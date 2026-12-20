//! Topic channel collecting values, with optional accumulation across steps.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::channel::Channel;
use crate::error::ChannelError;

/// A single topic update: either one value or a list that is flattened.
///
/// The `Many` variant is declared first so an untagged JSON array is decoded
/// as multiple entries and flattened, while a scalar becomes one entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TopicUpdate<T> {
    /// Multiple values flattened into the topic.
    Many(Vec<T>),
    /// A single value appended to the topic.
    One(T),
}

impl<T> TopicUpdate<T> {
    /// Wraps one topic entry.
    pub const fn one(value: T) -> Self {
        Self::One(value)
    }

    /// Wraps multiple topic entries.
    pub fn many<I>(values: I) -> Self
    where
        I: IntoIterator<Item = T>,
    {
        Self::Many(values.into_iter().collect())
    }
}

/// Collects multiple values for a single or accumulating topic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Topic<T> {
    values: Vec<T>,
    accumulate: bool,
}

impl<T> Topic<T> {
    /// Creates a topic that resets at each step boundary.
    pub const fn new() -> Self {
        Self {
            values: Vec::new(),
            accumulate: false,
        }
    }

    /// Creates a topic, optionally accumulating values across steps.
    pub const fn with_accumulate(accumulate: bool) -> Self {
        Self {
            values: Vec::new(),
            accumulate,
        }
    }

    /// Returns whether values persist across steps.
    pub const fn is_accumulating(&self) -> bool {
        self.accumulate
    }
}

impl<T> Default for Topic<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Channel for Topic<T>
where
    T: Clone + Serialize + DeserializeOwned + Send + Sync,
{
    type Value = Vec<T>;
    type Update = TopicUpdate<T>;
    type Checkpoint = Vec<T>;

    fn get(&self) -> Result<&Self::Value, ChannelError> {
        if self.values.is_empty() {
            Err(ChannelError::EmptyChannel)
        } else {
            Ok(&self.values)
        }
    }

    fn is_available(&self) -> bool {
        !self.values.is_empty()
    }

    fn update(&mut self, values: &[Self::Update]) -> Result<(), ChannelError> {
        self.apply(values).map(|_| ())
    }

    fn apply(&mut self, values: &[Self::Update]) -> Result<bool, ChannelError> {
        let mut updated = false;
        if !self.accumulate && !self.values.is_empty() {
            self.values.clear();
            updated = true;
        }
        for update in values {
            match update {
                TopicUpdate::One(value) => {
                    self.values.push(value.clone());
                    updated = true;
                }
                TopicUpdate::Many(entries) => {
                    if !entries.is_empty() {
                        self.values.extend(entries.iter().cloned());
                        updated = true;
                    }
                }
            }
        }
        Ok(updated)
    }

    fn checkpoint(&self) -> Self::Checkpoint {
        self.values.clone()
    }

    fn from_checkpoint(&self, checkpoint: Self::Checkpoint) -> Self {
        Self {
            values: checkpoint,
            accumulate: self.accumulate,
        }
    }
}
