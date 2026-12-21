//! Transactional writes spanning journal, pending, grants, audit, and checkpoints.

use crate::approval::{ApprovalResponse, PendingApproval};
use crate::audit::AuditEvent;
use crate::grant::Grant;
use crate::journal::{ToolExecution, ToolExecutionState};

/// One checkpoint row written in the same execution-store transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointWrite {
    /// Thread / session identifier.
    pub thread_id: String,
    /// Checkpoint namespace.
    pub checkpoint_ns: String,
    /// Checkpoint identifier.
    pub checkpoint_id: String,
    /// Parent checkpoint identifier.
    pub parent_checkpoint_id: Option<String>,
    /// Serializer type tag for the checkpoint payload.
    pub type_tag: String,
    /// Serialized checkpoint payload.
    pub checkpoint: Vec<u8>,
    /// Serializer type tag for metadata.
    pub metadata_type_tag: String,
    /// Serialized metadata payload.
    pub metadata: Vec<u8>,
    /// Creation timestamp string stored with the checkpoint.
    pub created_at: String,
}

/// Compare-and-swap pending consumption inside a batch.
#[derive(Clone, Debug)]
pub struct PendingConsume {
    /// Approval identifier.
    pub approval_id: String,
    /// Nonce from the pending request.
    pub nonce: String,
    /// Argument hash from the pending request.
    pub args_hash: String,
    /// Current time.
    pub now_ms: u64,
    /// Response being consumed.
    pub response: ApprovalResponse,
}

/// Journal state transition inside a batch.
#[derive(Clone, Debug)]
pub struct ExecutionTransition {
    /// Execution identifier.
    pub execution_id: String,
    /// Expected current state.
    pub from: ToolExecutionState,
    /// Replacement record.
    pub record: ToolExecution,
}

/// Writes that must commit or roll back together.
#[derive(Clone, Debug, Default)]
pub struct ExecutionBatch {
    /// New journal records.
    pub insert_executions: Vec<ToolExecution>,
    /// Journal transitions.
    pub transition_executions: Vec<ExecutionTransition>,
    /// Pending interactions to insert or replace.
    pub put_pending: Vec<PendingApproval>,
    /// Pending interactions to consume.
    pub consume_pending: Vec<PendingConsume>,
    /// Grants to insert or replace.
    pub put_grants: Vec<Grant>,
    /// Grants to revoke: `(grant_id, now_ms)`.
    pub revoke_grants: Vec<(String, u64)>,
    /// Audit events to append.
    pub audit_events: Vec<AuditEvent>,
    /// Optional checkpoint row in the same database.
    pub checkpoint: Option<CheckpointWrite>,
}

impl ExecutionBatch {
    /// Creates an empty batch.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when the batch contains no writes.
    pub fn is_empty(&self) -> bool {
        self.insert_executions.is_empty()
            && self.transition_executions.is_empty()
            && self.put_pending.is_empty()
            && self.consume_pending.is_empty()
            && self.put_grants.is_empty()
            && self.revoke_grants.is_empty()
            && self.audit_events.is_empty()
            && self.checkpoint.is_none()
    }
}
