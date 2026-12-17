//! Channel accepting any number of writes and keeping the last one.

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::channel::Channel;
use crate::checkpoint_value::CheckpointValue;
use crate::error::ChannelError;

/// Stores the last value received, assuming concurrent writes are equivalent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnyValue<T> {
    value: Option<T>,
}

impl<T> AnyValue<T> {
    /// Creates an empty channel.
    pub const fn new() -> Self {
        Self { value: None }
    }

    /// Creates a channel pre-populated with a value.
    pub fn with_value(value: T) -> Self {
        Self { value: Some(value) }
    }
}

impl<T> Default for AnyValue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Channel for AnyValue<T>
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
        if let Some(value) = values.last() {
            self.value = Some(value.clone());
            return Ok(true);
        }
        Ok(self.value.take().is_some())
    }

    fn checkpoint(&self) -> Self::Checkpoint {
        CheckpointValue::from_option(self.value.clone())
    }

    fn from_checkpoint(&self, checkpoint: Self::Checkpoint) -> Self {
        Self {
            value: checkpoint.into_option(),
        }
    }
}
