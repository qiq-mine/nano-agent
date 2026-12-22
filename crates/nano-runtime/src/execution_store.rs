//! Execution-store trait and in-memory implementation for grants, approvals, journal, and audit.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nano_checkpoint::{
    Checkpoint, CheckpointMetadata, CheckpointSaver, CheckpointTuple, ListOpts, PendingWrite,
    Serializer,
};
use nano_types::{GraphError, Result, RunnableConfig, StreamEnvelope};

use crate::approval::{
    PendingApproval, PendingInteraction, PendingQuestion, PendingStatus, QuestionResponse,
    QuestionStatus,
};
use crate::audit::{AuditEvent, generate_hmac_key};
use crate::execution_batch::{
    CheckpointWrite, ExecutionBatch, ExecutionTransition, PendingConsume,
};
use crate::grant::Grant;
use crate::intake::EvalCaseResult;
use crate::journal::{
    ReconcileRequest, SessionBinding, ToolExecution, ToolExecutionState, apply_reconcile,
    ensure_transition,
};
use crate::skills::SkillRecord;
use crate::subagent::{
    SubAgentCreationGrant, SubAgentInboxMessage, SubAgentInboxStatus, SubAgentSessionRecord,
    SubAgentSessionStatus, apply_subagent_usage, cancel_subagent_record, close_subagent_record,
    finish_subagent_run_record, reserve_subagent_call, validate_subagent_creation_record,
};
use crate::trace::TraceEvent;

/// Persistence for grants, pending approvals, journal, audit, and session bindings.
///
/// SQLite and Postgres implementations store these tables in the same database
/// as checkpoints and can commit them in one transaction.
#[async_trait]
pub trait ExecutionStore: Send + Sync {
    /// Inserts or replaces a grant after validation by the caller.
    async fn put_grant(&self, grant: Grant) -> Result<()>;

    /// Returns grants for `session_id`.
    async fn list_grants(&self, session_id: &str) -> Result<Vec<Grant>>;

    /// Returns one grant by id.
    async fn get_grant(&self, grant_id: &str) -> Result<Option<Grant>>;

    /// Marks a grant revoked at `now_ms`.
    async fn revoke_grant(&self, grant_id: &str, now_ms: u64) -> Result<()>;

    /// Inserts a pending approval.
    async fn put_pending(&self, pending: PendingApproval) -> Result<()>;

    /// Returns a pending approval by id.
    async fn get_pending(&self, approval_id: &str) -> Result<Option<PendingApproval>>;

    /// Returns the latest pending approval for an execution, if any.
    async fn pending_for_execution(
        &self,
        session_id: &str,
        execution_id: &str,
    ) -> Result<Option<PendingApproval>>;

    /// Returns the latest approval for an execution and argument hash.
    async fn pending_for_args(
        &self,
        session_id: &str,
        execution_id: &str,
        args_hash: &str,
    ) -> Result<Option<PendingApproval>>;

    /// Compare-and-swap `pending -> consumed`. Returns the consumed record.
    async fn consume_pending(
        &self,
        approval_id: &str,
        nonce: &str,
        args_hash: &str,
        now_ms: u64,
        response: crate::approval::ApprovalResponse,
    ) -> Result<PendingApproval>;

    /// Marks a pending approval expired.
    async fn expire_pending(&self, approval_id: &str) -> Result<()>;

    /// Marks a pending approval cancelled.
    async fn cancel_pending(&self, approval_id: &str) -> Result<()>;

    /// Returns pending interactions for `session_id`.
    async fn list_pending(&self, session_id: &str) -> Result<Vec<PendingApproval>>;

    /// Inserts or replaces a pending question.
    async fn put_question(&self, question: PendingQuestion) -> Result<()>;

    /// Returns a pending question by interaction id.
    async fn get_question(&self, question_id: &str) -> Result<Option<PendingQuestion>>;

    /// Returns pending (unanswered) questions for `session_id`.
    async fn list_questions(&self, session_id: &str) -> Result<Vec<PendingQuestion>>;

    /// Compare-and-swap `pending -> answered`.
    async fn consume_question(
        &self,
        question_id: &str,
        response: QuestionResponse,
        actor: &crate::builtin::Principal,
        now_ms: u64,
    ) -> Result<PendingQuestion>;

    /// Cancels a pending question.
    async fn cancel_question(&self, question_id: &str) -> Result<()>;

    /// Returns all pending approval and question interactions for `session_id`.
    async fn list_pending_interactions(&self, session_id: &str) -> Result<Vec<PendingInteraction>> {
        let approvals = self
            .list_pending(session_id)
            .await?
            .into_iter()
            .map(|pending| PendingInteraction::ToolApproval(Box::new(pending)));
        let questions = self
            .list_questions(session_id)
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

    /// Inserts a journal record. Fails if `execution_id` already exists.
    async fn insert_execution(&self, record: ToolExecution) -> Result<()>;

    /// Returns one journal record.
    async fn get_execution(&self, execution_id: &str) -> Result<Option<ToolExecution>>;

    /// Returns journal records for `session_id`.
    async fn list_executions(&self, session_id: &str) -> Result<Vec<ToolExecution>>;

    /// Compare-and-swap a journal state transition and replace the record.
    async fn transition_execution(
        &self,
        execution_id: &str,
        from: ToolExecutionState,
        record: ToolExecution,
    ) -> Result<ToolExecution>;

    /// Converts leftover `started` records in `session_id` to `unknown`.
    async fn recover_started(&self, session_id: &str, now_ms: u64) -> Result<Vec<ToolExecution>>;

    /// Lists `unknown` records, recovering leftover `started` rows first.
    async fn list_unknown(&self, session_id: &str, now_ms: u64) -> Result<Vec<ToolExecution>> {
        self.recover_started(session_id, now_ms).await
    }

    /// Reconciles an `unknown` record.
    async fn reconcile_execution(
        &self,
        request: ReconcileRequest,
        now_ms: u64,
    ) -> Result<ToolExecution>;

    /// Writes session definition binding metadata.
    async fn put_session_binding(&self, binding: SessionBinding) -> Result<()>;

    /// Returns the session definition binding, if any.
    async fn get_session_binding(&self, session_id: &str) -> Result<Option<SessionBinding>>;

    /// Appends one audit event. Existing rows are never updated.
    async fn append_audit(&self, event: AuditEvent) -> Result<AuditEvent>;

    /// Returns audit events for `session_id` in sequence order.
    async fn list_audit(&self, session_id: &str) -> Result<Vec<AuditEvent>>;

    /// Appends one trace event. Existing rows are never updated.
    async fn append_trace(&self, event: TraceEvent) -> Result<TraceEvent>;

    /// Returns trace events for `session_id` in recording order.
    async fn list_trace(&self, session_id: &str) -> Result<Vec<TraceEvent>>;

    /// Returns trace events for one submission within `session_id`.
    async fn list_trace_for_submission(
        &self,
        session_id: &str,
        submission_id: &str,
    ) -> Result<Vec<TraceEvent>> {
        Ok(self
            .list_trace(session_id)
            .await?
            .into_iter()
            .filter(|event| event.submission_id.as_deref() == Some(submission_id))
            .collect())
    }

    /// Appends one stream envelope for replay.
    ///
    /// `(session_id, seq)` and `event_id` are unique. Built-in stores persist
    /// accepted events and advance a per-session contiguous watermark; the
    /// default implementation is a no-op for source compatibility with custom
    /// stores.
    async fn append_stream_event(&self, event: StreamEnvelope) -> Result<StreamEnvelope> {
        Ok(event)
    }

    /// Lists persisted stream envelopes for `session_id` with `seq > after_seq`
    /// ordered by ascending `seq`.
    async fn list_stream_events(
        &self,
        _session_id: &str,
        _after_seq: u64,
    ) -> Result<Vec<StreamEnvelope>> {
        Ok(Vec::new())
    }

    /// Returns the contiguous persisted stream watermark for `session_id`.
    async fn stream_watermark(&self, _session_id: &str) -> Result<Option<u64>> {
        Ok(None)
    }

    /// Appends one eval case result. `(session_id, run_id, case_id)` must be unique.
    async fn append_eval_result(&self, result: EvalCaseResult) -> Result<EvalCaseResult>;

    /// Returns eval case results for `session_id` in append order.
    async fn list_eval_results(&self, session_id: &str) -> Result<Vec<EvalCaseResult>>;

    /// Returns eval case results for one run within `session_id`.
    async fn list_eval_results_for_run(
        &self,
        session_id: &str,
        run_id: &str,
    ) -> Result<Vec<EvalCaseResult>> {
        Ok(self
            .list_eval_results(session_id)
            .await?
            .into_iter()
            .filter(|row| row.run_id == run_id)
            .collect())
    }

    /// Returns eval case results for one turn within `session_id`.
    async fn list_eval_results_for_turn(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<Vec<EvalCaseResult>> {
        Ok(self
            .list_eval_results(session_id)
            .await?
            .into_iter()
            .filter(|row| row.turn_id == turn_id)
            .collect())
    }

    /// Inserts or replaces a sub-agent creation grant.
    async fn put_subagent_creation_grant(&self, _grant: SubAgentCreationGrant) -> Result<()> {
        Err(GraphError::Internal(
            "execution store does not implement subagent persistence".into(),
        ))
    }

    /// Lists sub-agent creation grants for a parent session.
    async fn list_subagent_creation_grants(
        &self,
        _parent_session_id: &str,
    ) -> Result<Vec<SubAgentCreationGrant>> {
        Err(GraphError::Internal(
            "execution store does not implement subagent persistence".into(),
        ))
    }

    /// Atomically creates a child session after enforcing grant and tree budgets.
    async fn create_subagent_session(
        &self,
        _record: SubAgentSessionRecord,
        _max_children: u32,
    ) -> Result<SubAgentSessionRecord> {
        Err(GraphError::Internal(
            "execution store does not implement subagent persistence".into(),
        ))
    }

    /// Returns one persisted sub-agent session.
    async fn get_subagent_session(
        &self,
        _session_id: &str,
    ) -> Result<Option<SubAgentSessionRecord>> {
        Err(GraphError::Internal(
            "execution store does not implement subagent persistence".into(),
        ))
    }

    /// Lists direct child sub-agent sessions of `parent_session_id`.
    async fn list_subagent_sessions(
        &self,
        _parent_session_id: &str,
    ) -> Result<Vec<SubAgentSessionRecord>> {
        Ok(Vec::new())
    }

    /// Atomically checks and reserves one sub-agent model call.
    async fn reserve_subagent_model_call(
        &self,
        _session_id: &str,
        _now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        Err(GraphError::Internal(
            "execution store does not implement subagent persistence".into(),
        ))
    }

    /// Atomically checks and reserves one sub-agent tool call.
    async fn reserve_subagent_tool_call(
        &self,
        _session_id: &str,
        _now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        Err(GraphError::Internal(
            "execution store does not implement subagent persistence".into(),
        ))
    }

    /// Persists one model usage observation for a sub-agent session.
    async fn record_subagent_usage(
        &self,
        _session_id: &str,
        _prompt_tokens: u64,
        _completion_tokens: u64,
        _total_tokens: u64,
        _usage_reported: bool,
        _now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        Err(GraphError::Internal(
            "execution store does not implement subagent persistence".into(),
        ))
    }

    /// Finishes a sub-agent run, returning a running session to active.
    async fn finish_subagent_run(
        &self,
        _session_id: &str,
        _now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        Err(GraphError::Internal(
            "execution store does not implement subagent persistence".into(),
        ))
    }

    /// Cancels a sub-agent session.
    async fn cancel_subagent_session(
        &self,
        _session_id: &str,
        _now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        Err(GraphError::Internal(
            "execution store does not implement subagent persistence".into(),
        ))
    }

    /// Closes a sub-agent session.
    async fn close_subagent_session(
        &self,
        _session_id: &str,
        _now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        Err(GraphError::Internal(
            "execution store does not implement subagent persistence".into(),
        ))
    }

    /// Appends a durable inbox message, assigning its sequence number.
    async fn append_subagent_inbox(
        &self,
        _message: SubAgentInboxMessage,
    ) -> Result<SubAgentInboxMessage> {
        Err(GraphError::Internal(
            "execution store does not implement subagent persistence".into(),
        ))
    }

    /// Lists durable inbox messages for a child session in sequence order.
    async fn list_subagent_inbox(&self, _session_id: &str) -> Result<Vec<SubAgentInboxMessage>> {
        Err(GraphError::Internal(
            "execution store does not implement subagent persistence".into(),
        ))
    }

    /// Updates the delivery status of an inbox message.
    async fn update_subagent_inbox_status(
        &self,
        _message_id: &str,
        _status: SubAgentInboxStatus,
        _now_ms: u64,
    ) -> Result<()> {
        Err(GraphError::Internal(
            "execution store does not implement subagent persistence".into(),
        ))
    }

    /// Inserts or replaces a verified skill registry record.
    async fn put_skill_record(&self, _record: SkillRecord) -> Result<()> {
        Err(GraphError::Internal(
            "execution store does not implement skill persistence".into(),
        ))
    }

    /// Returns a verified skill registry record by name.
    async fn get_skill_record(&self, _name: &str) -> Result<Option<SkillRecord>> {
        Ok(None)
    }

    /// Lists verified skill registry records ordered by name.
    async fn list_skill_records(&self) -> Result<Vec<SkillRecord>> {
        Ok(Vec::new())
    }

    /// Removes a verified skill registry record.
    async fn remove_skill_record(&self, _name: &str) -> Result<()> {
        Err(GraphError::Internal(
            "execution store does not implement skill persistence".into(),
        ))
    }

    /// Returns the store-level HMAC key used for low-entropy secret summaries.
    async fn hmac_key(&self) -> Result<Vec<u8>>;

    /// Commits journal, pending, grant, audit, and checkpoint writes together.
    async fn commit_batch(&self, batch: ExecutionBatch) -> Result<()>;

    /// Reads back one checkpoint row written through [`Self::commit_batch`].
    ///
    /// Stores that cannot read checkpoints back through this interface return
    /// an error instead of pretending the row is absent.
    async fn get_checkpoint(
        &self,
        _thread_id: &str,
        _checkpoint_ns: &str,
        _checkpoint_id: &str,
    ) -> Result<Option<CheckpointWrite>> {
        Err(GraphError::Internal(
            "execution store does not support checkpoint readback".into(),
        ))
    }

    /// Returns a stable identity for the physical storage backing this store,
    /// when known. Builders compare this with the checkpoint reader identity
    /// to reject mismatched atomic backends.
    fn backend_identity(&self) -> Option<String> {
        None
    }
}

/// In-memory execution store used when no persistent store is configured.
#[derive(Clone, Default)]
pub struct MemoryExecutionStore {
    inner: Arc<Mutex<MemoryState>>,
}

type CheckpointRowKey = (String, String, String);
type PendingWriteRowKey = (String, usize);
type CheckpointPendingWrites = BTreeMap<PendingWriteRowKey, PendingWrite>;

#[derive(Clone, Default)]
struct MemoryState {
    grants: BTreeMap<String, Grant>,
    pending: BTreeMap<String, PendingApproval>,
    questions: BTreeMap<String, PendingQuestion>,
    executions: BTreeMap<String, ToolExecution>,
    bindings: BTreeMap<String, SessionBinding>,
    audit: BTreeMap<String, Vec<AuditEvent>>,
    traces: BTreeMap<String, Vec<TraceEvent>>,
    stream_events: BTreeMap<String, Vec<StreamEnvelope>>,
    stream_watermarks: BTreeMap<String, u64>,
    eval_results: Vec<EvalCaseResult>,
    hmac_key: Option<Vec<u8>>,
    checkpoints: BTreeMap<CheckpointRowKey, crate::execution_batch::CheckpointWrite>,
    checkpoint_writes: BTreeMap<CheckpointRowKey, CheckpointPendingWrites>,
    subagent_sessions: BTreeMap<String, SubAgentSessionRecord>,
    subagent_inbox: BTreeMap<String, Vec<SubAgentInboxMessage>>,
    subagent_grants: BTreeMap<String, SubAgentCreationGrant>,
    skills: BTreeMap<String, SkillRecord>,
}

impl MemoryExecutionStore {
    /// Creates an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a checkpoint reader backed by this store's checkpoint rows.
    ///
    /// Pass this reader to [`crate::DeepAgentBuilder::atomic_backend`] together
    /// with the store so graph checkpoints and journal/audit writes share the
    /// same in-memory atomic backend.
    pub fn checkpoint_reader(self: &Arc<Self>) -> Arc<dyn CheckpointSaver> {
        Arc::new(MemoryCheckpointReader {
            store: Arc::clone(self),
        })
    }

    fn identity(&self) -> String {
        format!("memory:execution:{:p}", Arc::as_ptr(&self.inner))
    }
}

/// Read side of an in-memory atomic backend.
///
/// Writes with side effects must go through [`crate::ExecutionCheckpointSaver`]
/// so they commit through the execution store's batch transaction; this reader
/// serves `get_tuple`, `list`, and graph `put_writes` requests from the shared
/// in-memory state.
struct MemoryCheckpointReader {
    store: Arc<MemoryExecutionStore>,
}

impl MemoryCheckpointReader {
    fn materialize(
        &self,
        base: &RunnableConfig,
        state: &MemoryState,
        write: &crate::execution_batch::CheckpointWrite,
    ) -> Result<CheckpointTuple> {
        let serializer = nano_checkpoint::JsonSerializer::new();
        let mut checkpoint: Checkpoint =
            serializer.loads_typed(&(write.type_tag.clone(), write.checkpoint.clone()))?;
        let metadata: CheckpointMetadata =
            serializer.loads_typed(&(write.metadata_type_tag.clone(), write.metadata.clone()))?;
        checkpoint.id = write.checkpoint_id.clone();

        let pending_writes = state
            .checkpoint_writes
            .get(&(
                write.thread_id.clone(),
                write.checkpoint_ns.clone(),
                write.checkpoint_id.clone(),
            ))
            .map(|by_order| {
                by_order
                    .iter()
                    .map(|((task_id, _), write)| PendingWrite {
                        task_id: task_id.clone(),
                        channel: write.channel.clone(),
                        value: write.value.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let parent_config = write.parent_checkpoint_id.as_ref().map(|parent_id| {
            let mut config = RunnableConfig::new().with_thread_id(write.thread_id.clone());
            if !write.checkpoint_ns.is_empty() {
                config = config.with_checkpoint_ns(write.checkpoint_ns.clone());
            }
            config.with_checkpoint_id(parent_id.clone())
        });
        let mut config = base.clone();
        config.thread_id = Some(write.thread_id.clone());
        config.checkpoint_ns = if write.checkpoint_ns.is_empty() {
            None
        } else {
            Some(write.checkpoint_ns.clone())
        };
        config.checkpoint_id = Some(write.checkpoint_id.clone());
        Ok(CheckpointTuple {
            config,
            checkpoint,
            metadata,
            parent_config,
            pending_writes,
        })
    }
}

fn metadata_matches(
    metadata: &CheckpointMetadata,
    filter: &BTreeMap<String, serde_json::Value>,
) -> Result<bool> {
    if filter.is_empty() {
        return Ok(true);
    }
    let value = serde_json::to_value(metadata)?;
    let Some(object) = value.as_object() else {
        return Ok(false);
    };
    Ok(filter
        .iter()
        .all(|(key, expected)| object.get(key) == Some(expected)))
}

#[async_trait]
impl CheckpointSaver for MemoryCheckpointReader {
    async fn get_tuple(&self, config: &RunnableConfig) -> Result<Option<CheckpointTuple>> {
        let Some(thread_id) = config
            .thread_id
            .as_deref()
            .filter(|thread_id| !thread_id.is_empty())
        else {
            return Ok(None);
        };
        let checkpoint_ns = config.checkpoint_ns();
        let state = self.store.lock()?;
        let checkpoint_id = match config
            .checkpoint_id
            .as_deref()
            .filter(|checkpoint_id| !checkpoint_id.is_empty())
        {
            Some(checkpoint_id) => checkpoint_id.to_owned(),
            None => match state
                .checkpoints
                .iter()
                .rfind(|((thread, ns, _), _)| thread == thread_id && ns == checkpoint_ns)
            {
                Some(((_, _, checkpoint_id), _)) => checkpoint_id.clone(),
                None => return Ok(None),
            },
        };
        let Some(write) = state.checkpoints.get(&(
            thread_id.to_owned(),
            checkpoint_ns.to_owned(),
            checkpoint_id,
        )) else {
            return Ok(None);
        };
        self.materialize(config, &state, write).map(Some)
    }

    async fn list(&self, config: &RunnableConfig, opts: ListOpts) -> Result<Vec<CheckpointTuple>> {
        let limit = opts.limit.unwrap_or(usize::MAX);
        if limit == 0 {
            return Ok(Vec::new());
        }
        let thread_filter = config.thread_id.as_deref();
        let ns_filter = match thread_filter {
            Some(_) => Some(config.checkpoint_ns()),
            None => config.checkpoint_ns.as_deref(),
        };
        let id_filter = config.checkpoint_id.as_deref();
        let before_id = opts
            .before
            .as_ref()
            .and_then(|before| before.checkpoint_id.as_deref());
        let state = self.store.lock()?;
        let mut keys: Vec<&CheckpointRowKey> = state
            .checkpoints
            .keys()
            .filter(|(thread_id, checkpoint_ns, checkpoint_id)| {
                if let Some(thread) = thread_filter
                    && thread_id != thread
                {
                    return false;
                }
                if let Some(namespace) = ns_filter
                    && checkpoint_ns != namespace
                {
                    return false;
                }
                if let Some(id) = id_filter
                    && checkpoint_id != id
                {
                    return false;
                }
                if let Some(before) = before_id
                    && checkpoint_id.as_str() >= before
                {
                    return false;
                }
                true
            })
            .collect();
        keys.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| left.1.cmp(&right.1))
                .then_with(|| right.2.cmp(&left.2))
        });
        let mut results = Vec::new();
        for key in keys {
            let Some(write) = state.checkpoints.get(key) else {
                continue;
            };
            let serializer = nano_checkpoint::JsonSerializer::new();
            let metadata: CheckpointMetadata = serializer
                .loads_typed(&(write.metadata_type_tag.clone(), write.metadata.clone()))?;
            if !metadata_matches(&metadata, &opts.filter)? {
                continue;
            }
            results.push(self.materialize(config, &state, write)?);
            if results.len() >= limit {
                break;
            }
        }
        Ok(results)
    }

    async fn put(
        &self,
        _config: &RunnableConfig,
        _checkpoint: Checkpoint,
        _metadata: CheckpointMetadata,
        _new_versions: nano_checkpoint::ChannelVersions,
    ) -> Result<RunnableConfig> {
        Err(GraphError::Internal(
            "memory checkpoint reader is read-only; write through ExecutionCheckpointSaver".into(),
        ))
    }

    async fn put_writes(
        &self,
        config: &RunnableConfig,
        writes: &[PendingWrite],
        task_id: &str,
    ) -> Result<()> {
        let Some(thread_id) = config
            .thread_id
            .as_deref()
            .filter(|thread_id| !thread_id.is_empty())
            .map(str::to_owned)
        else {
            return Err(GraphError::InvalidUpdate(
                "thread_id is required to store pending writes".into(),
            ));
        };
        let Some(checkpoint_id) = config
            .checkpoint_id
            .as_deref()
            .filter(|checkpoint_id| !checkpoint_id.is_empty())
            .map(str::to_owned)
        else {
            return Err(GraphError::InvalidUpdate(
                "checkpoint_id is required to store pending writes".into(),
            ));
        };
        let key = (thread_id, config.checkpoint_ns().to_owned(), checkpoint_id);
        let mut state = self.store.lock()?;
        let by_order = state.checkpoint_writes.entry(key).or_default();
        for (idx, write) in writes.iter().enumerate() {
            by_order
                .entry((task_id.to_owned(), idx))
                .or_insert_with(|| PendingWrite {
                    task_id: task_id.to_owned(),
                    channel: write.channel.clone(),
                    value: write.value.clone(),
                });
        }
        Ok(())
    }

    fn backend_identity(&self) -> Option<String> {
        Some(self.store.identity())
    }
}

#[async_trait]
impl ExecutionStore for MemoryExecutionStore {
    async fn put_grant(&self, grant: Grant) -> Result<()> {
        let mut state = self.lock()?;
        state.grants.insert(grant.grant_id.clone(), grant);
        Ok(())
    }

    async fn list_grants(&self, session_id: &str) -> Result<Vec<Grant>> {
        let state = self.lock()?;
        Ok(state
            .grants
            .values()
            .filter(|grant| grant.session_id == session_id)
            .cloned()
            .collect())
    }

    async fn get_grant(&self, grant_id: &str) -> Result<Option<Grant>> {
        let state = self.lock()?;
        Ok(state.grants.get(grant_id).cloned())
    }

    async fn revoke_grant(&self, grant_id: &str, now_ms: u64) -> Result<()> {
        let mut state = self.lock()?;
        let grant = state
            .grants
            .get_mut(grant_id)
            .ok_or_else(|| GraphError::GrantInvalid(format!("unknown grant `{grant_id}`")))?;
        grant.revoked_at_ms = Some(now_ms);
        Ok(())
    }

    async fn put_pending(&self, pending: PendingApproval) -> Result<()> {
        let mut state = self.lock()?;
        state
            .pending
            .insert(pending.interaction_id.clone(), pending);
        Ok(())
    }

    async fn get_pending(&self, approval_id: &str) -> Result<Option<PendingApproval>> {
        let state = self.lock()?;
        Ok(state.pending.get(approval_id).cloned())
    }

    async fn pending_for_execution(
        &self,
        session_id: &str,
        execution_id: &str,
    ) -> Result<Option<PendingApproval>> {
        let state = self.lock()?;
        Ok(state
            .pending
            .values()
            .filter(|pending| {
                pending.session_id == session_id && pending.execution_id == execution_id
            })
            .max_by_key(|pending| pending.expires_at_ms)
            .cloned())
    }

    async fn pending_for_args(
        &self,
        session_id: &str,
        execution_id: &str,
        args_hash: &str,
    ) -> Result<Option<PendingApproval>> {
        let state = self.lock()?;
        Ok(state
            .pending
            .values()
            .filter(|pending| {
                pending.session_id == session_id
                    && pending.execution_id == execution_id
                    && pending.args_hash == args_hash
            })
            .max_by_key(|pending| pending.expires_at_ms)
            .cloned())
    }

    async fn consume_pending(
        &self,
        approval_id: &str,
        nonce: &str,
        args_hash: &str,
        now_ms: u64,
        response: crate::approval::ApprovalResponse,
    ) -> Result<PendingApproval> {
        let mut state = self.lock()?;
        consume_locked(
            state.pending.get_mut(approval_id),
            approval_id,
            nonce,
            args_hash,
            now_ms,
            response,
        )
    }

    async fn expire_pending(&self, approval_id: &str) -> Result<()> {
        let mut state = self.lock()?;
        if let Some(pending) = state.pending.get_mut(approval_id)
            && pending.status == PendingStatus::Pending
        {
            pending.status = PendingStatus::Expired;
        }
        Ok(())
    }

    async fn cancel_pending(&self, approval_id: &str) -> Result<()> {
        let mut state = self.lock()?;
        if let Some(pending) = state.pending.get_mut(approval_id)
            && pending.status == PendingStatus::Pending
        {
            pending.status = PendingStatus::Cancelled;
        }
        Ok(())
    }

    async fn list_pending(&self, session_id: &str) -> Result<Vec<PendingApproval>> {
        let state = self.lock()?;
        Ok(state
            .pending
            .values()
            .filter(|pending| {
                pending.session_id == session_id && pending.status == PendingStatus::Pending
            })
            .cloned()
            .collect())
    }

    async fn put_question(&self, question: PendingQuestion) -> Result<()> {
        let mut state = self.lock()?;
        state
            .questions
            .insert(question.interaction_id.clone(), question);
        Ok(())
    }

    async fn get_question(&self, question_id: &str) -> Result<Option<PendingQuestion>> {
        let state = self.lock()?;
        Ok(state.questions.get(question_id).cloned())
    }

    async fn list_questions(&self, session_id: &str) -> Result<Vec<PendingQuestion>> {
        let state = self.lock()?;
        Ok(state
            .questions
            .values()
            .filter(|question| {
                question.session_id == session_id && question.status == QuestionStatus::Pending
            })
            .cloned()
            .collect())
    }

    async fn consume_question(
        &self,
        question_id: &str,
        response: QuestionResponse,
        actor: &crate::builtin::Principal,
        now_ms: u64,
    ) -> Result<PendingQuestion> {
        let mut state = self.lock()?;
        consume_question_locked(
            state.questions.get_mut(question_id),
            question_id,
            &response.answer,
            actor,
            now_ms,
        )
    }

    async fn cancel_question(&self, question_id: &str) -> Result<()> {
        let mut state = self.lock()?;
        if let Some(question) = state.questions.get_mut(question_id)
            && question.status == QuestionStatus::Pending
        {
            question.status = QuestionStatus::Cancelled;
        }
        Ok(())
    }

    async fn insert_execution(&self, record: ToolExecution) -> Result<()> {
        let mut state = self.lock()?;
        if state.executions.contains_key(&record.execution_id) {
            return Err(GraphError::Internal(format!(
                "execution `{}` already exists",
                record.execution_id
            )));
        }
        state.executions.insert(record.execution_id.clone(), record);
        Ok(())
    }

    async fn get_execution(&self, execution_id: &str) -> Result<Option<ToolExecution>> {
        let state = self.lock()?;
        Ok(state.executions.get(execution_id).cloned())
    }

    async fn list_executions(&self, session_id: &str) -> Result<Vec<ToolExecution>> {
        let state = self.lock()?;
        Ok(state
            .executions
            .values()
            .filter(|record| record.session_id == session_id)
            .cloned()
            .collect())
    }

    async fn transition_execution(
        &self,
        execution_id: &str,
        from: ToolExecutionState,
        record: ToolExecution,
    ) -> Result<ToolExecution> {
        let mut state = self.lock()?;
        let current = state
            .executions
            .get(execution_id)
            .ok_or_else(|| GraphError::Internal(format!("unknown execution `{execution_id}`")))?;
        if current.state != from {
            return Err(GraphError::Internal(format!(
                "execution `{execution_id}` is {}, expected {}",
                current.state.as_str(),
                from.as_str()
            )));
        }
        ensure_transition(from, record.state)?;
        state
            .executions
            .insert(execution_id.to_owned(), record.clone());
        Ok(record)
    }

    async fn recover_started(&self, session_id: &str, now_ms: u64) -> Result<Vec<ToolExecution>> {
        let mut state = self.lock()?;
        let mut unknown = Vec::new();
        for record in state.executions.values_mut() {
            if record.session_id != session_id {
                continue;
            }
            if record.state == ToolExecutionState::Started {
                record.state = ToolExecutionState::Unknown;
                record.updated_at_ms = now_ms;
                record.finished_at_ms = Some(now_ms);
                record.error_code = Some("UNKNOWN_OUTCOME".into());
            }
            if record.state == ToolExecutionState::Unknown {
                unknown.push(record.clone());
            }
        }
        Ok(unknown)
    }

    async fn reconcile_execution(
        &self,
        request: ReconcileRequest,
        now_ms: u64,
    ) -> Result<ToolExecution> {
        let mut state = self.lock()?;
        let record = state
            .executions
            .get_mut(&request.execution_id)
            .ok_or_else(|| {
                GraphError::ReconcileRejected(format!(
                    "unknown execution `{}`",
                    request.execution_id
                ))
            })?;
        apply_reconcile(record, &request, now_ms)?;
        Ok(record.clone())
    }

    async fn put_session_binding(&self, binding: SessionBinding) -> Result<()> {
        let mut state = self.lock()?;
        state.bindings.insert(binding.session_id.clone(), binding);
        Ok(())
    }

    async fn get_session_binding(&self, session_id: &str) -> Result<Option<SessionBinding>> {
        let state = self.lock()?;
        Ok(state.bindings.get(session_id).cloned())
    }

    async fn append_audit(&self, event: AuditEvent) -> Result<AuditEvent> {
        let mut state = self.lock()?;
        append_audit_locked(&mut state, event)
    }

    async fn list_audit(&self, session_id: &str) -> Result<Vec<AuditEvent>> {
        let state = self.lock()?;
        Ok(state.audit.get(session_id).cloned().unwrap_or_default())
    }

    async fn append_trace(&self, event: TraceEvent) -> Result<TraceEvent> {
        let mut state = self.lock()?;
        if state
            .traces
            .values()
            .flatten()
            .any(|existing| existing.event_id == event.event_id)
        {
            return Err(GraphError::Internal(format!(
                "trace event `{}` already exists",
                event.event_id
            )));
        }
        state
            .traces
            .entry(event.session_id.clone())
            .or_default()
            .push(event.clone());
        Ok(event)
    }

    async fn list_trace(&self, session_id: &str) -> Result<Vec<TraceEvent>> {
        let state = self.lock()?;
        Ok(state.traces.get(session_id).cloned().unwrap_or_default())
    }

    async fn append_stream_event(&self, event: StreamEnvelope) -> Result<StreamEnvelope> {
        validate_stream_event(&event)?;
        let mut state = self.lock()?;
        if state
            .stream_events
            .values()
            .flatten()
            .any(|existing| existing.event_id == event.event_id)
        {
            return Err(stream_event_conflict(
                &event,
                format!("event_id `{}` already exists", event.event_id),
            ));
        }
        if state
            .stream_events
            .get(&event.session_id)
            .is_some_and(|events| events.iter().any(|existing| existing.seq == event.seq))
        {
            return Err(stream_event_conflict(
                &event,
                format!("seq {} already exists", event.seq),
            ));
        }
        let current_watermark = state
            .stream_watermarks
            .get(&event.session_id)
            .copied()
            .unwrap_or(0);
        let new_watermark = {
            let events = state
                .stream_events
                .entry(event.session_id.clone())
                .or_default();
            events.push(event.clone());
            events.sort_by_key(|item| item.seq);
            advance_stream_watermark(events, current_watermark, event.seq)
        };
        if let Some(watermark) = new_watermark {
            state
                .stream_watermarks
                .insert(event.session_id.clone(), watermark);
        }
        Ok(event)
    }

    async fn list_stream_events(
        &self,
        session_id: &str,
        after_seq: u64,
    ) -> Result<Vec<StreamEnvelope>> {
        let state = self.lock()?;
        Ok(state
            .stream_events
            .get(session_id)
            .map(|events| {
                events
                    .iter()
                    .filter(|event| event.seq > after_seq)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn stream_watermark(&self, session_id: &str) -> Result<Option<u64>> {
        let state = self.lock()?;
        Ok(state.stream_watermarks.get(session_id).copied())
    }

    async fn append_eval_result(&self, result: EvalCaseResult) -> Result<EvalCaseResult> {
        let mut state = self.lock()?;
        if state.eval_results.iter().any(|existing| {
            existing.session_id == result.session_id
                && existing.run_id == result.run_id
                && existing.case_id == result.case_id
        }) {
            return Err(GraphError::Internal(format!(
                "eval result `{}` for run `{}` already exists",
                result.case_id, result.run_id
            )));
        }
        state.eval_results.push(result.clone());
        Ok(result)
    }

    async fn list_eval_results(&self, session_id: &str) -> Result<Vec<EvalCaseResult>> {
        let state = self.lock()?;
        Ok(state
            .eval_results
            .iter()
            .filter(|row| row.session_id == session_id)
            .cloned()
            .collect())
    }

    async fn put_subagent_creation_grant(&self, grant: SubAgentCreationGrant) -> Result<()> {
        let mut state = self.lock()?;
        state.subagent_grants.insert(grant.grant_id.clone(), grant);
        Ok(())
    }

    async fn list_subagent_creation_grants(
        &self,
        parent_session_id: &str,
    ) -> Result<Vec<SubAgentCreationGrant>> {
        let state = self.lock()?;
        let mut grants: Vec<SubAgentCreationGrant> = state
            .subagent_grants
            .values()
            .filter(|grant| grant.parent_session_id == parent_session_id)
            .cloned()
            .collect();
        grants.sort_by(|left, right| left.grant_id.cmp(&right.grant_id));
        Ok(grants)
    }

    async fn create_subagent_session(
        &self,
        record: SubAgentSessionRecord,
        max_children: u32,
    ) -> Result<SubAgentSessionRecord> {
        validate_subagent_creation_record(&record)?;
        let mut state = self.lock()?;
        if state.subagent_sessions.contains_key(&record.session_id) {
            return Err(GraphError::Internal(format!(
                "subagent session `{}` already exists",
                record.session_id
            )));
        }
        let grant_children = state
            .subagent_sessions
            .values()
            .filter(|session| session.grant_id == record.grant_id)
            .count();
        if grant_children >= max_children as usize {
            return Err(GraphError::SubagentBudgetExceeded(format!(
                "max_children {max_children} exceeded for subagent creation grant `{}`",
                record.grant_id
            )));
        }
        let total = state
            .subagent_sessions
            .values()
            .filter(|session| session.root_session_id == record.root_session_id)
            .count();
        if total >= record.budgets.max_total as usize {
            return Err(GraphError::SubagentBudgetExceeded(format!(
                "max_total {} exceeded for subagent tree `{}`",
                record.budgets.max_total, record.root_session_id
            )));
        }
        let concurrent = state
            .subagent_sessions
            .values()
            .filter(|session| {
                session.root_session_id == record.root_session_id
                    && matches!(
                        session.status,
                        SubAgentSessionStatus::Active | SubAgentSessionStatus::Running
                    )
            })
            .count();
        if concurrent >= record.budgets.max_concurrent as usize {
            return Err(GraphError::SubagentBudgetExceeded(format!(
                "max_concurrent {} exceeded for subagent tree `{}`",
                record.budgets.max_concurrent, record.root_session_id
            )));
        }
        state
            .subagent_sessions
            .insert(record.session_id.clone(), record.clone());
        Ok(record)
    }

    async fn get_subagent_session(
        &self,
        session_id: &str,
    ) -> Result<Option<SubAgentSessionRecord>> {
        let state = self.lock()?;
        Ok(state.subagent_sessions.get(session_id).cloned())
    }

    async fn list_subagent_sessions(
        &self,
        parent_session_id: &str,
    ) -> Result<Vec<SubAgentSessionRecord>> {
        let state = self.lock()?;
        let mut sessions: Vec<SubAgentSessionRecord> = state
            .subagent_sessions
            .values()
            .filter(|session| session.parent_session_id == parent_session_id)
            .cloned()
            .collect();
        sessions.sort_by(|left, right| {
            left.created_at_ms
                .cmp(&right.created_at_ms)
                .then_with(|| left.session_id.cmp(&right.session_id))
        });
        Ok(sessions)
    }

    async fn reserve_subagent_model_call(
        &self,
        session_id: &str,
        now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        let mut state = self.lock()?;
        let record = state
            .subagent_sessions
            .get_mut(session_id)
            .ok_or_else(|| GraphError::TaskNotFound(format!("subagent session `{session_id}`")))?;
        reserve_subagent_call(record, true, now_ms)?;
        Ok(record.clone())
    }

    async fn reserve_subagent_tool_call(
        &self,
        session_id: &str,
        now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        let mut state = self.lock()?;
        let record = state
            .subagent_sessions
            .get_mut(session_id)
            .ok_or_else(|| GraphError::TaskNotFound(format!("subagent session `{session_id}`")))?;
        reserve_subagent_call(record, false, now_ms)?;
        Ok(record.clone())
    }

    async fn record_subagent_usage(
        &self,
        session_id: &str,
        prompt_tokens: u64,
        completion_tokens: u64,
        total_tokens: u64,
        usage_reported: bool,
        now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        let mut state = self.lock()?;
        let record = state
            .subagent_sessions
            .get_mut(session_id)
            .ok_or_else(|| GraphError::TaskNotFound(format!("subagent session `{session_id}`")))?;
        apply_subagent_usage(
            record,
            prompt_tokens,
            completion_tokens,
            total_tokens,
            usage_reported,
            now_ms,
        );
        Ok(record.clone())
    }

    async fn finish_subagent_run(
        &self,
        session_id: &str,
        now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        let mut state = self.lock()?;
        let record = state
            .subagent_sessions
            .get_mut(session_id)
            .ok_or_else(|| GraphError::TaskNotFound(format!("subagent session `{session_id}`")))?;
        finish_subagent_run_record(record, now_ms);
        Ok(record.clone())
    }

    async fn cancel_subagent_session(
        &self,
        session_id: &str,
        now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        let mut state = self.lock()?;
        let record = state
            .subagent_sessions
            .get_mut(session_id)
            .ok_or_else(|| GraphError::TaskNotFound(format!("subagent session `{session_id}`")))?;
        cancel_subagent_record(record, now_ms)?;
        Ok(record.clone())
    }

    async fn close_subagent_session(
        &self,
        session_id: &str,
        now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        let mut state = self.lock()?;
        let record = state
            .subagent_sessions
            .get_mut(session_id)
            .ok_or_else(|| GraphError::TaskNotFound(format!("subagent session `{session_id}`")))?;
        close_subagent_record(record, now_ms)?;
        Ok(record.clone())
    }

    async fn append_subagent_inbox(
        &self,
        mut message: SubAgentInboxMessage,
    ) -> Result<SubAgentInboxMessage> {
        let mut state = self.lock()?;
        let inbox = state
            .subagent_inbox
            .entry(message.session_id.clone())
            .or_default();
        if inbox
            .iter()
            .any(|existing| existing.message_id == message.message_id)
        {
            return Err(GraphError::Internal(format!(
                "subagent inbox message `{}` already exists",
                message.message_id
            )));
        }
        message.seq = inbox.last().map(|item| item.seq + 1).unwrap_or(1);
        inbox.push(message.clone());
        Ok(message)
    }

    async fn list_subagent_inbox(&self, session_id: &str) -> Result<Vec<SubAgentInboxMessage>> {
        let state = self.lock()?;
        Ok(state
            .subagent_inbox
            .get(session_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn update_subagent_inbox_status(
        &self,
        message_id: &str,
        status: SubAgentInboxStatus,
        now_ms: u64,
    ) -> Result<()> {
        let mut state = self.lock()?;
        for inbox in state.subagent_inbox.values_mut() {
            if let Some(message) = inbox
                .iter_mut()
                .find(|message| message.message_id == message_id)
            {
                message.status = status;
                match status {
                    SubAgentInboxStatus::Delivered => {
                        message.delivered_at_ms.get_or_insert(now_ms);
                    }
                    SubAgentInboxStatus::Consumed => {
                        message.delivered_at_ms.get_or_insert(now_ms);
                        message.consumed_at_ms.get_or_insert(now_ms);
                    }
                    SubAgentInboxStatus::Queued => {}
                }
                return Ok(());
            }
        }
        Err(GraphError::TaskNotFound(format!(
            "subagent inbox message `{message_id}` was not found"
        )))
    }

    async fn put_skill_record(&self, record: SkillRecord) -> Result<()> {
        let mut state = self.lock()?;
        state.skills.insert(record.name.clone(), record);
        Ok(())
    }

    async fn get_skill_record(&self, name: &str) -> Result<Option<SkillRecord>> {
        let state = self.lock()?;
        Ok(state.skills.get(name).cloned())
    }

    async fn list_skill_records(&self) -> Result<Vec<SkillRecord>> {
        let state = self.lock()?;
        Ok(state.skills.values().cloned().collect())
    }

    async fn remove_skill_record(&self, name: &str) -> Result<()> {
        let mut state = self.lock()?;
        state.skills.remove(name);
        Ok(())
    }

    async fn hmac_key(&self) -> Result<Vec<u8>> {
        let mut state = self.lock()?;
        Ok(ensure_hmac_key(&mut state))
    }

    async fn commit_batch(&self, batch: ExecutionBatch) -> Result<()> {
        let mut state = self.lock()?;
        let snapshot = state.clone();
        if let Err(error) = apply_memory_batch(&mut state, batch) {
            *state = snapshot;
            return Err(error);
        }
        Ok(())
    }

    async fn get_checkpoint(
        &self,
        thread_id: &str,
        checkpoint_ns: &str,
        checkpoint_id: &str,
    ) -> Result<Option<CheckpointWrite>> {
        let state = self.lock()?;
        Ok(state
            .checkpoints
            .get(&(
                thread_id.to_owned(),
                checkpoint_ns.to_owned(),
                checkpoint_id.to_owned(),
            ))
            .cloned())
    }

    fn backend_identity(&self) -> Option<String> {
        Some(self.identity())
    }
}

impl MemoryExecutionStore {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, MemoryState>> {
        self.inner
            .lock()
            .map_err(|_| GraphError::Internal("execution store mutex poisoned".into()))
    }

    /// Returns checkpoint rows written through [`ExecutionStore::commit_batch`].
    pub fn checkpoint_ids(&self) -> Result<Vec<String>> {
        let state = self.lock()?;
        Ok(state
            .checkpoints
            .keys()
            .map(|(_, _, checkpoint_id)| checkpoint_id.clone())
            .collect())
    }
}

fn ensure_hmac_key(state: &mut MemoryState) -> Vec<u8> {
    if let Some(key) = &state.hmac_key {
        return key.clone();
    }
    let key = generate_hmac_key();
    state.hmac_key = Some(key.clone());
    key
}

fn append_audit_locked(state: &mut MemoryState, mut event: AuditEvent) -> Result<AuditEvent> {
    let events = state.audit.entry(event.session_id.clone()).or_default();
    let seq = events.last().map(|item| item.seq + 1).unwrap_or(1);
    event.seq = seq;
    event.prev_event_hash = events.last().map(AuditEvent::content_hash).transpose()?;
    events.push(event.clone());
    Ok(event)
}

fn apply_memory_batch(state: &mut MemoryState, batch: ExecutionBatch) -> Result<()> {
    for record in batch.insert_executions {
        if state.executions.contains_key(&record.execution_id) {
            return Err(GraphError::Internal(format!(
                "execution `{}` already exists",
                record.execution_id
            )));
        }
        state.executions.insert(record.execution_id.clone(), record);
    }
    for pending in batch.put_pending {
        state
            .pending
            .insert(pending.interaction_id.clone(), pending);
    }
    for consume in batch.consume_pending {
        consume_pending_locked(state, consume)?;
    }
    for grant in batch.put_grants {
        state.grants.insert(grant.grant_id.clone(), grant);
    }
    for (grant_id, now_ms) in batch.revoke_grants {
        let grant = state
            .grants
            .get_mut(&grant_id)
            .ok_or_else(|| GraphError::GrantInvalid(format!("unknown grant `{grant_id}`")))?;
        grant.revoked_at_ms = Some(now_ms);
    }
    for transition in batch.transition_executions {
        apply_transition_locked(state, transition)?;
    }
    for event in batch.audit_events {
        append_audit_locked(state, event)?;
    }
    if let Some(checkpoint) = batch.checkpoint {
        state.checkpoints.insert(
            (
                checkpoint.thread_id.clone(),
                checkpoint.checkpoint_ns.clone(),
                checkpoint.checkpoint_id.clone(),
            ),
            checkpoint,
        );
    }
    Ok(())
}

fn consume_pending_locked(state: &mut MemoryState, consume: PendingConsume) -> Result<()> {
    consume_locked(
        state.pending.get_mut(&consume.approval_id),
        &consume.approval_id,
        &consume.nonce,
        &consume.args_hash,
        consume.now_ms,
        consume.response,
    )?;
    Ok(())
}

fn apply_transition_locked(state: &mut MemoryState, transition: ExecutionTransition) -> Result<()> {
    let current = state
        .executions
        .get(&transition.execution_id)
        .ok_or_else(|| {
            GraphError::Internal(format!("unknown execution `{}`", transition.execution_id))
        })?;
    if current.state != transition.from {
        return Err(GraphError::Internal(format!(
            "execution `{}` is {}, expected {}",
            transition.execution_id,
            current.state.as_str(),
            transition.from.as_str()
        )));
    }
    ensure_transition(transition.from, transition.record.state)?;
    state
        .executions
        .insert(transition.execution_id, transition.record);
    Ok(())
}

use crate::approval::consume_question_locked;

pub(crate) fn validate_stream_event(event: &StreamEnvelope) -> Result<()> {
    if event.event_id.trim().is_empty() {
        return Err(GraphError::InvalidGraph(
            "stream event requires a non-empty event_id".into(),
        ));
    }
    if event.session_id.trim().is_empty() {
        return Err(GraphError::InvalidGraph(
            "stream event requires a non-empty session_id".into(),
        ));
    }
    if event.seq == 0 {
        return Err(GraphError::InvalidGraph(
            "stream event seq must be >= 1".into(),
        ));
    }
    Ok(())
}

pub(crate) fn stream_event_conflict(event: &StreamEnvelope, detail: String) -> GraphError {
    GraphError::InvalidGraph(format!(
        "stream event conflict for session `{}` seq {} event `{}`: {detail}",
        event.session_id, event.seq, event.event_id
    ))
}

fn advance_stream_watermark(
    events: &[StreamEnvelope],
    current: u64,
    inserted_seq: u64,
) -> Option<u64> {
    if inserted_seq != current.saturating_add(1) {
        return None;
    }
    let mut watermark = current;
    while events
        .iter()
        .any(|event| event.seq == watermark.saturating_add(1))
    {
        watermark = watermark.saturating_add(1);
    }
    Some(watermark)
}

pub(crate) fn consume_locked(
    pending: Option<&mut PendingApproval>,
    approval_id: &str,
    nonce: &str,
    args_hash: &str,
    now_ms: u64,
    response: crate::approval::ApprovalResponse,
) -> Result<PendingApproval> {
    let pending = pending
        .ok_or_else(|| GraphError::ApprovalMismatch(format!("unknown approval `{approval_id}`")))?;
    if pending.nonce != nonce || pending.args_hash != args_hash {
        return Err(GraphError::ApprovalMismatch(
            "approval_id, nonce, or args_hash does not match pending approval".into(),
        ));
    }
    match pending.status {
        PendingStatus::Consumed => Err(GraphError::ApprovalAlreadyConsumed(approval_id.into())),
        PendingStatus::Expired | PendingStatus::Cancelled => {
            Err(GraphError::ApprovalExpired(approval_id.into()))
        }
        PendingStatus::Pending => {
            if now_ms >= pending.expires_at_ms {
                pending.status = PendingStatus::Expired;
                return Err(GraphError::ApprovalExpired(approval_id.into()));
            }
            pending.status = PendingStatus::Consumed;
            pending.consumed_response = Some(response);
            Ok(pending.clone())
        }
    }
}
