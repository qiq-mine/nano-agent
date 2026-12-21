//! Execution-store trait and in-memory implementation for grants, approvals, journal, and audit.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nano_types::{GraphError, Result};

use crate::approval::{
    PendingApproval, PendingInteraction, PendingQuestion, PendingStatus, QuestionResponse,
    QuestionStatus,
};
use crate::audit::{AuditEvent, generate_hmac_key};
use crate::execution_batch::{ExecutionBatch, ExecutionTransition, PendingConsume};
use crate::grant::Grant;
use crate::intake::EvalCaseResult;
use crate::journal::{
    ReconcileRequest, SessionBinding, ToolExecution, ToolExecutionState, apply_reconcile,
    ensure_transition,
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

    /// Returns the store-level HMAC key used for low-entropy secret summaries.
    async fn hmac_key(&self) -> Result<Vec<u8>>;

    /// Commits journal, pending, grant, audit, and checkpoint writes together.
    async fn commit_batch(&self, batch: ExecutionBatch) -> Result<()>;
}

/// In-memory execution store used when no persistent store is configured.
#[derive(Clone, Default)]
pub struct MemoryExecutionStore {
    inner: Arc<Mutex<MemoryState>>,
}

#[derive(Clone, Default)]
struct MemoryState {
    grants: BTreeMap<String, Grant>,
    pending: BTreeMap<String, PendingApproval>,
    questions: BTreeMap<String, PendingQuestion>,
    executions: BTreeMap<String, ToolExecution>,
    bindings: BTreeMap<String, SessionBinding>,
    audit: BTreeMap<String, Vec<AuditEvent>>,
    traces: BTreeMap<String, Vec<TraceEvent>>,
    eval_results: Vec<EvalCaseResult>,
    hmac_key: Option<Vec<u8>>,
    checkpoints: BTreeMap<(String, String, String), crate::execution_batch::CheckpointWrite>,
}

impl MemoryExecutionStore {
    /// Creates an empty store.
    pub fn new() -> Self {
        Self::default()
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
