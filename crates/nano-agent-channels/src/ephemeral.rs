//! Channel holding a value for a single super-step.

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::channel::Channel;
use crate::checkpoint_value::CheckpointValue;
use crate::error::ChannelError;

/// Stores a value until the next step boundary without writes clears it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EphemeralValue<T> {
    value: Option<T>,
    guard: bool,
}

impl<T> EphemeralValue<T> {
    /// Creates a guarded channel that accepts at most one write per step.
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

impl<T> Default for EphemeralValue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Channel for EphemeralValue<T>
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
            return Ok(self.value.take().is_some());
        }
        if self.guard && values.len() != 1 {
            return Err(ChannelError::InvalidUpdate(
                "guarded ephemeral channel can receive only one value per step".into(),
            ));
        }
        let Some(last) = values.last() else {
            return Ok(false);
        };
        self.value = Some(last.clone());
        Ok(true)
    }

    fn checkpoint(&self) -> Self::Checkpoint {
        CheckpointValue::from_option(self.value.clone())
    }

    fn from_checkpoint(&self, checkpoint: Self::Checkpoint) -> Self {
        Self {
            value: checkpoint.into_option(),
            guard: self.guard,
        }
    }
}
