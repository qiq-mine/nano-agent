//! Execution-store trait and in-memory implementation for grants and approvals.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nano_types::{GraphError, Result};

use crate::approval::{PendingApproval, PendingStatus};
use crate::grant::Grant;

/// Persistence for grants and pending approvals.
///
/// SQLite and Postgres implementations store these tables in the same database
/// as checkpoints. Journal and audit tables are added by later slices.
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
}

/// In-memory execution store used when no persistent store is configured.
#[derive(Clone, Default)]
pub struct MemoryExecutionStore {
    inner: Arc<Mutex<MemoryState>>,
}

#[derive(Default)]
struct MemoryState {
    grants: BTreeMap<String, Grant>,
    pending: BTreeMap<String, PendingApproval>,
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
}

impl MemoryExecutionStore {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, MemoryState>> {
        self.inner
            .lock()
            .map_err(|_| GraphError::Internal("execution store mutex poisoned".into()))
    }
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
