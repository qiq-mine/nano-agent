//! Asynchronous checkpoint saver protocol.

use async_trait::async_trait;
use nano_agent_types::{Result, RunnableConfig};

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
}
