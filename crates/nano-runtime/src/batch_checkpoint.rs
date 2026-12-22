//! Checkpoint saver that routes graph checkpoint writes through the
//! execution store's atomic [`ExecutionBatch`] commit path.

use std::sync::Arc;

use async_trait::async_trait;
use nano_checkpoint::{
    ChannelVersions, Checkpoint, CheckpointMetadata, CheckpointSaver, CheckpointTuple,
    JsonSerializer, ListOpts, PendingWrite, Serializer, next_checkpoint_id, now_iso8601,
};
use nano_types::{GraphError, Result, RunnableConfig};

use crate::commit::{
    CommitOutcome, CommitResolution, ExecutionCommitter, StoreCommitter, resolve_commit,
};
use crate::execution_batch::{CheckpointWrite, ExecutionBatch};
use crate::execution_store::ExecutionStore;

/// [`CheckpointSaver`] that writes checkpoints through
/// [`ExecutionStore::commit_batch`] instead of a separate writer.
///
/// The execution store and `reader` must point at the same database: `put`
/// commits the checkpoint row through the execution store (so it can share a
/// transaction with journal/pending/audit writes), while `get_tuple`, `list`,
/// and `put_writes` read or write through `reader` (typically a
/// `SqliteSaver` opened on the same file).
///
/// The checkpoint header is serialized with its channel values inline
/// (`JsonSerializer`), matching how `SqliteSaver` materializes a row that has
/// no separate channel blobs.
pub struct ExecutionCheckpointSaver {
    store: Arc<dyn ExecutionStore>,
    committer: Arc<dyn ExecutionCommitter>,
    reader: Arc<dyn CheckpointSaver>,
    serializer: JsonSerializer,
}

impl ExecutionCheckpointSaver {
    /// Creates a saver backed by `store` with atomic commit classification.
    pub fn new(store: Arc<dyn ExecutionStore>, reader: Arc<dyn CheckpointSaver>) -> Self {
        let committer = Arc::new(StoreCommitter::new(Arc::clone(&store)));
        Self::with_committer(store, committer, reader)
    }

    /// Creates a saver using a caller-supplied committer (for example a
    /// [`crate::commit::FaultInjectingCommitter`] in recovery tests).
    pub fn with_committer(
        store: Arc<dyn ExecutionStore>,
        committer: Arc<dyn ExecutionCommitter>,
        reader: Arc<dyn CheckpointSaver>,
    ) -> Self {
        Self {
            store,
            committer,
            reader,
            serializer: JsonSerializer::new(),
        }
    }

    /// Returns the identity reported by the wrapped execution store.
    pub fn store_identity(&self) -> Option<String> {
        self.store.backend_identity()
    }

    /// Returns the identity reported by the wrapped checkpoint reader.
    pub fn reader_identity(&self) -> Option<String> {
        self.reader.backend_identity()
    }
}

#[async_trait]
impl CheckpointSaver for ExecutionCheckpointSaver {
    async fn get_tuple(&self, config: &RunnableConfig) -> Result<Option<CheckpointTuple>> {
        self.reader.get_tuple(config).await
    }

    async fn list(&self, config: &RunnableConfig, opts: ListOpts) -> Result<Vec<CheckpointTuple>> {
        self.reader.list(config, opts).await
    }

    async fn put(
        &self,
        config: &RunnableConfig,
        mut checkpoint: Checkpoint,
        metadata: CheckpointMetadata,
        _new_versions: ChannelVersions,
    ) -> Result<RunnableConfig> {
        let Some(thread_id) = config
            .thread_id
            .as_deref()
            .filter(|thread_id| !thread_id.is_empty())
            .map(str::to_owned)
        else {
            return Err(GraphError::InvalidUpdate(
                "thread_id is required to store checkpoints".into(),
            ));
        };
        let checkpoint_ns = config.checkpoint_ns().to_owned();
        if checkpoint.id.is_empty() {
            checkpoint.id = next_checkpoint_id();
        }
        if checkpoint.ts.is_empty() {
            checkpoint.ts = now_iso8601();
        }
        let checkpoint_id = checkpoint.id.clone();
        let parent_checkpoint_id = config
            .checkpoint_id
            .as_deref()
            .filter(|checkpoint_id| !checkpoint_id.is_empty())
            .map(str::to_owned);
        let (type_tag, checkpoint_bytes) = self.serializer.dumps_typed(&checkpoint)?;
        let (metadata_type_tag, metadata_bytes) = self.serializer.dumps_typed(&metadata)?;
        let batch = ExecutionBatch {
            checkpoint: Some(CheckpointWrite {
                thread_id: thread_id.clone(),
                checkpoint_ns: checkpoint_ns.clone(),
                checkpoint_id: checkpoint_id.clone(),
                parent_checkpoint_id,
                type_tag,
                checkpoint: checkpoint_bytes,
                metadata_type_tag,
                metadata: metadata_bytes,
                created_at: now_iso8601(),
            }),
            ..ExecutionBatch::new()
        };
        match self.committer.commit(batch.clone()).await {
            CommitOutcome::Committed => Ok(configured(
                config,
                &thread_id,
                &checkpoint_ns,
                &checkpoint_id,
            )),
            CommitOutcome::RolledBack { reason } => Err(GraphError::Internal(format!(
                "checkpoint commit rolled back: {reason}"
            ))),
            CommitOutcome::Unknown { reason } => {
                match resolve_commit(&*self.store, &batch).await? {
                    CommitResolution::Committed => Ok(configured(
                        config,
                        &thread_id,
                        &checkpoint_ns,
                        &checkpoint_id,
                    )),
                    CommitResolution::RolledBack => Err(GraphError::Internal(format!(
                        "checkpoint commit outcome unknown `{reason}`; read-back shows no durable write"
                    ))),
                    CommitResolution::Partial => Err(GraphError::Internal(format!(
                        "checkpoint commit outcome unknown `{reason}`; read-back shows partial state"
                    ))),
                }
            }
        }
    }

    async fn put_writes(
        &self,
        config: &RunnableConfig,
        writes: &[PendingWrite],
        task_id: &str,
    ) -> Result<()> {
        self.reader.put_writes(config, writes, task_id).await
    }

    fn backend_identity(&self) -> Option<String> {
        self.reader.backend_identity()
    }

    fn atomic_store_identity(&self) -> Option<String> {
        self.store.backend_identity()
    }
}

fn configured(
    base: &RunnableConfig,
    thread_id: &str,
    checkpoint_ns: &str,
    checkpoint_id: &str,
) -> RunnableConfig {
    let mut config = base.clone();
    config.thread_id = Some(thread_id.to_owned());
    config.checkpoint_ns = if checkpoint_ns.is_empty() {
        None
    } else {
        Some(checkpoint_ns.to_owned())
    };
    config.checkpoint_id = Some(checkpoint_id.to_owned());
    config
}
