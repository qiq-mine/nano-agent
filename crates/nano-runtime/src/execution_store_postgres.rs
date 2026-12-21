//! Postgres execution store for grants, pending approvals, journal, and audit.

use async_trait::async_trait;
use nano_types::{GraphError, Result};
use tokio::sync::Mutex;
use tokio_postgres::{Client, NoTls};

use crate::approval::{
    ApprovalResponse, PendingApproval, PendingQuestion, PendingStatus, QuestionResponse,
    QuestionStatus, consume_question_locked,
};
use crate::audit::{AuditEvent, generate_hmac_key};
use crate::execution_batch::{CheckpointWrite, ExecutionBatch};
use crate::execution_store::{ExecutionStore, consume_locked};
use crate::grant::Grant;
use crate::intake::EvalCaseResult;
use crate::journal::{
    ReconcileRequest, SessionBinding, ToolExecution, ToolExecutionState, apply_reconcile,
    ensure_transition,
};
use crate::trace::TraceEvent;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS nano_agent_grants (
    grant_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS nano_agent_grants_session
    ON nano_agent_grants (session_id);

CREATE TABLE IF NOT EXISTS nano_agent_pending_interactions (
    interaction_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    execution_id TEXT NOT NULL,
    status TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS nano_agent_pending_execution
    ON nano_agent_pending_interactions (session_id, execution_id);

CREATE TABLE IF NOT EXISTS nano_agent_pending_questions (
    interaction_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    status TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS nano_agent_pending_questions_session
    ON nano_agent_pending_questions (session_id, status);

CREATE TABLE IF NOT EXISTS nano_agent_tool_executions (
    execution_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    state TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS nano_agent_tool_executions_session
    ON nano_agent_tool_executions (session_id, state);

CREATE TABLE IF NOT EXISTS nano_agent_session_bindings (
    session_id TEXT PRIMARY KEY,
    definition_id TEXT NOT NULL,
    definition_hash TEXT NOT NULL,
    payload TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS nano_agent_audit_events (
    event_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    seq BIGINT NOT NULL,
    payload TEXT NOT NULL,
    UNIQUE (session_id, seq)
);
CREATE INDEX IF NOT EXISTS nano_agent_audit_events_session
    ON nano_agent_audit_events (session_id, seq);

CREATE TABLE IF NOT EXISTS nano_agent_audit_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS nano_agent_trace_events (
    event_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    submission_id TEXT,
    ts_ms BIGINT NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS nano_agent_trace_events_session
    ON nano_agent_trace_events (session_id, ts_ms);

CREATE TABLE IF NOT EXISTS nano_agent_eval_results (
    run_id TEXT NOT NULL,
    case_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    ordinal BIGINT NOT NULL,
    payload TEXT NOT NULL,
    PRIMARY KEY (session_id, run_id, case_id)
);
CREATE INDEX IF NOT EXISTS nano_agent_eval_results_session
    ON nano_agent_eval_results (session_id, ordinal);
CREATE INDEX IF NOT EXISTS nano_agent_eval_results_turn
    ON nano_agent_eval_results (session_id, turn_id);

CREATE TABLE IF NOT EXISTS nano_agent_checkpoints (
    thread_id TEXT NOT NULL,
    checkpoint_ns TEXT NOT NULL,
    checkpoint_id TEXT NOT NULL,
    parent_checkpoint_id TEXT,
    type_tag TEXT NOT NULL,
    checkpoint BYTEA NOT NULL,
    metadata_type_tag TEXT NOT NULL,
    metadata BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id)
);
"#;

/// Postgres-backed [`ExecutionStore`] that can share a checkpoint database.
pub struct PostgresExecutionStore {
    client: Mutex<Client>,
}

impl PostgresExecutionStore {
    /// Connects to `url` and applies the grant schema.
    pub async fn connect(url: &str) -> Result<Self> {
        let (client, connection) = tokio_postgres::connect(url, NoTls)
            .await
            .map_err(pg_error)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        client.batch_execute(SCHEMA).await.map_err(pg_error)?;
        Ok(Self {
            client: Mutex::new(client),
        })
    }
}

#[async_trait]
impl ExecutionStore for PostgresExecutionStore {
    async fn put_grant(&self, grant: Grant) -> Result<()> {
        let payload = serde_json::to_string(&grant)?;
        let client = self.client.lock().await;
        client
            .execute(
                "INSERT INTO nano_agent_grants (grant_id, session_id, tool_name, payload)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (grant_id) DO UPDATE SET
                    session_id = EXCLUDED.session_id,
                    tool_name = EXCLUDED.tool_name,
                    payload = EXCLUDED.payload",
                &[
                    &grant.grant_id,
                    &grant.session_id,
                    &grant.tool_name,
                    &payload,
                ],
            )
            .await
            .map_err(pg_error)?;
        Ok(())
    }

    async fn list_grants(&self, session_id: &str) -> Result<Vec<Grant>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_grants WHERE session_id = $1",
                &[&session_id],
            )
            .await
            .map_err(pg_error)?;
        rows.into_iter()
            .map(|row| {
                let payload: String = row.get(0);
                serde_json::from_str(&payload).map_err(Into::into)
            })
            .collect()
    }

    async fn get_grant(&self, grant_id: &str) -> Result<Option<Grant>> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT payload FROM nano_agent_grants WHERE grant_id = $1",
                &[&grant_id],
            )
            .await
            .map_err(pg_error)?;
        row.map(|row| {
            let payload: String = row.get(0);
            serde_json::from_str(&payload).map_err(Into::into)
        })
        .transpose()
    }

    async fn revoke_grant(&self, grant_id: &str, now_ms: u64) -> Result<()> {
        let mut grant = self
            .get_grant(grant_id)
            .await?
            .ok_or_else(|| GraphError::GrantInvalid(format!("unknown grant `{grant_id}`")))?;
        grant.revoked_at_ms = Some(now_ms);
        self.put_grant(grant).await
    }

    async fn put_pending(&self, pending: PendingApproval) -> Result<()> {
        let payload = serde_json::to_string(&pending)?;
        let status = status_str(pending.status);
        let client = self.client.lock().await;
        client
            .execute(
                "INSERT INTO nano_agent_pending_interactions
                    (interaction_id, session_id, execution_id, status, payload)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (interaction_id) DO UPDATE SET
                    session_id = EXCLUDED.session_id,
                    execution_id = EXCLUDED.execution_id,
                    status = EXCLUDED.status,
                    payload = EXCLUDED.payload",
                &[
                    &pending.interaction_id,
                    &pending.session_id,
                    &pending.execution_id,
                    &status,
                    &payload,
                ],
            )
            .await
            .map_err(pg_error)?;
        Ok(())
    }

    async fn get_pending(&self, approval_id: &str) -> Result<Option<PendingApproval>> {
        let client = self.client.lock().await;
        load_pending(&client, approval_id).await
    }

    async fn pending_for_execution(
        &self,
        session_id: &str,
        execution_id: &str,
    ) -> Result<Option<PendingApproval>> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT payload FROM nano_agent_pending_interactions
                 WHERE session_id = $1 AND execution_id = $2
                 ORDER BY interaction_id DESC
                 LIMIT 1",
                &[&session_id, &execution_id],
            )
            .await
            .map_err(pg_error)?;
        row.map(|row| {
            let payload: String = row.get(0);
            serde_json::from_str(&payload).map_err(Into::into)
        })
        .transpose()
    }

    async fn pending_for_args(
        &self,
        session_id: &str,
        execution_id: &str,
        args_hash: &str,
    ) -> Result<Option<PendingApproval>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_pending_interactions
                 WHERE session_id = $1 AND execution_id = $2
                 ORDER BY interaction_id DESC",
                &[&session_id, &execution_id],
            )
            .await
            .map_err(pg_error)?;
        for row in rows {
            let payload: String = row.get(0);
            let pending: PendingApproval = serde_json::from_str(&payload)?;
            if pending.args_hash == args_hash {
                return Ok(Some(pending));
            }
        }
        Ok(None)
    }

    async fn consume_pending(
        &self,
        approval_id: &str,
        nonce: &str,
        args_hash: &str,
        now_ms: u64,
        response: ApprovalResponse,
    ) -> Result<PendingApproval> {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        let row = tx
            .query_opt(
                "SELECT payload FROM nano_agent_pending_interactions
                 WHERE interaction_id = $1 FOR UPDATE",
                &[&approval_id],
            )
            .await
            .map_err(pg_error)?;
        let mut pending = row
            .map(|row| {
                let payload: String = row.get(0);
                serde_json::from_str::<PendingApproval>(&payload).map_err(GraphError::from)
            })
            .transpose()?;
        let consumed = consume_locked(
            pending.as_mut(),
            approval_id,
            nonce,
            args_hash,
            now_ms,
            response,
        )?;
        let payload = serde_json::to_string(&consumed)?;
        let updated = tx
            .execute(
                "UPDATE nano_agent_pending_interactions
                 SET status = $1, payload = $2
                 WHERE interaction_id = $3 AND status = 'pending'",
                &[&status_str(consumed.status), &payload, &approval_id],
            )
            .await
            .map_err(pg_error)?;
        if updated == 0 {
            tx.commit().await.map_err(pg_error)?;
            return Err(GraphError::ApprovalAlreadyConsumed(approval_id.into()));
        }
        tx.commit().await.map_err(pg_error)?;
        Ok(consumed)
    }

    async fn expire_pending(&self, approval_id: &str) -> Result<()> {
        let Some(mut pending) = self.get_pending(approval_id).await? else {
            return Ok(());
        };
        if pending.status == PendingStatus::Pending {
            pending.status = PendingStatus::Expired;
            self.put_pending(pending).await?;
        }
        Ok(())
    }

    async fn cancel_pending(&self, approval_id: &str) -> Result<()> {
        let Some(mut pending) = self.get_pending(approval_id).await? else {
            return Ok(());
        };
        if pending.status == PendingStatus::Pending {
            pending.status = PendingStatus::Cancelled;
            self.put_pending(pending).await?;
        }
        Ok(())
    }

    async fn list_pending(&self, session_id: &str) -> Result<Vec<PendingApproval>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_pending_interactions
                 WHERE session_id = $1 AND status = 'pending'",
                &[&session_id],
            )
            .await
            .map_err(pg_error)?;
        rows.into_iter()
            .map(|row| {
                let payload: String = row.get(0);
                serde_json::from_str(&payload).map_err(Into::into)
            })
            .collect()
    }

    async fn put_question(&self, question: PendingQuestion) -> Result<()> {
        let payload = serde_json::to_string(&question)?;
        let status = question_status_str(question.status);
        let client = self.client.lock().await;
        client
            .execute(
                "INSERT INTO nano_agent_pending_questions
                    (interaction_id, session_id, status, payload)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (interaction_id) DO UPDATE SET
                    session_id = EXCLUDED.session_id,
                    status = EXCLUDED.status,
                    payload = EXCLUDED.payload",
                &[
                    &question.interaction_id,
                    &question.session_id,
                    &status,
                    &payload,
                ],
            )
            .await
            .map_err(pg_error)?;
        Ok(())
    }

    async fn get_question(&self, question_id: &str) -> Result<Option<PendingQuestion>> {
        let client = self.client.lock().await;
        load_question(&client, question_id).await
    }

    async fn list_questions(&self, session_id: &str) -> Result<Vec<PendingQuestion>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_pending_questions
                 WHERE session_id = $1 AND status = 'pending'",
                &[&session_id],
            )
            .await
            .map_err(pg_error)?;
        rows.into_iter()
            .map(|row| {
                let payload: String = row.get(0);
                serde_json::from_str(&payload).map_err(Into::into)
            })
            .collect()
    }

    async fn consume_question(
        &self,
        question_id: &str,
        response: QuestionResponse,
        actor: &crate::builtin::Principal,
        now_ms: u64,
    ) -> Result<PendingQuestion> {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        let row = tx
            .query_opt(
                "SELECT payload FROM nano_agent_pending_questions
                 WHERE interaction_id = $1 FOR UPDATE",
                &[&question_id],
            )
            .await
            .map_err(pg_error)?;
        let mut question = row
            .map(|row| {
                let payload: String = row.get(0);
                serde_json::from_str::<PendingQuestion>(&payload).map_err(GraphError::from)
            })
            .transpose()?;
        let consumed = consume_question_locked(
            question.as_mut(),
            question_id,
            &response.answer,
            actor,
            now_ms,
        )?;
        let payload = serde_json::to_string(&consumed)?;
        let status = question_status_str(consumed.status);
        tx.execute(
            "UPDATE nano_agent_pending_questions
             SET status = $1, payload = $2
             WHERE interaction_id = $3 AND status = 'pending'",
            &[&status, &payload, &question_id],
        )
        .await
        .map_err(pg_error)?;
        tx.commit().await.map_err(pg_error)?;
        Ok(consumed)
    }

    async fn cancel_question(&self, question_id: &str) -> Result<()> {
        let Some(mut question) = self.get_question(question_id).await? else {
            return Ok(());
        };
        if question.status == QuestionStatus::Pending {
            question.status = QuestionStatus::Cancelled;
            self.put_question(question).await?;
        }
        Ok(())
    }

    async fn insert_execution(&self, record: ToolExecution) -> Result<()> {
        let payload = serde_json::to_string(&record)?;
        let state = record.state.as_str();
        let client = self.client.lock().await;
        client
            .execute(
                "INSERT INTO nano_agent_tool_executions (execution_id, session_id, state, payload)
                 VALUES ($1, $2, $3, $4)",
                &[&record.execution_id, &record.session_id, &state, &payload],
            )
            .await
            .map_err(pg_error)?;
        Ok(())
    }

    async fn get_execution(&self, execution_id: &str) -> Result<Option<ToolExecution>> {
        let client = self.client.lock().await;
        load_execution(&client, execution_id).await
    }

    async fn list_executions(&self, session_id: &str) -> Result<Vec<ToolExecution>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_tool_executions WHERE session_id = $1",
                &[&session_id],
            )
            .await
            .map_err(pg_error)?;
        rows.into_iter()
            .map(|row| {
                let payload: String = row.get(0);
                serde_json::from_str(&payload).map_err(Into::into)
            })
            .collect()
    }

    async fn transition_execution(
        &self,
        execution_id: &str,
        from: ToolExecutionState,
        record: ToolExecution,
    ) -> Result<ToolExecution> {
        ensure_transition(from, record.state)?;
        let payload = serde_json::to_string(&record)?;
        let state = record.state.as_str();
        let from_state = from.as_str();
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        let updated = tx
            .execute(
                "UPDATE nano_agent_tool_executions
                 SET state = $1, payload = $2
                 WHERE execution_id = $3 AND state = $4",
                &[&state, &payload, &execution_id, &from_state],
            )
            .await
            .map_err(pg_error)?;
        if updated == 0 {
            tx.commit().await.map_err(pg_error)?;
            return Err(GraphError::Internal(format!(
                "execution `{execution_id}` could not transition from {from_state}"
            )));
        }
        tx.commit().await.map_err(pg_error)?;
        Ok(record)
    }

    async fn recover_started(&self, session_id: &str, now_ms: u64) -> Result<Vec<ToolExecution>> {
        let records = self.list_executions(session_id).await?;
        let mut unknown = Vec::new();
        for mut record in records {
            if record.state == ToolExecutionState::Started {
                let from = record.state;
                record.state = ToolExecutionState::Unknown;
                record.updated_at_ms = now_ms;
                record.finished_at_ms = Some(now_ms);
                record.error_code = Some("UNKNOWN_OUTCOME".into());
                record = self
                    .transition_execution(&record.execution_id.clone(), from, record)
                    .await?;
            }
            if record.state == ToolExecutionState::Unknown {
                unknown.push(record);
            }
        }
        Ok(unknown)
    }

    async fn reconcile_execution(
        &self,
        request: ReconcileRequest,
        now_ms: u64,
    ) -> Result<ToolExecution> {
        let mut record = self
            .get_execution(&request.execution_id)
            .await?
            .ok_or_else(|| {
                GraphError::ReconcileRejected(format!(
                    "unknown execution `{}`",
                    request.execution_id
                ))
            })?;
        if record.state == ToolExecutionState::Started {
            let from = record.state;
            record.state = ToolExecutionState::Unknown;
            record.updated_at_ms = now_ms;
            record.finished_at_ms = Some(now_ms);
            record.error_code = Some("UNKNOWN_OUTCOME".into());
            record = self
                .transition_execution(&record.execution_id.clone(), from, record)
                .await?;
        }
        let from = record.state;
        apply_reconcile(&mut record, &request, now_ms)?;
        self.transition_execution(&record.execution_id.clone(), from, record)
            .await
    }

    async fn put_session_binding(&self, binding: SessionBinding) -> Result<()> {
        let payload = serde_json::to_string(&binding)?;
        let client = self.client.lock().await;
        client
            .execute(
                "INSERT INTO nano_agent_session_bindings
                    (session_id, definition_id, definition_hash, payload)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (session_id) DO UPDATE SET
                    definition_id = EXCLUDED.definition_id,
                    definition_hash = EXCLUDED.definition_hash,
                    payload = EXCLUDED.payload",
                &[
                    &binding.session_id,
                    &binding.definition_id,
                    &binding.definition_hash,
                    &payload,
                ],
            )
            .await
            .map_err(pg_error)?;
        Ok(())
    }

    async fn get_session_binding(&self, session_id: &str) -> Result<Option<SessionBinding>> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT payload FROM nano_agent_session_bindings WHERE session_id = $1",
                &[&session_id],
            )
            .await
            .map_err(pg_error)?;
        row.map(|row| {
            let payload: String = row.get(0);
            serde_json::from_str(&payload).map_err(Into::into)
        })
        .transpose()
    }

    async fn append_audit(&self, event: AuditEvent) -> Result<AuditEvent> {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        let stored = append_audit_pg(&tx, event).await?;
        tx.commit().await.map_err(pg_error)?;
        Ok(stored)
    }

    async fn list_audit(&self, session_id: &str) -> Result<Vec<AuditEvent>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_audit_events
                 WHERE session_id = $1 ORDER BY seq ASC",
                &[&session_id],
            )
            .await
            .map_err(pg_error)?;
        rows.into_iter()
            .map(|row| {
                let payload: String = row.get(0);
                serde_json::from_str(&payload).map_err(Into::into)
            })
            .collect()
    }

    async fn append_trace(&self, event: TraceEvent) -> Result<TraceEvent> {
        let payload = serde_json::to_string(&event)?;
        let ts_ms = event.ts_ms as i64;
        let client = self.client.lock().await;
        client
            .execute(
                "INSERT INTO nano_agent_trace_events
                    (event_id, session_id, submission_id, ts_ms, payload)
                 VALUES ($1, $2, $3, $4, $5)",
                &[
                    &event.event_id,
                    &event.session_id,
                    &event.submission_id,
                    &ts_ms,
                    &payload,
                ],
            )
            .await
            .map_err(pg_error)?;
        Ok(event)
    }

    async fn list_trace(&self, session_id: &str) -> Result<Vec<TraceEvent>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_trace_events
                 WHERE session_id = $1 ORDER BY ts_ms ASC, event_id ASC",
                &[&session_id],
            )
            .await
            .map_err(pg_error)?;
        rows.into_iter()
            .map(|row| {
                let payload: String = row.get(0);
                serde_json::from_str(&payload).map_err(Into::into)
            })
            .collect()
    }

    async fn append_eval_result(&self, result: EvalCaseResult) -> Result<EvalCaseResult> {
        let payload = serde_json::to_string(&result)?;
        let client = self.client.lock().await;
        let ordinal: i64 = client
            .query_one(
                "SELECT COALESCE(MAX(ordinal), -1) + 1 FROM nano_agent_eval_results",
                &[],
            )
            .await
            .map_err(pg_error)?
            .get(0);
        client
            .execute(
                "INSERT INTO nano_agent_eval_results
                    (run_id, case_id, session_id, turn_id, ordinal, payload)
                 VALUES ($1, $2, $3, $4, $5, $6)",
                &[
                    &result.run_id,
                    &result.case_id,
                    &result.session_id,
                    &result.turn_id,
                    &ordinal,
                    &payload,
                ],
            )
            .await
            .map_err(pg_error)?;
        Ok(result)
    }

    async fn list_eval_results(&self, session_id: &str) -> Result<Vec<EvalCaseResult>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_eval_results
                 WHERE session_id = $1 ORDER BY ordinal ASC",
                &[&session_id],
            )
            .await
            .map_err(pg_error)?;
        rows.into_iter()
            .map(|row| {
                let payload: String = row.get(0);
                serde_json::from_str(&payload).map_err(Into::into)
            })
            .collect()
    }

    async fn hmac_key(&self) -> Result<Vec<u8>> {
        let client = self.client.lock().await;
        hmac_key_pg(&client).await
    }

    async fn commit_batch(&self, batch: ExecutionBatch) -> Result<()> {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        apply_pg_batch(&tx, batch).await?;
        tx.commit().await.map_err(pg_error)?;
        Ok(())
    }
}

async fn load_execution(client: &Client, execution_id: &str) -> Result<Option<ToolExecution>> {
    let row = client
        .query_opt(
            "SELECT payload FROM nano_agent_tool_executions WHERE execution_id = $1",
            &[&execution_id],
        )
        .await
        .map_err(pg_error)?;
    row.map(|row| {
        let payload: String = row.get(0);
        serde_json::from_str(&payload).map_err(Into::into)
    })
    .transpose()
}

async fn load_pending(client: &Client, approval_id: &str) -> Result<Option<PendingApproval>> {
    let row = client
        .query_opt(
            "SELECT payload FROM nano_agent_pending_interactions WHERE interaction_id = $1",
            &[&approval_id],
        )
        .await
        .map_err(pg_error)?;
    row.map(|row| {
        let payload: String = row.get(0);
        serde_json::from_str(&payload).map_err(Into::into)
    })
    .transpose()
}

async fn load_question(client: &Client, question_id: &str) -> Result<Option<PendingQuestion>> {
    let row = client
        .query_opt(
            "SELECT payload FROM nano_agent_pending_questions WHERE interaction_id = $1",
            &[&question_id],
        )
        .await
        .map_err(pg_error)?;
    row.map(|row| {
        let payload: String = row.get(0);
        serde_json::from_str(&payload).map_err(Into::into)
    })
    .transpose()
}

fn question_status_str(status: QuestionStatus) -> &'static str {
    match status {
        QuestionStatus::Pending => "pending",
        QuestionStatus::Answered => "answered",
        QuestionStatus::Expired => "expired",
        QuestionStatus::Cancelled => "cancelled",
    }
}

fn status_str(status: PendingStatus) -> &'static str {
    match status {
        PendingStatus::Pending => "pending",
        PendingStatus::Consumed => "consumed",
        PendingStatus::Expired => "expired",
        PendingStatus::Cancelled => "cancelled",
    }
}

fn pg_error(error: tokio_postgres::Error) -> GraphError {
    GraphError::Internal(format!("postgres execution store error: {error}"))
}

async fn hmac_key_pg(client: &Client) -> Result<Vec<u8>> {
    let existing = client
        .query_opt(
            "SELECT value FROM nano_agent_audit_meta WHERE key = 'hmac_key'",
            &[],
        )
        .await
        .map_err(pg_error)?;
    if let Some(row) = existing {
        let value: String = row.get(0);
        return decode_hex_key(&value);
    }
    let key = generate_hmac_key();
    client
        .execute(
            "INSERT INTO nano_agent_audit_meta (key, value) VALUES ('hmac_key', $1)
             ON CONFLICT (key) DO NOTHING",
            &[&encode_hex_key(&key)],
        )
        .await
        .map_err(pg_error)?;
    hmac_key_pg_reload(client).await
}

async fn hmac_key_pg_reload(client: &Client) -> Result<Vec<u8>> {
    let row = client
        .query_one(
            "SELECT value FROM nano_agent_audit_meta WHERE key = 'hmac_key'",
            &[],
        )
        .await
        .map_err(pg_error)?;
    let value: String = row.get(0);
    decode_hex_key(&value)
}

fn encode_hex_key(key: &[u8]) -> String {
    let mut hex = String::with_capacity(key.len() * 2);
    for byte in key {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

fn decode_hex_key(value: &str) -> Result<Vec<u8>> {
    if !value.len().is_multiple_of(2) {
        return Err(GraphError::Internal("invalid audit hmac key".into()));
    }
    (0..value.len())
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&value[index..index + 2], 16)
                .map_err(|_| GraphError::Internal("invalid audit hmac key".into()))
        })
        .collect()
}

async fn append_audit_pg(
    tx: &tokio_postgres::Transaction<'_>,
    mut event: AuditEvent,
) -> Result<AuditEvent> {
    let last = tx
        .query_opt(
            "SELECT seq, payload FROM nano_agent_audit_events
             WHERE session_id = $1 ORDER BY seq DESC LIMIT 1",
            &[&event.session_id],
        )
        .await
        .map_err(pg_error)?;
    let seq = last
        .as_ref()
        .map(|row| row.get::<_, i64>(0) + 1)
        .unwrap_or(1);
    event.seq = u64::try_from(seq).unwrap_or(1);
    event.prev_event_hash = last
        .map(|row| {
            let payload: String = row.get(1);
            serde_json::from_str::<AuditEvent>(&payload)
        })
        .transpose()?
        .map(|previous| previous.content_hash())
        .transpose()?;
    let payload = serde_json::to_string(&event)?;
    tx.execute(
        "INSERT INTO nano_agent_audit_events (event_id, session_id, seq, payload)
         VALUES ($1, $2, $3, $4)",
        &[&event.event_id, &event.session_id, &seq, &payload],
    )
    .await
    .map_err(pg_error)?;
    Ok(event)
}

async fn apply_pg_batch(tx: &tokio_postgres::Transaction<'_>, batch: ExecutionBatch) -> Result<()> {
    for record in batch.insert_executions {
        let payload = serde_json::to_string(&record)?;
        let state = record.state.as_str();
        tx.execute(
            "INSERT INTO nano_agent_tool_executions (execution_id, session_id, state, payload)
             VALUES ($1, $2, $3, $4)",
            &[&record.execution_id, &record.session_id, &state, &payload],
        )
        .await
        .map_err(pg_error)?;
    }
    for pending in batch.put_pending {
        let payload = serde_json::to_string(&pending)?;
        let status = status_str(pending.status);
        tx.execute(
            "INSERT INTO nano_agent_pending_interactions
                (interaction_id, session_id, execution_id, status, payload)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (interaction_id) DO UPDATE SET
                session_id = EXCLUDED.session_id,
                execution_id = EXCLUDED.execution_id,
                status = EXCLUDED.status,
                payload = EXCLUDED.payload",
            &[
                &pending.interaction_id,
                &pending.session_id,
                &pending.execution_id,
                &status,
                &payload,
            ],
        )
        .await
        .map_err(pg_error)?;
    }
    for consume in batch.consume_pending {
        let row = tx
            .query_opt(
                "SELECT payload FROM nano_agent_pending_interactions
                 WHERE interaction_id = $1 FOR UPDATE",
                &[&consume.approval_id],
            )
            .await
            .map_err(pg_error)?;
        let mut pending = row
            .map(|row| {
                let payload: String = row.get(0);
                serde_json::from_str::<PendingApproval>(&payload).map_err(GraphError::from)
            })
            .transpose()?;
        let consumed = consume_locked(
            pending.as_mut(),
            &consume.approval_id,
            &consume.nonce,
            &consume.args_hash,
            consume.now_ms,
            consume.response,
        )?;
        let payload = serde_json::to_string(&consumed)?;
        let status = status_str(consumed.status);
        let updated = tx
            .execute(
                "UPDATE nano_agent_pending_interactions
                 SET status = $1, payload = $2
                 WHERE interaction_id = $3 AND status = 'pending'",
                &[&status, &payload, &consume.approval_id],
            )
            .await
            .map_err(pg_error)?;
        if updated == 0 {
            return Err(GraphError::ApprovalAlreadyConsumed(consume.approval_id));
        }
    }
    for grant in batch.put_grants {
        let payload = serde_json::to_string(&grant)?;
        tx.execute(
            "INSERT INTO nano_agent_grants (grant_id, session_id, tool_name, payload)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (grant_id) DO UPDATE SET
                session_id = EXCLUDED.session_id,
                tool_name = EXCLUDED.tool_name,
                payload = EXCLUDED.payload",
            &[
                &grant.grant_id,
                &grant.session_id,
                &grant.tool_name,
                &payload,
            ],
        )
        .await
        .map_err(pg_error)?;
    }
    for (grant_id, now_ms) in batch.revoke_grants {
        let row = tx
            .query_opt(
                "SELECT payload FROM nano_agent_grants WHERE grant_id = $1",
                &[&grant_id],
            )
            .await
            .map_err(pg_error)?;
        let payload: String = row
            .ok_or_else(|| GraphError::GrantInvalid(format!("unknown grant `{grant_id}`")))?
            .get(0);
        let mut grant: Grant = serde_json::from_str(&payload)?;
        grant.revoked_at_ms = Some(now_ms);
        let payload = serde_json::to_string(&grant)?;
        tx.execute(
            "UPDATE nano_agent_grants SET payload = $1 WHERE grant_id = $2",
            &[&payload, &grant_id],
        )
        .await
        .map_err(pg_error)?;
    }
    for transition in batch.transition_executions {
        ensure_transition(transition.from, transition.record.state)?;
        let payload = serde_json::to_string(&transition.record)?;
        let state = transition.record.state.as_str();
        let from_state = transition.from.as_str();
        let updated = tx
            .execute(
                "UPDATE nano_agent_tool_executions
                 SET state = $1, payload = $2
                 WHERE execution_id = $3 AND state = $4",
                &[&state, &payload, &transition.execution_id, &from_state],
            )
            .await
            .map_err(pg_error)?;
        if updated == 0 {
            return Err(GraphError::Internal(format!(
                "execution `{}` could not transition from {from_state}",
                transition.execution_id
            )));
        }
    }
    for event in batch.audit_events {
        append_audit_pg(tx, event).await?;
    }
    if let Some(checkpoint) = batch.checkpoint {
        insert_checkpoint_pg(tx, &checkpoint).await?;
    }
    Ok(())
}

async fn insert_checkpoint_pg(
    tx: &tokio_postgres::Transaction<'_>,
    checkpoint: &CheckpointWrite,
) -> Result<()> {
    tx.execute(
        "INSERT INTO nano_agent_checkpoints (
            thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id,
            type_tag, checkpoint, metadata_type_tag, metadata, created_at
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NOW())",
        &[
            &checkpoint.thread_id,
            &checkpoint.checkpoint_ns,
            &checkpoint.checkpoint_id,
            &checkpoint.parent_checkpoint_id,
            &checkpoint.type_tag,
            &checkpoint.checkpoint,
            &checkpoint.metadata_type_tag,
            &checkpoint.metadata,
        ],
    )
    .await
    .map_err(pg_error)?;
    Ok(())
}
