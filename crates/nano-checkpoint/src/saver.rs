//! Asynchronous checkpoint saver protocol.

use async_trait::async_trait;
use nano_types::{Result, RunnableConfig};

use crate::checkpoint::{
    ChannelVersions, Checkpoint, CheckpointMetadata, CheckpointTuple, ListOpts, PendingWrite,
};

/// Persistent storage contract for checkpoints and pending task writes.
#[async_trait]
pub trait CheckpointSaver: Send + Sync {
    /// Fetches the checkpoint addressed by `config`, or the latest checkpoint
    /// of the thread/namespace when `checkpoint_id` is omitted.
    async fn get_tuple(&self, config: &RunnableConfig) -> Result<Option<CheckpointTuple>>;

    /// Lists checkpoints matching the config and options in deterministic
    /// newest-first order.
    async fn list(&self, config: &RunnableConfig, opts: ListOpts) -> Result<Vec<CheckpointTuple>>;

    /// Stores a checkpoint together with metadata and newly versioned channel
    /// blobs, returning the configuration addressing the stored checkpoint.
    async fn put(
        &self,
        config: &RunnableConfig,
        checkpoint: Checkpoint,
        metadata: CheckpointMetadata,
        new_versions: ChannelVersions,
    ) -> Result<RunnableConfig>;

    /// Stores intermediate writes associated with a task.
    async fn put_writes(
        &self,
        config: &RunnableConfig,
        writes: &[PendingWrite],
        task_id: &str,
    ) -> Result<()>;

    /// Returns a stable identity for the physical checkpoint storage when the
    /// saver can provide one. Builders compare it with
    /// [`Self::atomic_store_identity`] and the execution store identity to
    /// reject mismatched deployments.
    fn backend_identity(&self) -> Option<String> {
        None
    }

    /// Returns the identity of the execution store that commits this saver's
    /// checkpoint rows when the saver is an atomic execution-store saver.
    ///
    /// Plain checkpoint savers return `None`; builders reject them because
    /// checkpoint writes would not share a transaction with journal and audit
    /// writes.
    fn atomic_store_identity(&self) -> Option<String> {
        None
    }
}
