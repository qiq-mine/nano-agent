//! Errors returned by channel operations.

use nano_agent_types::{ErrorCode, GraphError};
use thiserror::Error;

/// Errors produced while reading, updating, or restoring a channel.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ChannelError {
    /// The channel has no value yet.
    #[error("channel is empty")]
    EmptyChannel,
    /// An update is invalid for the target channel.
    #[error("invalid update: {0}")]
    InvalidUpdate(String),
    /// Concurrent writes violated the channel's merge rules.
    #[error("invalid concurrent update: {0}")]
    InvalidConcurrentUpdate(String),
    /// A channel value or checkpoint failed to serialize or deserialize.
    #[error("serialization error: {0}")]
    Serialization(String),
}

impl ChannelError {
    /// Maps this error to its stable error code.
    pub fn error_code(&self) -> ErrorCode {
        match self {
            Self::EmptyChannel => ErrorCode::EmptyChannel,
            Self::InvalidUpdate(_) => ErrorCode::InvalidUpdate,
            Self::InvalidConcurrentUpdate(_) => ErrorCode::InvalidConcurrentGraphUpdate,
            Self::Serialization(_) => ErrorCode::Serialization,
        }
    }

    /// Converts this error into an engine error, attaching a channel name to
    /// empty-channel errors.
    pub fn into_graph_error(self, channel: impl Into<String>) -> GraphError {
        match self {
            Self::EmptyChannel => GraphError::EmptyChannel {
                channel: channel.into(),
            },
            Self::InvalidUpdate(message) => GraphError::InvalidUpdate(message),
            Self::InvalidConcurrentUpdate(message) => GraphError::InvalidConcurrentUpdate(message),
            Self::Serialization(message) => GraphError::Serialization(message),
        }
    }
}

impl From<ChannelError> for GraphError {
    fn from(error: ChannelError) -> Self {
        match error {
            ChannelError::EmptyChannel => GraphError::EmptyChannel {
                channel: String::new(),
            },
            ChannelError::InvalidUpdate(message) => GraphError::InvalidUpdate(message),
            ChannelError::InvalidConcurrentUpdate(message) => {
                GraphError::InvalidConcurrentUpdate(message)
            }
            ChannelError::Serialization(message) => GraphError::Serialization(message),
        }
    }
}

impl From<serde_json::Error> for ChannelError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error.to_string())
    }
}
