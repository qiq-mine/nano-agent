//! State schema definitions and the [`GraphState`] trait.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use nano_agent_channels::{
    AnyValue, BinaryOpAggregate, EphemeralValue, ErasedChannel, LastValue, Topic, Untracked,
};
use nano_agent_engine::ChannelFactory;
use nano_agent_types::{GraphError, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Collection of state channels backing a typed graph state.
#[derive(Clone)]
pub struct StateSchema {
    channels: Vec<(String, ChannelFactory)>,
    accumulating_topics: BTreeSet<String>,
}

impl StateSchema {
    /// Creates an empty schema.
    pub fn new() -> Self {
        Self {
            channels: Vec::new(),
            accumulating_topics: BTreeSet::new(),
        }
    }

    /// Adds a channel created by a custom factory.
    pub fn channel<F>(mut self, name: impl Into<String>, factory: F) -> Self
    where
        F: Fn() -> ErasedChannel + Send + Sync + 'static,
    {
        self.channels.push((name.into(), Arc::new(factory)));
        self
    }

    /// Adds a last-value channel for `name`.
    pub fn last_value<T>(self, name: impl Into<String>) -> Self
    where
        T: Clone + Serialize + DeserializeOwned + Send + Sync + 'static,
    {
        self.channel(name, || ErasedChannel::new(LastValue::<T>::new()))
    }

    /// Adds a binary reducer channel for `name` starting from `initial`.
    pub fn aggregate<T, F>(self, name: impl Into<String>, reducer: F, initial: T) -> Self
    where
        T: Clone + Serialize + DeserializeOwned + Send + Sync + 'static,
        F: Fn(T, T) -> T + Send + Sync + 'static,
    {
        let reducer = Arc::new(reducer);
        self.channel(name, move || {
            let reducer = Arc::clone(&reducer);
            let initial = initial.clone();
            ErasedChannel::new(BinaryOpAggregate::<T>::with_initial(
                move |a, b| reducer(a, b),
                initial,
            ))
        })
    }

    /// Adds a topic channel that either accumulates or resets each step.
    pub fn topic<T>(mut self, name: impl Into<String>, accumulate: bool) -> Self
    where
        T: Clone + Serialize + DeserializeOwned + Send + Sync + 'static,
    {
        let name = name.into();
        if accumulate {
            self.accumulating_topics.insert(name.clone());
        }
        self.channel(name, move || {
            ErasedChannel::new(Topic::<T>::with_accumulate(accumulate))
        })
    }

    /// Returns channel names whose topic values accumulate across steps.
    pub fn accumulating_topics(&self) -> &BTreeSet<String> {
        &self.accumulating_topics
    }

    /// Adds a guarded ephemeral channel that expires at each step boundary.
    pub fn ephemeral<T>(self, name: impl Into<String>) -> Self
    where
        T: Clone + Serialize + DeserializeOwned + Send + Sync + 'static,
    {
        self.channel(name, || ErasedChannel::new(EphemeralValue::<T>::new()))
    }

    /// Adds an unguarded ephemeral channel keeping the last write per step.
    pub fn ephemeral_unchecked<T>(self, name: impl Into<String>) -> Self
    where
        T: Clone + Serialize + DeserializeOwned + Send + Sync + 'static,
    {
        self.channel(
            name,
            || ErasedChannel::new(EphemeralValue::<T>::unchecked()),
        )
    }

    /// Adds an any-value channel keeping the last write.
    pub fn any_value<T>(self, name: impl Into<String>) -> Self
    where
        T: Clone + Serialize + DeserializeOwned + Send + Sync + 'static,
    {
        self.channel(name, || ErasedChannel::new(AnyValue::<T>::new()))
    }

    /// Adds an untracked channel excluded from checkpoints.
    pub fn untracked<T>(self, name: impl Into<String>) -> Self
    where
        T: Clone + Serialize + DeserializeOwned + Send + Sync + 'static,
    {
        self.channel(name, || ErasedChannel::new(Untracked::<T>::new()))
    }

    /// Returns the configured channel names in insertion order.
    pub fn channel_names(&self) -> impl Iterator<Item = &str> {
        self.channels.iter().map(|(name, _)| name.as_str())
    }

    /// Returns the configured channel definitions.
    pub fn channels(&self) -> &[(String, ChannelFactory)] {
        &self.channels
    }

    pub(crate) fn into_channels(self) -> Vec<(String, ChannelFactory)> {
        self.channels
    }
}

impl Default for StateSchema {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for StateSchema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateSchema")
            .field("channels", &self.channel_names().collect::<Vec<_>>())
            .finish()
    }
}

/// Typed graph state defining the channels used by a [`crate::StateGraph`].
///
/// Implement this trait manually for the first phase (a derive macro may be
/// added later). Conditional edges and typed node closures receive `Self`
/// decoded from the current readable channel values.
pub trait GraphState: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// Returns the channel schema for this state type.
    fn schema() -> StateSchema;

    /// Decodes the typed state from readable channel values.
    fn from_state(values: &BTreeMap<String, Value>) -> Result<Self> {
        let mut object = serde_json::Map::with_capacity(values.len());
        for (name, value) in values {
            object.insert(name.clone(), value.clone());
        }
        serde_json::from_value(Value::Object(object)).map_err(GraphError::from)
    }

    /// Encodes the typed state into channel values.
    fn to_state(&self) -> Result<BTreeMap<String, Value>> {
        match serde_json::to_value(self)? {
            Value::Object(map) => Ok(map.into_iter().collect()),
            _ => Err(GraphError::Serialization(
                "graph state must serialize to a JSON object".into(),
            )),
        }
    }
}
