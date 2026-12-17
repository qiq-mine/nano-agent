//! Channel trait and the type-erased adapter used by the engine.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::ChannelError;

/// Storage and merge rule for one state field.
///
/// Updates for a single channel are applied through a mutable reference in
/// one place at a time. The engine collects concurrent node writes for a
/// super-step and passes them to [`Channel::apply`] in a deterministic order;
/// channels do not perform internal locking.
///
/// `from_checkpoint` takes `&self` so channel configuration (reducers,
/// guards, barrier names, accumulation flags) survives restoration.
pub trait Channel: Send + Sync {
    /// Value exposed to readers.
    type Value;
    /// Single update accepted from a writer.
    type Update;
    /// Serializable representation stored in checkpoints.
    type Checkpoint: Serialize + DeserializeOwned;

    /// Returns the current value, or an error when the channel is empty.
    fn get(&self) -> Result<&Self::Value, ChannelError>;
    /// Returns `true` when a value can be read.
    fn is_available(&self) -> bool;
    /// Applies a batch of updates for one super-step.
    ///
    /// An empty slice signals a step boundary in which no writer targeted
    /// this channel; channels that expire per step clear their value here.
    fn update(&mut self, values: &[Self::Update]) -> Result<(), ChannelError>;
    /// Applies updates and reports whether the channel changed.
    ///
    /// Built-in channels override this with their exact change signal. The
    /// default implementation approximates it from non-empty input and
    /// availability changes.
    fn apply(&mut self, values: &[Self::Update]) -> Result<bool, ChannelError> {
        let was_available = self.is_available();
        self.update(values)?;
        Ok(!values.is_empty() || was_available != self.is_available())
    }
    /// Captures the channel state for persistence.
    fn checkpoint(&self) -> Self::Checkpoint;
    /// Creates a channel with the same configuration restored from a checkpoint.
    #[allow(clippy::wrong_self_convention)] // must retain reducer/guard configuration
    fn from_checkpoint(&self, checkpoint: Self::Checkpoint) -> Self;
    /// Notifies the channel that a subscribed task consumed its value.
    fn consume(&mut self) -> bool {
        false
    }
    /// Notifies the channel that the run is finishing.
    fn finish(&mut self) -> bool {
        false
    }
}

trait ChannelDriver: Send + Sync {
    fn is_available(&self) -> bool;
    fn get_json(&self) -> Result<Value, ChannelError>;
    fn apply_json(&mut self, values: &[Value]) -> Result<bool, ChannelError>;
    fn checkpoint_json(&self) -> Result<Value, ChannelError>;
    fn restore_json(&self, checkpoint: Value) -> Result<Box<dyn ChannelDriver>, ChannelError>;
    fn consume(&mut self) -> bool;
    fn finish(&mut self) -> bool;
}

struct TypedDriver<C> {
    channel: C,
}

impl<C> ChannelDriver for TypedDriver<C>
where
    C: Channel + 'static,
    C::Value: Serialize + DeserializeOwned,
    C::Update: DeserializeOwned,
{
    fn is_available(&self) -> bool {
        self.channel.is_available()
    }

    fn get_json(&self) -> Result<Value, ChannelError> {
        let value = self.channel.get()?;
        serde_json::to_value(value).map_err(ChannelError::from)
    }

    fn apply_json(&mut self, values: &[Value]) -> Result<bool, ChannelError> {
        let updates = values
            .iter()
            .cloned()
            .map(serde_json::from_value)
            .collect::<Result<Vec<C::Update>, _>>()
            .map_err(ChannelError::from)?;
        self.channel.apply(&updates)
    }

    fn checkpoint_json(&self) -> Result<Value, ChannelError> {
        serde_json::to_value(self.channel.checkpoint()).map_err(ChannelError::from)
    }

    fn restore_json(&self, checkpoint: Value) -> Result<Box<dyn ChannelDriver>, ChannelError> {
        let checkpoint: C::Checkpoint =
            serde_json::from_value(checkpoint).map_err(ChannelError::from)?;
        let restored = self.channel.from_checkpoint(checkpoint);
        Ok(Box::new(TypedDriver { channel: restored }))
    }

    fn consume(&mut self) -> bool {
        self.channel.consume()
    }

    fn finish(&mut self) -> bool {
        self.channel.finish()
    }
}

/// Object-safe, JSON-based handle to any [`Channel`].
///
/// The engine stores heterogeneous channels in maps without introducing a
/// generic parameter per field. Values, updates, and checkpoints cross the
/// boundary as JSON values while the typed channel keeps its native types.
pub struct ErasedChannel {
    inner: Box<dyn ChannelDriver>,
}

impl std::fmt::Debug for ErasedChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ErasedChannel")
            .field("available", &self.is_available())
            .finish()
    }
}

impl ErasedChannel {
    /// Wraps a typed channel for storage in a heterogeneous channel table.
    pub fn new<C>(channel: C) -> Self
    where
        C: Channel + 'static,
        C::Value: Serialize + DeserializeOwned,
        C::Update: DeserializeOwned,
    {
        Self {
            inner: Box::new(TypedDriver { channel }),
        }
    }

    /// Returns `true` when the channel currently has a readable value.
    pub fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    /// Reads the current value as JSON.
    pub fn get(&self) -> Result<Value, ChannelError> {
        self.inner.get_json()
    }

    /// Applies JSON-encoded updates and reports whether the channel changed.
    pub fn update(&mut self, values: &[Value]) -> Result<bool, ChannelError> {
        self.inner.apply_json(values)
    }

    /// Captures the checkpoint as JSON.
    pub fn checkpoint(&self) -> Result<Value, ChannelError> {
        self.inner.checkpoint_json()
    }

    /// Restores a channel of the same configuration from a JSON checkpoint.
    pub fn restore(&self, checkpoint: Value) -> Result<Self, ChannelError> {
        self.inner
            .restore_json(checkpoint)
            .map(|inner| Self { inner })
    }

    /// Notifies the channel that a subscribed task consumed its value.
    pub fn consume(&mut self) -> bool {
        self.inner.consume()
    }

    /// Notifies the channel that the run is finishing.
    pub fn finish(&mut self) -> bool {
        self.inner.finish()
    }
}
