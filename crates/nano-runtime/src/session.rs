//! Session facade over thread identifiers, checkpoints, and store.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use nano_checkpoint::ListOpts;
use nano_store::Store;
use nano_stream::{CancellationToken, StreamModes};
use nano_types::{Command, Result, RunnableConfig, StateSnapshot, StreamEnvelope};
use serde_json::json;

use crate::agent::DeepAgent;
use crate::approval::{
    ApprovalResponse, PendingApproval, PendingInteraction, PendingQuestion, QuestionRequest,
    QuestionResponse,
};
use crate::audit::{AuditConfig, AuditEvent, AuditEventKind, AuditIdentity};
use crate::builtin::Principal;
use crate::definition::{
    DefinitionMigration, RecordedDefinition, check_restore_compatibility, session_mismatch,
};
use crate::execution_batch::ExecutionBatch;
use crate::intake::{
    EvalCaseResult, EvalRunResult, assemble_eval_run, group_eval_runs, run_eval_suite,
};
use crate::journal::{
    CompletedTurnBinding, ReconcileRequest, SessionBinding, ToolExecution, ToolExecutionState,
    TurnIdentity, derive_turn_run_id, fresh_submission_id,
};
use crate::provenance::ContentSource;
use crate::run::RunHandle;
use crate::session_stream::{EnvelopeStream, StreamTurnCompletion, dedup_envelopes};
use crate::state::{CompactionRecord, HarnessState, MessageRecord, TodoItem, UsageTotals};
use crate::subagent::{
    SubAgentCreationGrant, SubAgentInboxMessage, SubAgentManager, SubAgentRunResult,
    SubAgentSessionRecord,
};
use crate::trace::{TraceEvent, TraceEventKind, TraceStatus, TraceTreeNode, build_trace_tree};

/// Creates and opens sessions for a compiled [`DeepAgent`].
#[derive(Clone)]
pub struct SessionManager {
    agent: DeepAgent,
    store: Option<Arc<dyn Store>>,
}

impl SessionManager {
    /// Creates a session manager.
    pub fn new(agent: DeepAgent, store: Option<Arc<dyn Store>>) -> Self {
        Self { agent, store }
    }

    /// Creates a new session with `id`.
    pub fn create(&self, id: impl Into<String>) -> Session {
        Session {
            id: id.into(),
            agent: self.agent.clone(),
            store: self.store.clone(),
        }
    }

    /// Opens an existing session id.
    pub fn open(&self, id: impl Into<String>) -> Session {
        self.create(id)
    }
}

/// One conversation session bound to a thread identifier.
#[derive(Clone)]
pub struct Session {
    id: String,
    agent: DeepAgent,
    store: Option<Arc<dyn Store>>,
}

impl Session {
    /// Returns the session / thread identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    fn config(&self) -> RunnableConfig {
        RunnableConfig::new()
            .with_thread_id(self.id.clone())
            .with_recursion_limit(self.agent.max_steps())
    }

    /// Checks that this session can continue under the compiled definition.
    ///
    /// A matching hash continues. A missing 0.1.x hash or a different hash
    /// returns [`nano_types::ErrorCode::SessionExecutionMismatch`] unless the
    /// caller first runs [`Self::migrate`].
    pub async fn restore(&self) -> Result<()> {
        let recorded = self.recorded_definition().await?;
        check_restore_compatibility(&recorded, self.agent.definition())?;
        if let Ok(state) = self.state().await {
            // Guardrails are repeatable: restore recomputes provenance instead of
            // treating historical tool results as new session input.
            let _snapshot = crate::provenance::ProvenanceSnapshot::from_state(&state);
            self.agent
                .guard_output(&self.id, &state, "", ContentSource::System)
                .await?;
        }
        Ok(())
    }

    /// Rebinds an incompatible session to the current definition and writes audit.
    ///
    /// `from_hash` must match the recorded hash. Use
    /// [`DefinitionMigration::unhashed`] for a 0.1.x session with no hash.
    pub async fn migrate(&self, migration: DefinitionMigration) -> Result<()> {
        let recorded = self.recorded_definition().await?;
        match &recorded {
            RecordedDefinition::Absent => {
                return Err(session_mismatch(
                    "cannot migrate a session that has not started",
                ));
            }
            RecordedDefinition::Unhashed => {
                if migration.from_hash.is_some() {
                    return Err(session_mismatch(
                        "migration from_hash does not match a session with no definition hash",
                    ));
                }
            }
            RecordedDefinition::Bound {
                definition_hash, ..
            } => {
                if migration.from_hash.as_deref() != Some(definition_hash.as_str()) {
                    return Err(session_mismatch(
                        "migration from_hash does not match the recorded definition hash",
                    ));
                }
                if definition_hash == self.agent.definition_hash()
                    && recorded_id_matches(&recorded, self.agent.definition_id())
                {
                    return Ok(());
                }
            }
        }
        let previous_hash = match &recorded {
            RecordedDefinition::Bound {
                definition_hash, ..
            } => Some(definition_hash.clone()),
            RecordedDefinition::Unhashed | RecordedDefinition::Absent => None,
        };
        self.write_binding(None).await?;
        let mut event = AuditEvent::new(
            AuditEventKind::DefinitionMigrated,
            &AuditIdentity {
                actor: self.agent.principal().clone(),
                definition_id: self.agent.definition_id().to_owned(),
                definition_hash: self.agent.definition_hash().to_owned(),
                policy_version: crate::audit::DEFAULT_POLICY_VERSION.into(),
            },
            self.id.clone(),
            self.agent.clock().now_ms(),
            "migrate",
            "definition_migration",
        );
        event.result_summary = Some(json!({
            "from_hash": previous_hash,
            "to_hash": self.agent.definition_hash(),
            "reason": migration.reason,
        }));
        self.agent.execution_store().append_audit(event).await?;
        Ok(())
    }

    /// Sends a user message and runs the agent.
    pub async fn send(&self, user_text: impl Into<String>) -> Result<HarnessState> {
        self.send_from(user_text, ContentSource::User).await
    }

    /// Sends input labeled with `source` and runs the agent.
    pub async fn send_from(
        &self,
        user_text: impl Into<String>,
        source: ContentSource,
    ) -> Result<HarnessState> {
        self.send_with_identity_from(user_text, TurnIdentity::new(), source)
            .await
    }

    /// Sends a user message with an explicit turn identity.
    ///
    /// Supplying `run_id` fixes both the public run id and the 0.2.x
    /// `submission_id` (they are 1:1). Supplying only `idempotency_key` derives
    /// a stable run id; repeating the same key with the same input returns the
    /// already-committed state without re-running the turn. Reusing a key with
    /// different input fails with [`nano_types::ErrorCode::IdempotencyConflict`],
    /// and reusing a run id fails with [`nano_types::ErrorCode::RunConflict`].
    pub async fn send_with_identity(
        &self,
        user_text: impl Into<String>,
        identity: TurnIdentity,
    ) -> Result<HarnessState> {
        self.send_with_identity_from(user_text, identity, ContentSource::User)
            .await
    }

    /// Sends input with an explicit turn identity and provenance `source`.
    ///
    /// Dropping the returned future before completion cancels the active run.
    /// Use [`Self::start_send_with_identity_from`] to keep a cancellable
    /// [`RunHandle`] explicitly.
    pub async fn send_with_identity_from(
        &self,
        user_text: impl Into<String>,
        identity: TurnIdentity,
        source: ContentSource,
    ) -> Result<HarnessState> {
        self.start_send_with_identity_from(user_text, identity, source)
            .await?
            .wait()
            .await
            .into_result()
    }

    /// Starts a cancellable turn run and returns its [`RunHandle`].
    pub async fn start_send(&self, user_text: impl Into<String>) -> Result<RunHandle> {
        self.start_send_with_identity_from(user_text, TurnIdentity::new(), ContentSource::User)
            .await
    }

    /// Starts a cancellable turn run with an explicit identity.
    pub async fn start_send_with_identity(
        &self,
        user_text: impl Into<String>,
        identity: TurnIdentity,
    ) -> Result<RunHandle> {
        self.start_send_with_identity_from(user_text, identity, ContentSource::User)
            .await
    }

    /// Starts a cancellable turn run with an explicit identity and provenance.
    ///
    /// The run is registered in the session/agent active-run registry so
    /// [`Self::cancel_active_runs`] and [`Self::cancel_run`] can cancel it,
    /// including from another task or a service cancel endpoint. A duplicate
    /// idempotent turn returns an already-[`RunStatus::Done`](crate::RunStatus)
    /// handle without re-executing.
    pub async fn start_send_with_identity_from(
        &self,
        user_text: impl Into<String>,
        identity: TurnIdentity,
        source: ContentSource,
    ) -> Result<RunHandle> {
        self.start_send_with_identity_from_with_cancel(
            user_text,
            identity,
            source,
            CancellationToken::new(),
        )
        .await
    }

    /// Starts a cancellable turn run with a caller-owned cancellation token.
    ///
    /// Service workers use this to share their lease/stale token with the
    /// graph and tool boundary. Cancelling the token is equivalent to
    /// [`Self::cancel_run`] for this run. If the token is already cancelled no
    /// turn binding or model/tool work is started.
    pub async fn start_send_with_identity_from_with_cancel(
        &self,
        user_text: impl Into<String>,
        identity: TurnIdentity,
        source: ContentSource,
        cancel_token: CancellationToken,
    ) -> Result<RunHandle> {
        if cancel_token.is_cancelled() {
            return Err(nano_types::GraphError::NodeCancelled { node: "run".into() });
        }
        self.restore().await?;
        let text = user_text.into();
        let state = self.state().await.unwrap_or_default();
        let request_hash = turn_request_hash(&self.id, &text, source)?;
        let resolved = self.resolve_turn_identity(identity)?;
        let previous_binding = self.binding().await?;
        if resolved.tracked
            && let Some(duplicate) = self
                .check_existing_turn(&state, &resolved, &request_hash, false)
                .await?
        {
            return Ok(RunHandle::ready(
                Some(resolved.run_id.clone()),
                Ok(duplicate),
            ));
        }
        self.agent
            .guard_input(&self.id, &state, text.clone(), source)
            .await?;
        self.write_binding_fields(
            Some(resolved.submission_id.clone()),
            Some(resolved.run_id.clone()),
            resolved.idempotency_key.clone(),
            Some(request_hash.clone()),
        )
        .await?;
        let guard = self.agent.active_runs().register(
            &self.id,
            Some(resolved.run_id.as_str()),
            &cancel_token,
        );
        let run_id = resolved.run_id.clone();
        let session = self.clone();
        let task_token = cancel_token.clone();
        let task = tokio::spawn(async move {
            let result = session
                .execute_turn_prepared(
                    text,
                    resolved,
                    request_hash,
                    source,
                    previous_binding,
                    &task_token,
                )
                .await;
            drop(guard);
            result
        });
        Ok(RunHandle::spawned(Some(run_id), cancel_token, task))
    }

    async fn execute_turn_prepared(
        &self,
        text: String,
        resolved: ResolvedTurn,
        request_hash: String,
        source: ContentSource,
        previous_binding: Option<SessionBinding>,
        cancel_token: &CancellationToken,
    ) -> Result<HarnessState> {
        let output = match self
            .agent
            .graph()
            .invoke_with_cancel(
                json!({
                    "messages": [MessageRecord::new(
                        format!("user-{}", crate::backend::now_ms_public()),
                        nano_prebuilt::Message::user(text),
                    ).with_source(source)],
                    "submission_id": resolved.submission_id.clone(),
                    "run_id": resolved.run_id.clone(),
                    "definition_hash": self.agent.definition_hash(),
                }),
                &self.config(),
                cancel_token,
            )
            .await
        {
            Ok(output) => output,
            Err(error) => {
                self.restore_binding(previous_binding).await?;
                return Err(error);
            }
        };
        let decoded = decode_state(output)?;
        if let Some(text) = decoded
            .messages
            .last()
            .and_then(|record| record.message.text())
        {
            self.agent
                .guard_output(&self.id, &decoded, text, ContentSource::System)
                .await?;
        }
        if resolved.tracked {
            self.record_completed_turn(&resolved, &request_hash).await?;
        }
        Ok(decoded)
    }

    /// Returns the run ids of currently registered active runs for this session.
    pub fn active_run_ids(&self) -> Vec<String> {
        self.agent.active_runs().active_run_ids(&self.id)
    }

    /// Cancels active runs of this session.
    ///
    /// When `run_id` is `Some`, only that run is cancelled; `None` cancels all
    /// active runs for the session. Returns the number of runs newly cancelled.
    pub fn cancel_active_runs(&self, run_id: Option<&str>) -> usize {
        self.agent.active_runs().cancel(&self.id, run_id)
    }

    /// Cancels one active run by its stable run id.
    pub fn cancel_run(&self, run_id: &str) -> bool {
        self.cancel_active_runs(Some(run_id)) > 0
    }

    /// Streams a user message and yields [`nano_types::StreamEnvelope`] events.
    pub async fn stream(
        &self,
        user_text: impl Into<String>,
        modes: impl Into<StreamModes>,
    ) -> Result<EnvelopeStream> {
        self.stream_with_identity_from(user_text, TurnIdentity::new(), ContentSource::User, modes)
            .await
    }

    /// Streams a user message with an explicit turn identity.
    pub async fn stream_with_identity(
        &self,
        user_text: impl Into<String>,
        modes: impl Into<StreamModes>,
        identity: TurnIdentity,
    ) -> Result<EnvelopeStream> {
        self.stream_with_identity_from(user_text, identity, ContentSource::User, modes)
            .await
    }

    /// Streams input with an explicit turn identity and provenance `source`.
    ///
    /// Duplicate stream retries return
    /// [`nano_types::ErrorCode::IdempotencyReplayUnavailable`] until durable
    /// event replay is implemented; they never re-execute the turn. The turn
    /// is recorded as completed only after the background graph run finishes
    /// successfully (via [`EnvelopeStream::finish`] or draining `next` to EOF).
    /// Dropping the stream early or cancelling it restores the previous binding
    /// and preserves already committed checkpoints.
    pub async fn stream_with_identity_from(
        &self,
        user_text: impl Into<String>,
        identity: TurnIdentity,
        source: ContentSource,
        modes: impl Into<StreamModes>,
    ) -> Result<EnvelopeStream> {
        self.restore().await?;
        let text = user_text.into();
        let modes = modes.into();
        let state = self.state().await.unwrap_or_default();
        let request_hash = turn_request_hash(&self.id, &text, source)?;
        let resolved = self.resolve_turn_identity(identity)?;
        let previous_binding = self.binding().await?;
        if resolved.tracked
            && self
                .check_existing_turn(&state, &resolved, &request_hash, true)
                .await?
                .is_some()
        {
            return Err(nano_types::GraphError::IdempotencyReplayUnavailable(
                format!(
                    "turn `{}` already ran; duplicate stream retries cannot be replayed",
                    resolved.run_id
                ),
            ));
        }
        self.agent
            .guard_input(&self.id, &state, text.clone(), source)
            .await?;
        self.write_binding_fields(
            Some(resolved.submission_id.clone()),
            Some(resolved.run_id.clone()),
            resolved.idempotency_key.clone(),
            Some(request_hash.clone()),
        )
        .await?;
        let binding_seq = self
            .binding()
            .await?
            .map(|binding| binding.last_stream_seq)
            .unwrap_or(0);
        let persisted_seq = self
            .agent
            .execution_store()
            .stream_watermark(&self.id)
            .await?
            .unwrap_or(0);
        let last_seq = binding_seq.max(persisted_seq);
        let cancel_token = CancellationToken::new();
        let guard = self.agent.active_runs().register(
            &self.id,
            Some(resolved.run_id.as_str()),
            &cancel_token,
        );
        let handle = match self
            .agent
            .graph()
            .stream_with_cancel(
                json!({
                    "messages": [MessageRecord::new(
                        format!("user-{}", crate::backend::now_ms_public()),
                        nano_prebuilt::Message::user(text),
                    ).with_source(source)],
                    "submission_id": resolved.submission_id.clone(),
                    "run_id": resolved.run_id.clone(),
                    "definition_hash": self.agent.definition_hash(),
                }),
                &self.config(),
                modes,
                &cancel_token,
            )
            .await
        {
            Ok(handle) => handle,
            Err(error) => {
                self.restore_binding(previous_binding).await?;
                return Err(error);
            }
        };
        let completion = StreamTurnCompletion {
            session: self.clone(),
            tracked: resolved.tracked,
            run_id: resolved.run_id.clone(),
            submission_id: resolved.submission_id.clone(),
            idempotency_key: resolved.idempotency_key.clone(),
            request_hash,
            previous_binding,
            guard,
        };
        Ok(EnvelopeStream::new(
            handle,
            self.id.clone(),
            Some(resolved.submission_id),
            if state.attempt_id.is_empty() {
                None
            } else {
                Some(state.attempt_id)
            },
            last_seq,
            self.agent.clock().as_ref(),
        )
        .with_run_id(Some(resolved.run_id))
        .with_execution_store(Arc::clone(self.agent.execution_store()))
        .with_turn_completion(completion))
    }

    /// Records the last emitted stream sequence for reconnect.
    pub async fn record_stream_seq(&self, seq: u64) -> Result<()> {
        let mut binding = self.binding().await?.unwrap_or(SessionBinding {
            session_id: self.id.clone(),
            definition_id: self.agent.definition_id().to_owned(),
            definition_hash: self.agent.definition_hash().to_owned(),
            ..SessionBinding::default()
        });
        binding.last_stream_seq = seq;
        self.agent
            .execution_store()
            .put_session_binding(binding)
            .await
    }

    /// Returns persisted stream envelopes for this session with `seq > after_seq`
    /// ordered by ascending seq.
    ///
    /// Replay reads the durable event table, not the `last_stream_seq` cursor.
    pub async fn stream_events_after(&self, after_seq: u64) -> Result<Vec<StreamEnvelope>> {
        self.agent
            .execution_store()
            .list_stream_events(&self.id, after_seq)
            .await
    }

    /// Returns the contiguous persisted stream watermark for this session.
    pub async fn stream_watermark(&self) -> Result<Option<u64>> {
        self.agent
            .execution_store()
            .stream_watermark(&self.id)
            .await
    }

    /// Drops duplicate stream envelopes by seq or event id.
    pub fn dedup_stream(
        events: Vec<nano_types::StreamEnvelope>,
    ) -> Vec<nano_types::StreamEnvelope> {
        dedup_envelopes(events)
    }

    /// Resumes a paused session with `command`.
    pub async fn resume(&self, command: Command) -> Result<HarnessState> {
        self.resume_with_cancel(command, CancellationToken::new())
            .await
    }

    /// Resumes a paused session with cooperative cancellation.
    pub async fn resume_with_cancel(
        &self,
        command: Command,
        cancel_token: CancellationToken,
    ) -> Result<HarnessState> {
        if cancel_token.is_cancelled() {
            return Err(nano_types::GraphError::NodeCancelled { node: "run".into() });
        }
        self.restore().await?;
        let output = self
            .agent
            .graph()
            .invoke_with_cancel(command, &self.config(), &cancel_token)
            .await?;
        decode_state(output)
    }

    /// Returns checkpoint history.
    pub async fn history(&self) -> Result<Vec<StateSnapshot>> {
        self.agent
            .graph()
            .get_state_history(&self.config(), ListOpts::default())
            .await
    }

    /// Forks this session from `checkpoint_id` into `new_session_id`.
    pub async fn fork(
        &self,
        checkpoint_id: &str,
        new_session_id: impl Into<String>,
    ) -> Result<Session> {
        let saver = self.agent.checkpointer().ok_or_else(|| {
            nano_types::GraphError::InvalidGraph("fork requires a checkpointer".into())
        })?;
        let tuple = saver
            .get_tuple(&self.config().with_checkpoint_id(checkpoint_id.to_owned()))
            .await?
            .ok_or_else(|| {
                nano_types::GraphError::TaskNotFound("checkpoint for the configured thread".into())
            })?;
        self.restore().await?;
        let child = Session {
            id: new_session_id.into(),
            agent: self.agent.clone(),
            store: self.store.clone(),
        };
        saver
            .put(
                &child.config(),
                tuple.checkpoint.clone(),
                tuple.metadata,
                tuple.checkpoint.channel_versions,
            )
            .await?;
        child.write_binding(None).await?;
        Ok(child)
    }

    /// Returns the latest state.
    pub async fn state(&self) -> Result<HarnessState> {
        let snapshot = self.agent.graph().get_state(&self.config()).await?;
        decode_state(snapshot.values)
    }

    /// Returns current todos.
    pub async fn todos(&self) -> Result<Vec<TodoItem>> {
        Ok(self.state().await?.todos)
    }

    /// Returns accumulated usage.
    pub async fn usage(&self) -> Result<UsageTotals> {
        Ok(self.state().await?.usage)
    }

    /// Returns compaction records.
    pub async fn compactions(&self) -> Result<Vec<CompactionRecord>> {
        Ok(self.state().await?.compactions)
    }

    /// Returns pending approval interactions for this session.
    pub async fn pending(&self) -> Result<Vec<PendingApproval>> {
        self.agent.execution_store().list_pending(&self.id).await
    }

    /// Returns pending approvals and questions for this session.
    pub async fn pending_interactions(&self) -> Result<Vec<PendingInteraction>> {
        let approvals = self
            .agent
            .execution_store()
            .list_pending(&self.id)
            .await?
            .into_iter()
            .map(|pending| PendingInteraction::ToolApproval(Box::new(pending)));
        let questions = self
            .pending_questions()
            .await?
            .into_iter()
            .map(|question| PendingInteraction::Question(Box::new(question)));
        let mut interactions: Vec<PendingInteraction> = approvals.chain(questions).collect();
        interactions.sort_by(|left, right| {
            left.expires_at_ms()
                .cmp(&right.expires_at_ms())
                .then_with(|| left.id().cmp(right.id()))
        });
        Ok(interactions)
    }

    /// Returns pending questions for this session, marking stale ones expired.
    pub async fn pending_questions(&self) -> Result<Vec<PendingQuestion>> {
        let now_ms = self.agent.clock().now_ms();
        let questions = self
            .agent
            .execution_store()
            .list_questions(&self.id)
            .await?;
        let mut active = Vec::new();
        for mut question in questions {
            if now_ms >= question.expires_at_ms {
                question.status = crate::approval::QuestionStatus::Expired;
                self.agent.execution_store().put_question(question).await?;
            } else {
                active.push(question);
            }
        }
        Ok(active)
    }

    /// Creates a pending question for the application/user to answer.
    pub async fn ask_question(&self, request: QuestionRequest) -> Result<PendingQuestion> {
        static QUESTION_COUNTER: AtomicU64 = AtomicU64::new(1);
        if request.question.trim().is_empty() {
            return Err(nano_types::GraphError::QuestionInvalid(
                "question text must not be empty".into(),
            ));
        }
        let now_ms = self.agent.clock().now_ms();
        let submission_id = self
            .binding()
            .await?
            .and_then(|binding| binding.submission_id)
            .unwrap_or_default();
        let sequence = QUESTION_COUNTER.fetch_add(1, Ordering::Relaxed);
        let question_id = format!(
            "q-{}-{sequence}",
            crate::canonical::sha256_hex(
                format!("{}:{}:{now_ms}", self.id, submission_id).as_bytes()
            )
        );
        let question = PendingQuestion::new(
            question_id,
            self.id.clone(),
            submission_id.clone(),
            request,
            now_ms,
        );
        self.agent
            .execution_store()
            .put_question(question.clone())
            .await?;
        let mut event = AuditEvent::new(
            AuditEventKind::QuestionAsked,
            &AuditIdentity {
                actor: self.agent.principal().clone(),
                definition_id: self.agent.definition_id().to_owned(),
                definition_hash: self.agent.definition_hash().to_owned(),
                policy_version: crate::audit::DEFAULT_POLICY_VERSION.into(),
            },
            self.id.clone(),
            now_ms,
            "ask_question",
            "application",
        );
        event.submission_id = (!submission_id.is_empty()).then_some(submission_id);
        event.result_summary = Some(json!({
            "question_id": question.interaction_id,
            "options": question.options.len(),
            "expires_at_ms": question.expires_at_ms,
        }));
        self.agent.execution_store().append_audit(event).await?;
        Ok(question)
    }

    /// Answers a pending question exactly once.
    pub async fn respond_question(
        &self,
        question_id: &str,
        response: QuestionResponse,
    ) -> Result<PendingQuestion> {
        let actor = self.agent.principal().clone();
        self.respond_question_as(question_id, response, &actor)
            .await
    }

    /// Answers a pending question as the supplied verified principal.
    ///
    /// Service layers that authenticate callers use this to record the real
    /// answering actor in the pending record and audit ledger.
    pub async fn respond_question_as(
        &self,
        question_id: &str,
        response: QuestionResponse,
        actor: &Principal,
    ) -> Result<PendingQuestion> {
        if let Some(question) = self
            .agent
            .execution_store()
            .get_question(question_id)
            .await?
            && question.session_id != self.id
        {
            return Err(nano_types::GraphError::QuestionInvalid(format!(
                "question `{question_id}` does not belong to session `{}`",
                self.id
            )));
        }
        let now_ms = self.agent.clock().now_ms();
        let answered = self
            .agent
            .execution_store()
            .consume_question(question_id, response, actor, now_ms)
            .await?;
        let mut event = AuditEvent::new(
            AuditEventKind::QuestionAnswered,
            &AuditIdentity {
                actor: actor.clone(),
                definition_id: self.agent.definition_id().to_owned(),
                definition_hash: self.agent.definition_hash().to_owned(),
                policy_version: crate::audit::DEFAULT_POLICY_VERSION.into(),
            },
            self.id.clone(),
            now_ms,
            "answered",
            "application",
        );
        event.attempt_id = Some(question_id.to_owned());
        event.result_summary = Some(json!({
            "question_id": question_id,
            "answered_by": actor.id,
        }));
        self.agent.execution_store().append_audit(event).await?;
        Ok(answered)
    }

    /// Cancels an approval or question interaction owned by this session.
    pub async fn cancel_interaction(&self, interaction_id: &str) -> Result<()> {
        if let Some(pending) = self
            .agent
            .execution_store()
            .get_pending(interaction_id)
            .await?
        {
            if pending.session_id != self.id {
                return Err(nano_types::GraphError::ApprovalMismatch(format!(
                    "approval `{interaction_id}` does not belong to session `{}`",
                    self.id
                )));
            }
            return self.cancel(interaction_id).await;
        }
        if let Some(question) = self
            .agent
            .execution_store()
            .get_question(interaction_id)
            .await?
        {
            if question.session_id != self.id {
                return Err(nano_types::GraphError::QuestionInvalid(format!(
                    "question `{interaction_id}` does not belong to session `{}`",
                    self.id
                )));
            }
            return self
                .agent
                .execution_store()
                .cancel_question(interaction_id)
                .await;
        }
        Err(nano_types::GraphError::QuestionInvalid(format!(
            "unknown interaction `{interaction_id}`"
        )))
    }

    /// Resumes the session by answering `approval_id`.
    pub async fn respond(
        &self,
        approval_id: &str,
        response: ApprovalResponse,
    ) -> Result<HarnessState> {
        self.respond_with_cancel(approval_id, response, CancellationToken::new())
            .await
    }

    /// Resumes the session by answering `approval_id` with cancellation.
    pub async fn respond_with_cancel(
        &self,
        approval_id: &str,
        mut response: ApprovalResponse,
        cancel_token: CancellationToken,
    ) -> Result<HarnessState> {
        response.approval_id = approval_id.to_owned();
        self.resume_with_cancel(
            Command::resume(nano_types::Resume::single(serde_json::to_value(response)?)),
            cancel_token,
        )
        .await
    }

    /// Cancels a pending approval that has not started execution.
    pub async fn cancel(&self, approval_id: &str) -> Result<()> {
        let pending = self
            .agent
            .execution_store()
            .get_pending(approval_id)
            .await?
            .ok_or_else(|| {
                nano_types::GraphError::ApprovalMismatch(format!(
                    "unknown approval `{approval_id}`"
                ))
            })?;
        self.agent
            .execution_store()
            .cancel_pending(approval_id)
            .await?;
        if let Some(mut record) = self
            .agent
            .execution_store()
            .get_execution(&pending.execution_id)
            .await?
            && matches!(
                record.state,
                ToolExecutionState::Proposed | ToolExecutionState::Approved
            )
        {
            let from = record.state;
            record.state = ToolExecutionState::Cancelled;
            record.updated_at_ms = self.agent.clock().now_ms();
            record.finished_at_ms = Some(record.updated_at_ms);
            self.agent
                .execution_store()
                .transition_execution(&record.execution_id.clone(), from, record)
                .await?;
        }
        Ok(())
    }

    /// Returns unknown executions, converting leftover `started` records first.
    pub async fn unknown_executions(&self) -> Result<Vec<ToolExecution>> {
        self.agent
            .execution_store()
            .list_unknown(&self.id, self.agent.clock().now_ms())
            .await
    }

    /// Reconciles an unknown execution. The model cannot call this path.
    pub async fn reconcile(&self, request: ReconcileRequest) -> Result<ToolExecution> {
        if request.actor.id == "model" {
            return Err(nano_types::GraphError::ReconcileRejected(
                "the model cannot reconcile an unknown execution".into(),
            ));
        }
        let record = self
            .agent
            .execution_store()
            .reconcile_execution(request.clone(), self.agent.clock().now_ms())
            .await?;
        let mut event = AuditEvent::new(
            AuditEventKind::Reconcile,
            &AuditIdentity {
                actor: request.actor.clone(),
                definition_id: self.agent.definition_id().to_owned(),
                definition_hash: self.agent.definition_hash().to_owned(),
                policy_version: crate::audit::DEFAULT_POLICY_VERSION.into(),
            },
            self.id.clone(),
            self.agent.clock().now_ms(),
            "reconcile",
            request.actor.id.clone(),
        );
        event.execution_id = Some(record.execution_id.clone());
        event.tool_name = Some(record.tool_name.clone());
        event.args_hash = Some(record.args_hash.clone());
        event.execution_state = Some(record.state);
        event.result_summary = record.result_summary.clone();
        self.agent.execution_store().append_audit(event).await?;
        Ok(record)
    }

    /// Returns the append-only audit ledger for this session.
    pub async fn audit(&self) -> Result<Vec<AuditEvent>> {
        self.agent.execution_store().list_audit(&self.id).await
    }

    /// Returns trace events for this session in recording order.
    pub async fn trace(&self) -> Result<Vec<TraceEvent>> {
        self.agent.execution_store().list_trace(&self.id).await
    }

    /// Returns trace events for one submission within this session.
    pub async fn trace_for_submission(&self, submission_id: &str) -> Result<Vec<TraceEvent>> {
        self.agent
            .execution_store()
            .list_trace_for_submission(&self.id, submission_id)
            .await
    }

    /// Returns this session's trace events organized by `parent_event_id`,
    /// including descendant sub-agent session traces.
    pub async fn trace_tree(&self) -> Result<Vec<TraceTreeNode>> {
        Ok(build_trace_tree(self.trace_with_descendants().await?))
    }

    /// Returns one submission's trace events organized by `parent_event_id`,
    /// including child events nested under that submission's `task` events.
    pub async fn trace_tree_for_submission(
        &self,
        submission_id: &str,
    ) -> Result<Vec<TraceTreeNode>> {
        let parent_events = self.trace_for_submission(submission_id).await?;
        if parent_events.is_empty() {
            return Ok(Vec::new());
        }
        let mut allowed: HashSet<String> = parent_events
            .iter()
            .map(|event| event.event_id.clone())
            .collect();
        let all_events = self.trace_with_descendants().await?;
        loop {
            let mut changed = false;
            for event in &all_events {
                if allowed.contains(&event.event_id) {
                    continue;
                }
                if event
                    .parent_event_id
                    .as_ref()
                    .is_some_and(|parent| allowed.contains(parent))
                {
                    allowed.insert(event.event_id.clone());
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let selected = all_events
            .into_iter()
            .filter(|event| allowed.contains(&event.event_id))
            .collect();
        Ok(build_trace_tree(selected))
    }

    async fn trace_with_descendants(&self) -> Result<Vec<TraceEvent>> {
        let mut events = self.trace().await?;
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        queue.push_back(self.id.clone());
        while let Some(parent_session_id) = queue.pop_front() {
            if !visited.insert(parent_session_id.clone()) {
                continue;
            }
            let children = self
                .agent
                .execution_store()
                .list_subagent_sessions(&parent_session_id)
                .await?;
            for child in children {
                if visited.contains(&child.session_id) {
                    continue;
                }
                let child_events = self
                    .agent
                    .execution_store()
                    .list_trace(&child.session_id)
                    .await?;
                events.extend(child_events);
                queue.push_back(child.session_id);
            }
        }
        Ok(events)
    }

    /// Returns the persistent sub-agent manager when defaults enable `task`.
    pub fn subagent_manager(&self) -> Option<&Arc<SubAgentManager>> {
        self.agent.subagent_manager()
    }

    /// Registers an explicit creation grant for this parent session.
    pub async fn grant_subagent_creation(
        &self,
        grant: SubAgentCreationGrant,
    ) -> Result<SubAgentCreationGrant> {
        if grant.parent_session_id != self.id {
            return Err(nano_types::GraphError::PolicyDenied(format!(
                "subagent creation grant parent `{}` does not match session `{}`",
                grant.parent_session_id, self.id
            )));
        }
        let manager = self.subagent_manager_required()?;
        manager.put_creation_grant(grant).await
    }

    /// Creates a persistent child sub-agent session owned by this session.
    pub async fn create_subagent(
        &self,
        subagent_type: &str,
        initial_prompt: Option<&str>,
    ) -> Result<SubAgentSessionRecord> {
        let manager = self.subagent_manager_required()?;
        manager
            .create_subagent(&self.id, subagent_type, initial_prompt)
            .await
    }

    /// Appends a follow-up message to a child session owned by this session.
    pub async fn follow_up_subagent(
        &self,
        session_id: &str,
        text: &str,
    ) -> Result<SubAgentInboxMessage> {
        self.owned_subagent(session_id).await?;
        self.subagent_manager_required()?
            .follow_up(session_id, text)
            .await
    }

    /// Runs a child session owned by this session.
    pub async fn run_subagent(&self, session_id: &str) -> Result<SubAgentRunResult> {
        self.owned_subagent(session_id).await?;
        self.subagent_manager_required()?
            .run_subagent(session_id)
            .await
    }

    /// Runs a child session owned by this session with a caller cancellation token.
    ///
    /// Cancelling the token cancels the child graph/model/tool work, marks the
    /// child `cancelled`, and rejects later messages/runs.
    pub async fn run_subagent_with_cancel(
        &self,
        session_id: &str,
        cancel: CancellationToken,
    ) -> Result<SubAgentRunResult> {
        self.owned_subagent(session_id).await?;
        self.subagent_manager_required()?
            .run_subagent_with_cancel(session_id, cancel)
            .await
    }

    /// Cancels a child session owned by this session.
    pub async fn cancel_subagent(&self, session_id: &str) -> Result<SubAgentSessionRecord> {
        self.owned_subagent(session_id).await?;
        self.subagent_manager_required()?.cancel(session_id).await
    }

    /// Closes a child session owned by this session.
    pub async fn close_subagent(&self, session_id: &str) -> Result<SubAgentSessionRecord> {
        self.owned_subagent(session_id).await?;
        self.subagent_manager_required()?.close(session_id).await
    }

    /// Returns the persisted status of a child session owned by this session.
    pub async fn subagent_status(&self, session_id: &str) -> Result<SubAgentSessionRecord> {
        self.owned_subagent(session_id).await
    }

    /// Returns the durable inbox of a child session owned by this session.
    pub async fn subagent_inbox(&self, session_id: &str) -> Result<Vec<SubAgentInboxMessage>> {
        self.owned_subagent(session_id).await?;
        self.subagent_manager_required()?.inbox(session_id).await
    }

    /// Returns child session trace events owned by this session.
    pub async fn subagent_trace(&self, session_id: &str) -> Result<Vec<TraceEvent>> {
        self.owned_subagent(session_id).await?;
        self.subagent_manager_required()?.trace(session_id).await
    }

    /// Lists direct child sub-agent sessions of this session.
    pub async fn list_subagents(&self) -> Result<Vec<SubAgentSessionRecord>> {
        self.subagent_manager_required()?
            .list_subagents(&self.id)
            .await
    }

    fn subagent_manager_required(&self) -> Result<&Arc<SubAgentManager>> {
        self.agent.subagent_manager().ok_or_else(|| {
            nano_types::GraphError::InvalidGraph(
                "sub-agent APIs require an agent compiled with defaults".into(),
            )
        })
    }

    async fn owned_subagent(&self, session_id: &str) -> Result<SubAgentSessionRecord> {
        let record = self.subagent_manager_required()?.status(session_id).await?;
        if record.parent_session_id != self.id {
            return Err(nano_types::GraphError::PolicyDenied(format!(
                "subagent session `{session_id}` does not belong to session `{}`",
                self.id
            )));
        }
        Ok(record)
    }

    /// Runs the 20-case intake eval on this session and persists each case.
    ///
    /// Every case row is bound to this session id, a real `submission_id`
    /// (turn id), the caller-provided `run_id`, and a runtime
    /// `TraceEvent(kind = eval)` event id. When the session has not started a
    /// turn yet, a bound eval submission id is created so the linkage is still
    /// a real session binding rather than an unbound synthetic label.
    ///
    /// Eval rows are stored in the execution store and can be queried by
    /// session, turn, or run id. Re-running an existing `run_id` is rejected
    /// before any trace or eval rows are written.
    pub async fn run_intake_eval(
        &self,
        run_id: &str,
        enable_rewrite: bool,
    ) -> Result<EvalRunResult> {
        if run_id.trim().is_empty() {
            return Err(nano_types::GraphError::Internal(
                "eval run_id must not be empty".into(),
            ));
        }
        if !self
            .agent
            .execution_store()
            .list_eval_results_for_run(&self.id, run_id)
            .await?
            .is_empty()
        {
            return Err(nano_types::GraphError::Internal(format!(
                "eval run `{run_id}` already exists for session `{}`",
                self.id
            )));
        }
        let existing_submission = self
            .binding()
            .await?
            .and_then(|binding| binding.submission_id)
            .filter(|submission_id| !submission_id.is_empty());
        let submission_id = match existing_submission {
            Some(submission_id) => submission_id,
            None => {
                let generated = format!(
                    "sub-{}",
                    crate::canonical::sha256_hex(
                        format!(
                            "eval:{}:{run_id}:{}",
                            self.id,
                            crate::backend::now_ms_public()
                        )
                        .as_bytes()
                    )
                );
                self.write_binding(Some(generated.clone())).await?;
                generated
            }
        };
        let parent_event_id = self
            .agent
            .execution_store()
            .list_trace_for_submission(&self.id, &submission_id)
            .await?
            .into_iter()
            .rev()
            .find(|event| event.kind != TraceEventKind::Eval)
            .map(|event| event.event_id);
        let turn_id = submission_id.clone();
        let mut run = run_eval_suite(&self.id, run_id, enable_rewrite);
        let now_ms = self.agent.clock().now_ms();
        for (index, row) in run.rows.iter_mut().enumerate() {
            row.turn_id = turn_id.clone();
            let mut event = TraceEvent::started(
                TraceEventKind::Eval,
                row.case_id.clone(),
                self.id.clone(),
                now_ms.saturating_add(index as u64),
            );
            event.status = if row.passed {
                TraceStatus::Succeeded
            } else {
                TraceStatus::Failed
            };
            event.submission_id = Some(submission_id.clone());
            event.parent_event_id = parent_event_id.clone();
            event.attributes = json!({
                "run_id": row.run_id,
                "case_id": row.case_id,
                "turn_id": row.turn_id,
                "session_id": self.id,
                "expected": row.expected,
                "actual": row.actual,
                "passed": row.passed,
            });
            let stored = self.agent.execution_store().append_trace(event).await?;
            row.runtime_event_ids = vec![stored.event_id];
            self.agent
                .execution_store()
                .append_eval_result(row.clone())
                .await?;
        }
        Ok(run)
    }

    /// Returns all stored eval case results for this session.
    pub async fn eval_results(&self) -> Result<Vec<EvalCaseResult>> {
        self.agent
            .execution_store()
            .list_eval_results(&self.id)
            .await
    }

    /// Returns stored eval case results for one real turn / submission id.
    pub async fn eval_results_for_turn(&self, turn_id: &str) -> Result<Vec<EvalCaseResult>> {
        self.agent
            .execution_store()
            .list_eval_results_for_turn(&self.id, turn_id)
            .await
    }

    /// Returns stored eval results for this session grouped by run id.
    pub async fn eval_runs(&self) -> Result<Vec<EvalRunResult>> {
        let rows = self.eval_results().await?;
        Ok(group_eval_runs(&self.id, rows))
    }

    /// Returns stored eval runs for one real turn / submission id.
    pub async fn eval_runs_for_turn(&self, turn_id: &str) -> Result<Vec<EvalRunResult>> {
        let rows = self.eval_results_for_turn(turn_id).await?;
        Ok(group_eval_runs(&self.id, rows))
    }

    /// Returns one stored eval run for this session, if present.
    pub async fn eval_run(&self, run_id: &str) -> Result<Option<EvalRunResult>> {
        let rows = self
            .agent
            .execution_store()
            .list_eval_results_for_run(&self.id, run_id)
            .await?;
        if rows.is_empty() {
            Ok(None)
        } else {
            Ok(Some(assemble_eval_run(&self.id, run_id, rows)))
        }
    }

    /// Exports the audit ledger when export is enabled.
    pub async fn export_audit(&self, config: &AuditConfig) -> Result<Vec<AuditEvent>> {
        if !config.export_enabled {
            return Ok(Vec::new());
        }
        let events = self.audit().await?;
        if let Some(retention_ms) = config.retention_ms {
            let now = self.agent.clock().now_ms();
            return Ok(events
                .into_iter()
                .filter(|event| now.saturating_sub(event.ts_ms) <= retention_ms)
                .collect());
        }
        Ok(events)
    }

    /// Revokes a grant and records `grant_revoked`.
    pub async fn revoke_grant(&self, grant_id: &str) -> Result<()> {
        let grant = self
            .agent
            .execution_store()
            .get_grant(grant_id)
            .await?
            .ok_or_else(|| {
                nano_types::GraphError::GrantInvalid(format!("unknown grant `{grant_id}`"))
            })?;
        let now_ms = self.agent.clock().now_ms();
        let mut event = AuditEvent::new(
            AuditEventKind::GrantRevoked,
            &AuditIdentity {
                actor: self.agent.principal().clone(),
                definition_id: self.agent.definition_id().to_owned(),
                definition_hash: self.agent.definition_hash().to_owned(),
                policy_version: crate::audit::DEFAULT_POLICY_VERSION.into(),
            },
            self.id.clone(),
            now_ms,
            "grant_revoke",
            "grant",
        );
        event.grant_id = Some(grant.grant_id.clone());
        event.grant_scope = Some(grant.scope.clone());
        event.tool_name = Some(grant.tool_name.clone());
        let mut batch = ExecutionBatch::new();
        batch.revoke_grants.push((grant_id.to_owned(), now_ms));
        batch.audit_events.push(event);
        self.agent.execution_store().commit_batch(batch).await
    }

    /// Returns the session definition binding written at send time.
    pub async fn binding(&self) -> Result<Option<SessionBinding>> {
        self.agent
            .execution_store()
            .get_session_binding(&self.id)
            .await
    }

    /// Returns the session principal used for reconcile authorization.
    pub fn principal(&self) -> &Principal {
        self.agent.principal()
    }

    async fn write_binding(&self, submission_id: Option<String>) -> Result<()> {
        let run_id = submission_id.clone();
        self.write_binding_fields(submission_id, run_id, None, None)
            .await
    }

    async fn write_binding_fields(
        &self,
        submission_id: Option<String>,
        run_id: Option<String>,
        idempotency_key: Option<String>,
        request_hash: Option<String>,
    ) -> Result<()> {
        let previous = self.binding().await?;
        let last_stream_seq = previous
            .as_ref()
            .map(|binding| binding.last_stream_seq)
            .unwrap_or(0);
        let completed_turns = previous
            .map(|binding| binding.completed_turns)
            .unwrap_or_default();
        self.agent
            .execution_store()
            .put_session_binding(SessionBinding {
                session_id: self.id.clone(),
                definition_id: self.agent.definition_id().to_owned(),
                definition_hash: self.agent.definition_hash().to_owned(),
                submission_id,
                run_id,
                idempotency_key,
                request_hash,
                completed_turns,
                last_stream_seq,
            })
            .await
    }

    async fn record_completed_turn(
        &self,
        resolved: &ResolvedTurn,
        request_hash: &str,
    ) -> Result<()> {
        let mut binding = self.binding().await?.unwrap_or(SessionBinding {
            session_id: self.id.clone(),
            definition_id: self.agent.definition_id().to_owned(),
            definition_hash: self.agent.definition_hash().to_owned(),
            ..SessionBinding::default()
        });
        let already_recorded = binding.completed_turns.iter().any(|record| {
            record.run_id == resolved.run_id
                && record.idempotency_key == resolved.idempotency_key
                && record.request_hash == request_hash
        });
        if !already_recorded {
            binding.completed_turns.push(CompletedTurnBinding {
                run_id: resolved.run_id.clone(),
                idempotency_key: resolved.idempotency_key.clone(),
                request_hash: request_hash.to_owned(),
            });
        }
        binding.submission_id = Some(resolved.submission_id.clone());
        binding.run_id = Some(resolved.run_id.clone());
        binding.idempotency_key = resolved.idempotency_key.clone();
        binding.request_hash = Some(request_hash.to_owned());
        self.agent
            .execution_store()
            .put_session_binding(binding)
            .await
    }

    pub(crate) async fn complete_stream_turn(
        &self,
        run_id: &str,
        submission_id: &str,
        idempotency_key: Option<String>,
        request_hash: &str,
        tracked: bool,
    ) -> Result<()> {
        if !tracked {
            return Ok(());
        }
        let resolved = ResolvedTurn {
            run_id: run_id.to_owned(),
            submission_id: submission_id.to_owned(),
            idempotency_key,
            tracked: true,
        };
        self.record_completed_turn(&resolved, request_hash).await
    }

    pub(crate) async fn restore_binding(&self, previous: Option<SessionBinding>) -> Result<()> {
        match previous {
            Some(binding) => {
                self.agent
                    .execution_store()
                    .put_session_binding(binding)
                    .await
            }
            None => {
                let last_stream_seq = self
                    .binding()
                    .await?
                    .map(|binding| binding.last_stream_seq)
                    .unwrap_or(0);
                self.agent
                    .execution_store()
                    .put_session_binding(SessionBinding {
                        session_id: self.id.clone(),
                        definition_id: self.agent.definition_id().to_owned(),
                        definition_hash: self.agent.definition_hash().to_owned(),
                        last_stream_seq,
                        ..SessionBinding::default()
                    })
                    .await
            }
        }
    }

    fn resolve_turn_identity(&self, identity: TurnIdentity) -> Result<ResolvedTurn> {
        identity.validate()?;
        let (run_id, tracked) = match identity.run_id {
            Some(run_id) => (run_id, true),
            None => match identity.idempotency_key.as_deref() {
                Some(key) => (
                    derive_turn_run_id("session", &self.agent.principal().id, &self.id, key),
                    true,
                ),
                None => (
                    fresh_submission_id(&self.id, self.agent.clock().now_ms()),
                    false,
                ),
            },
        };
        Ok(ResolvedTurn {
            submission_id: run_id.clone(),
            run_id,
            idempotency_key: identity.idempotency_key,
            tracked,
        })
    }

    async fn check_existing_turn(
        &self,
        state: &HarnessState,
        resolved: &ResolvedTurn,
        request_hash: &str,
        stream: bool,
    ) -> Result<Option<HarnessState>> {
        let Some(binding) = self.binding().await? else {
            return Ok(None);
        };
        let mut candidates: Vec<(CompletedTurnBinding, bool)> = binding
            .completed_turns
            .iter()
            .cloned()
            .map(|record| (record, true))
            .collect();
        if let Some(latest_run) = binding.effective_run_id() {
            let represented = candidates
                .iter()
                .any(|(record, _)| record.run_id == latest_run);
            if !represented {
                candidates.push((
                    CompletedTurnBinding {
                        run_id: latest_run.to_owned(),
                        idempotency_key: binding.idempotency_key.clone(),
                        request_hash: binding.request_hash.clone().unwrap_or_default(),
                    },
                    false,
                ));
            }
        }
        if let Some(key) = resolved.idempotency_key.as_deref() {
            if let Some((record, completed)) = candidates
                .iter()
                .find(|(record, _)| record.idempotency_key.as_deref() == Some(key))
            {
                let same_request =
                    record.run_id == resolved.run_id && record.request_hash == request_hash;
                if same_request {
                    return self.duplicate_turn(state, resolved, stream, *completed);
                }
                return Err(nano_types::GraphError::IdempotencyConflict(format!(
                    "idempotency key `{key}` was already used with a different turn request"
                )));
            }
            if candidates
                .iter()
                .any(|(record, _)| record.run_id == resolved.run_id)
            {
                return Err(nano_types::GraphError::RunConflict(format!(
                    "run id `{}` was already used by a different turn submission",
                    resolved.run_id
                )));
            }
            return Ok(None);
        }
        if let Some((record, completed)) = candidates
            .iter()
            .find(|(record, _)| record.run_id == resolved.run_id)
        {
            if record.idempotency_key.is_some() {
                return Err(nano_types::GraphError::RunConflict(format!(
                    "run id `{}` was already used with an idempotency key",
                    resolved.run_id
                )));
            }
            if record.request_hash == request_hash {
                return self.duplicate_turn(state, resolved, stream, *completed);
            }
            return Err(nano_types::GraphError::RunConflict(format!(
                "run id `{}` was already used by a different turn request",
                resolved.run_id
            )));
        }
        Ok(None)
    }

    fn duplicate_turn(
        &self,
        state: &HarnessState,
        resolved: &ResolvedTurn,
        stream: bool,
        completed: bool,
    ) -> Result<Option<HarnessState>> {
        if stream {
            return Err(nano_types::GraphError::IdempotencyReplayUnavailable(
                format!(
                    "turn `{}` already ran; duplicate stream retries cannot be replayed",
                    resolved.run_id
                ),
            ));
        }
        if effective_state_run(state) == resolved.run_id {
            return Ok(Some(state.clone()));
        }
        if completed {
            return Err(nano_types::GraphError::IdempotencyReplayUnavailable(
                format!(
                    "turn `{}` already ran but the current session state has moved on",
                    resolved.run_id
                ),
            ));
        }
        Ok(None)
    }

    async fn recorded_definition(&self) -> Result<RecordedDefinition> {
        if let Some(binding) = self
            .agent
            .execution_store()
            .get_session_binding(&self.id)
            .await?
        {
            if binding.definition_hash.is_empty() {
                return Ok(RecordedDefinition::Unhashed);
            }
            return Ok(RecordedDefinition::Bound {
                definition_id: binding.definition_id,
                definition_hash: binding.definition_hash,
            });
        }
        if self.agent.checkpointer().is_none() {
            return Ok(RecordedDefinition::Absent);
        }
        let snapshot = self.agent.graph().get_state(&self.config()).await?;
        let empty = snapshot
            .values
            .as_object()
            .is_none_or(serde_json::Map::is_empty)
            && snapshot.metadata.is_none();
        if empty {
            return Ok(RecordedDefinition::Absent);
        }
        let state_hash = snapshot
            .values
            .get("definition_hash")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if state_hash.is_empty() {
            Ok(RecordedDefinition::Unhashed)
        } else {
            Ok(RecordedDefinition::Bound {
                definition_id: self.agent.definition_id().to_owned(),
                definition_hash: state_hash.to_owned(),
            })
        }
    }
}

#[derive(Clone, Debug)]
struct ResolvedTurn {
    run_id: String,
    submission_id: String,
    idempotency_key: Option<String>,
    tracked: bool,
}

fn effective_state_run(state: &HarnessState) -> &str {
    if state.run_id.is_empty() {
        &state.submission_id
    } else {
        &state.run_id
    }
}

fn turn_request_hash(session_id: &str, text: &str, source: ContentSource) -> Result<String> {
    let payload = json!({
        "v": 1,
        "session_id": session_id,
        "text": text,
        "source": source.as_str(),
    });
    let bytes = crate::canonical::canonical_json_bytes(&payload)?;
    Ok(crate::canonical::sha256_hex(&bytes))
}

fn recorded_id_matches(recorded: &RecordedDefinition, current_id: &str) -> bool {
    match recorded {
        RecordedDefinition::Bound { definition_id, .. } => definition_id == current_id,
        RecordedDefinition::Absent | RecordedDefinition::Unhashed => false,
    }
}

fn decode_state(value: serde_json::Value) -> Result<HarnessState> {
    let mut value = value;
    if let Some(object) = value.as_object_mut() {
        object.remove(nano_types::constants::INTERRUPT);
    }
    serde_json::from_value(value).map_err(nano_types::GraphError::from)
}
