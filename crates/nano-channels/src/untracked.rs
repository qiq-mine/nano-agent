//! Channel that participates in execution but is never checkpointed.

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::channel::Channel;
use crate::checkpoint_value::CheckpointValue;
use crate::error::ChannelError;

/// Stores the last value received but excludes it from checkpoints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Untracked<T> {
    value: Option<T>,
    guard: bool,
}

/// Alias matching the value-oriented naming of the other built-in channels.
pub type UntrackedValue<T> = Untracked<T>;

impl<T> Untracked<T> {
    /// Creates a guarded channel that rejects multiple writes per step.
    pub const fn new() -> Self {
        Self {
            value: None,
            guard: true,
        }
    }

    /// Creates a channel with an explicit multi-write guard setting.
    pub const fn with_guard(guard: bool) -> Self {
        Self { value: None, guard }
    }

    /// Creates an unguarded channel; concurrent writes keep the last value.
    pub const fn unchecked() -> Self {
        Self::with_guard(false)
    }

    /// Returns whether multiple writes in one step are rejected.
    pub const fn is_guarded(&self) -> bool {
        self.guard
    }
}

impl<T> Default for Untracked<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Channel for Untracked<T>
where
    T: Clone + Serialize + DeserializeOwned + Send + Sync,
{
    type Value = T;
    type Update = T;
    type Checkpoint = CheckpointValue<T>;

    fn get(&self) -> Result<&Self::Value, ChannelError> {
        self.value.as_ref().ok_or(ChannelError::EmptyChannel)
    }

    fn is_available(&self) -> bool {
        self.value.is_some()
    }

    fn update(&mut self, values: &[Self::Update]) -> Result<(), ChannelError> {
        self.apply(values).map(|_| ())
    }

    fn apply(&mut self, values: &[Self::Update]) -> Result<bool, ChannelError> {
        if values.is_empty() {
            return Ok(false);
        }
        if self.guard && values.len() != 1 {
            return Err(ChannelError::InvalidUpdate(
                "guarded untracked channel can receive only one value per step".into(),
            ));
        }
        let Some(last) = values.last() else {
            return Ok(false);
        };
        self.value = Some(last.clone());
        Ok(true)
    }

    fn checkpoint(&self) -> Self::Checkpoint {
        CheckpointValue::Empty
    }

    fn from_checkpoint(&self, _checkpoint: Self::Checkpoint) -> Self {
        Self {
            value: None,
            guard: self.guard,
        }
    }
}
