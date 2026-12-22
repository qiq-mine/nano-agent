//! Error types for the OpenAI-compatible HTTP/SSE client.

use nano_types::GraphError;
use serde_json::Value;
use thiserror::Error;

/// Errors returned by [`crate::OpenAiClient`] and [`crate::OpenAiChatModel`].
#[derive(Clone, Debug, Error)]
pub enum OpenAiError {
    /// Invalid client or request configuration.
    #[error("invalid openai config: {0}")]
    InvalidConfig(String),
    /// Outbound URL, DNS result, or redirect violated the SSRF guard policy.
    #[error("forbidden outbound address: {0}")]
    ForbiddenAddress(String),
    /// Upstream server returned a non-2xx HTTP status or an in-stream error object.
    #[error("openai HTTP {status}: {message}")]
    Http {
        /// HTTP status code (or synthetic status for in-stream errors).
        status: u16,
        /// Human-readable error message extracted from the response body.
        message: String,
        /// Parsed JSON error body when available.
        body: Option<Value>,
    },
    /// Transport, timeout, or TLS failure while talking to the upstream server.
    #[error("openai transport error: {0}")]
    Transport(String),
    /// JSON or SSE payload could not be decoded.
    #[error("openai decode error: {0}")]
    Decode(String),
    /// Upstream returned a 2xx response without the expected choice or embedding data.
    #[error("openai empty response: {0}")]
    EmptyResponse(String),
    /// The request or stream was cancelled cooperatively by the caller.
    #[error("openai request cancelled")]
    Cancelled,
}

impl OpenAiError {
    /// Returns `true` when the error represents an authentication or authorization failure.
    pub const fn is_auth_error(&self) -> bool {
        matches!(
            self,
            Self::Http {
                status: 401 | 403,
                ..
            }
        )
    }

    /// Returns `true` when the error is transient and generally safe to retry.
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::Http { status, .. } => matches!(status, 408 | 409 | 429 | 500..=599),
            Self::Transport(_) => true,
            Self::InvalidConfig(_)
            | Self::ForbiddenAddress(_)
            | Self::Decode(_)
            | Self::EmptyResponse(_)
            | Self::Cancelled => false,
        }
    }
}

impl From<OpenAiError> for GraphError {
    fn from(error: OpenAiError) -> Self {
        match error {
            OpenAiError::InvalidConfig(msg) => Self::InvalidPolicy(msg),
            OpenAiError::Decode(msg) => Self::Serialization(msg),
            OpenAiError::Cancelled => Self::NodeCancelled {
                node: "model".into(),
            },
            other => Self::Internal(other.to_string()),
        }
    }
}
