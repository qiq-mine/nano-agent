//! Postgres execution store for grants and pending approvals.

use async_trait::async_trait;
use nano_types::{GraphError, Result};
use tokio::sync::Mutex;
use tokio_postgres::{Client, NoTls};

use crate::approval::{ApprovalResponse, PendingApproval, PendingStatus};
use crate::execution_store::{ExecutionStore, consume_locked};
use crate::grant::Grant;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS nano_harness_grants (
    grant_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS nano_harness_grants_session
    ON nano_harness_grants (session_id);

CREATE TABLE IF NOT EXISTS nano_harness_pending_interactions (
    interaction_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    execution_id TEXT NOT NULL,
    status TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS nano_harness_pending_execution
    ON nano_harness_pending_interactions (session_id, execution_id);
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
                "INSERT INTO nano_harness_grants (grant_id, session_id, tool_name, payload)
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
                "SELECT payload FROM nano_harness_grants WHERE session_id = $1",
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
                "SELECT payload FROM nano_harness_grants WHERE grant_id = $1",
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
                "INSERT INTO nano_harness_pending_interactions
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
                "SELECT payload FROM nano_harness_pending_interactions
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
                "SELECT payload FROM nano_harness_pending_interactions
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
                "SELECT payload FROM nano_harness_pending_interactions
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
                "UPDATE nano_harness_pending_interactions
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
}

async fn load_pending(client: &Client, approval_id: &str) -> Result<Option<PendingApproval>> {
    let row = client
        .query_opt(
            "SELECT payload FROM nano_harness_pending_interactions WHERE interaction_id = $1",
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
