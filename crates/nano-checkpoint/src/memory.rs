//! In-memory checkpoint saver backed by typed serialization.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use nano_types::{GraphError, Result, RunnableConfig};
use serde_json::Value;

use crate::checkpoint::{
    ChannelVersions, Checkpoint, CheckpointMetadata, CheckpointTuple, ListOpts, PendingWrite,
    next_checkpoint_id, now_iso8601,
};
use crate::saver::CheckpointSaver;
use crate::serializer::{JsonSerializer, Serializer, TypedBytes};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Scope {
    thread_id: String,
    checkpoint_ns: String,
}

impl Scope {
    fn from_config(config: &RunnableConfig) -> Option<Self> {
        let thread_id = config
            .thread_id
            .as_deref()
            .filter(|thread_id| !thread_id.is_empty())?;
        Some(Self {
            thread_id: thread_id.to_owned(),
            checkpoint_ns: config.checkpoint_ns().to_owned(),
        })
    }
}

type BlobKey = (String, String, String, u64);
type WriteOrder = (String, usize);

struct StoredCheckpoint {
    header: TypedBytes,
    metadata: TypedBytes,
    parent_checkpoint_id: Option<String>,
}

struct StoredWrite {
    channel: String,
    value: TypedBytes,
}

#[derive(Default)]
struct MemoryState {
    checkpoints: BTreeMap<Scope, BTreeMap<String, StoredCheckpoint>>,
    blobs: BTreeMap<BlobKey, Option<TypedBytes>>,
    writes: BTreeMap<Scope, BTreeMap<String, BTreeMap<WriteOrder, StoredWrite>>>,
}

/// In-memory [`CheckpointSaver`] with a pluggable [`Serializer`].
///
/// Checkpoints, per-version channel blobs, and pending writes are kept in
/// process memory. Operations are synchronous inside the async interface and
/// protected by a mutex, so values are fully serialized before the store is
/// mutated.
static MEMORY_SAVER_IDS: AtomicU64 = AtomicU64::new(0);

pub struct MemorySaver<S = JsonSerializer> {
    serializer: S,
    state: Mutex<MemoryState>,
    identity: String,
}

impl MemorySaver<JsonSerializer> {
    /// Creates an empty saver using the default JSON serializer.
    pub fn new() -> Self {
        Self::with_serializer(JsonSerializer::new())
    }
}

impl Default for MemorySaver<JsonSerializer> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S> MemorySaver<S> {
    /// Creates an empty saver with a custom serializer.
    pub fn with_serializer(serializer: S) -> Self {
        let id = MEMORY_SAVER_IDS.fetch_add(1, Ordering::Relaxed);
        Self {
            serializer,
            state: Mutex::new(MemoryState::default()),
            identity: format!("memory:saver:{}:{id}", std::process::id()),
        }
    }

    /// Returns a shared reference to the serializer.
    pub const fn serializer(&self) -> &S {
        &self.serializer
    }

    /// Returns a mutable reference to the serializer, for example to register
    /// custom type tags before storing values.
    pub const fn serializer_mut(&mut self) -> &mut S {
        &mut self.serializer
    }

    fn lock_state(&self) -> Result<MutexGuard<'_, MemoryState>> {
        self.state
            .lock()
            .map_err(|_| GraphError::Internal("checkpoint store mutex poisoned".into()))
    }
}

fn configured(base: &RunnableConfig, scope: &Scope, checkpoint_id: &str) -> RunnableConfig {
    let mut config = base.clone();
    config.thread_id = Some(scope.thread_id.clone());
    config.checkpoint_ns = if scope.checkpoint_ns.is_empty() {
        None
    } else {
        Some(scope.checkpoint_ns.clone())
    };
    config.checkpoint_id = Some(checkpoint_id.to_owned());
    config
}

fn metadata_matches(
    metadata: &CheckpointMetadata,
    filter: &BTreeMap<String, Value>,
) -> Result<bool> {
    if filter.is_empty() {
        return Ok(true);
    }
    let value = serde_json::to_value(metadata)?;
    let Some(object) = value.as_object() else {
        return Ok(false);
    };
    Ok(filter
        .iter()
        .all(|(key, expected)| object.get(key) == Some(expected)))
}

impl<S: Serializer> MemorySaver<S> {
    fn materialize(
        &self,
        base: &RunnableConfig,
        scope: &Scope,
        checkpoint_id: &str,
        stored: &StoredCheckpoint,
        state: &MemoryState,
    ) -> Result<CheckpointTuple> {
        let mut checkpoint: Checkpoint = self.serializer.loads_typed(&stored.header)?;
        let metadata: CheckpointMetadata = self.serializer.loads_typed(&stored.metadata)?;
        checkpoint.id = checkpoint_id.to_owned();

        for (channel, version) in &checkpoint.channel_versions {
            let key = (
                scope.thread_id.clone(),
                scope.checkpoint_ns.clone(),
                channel.clone(),
                *version,
            );
            if let Some(Some(bytes)) = state.blobs.get(&key) {
                let value: Value = self.serializer.loads_typed(bytes)?;
                checkpoint.channel_values.insert(channel.clone(), value);
            }
        }

        let pending_writes = match state
            .writes
            .get(scope)
            .and_then(|by_checkpoint| by_checkpoint.get(checkpoint_id))
        {
            Some(writes) => {
                let mut loaded = Vec::with_capacity(writes.len());
                for ((task_id, _), write) in writes {
                    let value: Value = self.serializer.loads_typed(&write.value)?;
                    loaded.push(PendingWrite {
                        task_id: task_id.clone(),
                        channel: write.channel.clone(),
                        value,
                    });
                }
                loaded
            }
            None => Vec::new(),
        };

        let parent_config = stored.parent_checkpoint_id.as_ref().map(|parent_id| {
            let mut config = RunnableConfig::new()
                .with_thread_id(scope.thread_id.clone())
                .with_checkpoint_id(parent_id.clone());
            if !scope.checkpoint_ns.is_empty() {
                config = config.with_checkpoint_ns(scope.checkpoint_ns.clone());
            }
            config
        });

        Ok(CheckpointTuple {
            config: configured(base, scope, checkpoint_id),
            checkpoint,
            metadata,
            parent_config,
            pending_writes,
        })
    }
}

#[async_trait]
impl<S: Serializer> CheckpointSaver for MemorySaver<S> {
    async fn get_tuple(&self, config: &RunnableConfig) -> Result<Option<CheckpointTuple>> {
        let Some(scope) = Scope::from_config(config) else {
            return Ok(None);
        };
        let state = self.lock_state()?;
        let Some(by_id) = state.checkpoints.get(&scope) else {
            return Ok(None);
        };
        let checkpoint_id = match config
            .checkpoint_id
            .as_deref()
            .filter(|checkpoint_id| !checkpoint_id.is_empty())
        {
            Some(checkpoint_id) => checkpoint_id.to_owned(),
            None => match by_id.last_key_value() {
                Some((checkpoint_id, _)) => checkpoint_id.clone(),
                None => return Ok(None),
            },
        };
        let Some(stored) = by_id.get(&checkpoint_id) else {
            return Ok(None);
        };
        self.materialize(config, &scope, &checkpoint_id, stored, &state)
            .map(Some)
    }

    async fn list(&self, config: &RunnableConfig, opts: ListOpts) -> Result<Vec<CheckpointTuple>> {
        let limit = opts.limit.unwrap_or(usize::MAX);
        if limit == 0 {
            return Ok(Vec::new());
        }
        let thread_filter = config.thread_id.as_deref();
        let ns_filter = match thread_filter {
            Some(_) => Some(config.checkpoint_ns()),
            None => config.checkpoint_ns.as_deref(),
        };
        let id_filter = config.checkpoint_id.as_deref();
        let before_id = opts
            .before
            .as_ref()
            .and_then(|before| before.checkpoint_id.as_deref());

        let state = self.lock_state()?;
        let mut results = Vec::new();
        for (scope, by_id) in &state.checkpoints {
            if let Some(thread_id) = thread_filter
                && scope.thread_id != thread_id
            {
                continue;
            }
            if let Some(namespace) = ns_filter
                && scope.checkpoint_ns != namespace
            {
                continue;
            }
            for (checkpoint_id, stored) in by_id.iter().rev() {
                if let Some(id) = id_filter
                    && checkpoint_id != id
                {
                    continue;
                }
                if let Some(before) = before_id
                    && checkpoint_id.as_str() >= before
                {
                    continue;
                }
                let metadata: CheckpointMetadata = self.serializer.loads_typed(&stored.metadata)?;
                if !metadata_matches(&metadata, &opts.filter)? {
                    continue;
                }
                let tuple = self.materialize(config, scope, checkpoint_id, stored, &state)?;
                results.push(tuple);
                if results.len() >= limit {
                    return Ok(results);
                }
            }
        }
        Ok(results)
    }

    async fn put(
        &self,
        config: &RunnableConfig,
        mut checkpoint: Checkpoint,
        metadata: CheckpointMetadata,
        new_versions: ChannelVersions,
    ) -> Result<RunnableConfig> {
        let Some(scope) = Scope::from_config(config) else {
            return Err(GraphError::InvalidUpdate(
                "thread_id is required to store checkpoints".into(),
            ));
        };
        if checkpoint.id.is_empty() {
            checkpoint.id = next_checkpoint_id();
        }
        if checkpoint.ts.is_empty() {
            checkpoint.ts = now_iso8601();
        }
        let checkpoint_id = checkpoint.id.clone();

        let mut blobs = Vec::with_capacity(new_versions.len());
        for (channel, version) in &new_versions {
            let typed = match checkpoint.channel_values.get(channel) {
                Some(value) => Some(self.serializer.dumps_typed(value)?),
                None => None,
            };
            blobs.push((
                (
                    scope.thread_id.clone(),
                    scope.checkpoint_ns.clone(),
                    channel.clone(),
                    *version,
                ),
                typed,
            ));
        }

        let mut header = checkpoint;
        header.channel_values.clear();
        let header_bytes = self.serializer.dumps_typed(&header)?;
        let metadata_bytes = self.serializer.dumps_typed(&metadata)?;
        let parent_checkpoint_id = config
            .checkpoint_id
            .as_deref()
            .filter(|checkpoint_id| !checkpoint_id.is_empty())
            .map(str::to_owned);
        let stored = StoredCheckpoint {
            header: header_bytes,
            metadata: metadata_bytes,
            parent_checkpoint_id,
        };

        let mut state = self.lock_state()?;
        state
            .checkpoints
            .entry(scope.clone())
            .or_default()
            .insert(checkpoint_id.clone(), stored);
        for (key, blob) in blobs {
            state.blobs.insert(key, blob);
        }
        drop(state);

        Ok(configured(config, &scope, &checkpoint_id))
    }

    async fn put_writes(
        &self,
        config: &RunnableConfig,
        writes: &[PendingWrite],
        task_id: &str,
    ) -> Result<()> {
        let Some(scope) = Scope::from_config(config) else {
            return Err(GraphError::InvalidUpdate(
                "thread_id is required to store pending writes".into(),
            ));
        };
        let Some(checkpoint_id) = config
            .checkpoint_id
            .as_deref()
            .filter(|checkpoint_id| !checkpoint_id.is_empty())
            .map(str::to_owned)
        else {
            return Err(GraphError::InvalidUpdate(
                "checkpoint_id is required to store pending writes".into(),
            ));
        };

        let mut typed_writes = Vec::with_capacity(writes.len());
        for (idx, write) in writes.iter().enumerate() {
            typed_writes.push((
                idx,
                write.channel.clone(),
                self.serializer.dumps_typed(&write.value)?,
            ));
        }

        let mut state = self.lock_state()?;
        let by_order = state
            .writes
            .entry(scope)
            .or_default()
            .entry(checkpoint_id)
            .or_default();
        for (idx, channel, value) in typed_writes {
            by_order
                .entry((task_id.to_owned(), idx))
                .or_insert(StoredWrite { channel, value });
        }
        Ok(())
    }

    fn backend_identity(&self) -> Option<String> {
        Some(self.identity.clone())
    }
}
