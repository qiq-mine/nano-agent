//! Channel storing at most one write per super-step.

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::channel::Channel;
use crate::checkpoint_value::CheckpointValue;
use crate::error::ChannelError;

/// Stores the last value received and accepts at most one write per step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastValue<T> {
    value: Option<T>,
}

impl<T> LastValue<T> {
    /// Creates an empty channel.
    pub const fn new() -> Self {
        Self { value: None }
    }

    /// Creates a channel pre-populated with a value.
    pub fn with_value(value: T) -> Self {
        Self { value: Some(value) }
    }
}

impl<T> Default for LastValue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Channel for LastValue<T>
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
        match values {
            [] => Ok(false),
            [value] => {
                self.value = Some(value.clone());
                Ok(true)
            }
            _ => Err(ChannelError::InvalidConcurrentUpdate(
                "last-value channel accepts at most one write per super-step".into(),
            )),
        }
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
