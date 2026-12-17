//! Functional entrypoint API with checkpointed task boundaries.
//!
//! An [`Entrypoint`] runs an async function that awaits named [`EntryContext::task`] calls.
//! Each completed task is persisted to the attached checkpointer, so invoking
//! the same thread again resumes from the last completed task boundary.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use nano_agent_checkpoint::{Checkpoint, CheckpointMetadata, CheckpointSaver, CheckpointSource};
use nano_agent_types::{GraphError, Result, RunnableConfig};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const ENTRYPOINT_CHANNEL: &str = "__entrypoint__";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct EntryState {
    #[serde(default)]
    tasks: BTreeMap<String, Value>,
    #[serde(default)]
    result: Option<Value>,
}

struct EntryInner {
    state: EntryState,
    next_index: usize,
    channel_version: u64,
    checkpoint_id: Option<String>,
}

/// Builder that runs an async entrypoint with checkpointed task boundaries.
#[derive(Clone, Default)]
pub struct Entrypoint {
    checkpointer: Option<Arc<dyn CheckpointSaver>>,
}

impl Entrypoint {
    /// Creates an entrypoint without a checkpointer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches the checkpointer used to persist task results.
    pub fn with_checkpointer(mut self, checkpointer: Arc<dyn CheckpointSaver>) -> Self {
        self.checkpointer = Some(checkpointer);
        self
    }

    /// Runs `entry`, reusing completed task results stored for the configured
    /// thread.
    ///
    /// A thread with a stored final result returns that result without running
    /// `entry` again. Use a fresh `thread_id` to start a new run.
    pub async fn invoke<F, Fut>(&self, config: &RunnableConfig, entry: F) -> Result<Value>
    where
        F: FnOnce(EntryContext) -> Fut,
        Fut: Future<Output = Result<Value>>,
    {
        let context = EntryContext::load(self.checkpointer.clone(), config).await?;
        if let Some(result) = context.result()? {
            return Ok(result);
        }
        let result = entry(context.clone()).await?;
        context.finish(&result).await?;
        Ok(result)
    }
}

/// Execution context passed to an entrypoint function.
#[derive(Clone)]
pub struct EntryContext {
    checkpointer: Option<Arc<dyn CheckpointSaver>>,
    config: RunnableConfig,
    inner: Arc<Mutex<EntryInner>>,
}

impl EntryContext {
    async fn load(
        checkpointer: Option<Arc<dyn CheckpointSaver>>,
        config: &RunnableConfig,
    ) -> Result<Self> {
        let mut state = EntryState::default();
        let mut channel_version = 0;
        let mut checkpoint_id = None;
        if let Some(saver) = &checkpointer {
            if config
                .thread_id
                .as_deref()
                .is_none_or(|thread_id| thread_id.is_empty())
            {
                return Err(GraphError::InvalidUpdate(
                    "entrypoint checkpointer requires a thread_id".into(),
                ));
            }
            if let Some(tuple) = saver.get_tuple(config).await? {
                if let Some(value) = tuple.checkpoint.channel_values.get(ENTRYPOINT_CHANNEL) {
                    state = serde_json::from_value(value.clone())?;
                }
                channel_version = tuple
                    .checkpoint
                    .channel_versions
                    .get(ENTRYPOINT_CHANNEL)
                    .copied()
                    .unwrap_or(0);
                checkpoint_id = tuple.config.checkpoint_id.clone().or_else(|| {
                    (!tuple.checkpoint.id.is_empty()).then(|| tuple.checkpoint.id.clone())
                });
            }
        }
        Ok(Self {
            checkpointer,
            config: config.clone(),
            inner: Arc::new(Mutex::new(EntryInner {
                state,
                next_index: 0,
                channel_version,
                checkpoint_id,
            })),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, EntryInner>> {
        self.inner
            .lock()
            .map_err(|_| GraphError::Internal("entrypoint state mutex poisoned".into()))
    }

    fn result(&self) -> Result<Option<Value>> {
        Ok(self.lock()?.state.result.clone())
    }

    /// Runs one named task, reusing its stored result when already completed.
    ///
    /// Task keys are derived from the sequential call index and `name`, so
    /// resumed runs must call tasks in the same order with the same names.
    pub async fn task<F, Fut>(&self, name: impl Into<String>, func: F) -> Result<Value>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Value>>,
    {
        let name = name.into();
        let (key, cached) = {
            let mut inner = self.lock()?;
            let index = inner.next_index;
            inner.next_index += 1;
            let key = format!("{index}:{name}");
            let cached = inner.state.tasks.get(&key).cloned();
            (key, cached)
        };
        if let Some(value) = cached {
            return Ok(value);
        }
        let value = func().await?;
        {
            let mut inner = self.lock()?;
            inner.state.tasks.insert(key, value.clone());
        }
        self.persist().await?;
        Ok(value)
    }

    async fn finish(&self, result: &Value) -> Result<()> {
        {
            let mut inner = self.lock()?;
            inner.state.result = Some(result.clone());
        }
        self.persist().await
    }

    async fn persist(&self) -> Result<()> {
        let Some(saver) = &self.checkpointer else {
            return Ok(());
        };
        let (state_value, version, parent_id, step) = {
            let inner = self.lock()?;
            (
                serde_json::to_value(&inner.state)?,
                inner.channel_version + 1,
                inner.checkpoint_id.clone(),
                inner.next_index,
            )
        };
        let mut checkpoint = Checkpoint::new(
            BTreeMap::from([(ENTRYPOINT_CHANNEL.to_owned(), state_value)]),
            BTreeMap::from([(ENTRYPOINT_CHANNEL.to_owned(), version)]),
        );
        checkpoint.updated_channels = Some(vec![ENTRYPOINT_CHANNEL.to_owned()]);
        let metadata = CheckpointMetadata::new()
            .with_source(CheckpointSource::Loop)
            .with_step(i64::try_from(step).unwrap_or(i64::MAX));
        let mut put_config = self.config.clone();
        put_config.checkpoint_id = parent_id;
        let stored = saver
            .put(
                &put_config,
                checkpoint,
                metadata,
                BTreeMap::from([(ENTRYPOINT_CHANNEL.to_owned(), version)]),
            )
            .await?;
        let mut inner = self.lock()?;
        inner.channel_version = version;
        inner.checkpoint_id = stored.checkpoint_id;
        Ok(())
    }
}
