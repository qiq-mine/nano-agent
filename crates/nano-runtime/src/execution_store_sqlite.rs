//! SQLite execution store for grants, pending approvals, journal, and audit.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use nano_types::{GraphError, Result};
use rusqlite::{Connection, OptionalExtension, params};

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
    seq INTEGER NOT NULL,
    payload TEXT NOT NULL,
    UNIQUE(session_id, seq)
);
CREATE INDEX IF NOT EXISTS nano_agent_audit_events_session
    ON nano_agent_audit_events (session_id, seq);

CREATE TABLE IF NOT EXISTS nano_agent_audit_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TRIGGER IF NOT EXISTS nano_agent_audit_events_no_update
BEFORE UPDATE ON nano_agent_audit_events
BEGIN
    SELECT RAISE(ABORT, 'audit ledger is append-only');
END;
CREATE TRIGGER IF NOT EXISTS nano_agent_audit_events_no_delete
BEFORE DELETE ON nano_agent_audit_events
BEGIN
    SELECT RAISE(ABORT, 'audit ledger is append-only');
END;

CREATE TABLE IF NOT EXISTS nano_agent_trace_events (
    event_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    submission_id TEXT,
    ts_ms INTEGER NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS nano_agent_trace_events_session
    ON nano_agent_trace_events (session_id, ts_ms);

CREATE TRIGGER IF NOT EXISTS nano_agent_trace_events_no_update
BEFORE UPDATE ON nano_agent_trace_events
BEGIN
    SELECT RAISE(ABORT, 'trace events are append-only');
END;
CREATE TRIGGER IF NOT EXISTS nano_agent_trace_events_no_delete
BEFORE DELETE ON nano_agent_trace_events
BEGIN
    SELECT RAISE(ABORT, 'trace events are append-only');
END;

CREATE TABLE IF NOT EXISTS nano_agent_eval_results (
    run_id TEXT NOT NULL,
    case_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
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
    checkpoint BLOB NOT NULL,
    metadata_type_tag TEXT NOT NULL,
    metadata BLOB NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id)
);
"#;

/// SQLite-backed [`ExecutionStore`] that can share a checkpoint database file.
pub struct SqliteExecutionStore {
    conn: Mutex<Connection>,
}

impl SqliteExecutionStore {
    /// Opens (or creates) a database file and applies the grant schema.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path).map_err(db_error)?;
        configure(&conn, true)?;
        conn.execute_batch(SCHEMA).map_err(db_error)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Creates an in-memory database.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(db_error)?;
        configure(&conn, false)?;
        conn.execute_batch(SCHEMA).map_err(db_error)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| GraphError::Internal("sqlite execution store mutex poisoned".into()))
    }
}

#[async_trait]
impl ExecutionStore for SqliteExecutionStore {
    async fn put_grant(&self, grant: Grant) -> Result<()> {
        let conn = self.lock()?;
        let payload = serde_json::to_string(&grant)?;
        conn.execute(
            "INSERT INTO nano_agent_grants (grant_id, session_id, tool_name, payload)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(grant_id) DO UPDATE SET
                session_id = excluded.session_id,
                tool_name = excluded.tool_name,
                payload = excluded.payload",
            params![grant.grant_id, grant.session_id, grant.tool_name, payload],
        )
        .map_err(db_error)?;
        Ok(())
    }

    async fn list_grants(&self, session_id: &str) -> Result<Vec<Grant>> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT payload FROM nano_agent_grants WHERE session_id = ?1")
            .map_err(db_error)?;
        let rows = stmt
            .query_map(params![session_id], |row| row.get::<_, String>(0))
            .map_err(db_error)?;
        let mut grants = Vec::new();
        for row in rows {
            grants.push(serde_json::from_str(&row.map_err(db_error)?)?);
        }
        Ok(grants)
    }

    async fn get_grant(&self, grant_id: &str) -> Result<Option<Grant>> {
        let conn = self.lock()?;
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload FROM nano_agent_grants WHERE grant_id = ?1",
                params![grant_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?;
        payload
            .map(|payload| serde_json::from_str(&payload).map_err(Into::into))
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
        let conn = self.lock()?;
        let payload = serde_json::to_string(&pending)?;
        conn.execute(
            "INSERT INTO nano_agent_pending_interactions
                (interaction_id, session_id, execution_id, status, payload)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(interaction_id) DO UPDATE SET
                session_id = excluded.session_id,
                execution_id = excluded.execution_id,
                status = excluded.status,
                payload = excluded.payload",
            params![
                pending.interaction_id,
                pending.session_id,
                pending.execution_id,
                status_str(pending.status),
                payload
            ],
        )
        .map_err(db_error)?;
        Ok(())
    }

    async fn get_pending(&self, approval_id: &str) -> Result<Option<PendingApproval>> {
        let conn = self.lock()?;
        load_pending(&conn, approval_id)
    }

    async fn pending_for_execution(
        &self,
        session_id: &str,
        execution_id: &str,
    ) -> Result<Option<PendingApproval>> {
        let conn = self.lock()?;
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload FROM nano_agent_pending_interactions
                 WHERE session_id = ?1 AND execution_id = ?2
                 ORDER BY rowid DESC LIMIT 1",
                params![session_id, execution_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?;
        payload
            .map(|payload| serde_json::from_str(&payload).map_err(Into::into))
            .transpose()
    }

    async fn pending_for_args(
        &self,
        session_id: &str,
        execution_id: &str,
        args_hash: &str,
    ) -> Result<Option<PendingApproval>> {
        let pending = self.pending_for_execution(session_id, execution_id).await?;
        if let Some(pending) = pending
            && pending.args_hash == args_hash
        {
            return Ok(Some(pending));
        }
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT payload FROM nano_agent_pending_interactions
                 WHERE session_id = ?1 AND execution_id = ?2
                 ORDER BY rowid DESC",
            )
            .map_err(db_error)?;
        let rows = stmt
            .query_map(params![session_id, execution_id], |row| {
                row.get::<_, String>(0)
            })
            .map_err(db_error)?;
        for row in rows {
            let pending: PendingApproval = serde_json::from_str(&row.map_err(db_error)?)?;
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
        let conn = self.lock()?;
        let tx = conn.unchecked_transaction().map_err(db_error)?;
        let mut pending = load_pending(&tx, approval_id)?;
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
                 SET status = ?1, payload = ?2
                 WHERE interaction_id = ?3 AND status = 'pending'",
                params![status_str(consumed.status), payload, approval_id],
            )
            .map_err(db_error)?;
        if updated == 0 {
            let current = load_pending(&tx, approval_id)?;
            tx.commit().map_err(db_error)?;
            return match current.map(|item| item.status) {
                Some(PendingStatus::Consumed) => {
                    Err(GraphError::ApprovalAlreadyConsumed(approval_id.into()))
                }
                Some(PendingStatus::Expired | PendingStatus::Cancelled) => {
                    Err(GraphError::ApprovalExpired(approval_id.into()))
                }
                _ => Err(GraphError::ApprovalMismatch(format!(
                    "approval `{approval_id}` could not be consumed"
                ))),
            };
        }
        tx.commit().map_err(db_error)?;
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
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT payload FROM nano_agent_pending_interactions
                 WHERE session_id = ?1 AND status = 'pending'",
            )
            .map_err(db_error)?;
        let rows = stmt
            .query_map(params![session_id], |row| row.get::<_, String>(0))
            .map_err(db_error)?;
        let mut pending = Vec::new();
        for row in rows {
            pending.push(serde_json::from_str(&row.map_err(db_error)?)?);
        }
        Ok(pending)
    }

    async fn put_question(&self, question: PendingQuestion) -> Result<()> {
        let conn = self.lock()?;
        let payload = serde_json::to_string(&question)?;
        conn.execute(
            "INSERT INTO nano_agent_pending_questions
                (interaction_id, session_id, status, payload)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(interaction_id) DO UPDATE SET
                session_id = excluded.session_id,
                status = excluded.status,
                payload = excluded.payload",
            params![
                question.interaction_id,
                question.session_id,
                question_status_str(question.status),
                payload
            ],
        )
        .map_err(db_error)?;
        Ok(())
    }

    async fn get_question(&self, question_id: &str) -> Result<Option<PendingQuestion>> {
        let conn = self.lock()?;
        load_question(&conn, question_id)
    }

    async fn list_questions(&self, session_id: &str) -> Result<Vec<PendingQuestion>> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT payload FROM nano_agent_pending_questions
                 WHERE session_id = ?1 AND status = 'pending'",
            )
            .map_err(db_error)?;
        let rows = stmt
            .query_map(params![session_id], |row| row.get::<_, String>(0))
            .map_err(db_error)?;
        let mut questions = Vec::new();
        for row in rows {
            questions.push(serde_json::from_str(&row.map_err(db_error)?)?);
        }
        Ok(questions)
    }

    async fn consume_question(
        &self,
        question_id: &str,
        response: QuestionResponse,
        actor: &crate::builtin::Principal,
        now_ms: u64,
    ) -> Result<PendingQuestion> {
        let conn = self.lock()?;
        let tx = conn.unchecked_transaction().map_err(db_error)?;
        let mut question = load_question(&tx, question_id)?;
        let consumed = consume_question_locked(
            question.as_mut(),
            question_id,
            &response.answer,
            actor,
            now_ms,
        )?;
        let payload = serde_json::to_string(&consumed)?;
        tx.execute(
            "UPDATE nano_agent_pending_questions
             SET status = ?1, payload = ?2
             WHERE interaction_id = ?3 AND status = 'pending'",
            params![question_status_str(consumed.status), payload, question_id],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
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
        let conn = self.lock()?;
        let payload = serde_json::to_string(&record)?;
        conn.execute(
            "INSERT INTO nano_agent_tool_executions (execution_id, session_id, state, payload)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                record.execution_id,
                record.session_id,
                record.state.as_str(),
                payload
            ],
        )
        .map_err(db_error)?;
        Ok(())
    }

    async fn get_execution(&self, execution_id: &str) -> Result<Option<ToolExecution>> {
        let conn = self.lock()?;
        load_execution(&conn, execution_id)
    }

    async fn list_executions(&self, session_id: &str) -> Result<Vec<ToolExecution>> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT payload FROM nano_agent_tool_executions WHERE session_id = ?1")
            .map_err(db_error)?;
        let rows = stmt
            .query_map(params![session_id], |row| row.get::<_, String>(0))
            .map_err(db_error)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(serde_json::from_str(&row.map_err(db_error)?)?);
        }
        Ok(records)
    }

    async fn transition_execution(
        &self,
        execution_id: &str,
        from: ToolExecutionState,
        record: ToolExecution,
    ) -> Result<ToolExecution> {
        ensure_transition(from, record.state)?;
        let conn = self.lock()?;
        let tx = conn.unchecked_transaction().map_err(db_error)?;
        let payload = serde_json::to_string(&record)?;
        let updated = tx
            .execute(
                "UPDATE nano_agent_tool_executions
                 SET state = ?1, payload = ?2
                 WHERE execution_id = ?3 AND state = ?4",
                params![record.state.as_str(), payload, execution_id, from.as_str()],
            )
            .map_err(db_error)?;
        if updated == 0 {
            tx.commit().map_err(db_error)?;
            return Err(GraphError::Internal(format!(
                "execution `{execution_id}` could not transition from {}",
                from.as_str()
            )));
        }
        tx.commit().map_err(db_error)?;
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
        let conn = self.lock()?;
        let payload = serde_json::to_string(&binding)?;
        conn.execute(
            "INSERT INTO nano_agent_session_bindings
                (session_id, definition_id, definition_hash, payload)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(session_id) DO UPDATE SET
                definition_id = excluded.definition_id,
                definition_hash = excluded.definition_hash,
                payload = excluded.payload",
            params![
                binding.session_id,
                binding.definition_id,
                binding.definition_hash,
                payload
            ],
        )
        .map_err(db_error)?;
        Ok(())
    }

    async fn get_session_binding(&self, session_id: &str) -> Result<Option<SessionBinding>> {
        let conn = self.lock()?;
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload FROM nano_agent_session_bindings WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?;
        payload
            .map(|payload| serde_json::from_str(&payload).map_err(Into::into))
            .transpose()
    }

    async fn append_audit(&self, event: AuditEvent) -> Result<AuditEvent> {
        let conn = self.lock()?;
        let tx = conn.unchecked_transaction().map_err(db_error)?;
        let stored = append_audit_sqlite(&tx, event)?;
        tx.commit().map_err(db_error)?;
        Ok(stored)
    }

    async fn list_audit(&self, session_id: &str) -> Result<Vec<AuditEvent>> {
        let conn = self.lock()?;
        list_audit_sqlite(&conn, session_id)
    }

    async fn append_trace(&self, event: TraceEvent) -> Result<TraceEvent> {
        let conn = self.lock()?;
        let payload = serde_json::to_string(&event)?;
        conn.execute(
            "INSERT INTO nano_agent_trace_events
                (event_id, session_id, submission_id, ts_ms, payload)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                event.event_id,
                event.session_id,
                event.submission_id,
                event.ts_ms as i64,
                payload
            ],
        )
        .map_err(db_error)?;
        Ok(event)
    }

    async fn list_trace(&self, session_id: &str) -> Result<Vec<TraceEvent>> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT payload FROM nano_agent_trace_events
                 WHERE session_id = ?1 ORDER BY ts_ms ASC, event_id ASC",
            )
            .map_err(db_error)?;
        let rows = stmt
            .query_map(params![session_id], |row| row.get::<_, String>(0))
            .map_err(db_error)?;
        let mut events = Vec::new();
        for row in rows {
            events.push(serde_json::from_str(&row.map_err(db_error)?)?);
        }
        Ok(events)
    }

    async fn append_eval_result(&self, result: EvalCaseResult) -> Result<EvalCaseResult> {
        let conn = self.lock()?;
        let ordinal: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(ordinal), -1) + 1 FROM nano_agent_eval_results",
                [],
                |row| row.get(0),
            )
            .map_err(db_error)?;
        let payload = serde_json::to_string(&result)?;
        conn.execute(
            "INSERT INTO nano_agent_eval_results
                (run_id, case_id, session_id, turn_id, ordinal, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                result.run_id,
                result.case_id,
                result.session_id,
                result.turn_id,
                ordinal,
                payload
            ],
        )
        .map_err(db_error)?;
        Ok(result)
    }

    async fn list_eval_results(&self, session_id: &str) -> Result<Vec<EvalCaseResult>> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT payload FROM nano_agent_eval_results
                 WHERE session_id = ?1 ORDER BY ordinal ASC",
            )
            .map_err(db_error)?;
        let rows = stmt
            .query_map(params![session_id], |row| row.get::<_, String>(0))
            .map_err(db_error)?;
        let mut results = Vec::new();
        for row in rows {
            results.push(serde_json::from_str(&row.map_err(db_error)?)?);
        }
        Ok(results)
    }

    async fn hmac_key(&self) -> Result<Vec<u8>> {
        let conn = self.lock()?;
        hmac_key_sqlite(&conn)
    }

    async fn commit_batch(&self, batch: ExecutionBatch) -> Result<()> {
        let conn = self.lock()?;
        let tx = conn.unchecked_transaction().map_err(db_error)?;
        apply_sqlite_batch(&tx, batch)?;
        tx.commit().map_err(db_error)?;
        Ok(())
    }
}

fn load_execution(conn: &Connection, execution_id: &str) -> Result<Option<ToolExecution>> {
    let payload: Option<String> = conn
        .query_row(
            "SELECT payload FROM nano_agent_tool_executions WHERE execution_id = ?1",
            params![execution_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    payload
        .map(|payload| serde_json::from_str(&payload).map_err(Into::into))
        .transpose()
}

fn load_pending(conn: &Connection, approval_id: &str) -> Result<Option<PendingApproval>> {
    let payload: Option<String> = conn
        .query_row(
            "SELECT payload FROM nano_agent_pending_interactions WHERE interaction_id = ?1",
            params![approval_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    payload
        .map(|payload| serde_json::from_str(&payload).map_err(Into::into))
        .transpose()
}

fn load_question(conn: &Connection, question_id: &str) -> Result<Option<PendingQuestion>> {
    let payload: Option<String> = conn
        .query_row(
            "SELECT payload FROM nano_agent_pending_questions WHERE interaction_id = ?1",
            params![question_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    payload
        .map(|payload| serde_json::from_str(&payload).map_err(Into::into))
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

fn configure(conn: &Connection, persistent: bool) -> Result<()> {
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(db_error)?;
    if persistent {
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(db_error)?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(db_error)?;
    }
    Ok(())
}

fn status_str(status: PendingStatus) -> &'static str {
    match status {
        PendingStatus::Pending => "pending",
        PendingStatus::Consumed => "consumed",
        PendingStatus::Expired => "expired",
        PendingStatus::Cancelled => "cancelled",
    }
}

fn db_error(error: rusqlite::Error) -> GraphError {
    GraphError::Internal(format!("sqlite execution store error: {error}"))
}

fn hmac_key_sqlite(conn: &Connection) -> Result<Vec<u8>> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT value FROM nano_agent_audit_meta WHERE key = 'hmac_key'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    if let Some(value) = existing {
        return decode_hex_key(&value);
    }
    let key = generate_hmac_key();
    conn.execute(
        "INSERT INTO nano_agent_audit_meta (key, value) VALUES ('hmac_key', ?1)",
        params![encode_hex_key(&key)],
    )
    .map_err(db_error)?;
    Ok(key)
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

fn list_audit_sqlite(conn: &Connection, session_id: &str) -> Result<Vec<AuditEvent>> {
    let mut stmt = conn
        .prepare(
            "SELECT payload FROM nano_agent_audit_events
             WHERE session_id = ?1 ORDER BY seq ASC",
        )
        .map_err(db_error)?;
    let rows = stmt
        .query_map(params![session_id], |row| row.get::<_, String>(0))
        .map_err(db_error)?;
    let mut events = Vec::new();
    for row in rows {
        events.push(serde_json::from_str(&row.map_err(db_error)?)?);
    }
    Ok(events)
}

fn append_audit_sqlite(conn: &Connection, mut event: AuditEvent) -> Result<AuditEvent> {
    let last: Option<(i64, String)> = conn
        .query_row(
            "SELECT seq, payload FROM nano_agent_audit_events
             WHERE session_id = ?1 ORDER BY seq DESC LIMIT 1",
            params![event.session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let seq = last.as_ref().map(|(seq, _)| seq + 1).unwrap_or(1);
    event.seq = u64::try_from(seq).unwrap_or(1);
    event.prev_event_hash = last
        .map(|(_, payload)| serde_json::from_str::<AuditEvent>(&payload))
        .transpose()?
        .map(|previous| previous.content_hash())
        .transpose()?;
    let payload = serde_json::to_string(&event)?;
    conn.execute(
        "INSERT INTO nano_agent_audit_events (event_id, session_id, seq, payload)
         VALUES (?1, ?2, ?3, ?4)",
        params![event.event_id, event.session_id, seq, payload],
    )
    .map_err(db_error)?;
    Ok(event)
}

fn apply_sqlite_batch(conn: &Connection, batch: ExecutionBatch) -> Result<()> {
    for record in batch.insert_executions {
        let payload = serde_json::to_string(&record)?;
        conn.execute(
            "INSERT INTO nano_agent_tool_executions (execution_id, session_id, state, payload)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                record.execution_id,
                record.session_id,
                record.state.as_str(),
                payload
            ],
        )
        .map_err(db_error)?;
    }
    for pending in batch.put_pending {
        let payload = serde_json::to_string(&pending)?;
        conn.execute(
            "INSERT INTO nano_agent_pending_interactions
                (interaction_id, session_id, execution_id, status, payload)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(interaction_id) DO UPDATE SET
                session_id = excluded.session_id,
                execution_id = excluded.execution_id,
                status = excluded.status,
                payload = excluded.payload",
            params![
                pending.interaction_id,
                pending.session_id,
                pending.execution_id,
                status_str(pending.status),
                payload
            ],
        )
        .map_err(db_error)?;
    }
    for consume in batch.consume_pending {
        let mut pending = load_pending(conn, &consume.approval_id)?;
        let consumed = consume_locked(
            pending.as_mut(),
            &consume.approval_id,
            &consume.nonce,
            &consume.args_hash,
            consume.now_ms,
            consume.response,
        )?;
        let payload = serde_json::to_string(&consumed)?;
        let updated = conn
            .execute(
                "UPDATE nano_agent_pending_interactions
                 SET status = ?1, payload = ?2
                 WHERE interaction_id = ?3 AND status = 'pending'",
                params![status_str(consumed.status), payload, consume.approval_id],
            )
            .map_err(db_error)?;
        if updated == 0 {
            return Err(GraphError::ApprovalAlreadyConsumed(consume.approval_id));
        }
    }
    for grant in batch.put_grants {
        let payload = serde_json::to_string(&grant)?;
        conn.execute(
            "INSERT INTO nano_agent_grants (grant_id, session_id, tool_name, payload)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(grant_id) DO UPDATE SET
                session_id = excluded.session_id,
                tool_name = excluded.tool_name,
                payload = excluded.payload",
            params![grant.grant_id, grant.session_id, grant.tool_name, payload],
        )
        .map_err(db_error)?;
    }
    for (grant_id, now_ms) in batch.revoke_grants {
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload FROM nano_agent_grants WHERE grant_id = ?1",
                params![grant_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?;
        let mut grant: Grant = serde_json::from_str(
            &payload
                .ok_or_else(|| GraphError::GrantInvalid(format!("unknown grant `{grant_id}`")))?,
        )?;
        grant.revoked_at_ms = Some(now_ms);
        let payload = serde_json::to_string(&grant)?;
        conn.execute(
            "UPDATE nano_agent_grants SET payload = ?1 WHERE grant_id = ?2",
            params![payload, grant_id],
        )
        .map_err(db_error)?;
    }
    for transition in batch.transition_executions {
        ensure_transition(transition.from, transition.record.state)?;
        let payload = serde_json::to_string(&transition.record)?;
        let updated = conn
            .execute(
                "UPDATE nano_agent_tool_executions
                 SET state = ?1, payload = ?2
                 WHERE execution_id = ?3 AND state = ?4",
                params![
                    transition.record.state.as_str(),
                    payload,
                    transition.execution_id,
                    transition.from.as_str()
                ],
            )
            .map_err(db_error)?;
        if updated == 0 {
            return Err(GraphError::Internal(format!(
                "execution `{}` could not transition from {}",
                transition.execution_id,
                transition.from.as_str()
            )));
        }
    }
    for event in batch.audit_events {
        append_audit_sqlite(conn, event)?;
    }
    if let Some(checkpoint) = batch.checkpoint {
        insert_checkpoint_sqlite(conn, &checkpoint)?;
    }
    Ok(())
}

fn insert_checkpoint_sqlite(conn: &Connection, checkpoint: &CheckpointWrite) -> Result<()> {
    conn.execute(
        "INSERT INTO nano_agent_checkpoints (
            thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id,
            type_tag, checkpoint, metadata_type_tag, metadata, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            checkpoint.thread_id,
            checkpoint.checkpoint_ns,
            checkpoint.checkpoint_id,
            checkpoint.parent_checkpoint_id,
            checkpoint.type_tag,
            checkpoint.checkpoint,
            checkpoint.metadata_type_tag,
            checkpoint.metadata,
            checkpoint.created_at
        ],
    )
    .map_err(db_error)?;
    Ok(())
}
