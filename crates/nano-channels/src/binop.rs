//! Binary reducer channel, including overwrite handling.

use std::fmt;
use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::channel::Channel;
use crate::checkpoint_value::CheckpointValue;
use crate::error::ChannelError;

/// Sentinel key marking an update that bypasses the reducer.
pub const OVERWRITE_KEY: &str = "__overwrite__";

/// Builds the sentinel object form accepted by [`BinaryOpAggregate`].
pub fn overwrite_value<T>(value: T) -> Result<Value, serde_json::Error>
where
    T: Serialize,
{
    let mut map = serde_json::Map::new();
    map.insert(OVERWRITE_KEY.to_owned(), serde_json::to_value(value)?);
    Ok(Value::Object(map))
}

/// Applies a binary reducer to a current value and each new value.
pub struct BinaryOpAggregate<T> {
    reducer: Arc<dyn Fn(T, T) -> T + Send + Sync>,
    initial: Option<T>,
    value: Option<T>,
}

impl<T> Clone for BinaryOpAggregate<T>
where
    T: Clone,
{
    fn clone(&self) -> Self {
        Self {
            reducer: Arc::clone(&self.reducer),
            initial: self.initial.clone(),
            value: self.value.clone(),
        }
    }
}

impl<T> fmt::Debug for BinaryOpAggregate<T>
where
    T: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BinaryOpAggregate")
            .field("reducer", &"<reducer>")
            .field("initial", &self.initial)
            .field("value", &self.value)
            .finish()
    }
}

impl<T: 'static> BinaryOpAggregate<T> {
    /// Creates an empty channel that starts reducing from the first value.
    pub fn new<F>(reducer: F) -> Self
    where
        F: Fn(T, T) -> T + Send + Sync + 'static,
    {
        Self {
            reducer: Arc::new(reducer),
            initial: None,
            value: None,
        }
    }

    /// Creates a channel starting from an initial value that is also restored
    /// when a checkpoint has no stored value.
    pub fn with_initial<F>(reducer: F, initial: T) -> Self
    where
        F: Fn(T, T) -> T + Send + Sync + 'static,
        T: Clone,
    {
        Self {
            reducer: Arc::new(reducer),
            initial: Some(initial.clone()),
            value: Some(initial),
        }
    }
}

fn extract_overwrite<T>(raw: &T) -> Result<Option<T>, ChannelError>
where
    T: Serialize + DeserializeOwned,
{
    let encoded = serde_json::to_value(raw).map_err(ChannelError::from)?;
    let Value::Object(map) = &encoded else {
        return Ok(None);
    };
    let overwritten = if map.len() == 1 {
        map.get(OVERWRITE_KEY).cloned()
    } else if map.get("type").and_then(Value::as_str) == Some(OVERWRITE_KEY) {
        map.get("value").cloned()
    } else {
        None
    };
    match overwritten {
        Some(value) => serde_json::from_value(value)
            .map(Some)
            .map_err(ChannelError::from),
        None => Ok(None),
    }
}

impl<T> Channel for BinaryOpAggregate<T>
where
    T: Clone + Serialize + DeserializeOwned + Send + Sync + 'static,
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
        let mut next = self.value.clone();
        let mut seen_overwrite = false;
        let mut updated = false;
        for raw in values {
            if let Some(overwritten) = extract_overwrite(raw)? {
                if seen_overwrite {
                    return Err(ChannelError::InvalidConcurrentUpdate(
                        "aggregate channel accepts at most one overwrite per super-step".into(),
                    ));
                }
                next = Some(overwritten);
                seen_overwrite = true;
                updated = true;
            } else if seen_overwrite {
                continue;
            } else {
                next = Some(match next {
                    Some(current) => (self.reducer)(current, raw.clone()),
                    None => raw.clone(),
                });
                updated = true;
            }
        }
        self.value = next;
        Ok(updated)
    }

    fn checkpoint(&self) -> Self::Checkpoint {
        CheckpointValue::from_option(self.value.clone())
    }

    fn from_checkpoint(&self, checkpoint: Self::Checkpoint) -> Self {
        let value = match checkpoint {
            CheckpointValue::Empty => self.initial.clone(),
            CheckpointValue::Value(value) => Some(value),
        };
        Self {
            reducer: Arc::clone(&self.reducer),
            initial: self.initial.clone(),
            value,
        }
    }
}
