//! Presence-aware checkpoint wrapper for single-value channels.

use serde::{Deserialize, Serialize};

/// Serialized channel state that distinguishes an absent value from a present
/// value, including a present JSON `null`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub enum CheckpointValue<T> {
    /// The channel has never been written (or was explicitly cleared).
    #[default]
    Empty,
    /// The channel holds the wrapped value.
    Value(T),
}

impl<T> CheckpointValue<T> {
    /// Builds a checkpoint value from an optional in-memory value.
    pub fn from_option(value: Option<T>) -> Self {
        match value {
            Some(value) => Self::Value(value),
            None => Self::Empty,
        }
    }

    /// Converts the checkpoint back into an optional value.
    pub fn into_option(self) -> Option<T> {
        match self {
            Self::Empty => None,
            Self::Value(value) => Some(value),
        }
    }

    /// Borrows the contained value, if present.
    pub fn as_ref(&self) -> Option<&T> {
        match self {
            Self::Empty => None,
            Self::Value(value) => Some(value),
        }
    }

    /// Returns `true` when no value is stored.
    pub const fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }
}

impl<T> From<Option<T>> for CheckpointValue<T> {
    fn from(value: Option<T>) -> Self {
        Self::from_option(value)
    }
}

impl<T> From<CheckpointValue<T>> for Option<T> {
    fn from(value: CheckpointValue<T>) -> Self {
        value.into_option()
    }
}
