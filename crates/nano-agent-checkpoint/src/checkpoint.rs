//! Checkpoint data structures and deterministic identifier helpers.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use nano_agent_types::{RunnableConfig, Send};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Current checkpoint format version.
pub const CHECKPOINT_VERSION: u32 = 1;

/// Monotonic per-channel version number.
pub type ChannelVersion = u64;

/// Mapping from channel name to its current version.
pub type ChannelVersions = BTreeMap<String, ChannelVersion>;

/// What produced a checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointSource {
    /// Created from graph input.
    Input,
    /// Created inside the super-step loop.
    Loop,
    /// Created by a manual state update.
    Update,
    /// Created as a copy or fork of another checkpoint.
    Fork,
}

impl CheckpointSource {
    /// Returns the lowercase wire representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Loop => "loop",
            Self::Update => "update",
            Self::Fork => "fork",
        }
    }
}

impl fmt::Display for CheckpointSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error returned when parsing an unknown checkpoint source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownCheckpointSource(pub String);

impl FromStr for CheckpointSource {
    type Err = UnknownCheckpointSource;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "input" => Ok(Self::Input),
            "loop" => Ok(Self::Loop),
            "update" => Ok(Self::Update),
            "fork" => Ok(Self::Fork),
            other => Err(UnknownCheckpointSource(other.to_owned())),
        }
    }
}

/// Metadata associated with a stored checkpoint.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckpointMetadata {
    /// Origin of the checkpoint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<CheckpointSource>,
    /// Step number; `-1` for input, `0` for the first loop step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<i64>,
    /// Parent checkpoint ids keyed by checkpoint namespace.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parents: BTreeMap<String, String>,
    /// Identifier of the run that produced the checkpoint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Additional caller-defined metadata fields.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl CheckpointMetadata {
    /// Creates empty metadata.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the checkpoint source.
    pub const fn with_source(mut self, source: CheckpointSource) -> Self {
        self.source = Some(source);
        self
    }

    /// Sets the checkpoint step.
    pub const fn with_step(mut self, step: i64) -> Self {
        self.step = Some(step);
        self
    }

    /// Sets the run identifier.
    pub fn with_run_id(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = Some(run_id.into());
        self
    }

    /// Records a parent checkpoint id for a namespace.
    pub fn with_parent(
        mut self,
        namespace: impl Into<String>,
        checkpoint_id: impl Into<String>,
    ) -> Self {
        self.parents.insert(namespace.into(), checkpoint_id.into());
        self
    }

    /// Adds an arbitrary metadata entry.
    pub fn with_extra(mut self, key: impl Into<String>, value: Value) -> Self {
        self.extra.insert(key.into(), value);
        self
    }
}

/// State snapshot at a super-step boundary.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    /// Checkpoint format version.
    #[serde(default = "default_checkpoint_version")]
    pub v: u32,
    /// Unique, monotonically increasing checkpoint identifier.
    #[serde(default)]
    pub id: String,
    /// ISO 8601 timestamp of checkpoint creation.
    #[serde(default)]
    pub ts: String,
    /// Current channel values.
    #[serde(default)]
    pub channel_values: BTreeMap<String, Value>,
    /// Current channel versions.
    #[serde(default)]
    pub channel_versions: ChannelVersions,
    /// Per-node versions of channels already seen.
    #[serde(default)]
    pub versions_seen: BTreeMap<String, ChannelVersions>,
    /// Dynamic sends queued for later delivery.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_sends: Vec<Send>,
    /// Channels updated in this checkpoint, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_channels: Option<Vec<String>>,
}

const fn default_checkpoint_version() -> u32 {
    CHECKPOINT_VERSION
}

impl Checkpoint {
    /// Creates a checkpoint with a generated id and current timestamp.
    pub fn new(channel_values: BTreeMap<String, Value>, channel_versions: ChannelVersions) -> Self {
        Self {
            v: CHECKPOINT_VERSION,
            id: next_checkpoint_id(),
            ts: now_iso8601(),
            channel_values,
            channel_versions,
            versions_seen: BTreeMap::new(),
            pending_sends: Vec::new(),
            updated_channels: None,
        }
    }

    /// Creates an empty checkpoint with a generated id and timestamp.
    pub fn empty() -> Self {
        Self::new(BTreeMap::new(), BTreeMap::new())
    }

    /// Replaces the checkpoint identifier.
    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }

    /// Replaces the timestamp.
    pub fn with_ts(mut self, ts: impl Into<String>) -> Self {
        self.ts = ts.into();
        self
    }

    /// Replaces the recorded seen versions.
    pub fn with_versions_seen(mut self, versions_seen: BTreeMap<String, ChannelVersions>) -> Self {
        self.versions_seen = versions_seen;
        self
    }

    /// Replaces the queued dynamic sends.
    pub fn with_pending_sends(mut self, pending_sends: Vec<Send>) -> Self {
        self.pending_sends = pending_sends;
        self
    }

    /// Replaces the set of channels updated in this checkpoint.
    pub fn with_updated_channels<I, S>(mut self, channels: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.updated_channels = Some(channels.into_iter().map(Into::into).collect());
        self
    }
}

/// One write produced by a task and stored before the next checkpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingWrite {
    /// Task that produced the write. The `task_id` argument passed to
    /// `put_writes` fills this field when stored.
    #[serde(default)]
    pub task_id: String,
    /// Target channel name.
    pub channel: String,
    /// Written value.
    pub value: Value,
}

impl PendingWrite {
    /// Creates a write record with an unset task id.
    pub fn new(channel: impl Into<String>, value: Value) -> Self {
        Self {
            task_id: String::new(),
            channel: channel.into(),
            value,
        }
    }

    /// Sets the task identifier on the write record.
    pub fn with_task_id(mut self, task_id: impl Into<String>) -> Self {
        self.task_id = task_id.into();
        self
    }
}

/// A checkpoint together with its configuration, metadata, and pending writes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckpointTuple {
    /// Configuration addressing this checkpoint.
    pub config: RunnableConfig,
    /// Stored checkpoint.
    pub checkpoint: Checkpoint,
    /// Stored metadata.
    #[serde(default)]
    pub metadata: CheckpointMetadata,
    /// Configuration of the parent checkpoint, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_config: Option<RunnableConfig>,
    /// Pending writes attached to this checkpoint, in replay order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_writes: Vec<PendingWrite>,
}

/// Options for listing checkpoints.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListOpts {
    /// Metadata fields that must equal the provided values.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub filter: BTreeMap<String, Value>,
    /// Only return checkpoints older than this checkpoint config.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<RunnableConfig>,
    /// Maximum number of checkpoints to return.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

impl ListOpts {
    /// Creates default list options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the metadata filter map.
    pub fn with_filter(mut self, filter: BTreeMap<String, Value>) -> Self {
        self.filter = filter;
        self
    }

    /// Adds one metadata equality filter.
    pub fn filter_entry(mut self, key: impl Into<String>, value: Value) -> Self {
        self.filter.insert(key.into(), value);
        self
    }

    /// Restricts results to checkpoints before the given config.
    pub fn with_before(mut self, before: RunnableConfig) -> Self {
        self.before = Some(before);
        self
    }

    /// Sets the maximum number of checkpoints to return.
    pub const fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// Returns a unique, monotonically increasing checkpoint identifier.
pub fn next_checkpoint_id() -> String {
    static LAST_ID: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64;
    let mut candidate = now;
    loop {
        let last = LAST_ID.load(Ordering::SeqCst);
        if candidate <= last {
            candidate = last.saturating_add(1);
        }
        if LAST_ID
            .compare_exchange(last, candidate, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return format!("{candidate:016x}");
        }
    }
}

/// Returns the current UTC time formatted as an ISO 8601 timestamp.
pub fn now_iso8601() -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = duration.as_secs();
    let micros = duration.subsec_micros();
    let days = (seconds / 86_400) as i64;
    let time_of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = time_of_day / 3_600;
    let minute = (time_of_day % 3_600) / 60;
    let second = time_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{micros:06}Z")
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

/// Returns all channel names present in a version map as a sorted set.
pub fn channel_names(versions: &ChannelVersions) -> BTreeSet<&str> {
    versions.keys().map(String::as_str).collect()
}
