//! Coordination between graph checkpoints and execution-store writes.
//!
//! Every logical step (journal transition, pending/approval change, audit
//! append, and the related graph checkpoint) is committed as one
//! [`ExecutionBatch`]. [`ExecutionCommitter`] classifies the result of that
//! commit so callers can tell a definitive rollback (safe to retry) from a
//! commit whose acknowledgement was lost (must be reconciled, never retried
//! blindly).
//!
//! [`FaultInjectingCommitter`] simulates the failure windows used by recovery
//! tests: a fault before the commit, an acknowledgement lost after a durable
//! commit, and partially applied writes (journal-only / checkpoint-only).
//! [`resolve_commit`] reads durable state back after an unknown outcome.

use std::sync::Arc;

use async_trait::async_trait;
use nano_types::Result;

use crate::execution_batch::ExecutionBatch;
use crate::execution_store::ExecutionStore;

/// Outcome of one atomic execution commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitOutcome {
    /// All writes in the batch are durable and visible.
    Committed,
    /// No write in the batch is visible; the caller may retry.
    RolledBack {
        /// Diagnostic reason for the rollback.
        reason: String,
    },
    /// The commit may or may not have become durable (for example the
    /// connection dropped after the commit was sent). Callers must reconcile
    /// by read-back and must not automatically replay side effects.
    Unknown {
        /// Diagnostic reason the outcome could not be determined.
        reason: String,
    },
}

impl CommitOutcome {
    /// Returns `true` only for [`Self::Committed`].
    pub const fn is_committed(&self) -> bool {
        matches!(self, Self::Committed)
    }

    /// Returns `true` only for [`Self::Unknown`].
    pub const fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown { .. })
    }
}

/// Commits one [`ExecutionBatch`] and classifies the result.
///
/// Atomic backends (memory, SQLite without connection loss) report
/// [`CommitOutcome::RolledBack`] when the transaction fails, because nothing
/// was made visible. Backends that can lose the commit acknowledgement must
/// report [`CommitOutcome::Unknown`] instead of guessing.
#[async_trait]
pub trait ExecutionCommitter: Send + Sync {
    /// Commits `batch` as one unit and reports what is known afterwards.
    async fn commit(&self, batch: ExecutionBatch) -> CommitOutcome;
}

#[async_trait]
impl<T: ExecutionStore + ?Sized> ExecutionCommitter for T {
    async fn commit(&self, batch: ExecutionBatch) -> CommitOutcome {
        match self.commit_batch(batch).await {
            Ok(()) => CommitOutcome::Committed,
            Err(error) => CommitOutcome::RolledBack {
                reason: error.to_string(),
            },
        }
    }
}

/// Adapts a shared [`ExecutionStore`] handle as an [`ExecutionCommitter`] so
/// decorators (for example [`FaultInjectingCommitter`]) can wrap it.
#[derive(Clone)]
pub struct StoreCommitter {
    store: Arc<dyn ExecutionStore>,
}

impl StoreCommitter {
    /// Creates a committer backed by `store`.
    pub fn new(store: Arc<dyn ExecutionStore>) -> Self {
        Self { store }
    }

    /// Returns the wrapped store.
    pub fn store(&self) -> &Arc<dyn ExecutionStore> {
        &self.store
    }
}

#[async_trait]
impl ExecutionCommitter for StoreCommitter {
    async fn commit(&self, batch: ExecutionBatch) -> CommitOutcome {
        match self.store.commit_batch(batch).await {
            Ok(()) => CommitOutcome::Committed,
            Err(error) => CommitOutcome::RolledBack {
                reason: error.to_string(),
            },
        }
    }
}

/// Fault window simulated by [`FaultInjectingCommitter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultMode {
    /// Delegate to the inner committer unchanged.
    None,
    /// Fail before the inner committer is called (nothing is written).
    BeforeCommit,
    /// Commit durably, then lose the acknowledgement.
    AfterCommit,
    /// Commit only the journal rows, then lose the acknowledgement.
    PartialJournalThenUnknown,
    /// Commit only the checkpoint row, then lose the acknowledgement.
    PartialCheckpointThenUnknown,
}

/// Wrapper that injects commit failure windows for recovery testing.
#[derive(Clone, Debug)]
pub struct FaultInjectingCommitter<C> {
    inner: C,
    mode: FaultMode,
}

impl<C> FaultInjectingCommitter<C> {
    /// Wraps `inner` with the given fault window.
    pub const fn new(inner: C, mode: FaultMode) -> Self {
        Self { inner, mode }
    }

    /// Returns the configured fault mode.
    pub const fn mode(&self) -> FaultMode {
        self.mode
    }

    /// Returns the wrapped committer.
    pub const fn inner(&self) -> &C {
        &self.inner
    }
}

#[async_trait]
impl<C: ExecutionCommitter> ExecutionCommitter for FaultInjectingCommitter<C> {
    async fn commit(&self, batch: ExecutionBatch) -> CommitOutcome {
        match self.mode {
            FaultMode::None => self.inner.commit(batch).await,
            FaultMode::BeforeCommit => CommitOutcome::RolledBack {
                reason: "injected fault before commit".into(),
            },
            FaultMode::AfterCommit => match self.inner.commit(batch).await {
                CommitOutcome::Committed => CommitOutcome::Unknown {
                    reason: "injected fault after durable commit".into(),
                },
                other => other,
            },
            FaultMode::PartialJournalThenUnknown => {
                match self.inner.commit(journal_only(&batch)).await {
                    CommitOutcome::Committed => CommitOutcome::Unknown {
                        reason: "injected partial commit: journal only".into(),
                    },
                    other => other,
                }
            }
            FaultMode::PartialCheckpointThenUnknown => {
                match self.inner.commit(checkpoint_only(&batch)).await {
                    CommitOutcome::Committed => CommitOutcome::Unknown {
                        reason: "injected partial commit: checkpoint only".into(),
                    },
                    other => other,
                }
            }
        }
    }
}

fn journal_only(batch: &ExecutionBatch) -> ExecutionBatch {
    ExecutionBatch {
        insert_executions: batch.insert_executions.clone(),
        transition_executions: batch.transition_executions.clone(),
        ..ExecutionBatch::new()
    }
}

fn checkpoint_only(batch: &ExecutionBatch) -> ExecutionBatch {
    ExecutionBatch {
        checkpoint: batch.checkpoint.clone(),
        ..ExecutionBatch::new()
    }
}

/// Durable state visible after an [`CommitOutcome::Unknown`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitResolution {
    /// Every write in the batch is visible.
    Committed,
    /// No write in the batch is visible.
    RolledBack,
    /// Some writes are visible and others are missing.
    Partial,
}

/// Reads durable state back after an unknown commit outcome.
///
/// The check compares journal records (by expected state) and the checkpoint
/// row against the batch. It cannot distinguish a pre-existing identical row
/// from one written by this batch, so it is a reconciliation aid, not a
/// replacement for idempotent keys. Stores that do not implement checkpoint
/// read-back return an error instead of a misleading resolution.
pub async fn resolve_commit(
    store: &dyn ExecutionStore,
    batch: &ExecutionBatch,
) -> Result<CommitResolution> {
    let mut expected = 0usize;
    let mut visible = 0usize;

    for record in &batch.insert_executions {
        expected += 1;
        if let Some(found) = store.get_execution(&record.execution_id).await?
            && found.state == record.state
        {
            visible += 1;
        }
    }
    for transition in &batch.transition_executions {
        expected += 1;
        if let Some(found) = store.get_execution(&transition.execution_id).await?
            && found.state == transition.record.state
        {
            visible += 1;
        }
    }
    if let Some(checkpoint) = &batch.checkpoint {
        expected += 1;
        if store
            .get_checkpoint(
                &checkpoint.thread_id,
                &checkpoint.checkpoint_ns,
                &checkpoint.checkpoint_id,
            )
            .await?
            .is_some()
        {
            visible += 1;
        }
    }

    Ok(match (expected, visible) {
        (expected, visible) if expected == visible => CommitResolution::Committed,
        (_, 0) => CommitResolution::RolledBack,
        _ => CommitResolution::Partial,
    })
}
