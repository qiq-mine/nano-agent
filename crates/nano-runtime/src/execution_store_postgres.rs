//! Postgres execution store for grants, pending approvals, journal, and audit.

use async_trait::async_trait;
use nano_types::{GraphError, Result, StreamEnvelope};
use tokio::sync::Mutex;
use tokio_postgres::{Client, NoTls};

use crate::approval::{
    ApprovalResponse, PendingApproval, PendingQuestion, PendingStatus, QuestionResponse,
    QuestionStatus, consume_question_locked,
};
use crate::audit::{AuditEvent, generate_hmac_key};
use crate::execution_batch::{CheckpointWrite, ExecutionBatch};
use crate::execution_store::{
    ExecutionStore, consume_locked, stream_event_conflict, validate_stream_event,
};
use crate::grant::Grant;
use crate::intake::EvalCaseResult;
use crate::journal::{
    ReconcileRequest, SessionBinding, ToolExecution, ToolExecutionState, apply_reconcile,
    ensure_transition,
};
use crate::subagent::{
    SubAgentCreationGrant, SubAgentInboxMessage, SubAgentInboxStatus, SubAgentSessionRecord,
    apply_subagent_usage, cancel_subagent_record, close_subagent_record,
    finish_subagent_run_record, reserve_subagent_call, validate_subagent_creation_record,
};
use crate::trace::TraceEvent;

/// Current PostgreSQL execution-store schema version.
pub const SCHEMA_VERSION: u32 = 2;

/// Advisory lock key shared with `nano-checkpoint-postgres` migrations so
/// schema changes to the shared `nano_agent_checkpoints` table serialize.
const MIGRATION_LOCK_KEY: i64 = 0x6e61_6e6f_6167_656e_i64;

const LEGACY_TABLE_PAIRS: &[(&str, &str)] = &[
    ("nano_harness_grants", "nano_agent_grants"),
    (
        "nano_harness_pending_interactions",
        "nano_agent_pending_interactions",
    ),
    (
        "nano_harness_pending_questions",
        "nano_agent_pending_questions",
    ),
    ("nano_harness_tool_executions", "nano_agent_tool_executions"),
    (
        "nano_harness_session_bindings",
        "nano_agent_session_bindings",
    ),
    ("nano_harness_audit_events", "nano_agent_audit_events"),
    ("nano_harness_audit_meta", "nano_agent_audit_meta"),
    ("nano_harness_trace_events", "nano_agent_trace_events"),
    ("nano_harness_eval_results", "nano_agent_eval_results"),
    ("nano_harness_checkpoints", "nano_agent_checkpoints"),
    (
        "nano_harness_checkpoint_blobs",
        "nano_agent_checkpoint_blobs",
    ),
    (
        "nano_harness_checkpoint_writes",
        "nano_agent_checkpoint_writes",
    ),
    (
        "nano_harness_checkpoint_migrations",
        "nano_agent_checkpoint_migrations",
    ),
    (
        "nano_harness_subagent_sessions",
        "nano_agent_subagent_sessions",
    ),
    ("nano_harness_subagent_inbox", "nano_agent_subagent_inbox"),
    ("nano_harness_subagent_grants", "nano_agent_subagent_grants"),
    ("nano_harness_skills", "nano_agent_skills"),
];

const LEGACY_INDEX_PAIRS: &[(&str, &str)] = &[
    ("nano_harness_grants_session", "nano_agent_grants_session"),
    (
        "nano_harness_pending_execution",
        "nano_agent_pending_execution",
    ),
    (
        "nano_harness_pending_questions_session",
        "nano_agent_pending_questions_session",
    ),
    (
        "nano_harness_tool_executions_session",
        "nano_agent_tool_executions_session",
    ),
    (
        "nano_harness_audit_events_session",
        "nano_agent_audit_events_session",
    ),
    (
        "nano_harness_trace_events_session",
        "nano_agent_trace_events_session",
    ),
    (
        "nano_harness_eval_results_session",
        "nano_agent_eval_results_session",
    ),
    (
        "nano_harness_eval_results_turn",
        "nano_agent_eval_results_turn",
    ),
    (
        "nano_harness_subagent_sessions_parent",
        "nano_agent_subagent_sessions_parent",
    ),
    (
        "nano_harness_subagent_sessions_root",
        "nano_agent_subagent_sessions_root",
    ),
    (
        "nano_harness_subagent_inbox_session",
        "nano_agent_subagent_inbox_session",
    ),
    (
        "nano_harness_subagent_grants_parent",
        "nano_agent_subagent_grants_parent",
    ),
];

const MIGRATION_V1: &str = r#"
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

CREATE TABLE IF NOT EXISTS nano_agent_subagent_sessions (
    session_id TEXT PRIMARY KEY,
    parent_session_id TEXT NOT NULL,
    root_session_id TEXT NOT NULL,
    status TEXT NOT NULL,
    depth BIGINT NOT NULL,
    grant_id TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS nano_agent_subagent_sessions_parent
    ON nano_agent_subagent_sessions (parent_session_id);
CREATE INDEX IF NOT EXISTS nano_agent_subagent_sessions_root
    ON nano_agent_subagent_sessions (root_session_id, status);

CREATE TABLE IF NOT EXISTS nano_agent_subagent_inbox (
    message_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    seq BIGINT NOT NULL,
    status TEXT NOT NULL,
    payload TEXT NOT NULL,
    UNIQUE (session_id, seq)
);
CREATE INDEX IF NOT EXISTS nano_agent_subagent_inbox_session
    ON nano_agent_subagent_inbox (session_id, seq);

CREATE TABLE IF NOT EXISTS nano_agent_subagent_grants (
    grant_id TEXT PRIMARY KEY,
    parent_session_id TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS nano_agent_subagent_grants_parent
    ON nano_agent_subagent_grants (parent_session_id);

CREATE TABLE IF NOT EXISTS nano_agent_skills (
    name TEXT PRIMARY KEY,
    version TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    payload TEXT NOT NULL
);
"#;

const MIGRATION_V2: &str = r#"
CREATE TABLE IF NOT EXISTS nano_agent_stream_events (
    event_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    seq BIGINT NOT NULL,
    run_id TEXT,
    submission_id TEXT,
    ts_ms BIGINT NOT NULL,
    payload TEXT NOT NULL,
    UNIQUE (session_id, seq)
);
CREATE INDEX IF NOT EXISTS nano_agent_stream_events_session
    ON nano_agent_stream_events (session_id, seq);

CREATE TABLE IF NOT EXISTS nano_agent_stream_watermarks (
    session_id TEXT PRIMARY KEY,
    watermark_seq BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL
);
"#;

const MIGRATIONS: &[(u32, &str)] = &[(1, MIGRATION_V1), (2, MIGRATION_V2)];

fn postgres_identity(config: &tokio_postgres::Config) -> String {
    let host = match config.get_hosts().first() {
        Some(tokio_postgres::config::Host::Tcp(host)) => host.clone(),
        #[cfg(unix)]
        Some(tokio_postgres::config::Host::Unix(path)) => path.to_string_lossy().into_owned(),
        None => String::new(),
    };
    let port = config.get_ports().first().copied().unwrap_or(5432);
    let user = config.get_user().unwrap_or("");
    let dbname = config.get_dbname().unwrap_or("");
    let options = config.get_options().unwrap_or("");
    format!("postgres://{user}@{host}:{port}/{dbname}?options={options}")
}

/// Postgres-backed [`ExecutionStore`] that can share a checkpoint database.
pub struct PostgresExecutionStore {
    client: Mutex<Client>,
    identity: String,
}

impl PostgresExecutionStore {
    /// Connects to `url` and applies pending schema migrations.
    pub async fn connect(url: &str) -> Result<Self> {
        let config: tokio_postgres::Config = url.parse().map_err(pg_error)?;
        let identity = postgres_identity(&config);
        let (mut client, connection) = tokio_postgres::connect(url, NoTls)
            .await
            .map_err(pg_error)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        migrate(&mut client).await?;
        Ok(Self {
            client: Mutex::new(client),
            identity,
        })
    }

    /// Returns the stable identity of the underlying Postgres database/schema.
    pub fn backend_identity(&self) -> Option<String> {
        Some(self.identity.clone())
    }

    /// Returns the applied execution-store schema version.
    pub async fn schema_version(&self) -> Result<u32> {
        let client = self.client.lock().await;
        let row = client
            .query_one(
                "SELECT COALESCE(MAX(version), 0) FROM nano_agent_execution_migrations",
                &[],
            )
            .await
            .map_err(pg_error)?;
        let version: i32 = row.try_get(0).map_err(pg_error)?;
        u32::try_from(version).map_err(|_| {
            GraphError::Internal(format!(
                "postgres execution schema version {version} is out of range"
            ))
        })
    }

    async fn update_subagent_with<F>(
        &self,
        session_id: &str,
        mutate: F,
    ) -> Result<SubAgentSessionRecord>
    where
        F: FnOnce(&mut SubAgentSessionRecord) -> Result<()>,
    {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        let row = tx
            .query_opt(
                "SELECT payload FROM nano_agent_subagent_sessions
                 WHERE session_id = $1 FOR UPDATE",
                &[&session_id],
            )
            .await
            .map_err(pg_error)?;
        let payload: String = row
            .ok_or_else(|| GraphError::TaskNotFound(format!("subagent session `{session_id}`")))?
            .get(0);
        let mut record: SubAgentSessionRecord = serde_json::from_str(&payload)?;
        mutate(&mut record)?;
        let payload = serde_json::to_string(&record)?;
        tx.execute(
            "UPDATE nano_agent_subagent_sessions SET status = $1, payload = $2
             WHERE session_id = $3",
            &[&record.status.as_str(), &payload, &session_id],
        )
        .await
        .map_err(pg_error)?;
        tx.commit().await.map_err(pg_error)?;
        Ok(record)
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

    async fn append_stream_event(&self, event: StreamEnvelope) -> Result<StreamEnvelope> {
        validate_stream_event(&event)?;
        let seq = i64::try_from(event.seq)
            .map_err(|_| GraphError::InvalidGraph("stream event seq is out of range".into()))?;
        let ts_ms = i64::try_from(event.ts_ms).unwrap_or(i64::MAX);
        let payload = serde_json::to_string(&event)?;
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        if let Err(error) = tx
            .execute(
                "INSERT INTO nano_agent_stream_events
                    (event_id, session_id, seq, run_id, submission_id, ts_ms, payload)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
                &[
                    &event.event_id,
                    &event.session_id,
                    &seq,
                    &event.run_id,
                    &event.submission_id,
                    &ts_ms,
                    &payload,
                ],
            )
            .await
        {
            if error
                .as_db_error()
                .is_some_and(|db| db.code().code() == "23505")
            {
                return Err(stream_event_conflict(
                    &event,
                    format!("duplicate event_id or (session_id, seq): {error}"),
                ));
            }
            return Err(pg_error(error));
        }
        let current: Option<i64> = tx
            .query_opt(
                "SELECT watermark_seq FROM nano_agent_stream_watermarks WHERE session_id = $1",
                &[&event.session_id],
            )
            .await
            .map_err(pg_error)?
            .map(|row| row.get(0));
        let mut watermark_to_store = None;
        if let Some(current) = current {
            let mut watermark = u64::try_from(current).map_err(|_| {
                GraphError::Internal(format!(
                    "invalid stream watermark {current} for session `{}`",
                    event.session_id
                ))
            })?;
            if event.seq == watermark.saturating_add(1) {
                let mut advanced = false;
                loop {
                    let candidate = watermark.saturating_add(1);
                    let Ok(candidate_i64) = i64::try_from(candidate) else {
                        break;
                    };
                    let exists = tx
                        .query_opt(
                            "SELECT 1 FROM nano_agent_stream_events
                             WHERE session_id = $1 AND seq = $2",
                            &[&event.session_id, &candidate_i64],
                        )
                        .await
                        .map_err(pg_error)?;
                    if exists.is_some() {
                        watermark = candidate;
                        advanced = true;
                    } else {
                        break;
                    }
                }
                if advanced {
                    watermark_to_store = Some(watermark);
                }
            }
        } else if event.seq == 1 {
            let mut watermark = 1u64;
            loop {
                let candidate = watermark.saturating_add(1);
                let Ok(candidate_i64) = i64::try_from(candidate) else {
                    break;
                };
                let exists = tx
                    .query_opt(
                        "SELECT 1 FROM nano_agent_stream_events
                         WHERE session_id = $1 AND seq = $2",
                        &[&event.session_id, &candidate_i64],
                    )
                    .await
                    .map_err(pg_error)?;
                if exists.is_some() {
                    watermark = candidate;
                } else {
                    break;
                }
            }
            watermark_to_store = Some(watermark);
        }
        if let Some(watermark) = watermark_to_store {
            let watermark_i64 = i64::try_from(watermark)
                .map_err(|_| GraphError::Internal("stream watermark is out of range".into()))?;
            tx.execute(
                "INSERT INTO nano_agent_stream_watermarks
                    (session_id, watermark_seq, updated_at_ms)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (session_id) DO UPDATE SET
                    watermark_seq = EXCLUDED.watermark_seq,
                    updated_at_ms = EXCLUDED.updated_at_ms",
                &[&event.session_id, &watermark_i64, &ts_ms],
            )
            .await
            .map_err(pg_error)?;
        }
        tx.commit().await.map_err(pg_error)?;
        Ok(event)
    }

    async fn list_stream_events(
        &self,
        session_id: &str,
        after_seq: u64,
    ) -> Result<Vec<StreamEnvelope>> {
        let Ok(after_seq) = i64::try_from(after_seq) else {
            return Ok(Vec::new());
        };
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_stream_events
                 WHERE session_id = $1 AND seq > $2 ORDER BY seq ASC",
                &[&session_id, &after_seq],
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

    async fn stream_watermark(&self, session_id: &str) -> Result<Option<u64>> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT watermark_seq FROM nano_agent_stream_watermarks WHERE session_id = $1",
                &[&session_id],
            )
            .await
            .map_err(pg_error)?;
        row.map(|row| {
            let value: i64 = row.get(0);
            u64::try_from(value).map_err(|_| {
                GraphError::Internal(format!(
                    "invalid stream watermark {value} for session `{session_id}`"
                ))
            })
        })
        .transpose()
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

    async fn put_subagent_creation_grant(&self, grant: SubAgentCreationGrant) -> Result<()> {
        let payload = serde_json::to_string(&grant)?;
        let client = self.client.lock().await;
        client
            .execute(
                "INSERT INTO nano_agent_subagent_grants (grant_id, parent_session_id, payload)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (grant_id) DO UPDATE SET
                    parent_session_id = EXCLUDED.parent_session_id,
                    payload = EXCLUDED.payload",
                &[&grant.grant_id, &grant.parent_session_id, &payload],
            )
            .await
            .map_err(pg_error)?;
        Ok(())
    }

    async fn list_subagent_creation_grants(
        &self,
        parent_session_id: &str,
    ) -> Result<Vec<SubAgentCreationGrant>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_subagent_grants
                 WHERE parent_session_id = $1 ORDER BY grant_id ASC",
                &[&parent_session_id],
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

    async fn create_subagent_session(
        &self,
        record: SubAgentSessionRecord,
        max_children: u32,
    ) -> Result<SubAgentSessionRecord> {
        validate_subagent_creation_record(&record)?;
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        let exists = tx
            .query_opt(
                "SELECT session_id FROM nano_agent_subagent_sessions WHERE session_id = $1",
                &[&record.session_id],
            )
            .await
            .map_err(pg_error)?;
        if exists.is_some() {
            return Err(GraphError::Internal(format!(
                "subagent session `{}` already exists",
                record.session_id
            )));
        }
        let grant_children: i64 = tx
            .query_one(
                "SELECT COUNT(*) FROM nano_agent_subagent_sessions WHERE grant_id = $1",
                &[&record.grant_id],
            )
            .await
            .map_err(pg_error)?
            .get(0);
        if grant_children >= i64::from(max_children) {
            return Err(GraphError::SubagentBudgetExceeded(format!(
                "max_children {max_children} exceeded for subagent creation grant `{}`",
                record.grant_id
            )));
        }
        let total: i64 = tx
            .query_one(
                "SELECT COUNT(*) FROM nano_agent_subagent_sessions WHERE root_session_id = $1",
                &[&record.root_session_id],
            )
            .await
            .map_err(pg_error)?
            .get(0);
        if total >= i64::from(record.budgets.max_total) {
            return Err(GraphError::SubagentBudgetExceeded(format!(
                "max_total {} exceeded for subagent tree `{}`",
                record.budgets.max_total, record.root_session_id
            )));
        }
        let concurrent: i64 = tx
            .query_one(
                "SELECT COUNT(*) FROM nano_agent_subagent_sessions
                 WHERE root_session_id = $1 AND status IN ('active', 'running')",
                &[&record.root_session_id],
            )
            .await
            .map_err(pg_error)?
            .get(0);
        if concurrent >= i64::from(record.budgets.max_concurrent) {
            return Err(GraphError::SubagentBudgetExceeded(format!(
                "max_concurrent {} exceeded for subagent tree `{}`",
                record.budgets.max_concurrent, record.root_session_id
            )));
        }
        let payload = serde_json::to_string(&record)?;
        let depth = i64::from(record.depth);
        tx.execute(
            "INSERT INTO nano_agent_subagent_sessions
                (session_id, parent_session_id, root_session_id, status, depth, grant_id, payload)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
            &[
                &record.session_id,
                &record.parent_session_id,
                &record.root_session_id,
                &record.status.as_str(),
                &depth,
                &record.grant_id,
                &payload,
            ],
        )
        .await
        .map_err(pg_error)?;
        tx.commit().await.map_err(pg_error)?;
        Ok(record)
    }

    async fn get_subagent_session(
        &self,
        session_id: &str,
    ) -> Result<Option<SubAgentSessionRecord>> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT payload FROM nano_agent_subagent_sessions WHERE session_id = $1",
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

    async fn list_subagent_sessions(
        &self,
        parent_session_id: &str,
    ) -> Result<Vec<SubAgentSessionRecord>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_subagent_sessions
                 WHERE parent_session_id = $1",
                &[&parent_session_id],
            )
            .await
            .map_err(pg_error)?;
        let mut sessions: Vec<SubAgentSessionRecord> = Vec::new();
        for row in rows {
            let payload: String = row.get(0);
            sessions.push(serde_json::from_str(&payload)?);
        }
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
        self.update_subagent_with(session_id, |record| {
            reserve_subagent_call(record, true, now_ms)
        })
        .await
    }

    async fn reserve_subagent_tool_call(
        &self,
        session_id: &str,
        now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        self.update_subagent_with(session_id, |record| {
            reserve_subagent_call(record, false, now_ms)
        })
        .await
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
        self.update_subagent_with(session_id, |record| {
            apply_subagent_usage(
                record,
                prompt_tokens,
                completion_tokens,
                total_tokens,
                usage_reported,
                now_ms,
            );
            Ok(())
        })
        .await
    }

    async fn finish_subagent_run(
        &self,
        session_id: &str,
        now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        self.update_subagent_with(session_id, |record| {
            finish_subagent_run_record(record, now_ms);
            Ok(())
        })
        .await
    }

    async fn cancel_subagent_session(
        &self,
        session_id: &str,
        now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        self.update_subagent_with(session_id, |record| cancel_subagent_record(record, now_ms))
            .await
    }

    async fn close_subagent_session(
        &self,
        session_id: &str,
        now_ms: u64,
    ) -> Result<SubAgentSessionRecord> {
        self.update_subagent_with(session_id, |record| close_subagent_record(record, now_ms))
            .await
    }

    async fn append_subagent_inbox(
        &self,
        mut message: SubAgentInboxMessage,
    ) -> Result<SubAgentInboxMessage> {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        let seq: i64 = tx
            .query_one(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM nano_agent_subagent_inbox
                 WHERE session_id = $1",
                &[&message.session_id],
            )
            .await
            .map_err(pg_error)?
            .get(0);
        message.seq = u64::try_from(seq).unwrap_or(0);
        let payload = serde_json::to_string(&message)?;
        tx.execute(
            "INSERT INTO nano_agent_subagent_inbox
                (message_id, session_id, seq, status, payload)
             VALUES ($1, $2, $3, $4, $5)",
            &[
                &message.message_id,
                &message.session_id,
                &seq,
                &message.status.as_str(),
                &payload,
            ],
        )
        .await
        .map_err(pg_error)?;
        tx.commit().await.map_err(pg_error)?;
        Ok(message)
    }

    async fn list_subagent_inbox(&self, session_id: &str) -> Result<Vec<SubAgentInboxMessage>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_subagent_inbox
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

    async fn update_subagent_inbox_status(
        &self,
        message_id: &str,
        status: SubAgentInboxStatus,
        now_ms: u64,
    ) -> Result<()> {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        let row = tx
            .query_opt(
                "SELECT payload FROM nano_agent_subagent_inbox
                 WHERE message_id = $1 FOR UPDATE",
                &[&message_id],
            )
            .await
            .map_err(pg_error)?;
        let payload: String = row
            .ok_or_else(|| {
                GraphError::TaskNotFound(format!(
                    "subagent inbox message `{message_id}` was not found"
                ))
            })?
            .get(0);
        let mut message: SubAgentInboxMessage = serde_json::from_str(&payload)?;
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
        let payload = serde_json::to_string(&message)?;
        tx.execute(
            "UPDATE nano_agent_subagent_inbox SET status = $1, payload = $2
             WHERE message_id = $3",
            &[&message.status.as_str(), &payload, &message_id],
        )
        .await
        .map_err(pg_error)?;
        tx.commit().await.map_err(pg_error)?;
        Ok(())
    }

    async fn put_skill_record(&self, record: crate::skills::SkillRecord) -> Result<()> {
        let client = self.client.lock().await;
        let payload = serde_json::to_string(&record)?;
        client
            .execute(
                "INSERT INTO nano_agent_skills (name, version, content_hash, payload)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (name) DO UPDATE SET
                    version = EXCLUDED.version,
                    content_hash = EXCLUDED.content_hash,
                    payload = EXCLUDED.payload",
                &[
                    &record.name,
                    &record.version,
                    &record.content_hash,
                    &payload,
                ],
            )
            .await
            .map_err(pg_error)?;
        Ok(())
    }

    async fn get_skill_record(&self, name: &str) -> Result<Option<crate::skills::SkillRecord>> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT payload FROM nano_agent_skills WHERE name = $1",
                &[&name],
            )
            .await
            .map_err(pg_error)?;
        row.map(|row| {
            let payload: String = row.get(0);
            serde_json::from_str(&payload).map_err(Into::into)
        })
        .transpose()
    }

    async fn list_skill_records(&self) -> Result<Vec<crate::skills::SkillRecord>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_skills ORDER BY name ASC",
                &[],
            )
            .await
            .map_err(pg_error)?;
        let mut records = Vec::new();
        for row in rows {
            let payload: String = row.get(0);
            records.push(serde_json::from_str(&payload)?);
        }
        Ok(records)
    }

    async fn remove_skill_record(&self, name: &str) -> Result<()> {
        let client = self.client.lock().await;
        client
            .execute("DELETE FROM nano_agent_skills WHERE name = $1", &[&name])
            .await
            .map_err(pg_error)?;
        Ok(())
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

    async fn get_checkpoint(
        &self,
        thread_id: &str,
        checkpoint_ns: &str,
        checkpoint_id: &str,
    ) -> Result<Option<CheckpointWrite>> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id,
                        type_tag, checkpoint, metadata_type_tag, metadata,
                        to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
                 FROM nano_agent_checkpoints
                 WHERE thread_id = $1 AND checkpoint_ns = $2 AND checkpoint_id = $3",
                &[&thread_id, &checkpoint_ns, &checkpoint_id],
            )
            .await
            .map_err(pg_error)?;
        row.map(|row| {
            Ok(CheckpointWrite {
                thread_id: row.try_get(0).map_err(pg_error)?,
                checkpoint_ns: row.try_get(1).map_err(pg_error)?,
                checkpoint_id: row.try_get(2).map_err(pg_error)?,
                parent_checkpoint_id: row.try_get(3).map_err(pg_error)?,
                type_tag: row.try_get(4).map_err(pg_error)?,
                checkpoint: row.try_get(5).map_err(pg_error)?,
                metadata_type_tag: row.try_get(6).map_err(pg_error)?,
                metadata: row.try_get(7).map_err(pg_error)?,
                created_at: row.try_get(8).map_err(pg_error)?,
            })
        })
        .transpose()
    }

    fn backend_identity(&self) -> Option<String> {
        Some(self.identity.clone())
    }
}

async fn migrate(client: &mut Client) -> Result<()> {
    let tx = client.transaction().await.map_err(pg_error)?;
    let lock_sql = format!("SELECT pg_advisory_xact_lock({MIGRATION_LOCK_KEY})");
    tx.batch_execute(&lock_sql).await.map_err(pg_error)?;
    rename_legacy_tables(&tx).await?;
    tx.batch_execute(
        "CREATE TABLE IF NOT EXISTS nano_agent_execution_migrations (
            version INTEGER PRIMARY KEY,
            applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .await
    .map_err(pg_error)?;
    let row = tx
        .query_one(
            "SELECT COALESCE(MAX(version), 0) FROM nano_agent_execution_migrations",
            &[],
        )
        .await
        .map_err(pg_error)?;
    let current: i32 = row.try_get(0).map_err(pg_error)?;
    let latest = i32::try_from(SCHEMA_VERSION).map_err(|_| {
        GraphError::Internal(format!(
            "invalid postgres execution schema version {SCHEMA_VERSION}"
        ))
    })?;
    if current > latest {
        return Err(GraphError::Internal(format!(
            "postgres execution schema version {current} is newer than supported version {SCHEMA_VERSION}"
        )));
    }
    for (version, sql) in MIGRATIONS {
        let version_i32 = i32::try_from(*version).map_err(|_| {
            GraphError::Internal(format!(
                "invalid postgres execution migration version {version}"
            ))
        })?;
        if version_i32 > current {
            tx.batch_execute(sql).await.map_err(pg_error)?;
            tx.execute(
                "INSERT INTO nano_agent_execution_migrations (version, applied_at) VALUES ($1, NOW())",
                &[&version_i32],
            )
            .await
            .map_err(pg_error)?;
        }
    }
    tx.commit().await.map_err(pg_error)
}

async fn rename_legacy_tables(tx: &tokio_postgres::Transaction<'_>) -> Result<()> {
    let mut renames = Vec::new();
    for (old, new) in LEGACY_TABLE_PAIRS {
        if !pg_object_exists(tx, old).await? {
            continue;
        }
        if pg_object_exists(tx, new).await? {
            return Err(GraphError::Internal(format!(
                "postgres execution schema migration found both legacy table `{old}` and current table `{new}`; resolve the conflict manually before connecting"
            )));
        }
        renames.push((*old, *new));
    }
    for (old, new) in renames {
        tx.batch_execute(&format!("ALTER TABLE {old} RENAME TO {new}"))
            .await
            .map_err(pg_error)?;
    }
    for (old, new) in LEGACY_INDEX_PAIRS {
        if !pg_object_exists(tx, old).await? {
            continue;
        }
        if !pg_object_exists(tx, new).await? {
            tx.batch_execute(&format!("ALTER INDEX {old} RENAME TO {new}"))
                .await
                .map_err(pg_error)?;
        }
    }
    Ok(())
}

async fn pg_object_exists(tx: &tokio_postgres::Transaction<'_>, name: &str) -> Result<bool> {
    let row = tx
        .query_one("SELECT to_regclass($1) IS NOT NULL", &[&name])
        .await
        .map_err(pg_error)?;
    row.try_get(0).map_err(pg_error)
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
