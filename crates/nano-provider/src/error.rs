//! Error type for provider configuration, credentials, and HTTP attempts.

use nano_prebuilt::ProviderDiagnostics;
use nano_types::{GraphError, NodeId};
use thiserror::Error;

use crate::credential::CredentialSource;

/// Errors returned by credential resolvers and provider models.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ProviderError {
    /// Invalid provider configuration or request parameters.
    #[error("invalid provider config: {0}")]
    InvalidConfig(String),
    /// A referenced credential was missing, empty, or could not be resolved.
    #[error("missing provider credential: {0}")]
    MissingCredential(String),
    /// A resolver implementation received a credential source it does not serve.
    #[error("credential resolver `{resolver}` does not support `{credential_source}` credentials")]
    UnsupportedCredentialSource {
        /// Resolver name.
        resolver: &'static str,
        /// Unsupported credential source.
        credential_source: CredentialSource,
    },
    /// A keychain backend was not configured or the configured command failed.
    #[error("keychain credential unavailable: {0}")]
    KeychainUnavailable(String),
    /// A secret-manager backend failed to resolve a credential.
    #[error("secret manager error: {0}")]
    SecretManager(String),
    /// A credential file could not be read.
    #[error("credential file unavailable: {0}")]
    FileUnavailable(String),
    /// The provider request or retry delay was cancelled cooperatively.
    #[error("provider request cancelled")]
    Cancelled,
    /// Upstream provider returned a non-success HTTP status.
    #[error("provider `{provider}` HTTP {status}: {message}")]
    Http {
        /// Provider label.
        provider: String,
        /// HTTP status code.
        status: u16,
        /// Redacted error message.
        message: String,
        /// Whether retrying this failure is allowed.
        retryable: bool,
    },
    /// Transport, timeout, or connection failure while calling a provider.
    #[error("provider `{provider}` transport error: {message}")]
    Transport {
        /// Provider label.
        provider: String,
        /// Redacted error message.
        message: String,
        /// Whether retrying this failure is allowed.
        retryable: bool,
    },
    /// Provider response could not be decoded.
    #[error("provider response decode error: {0}")]
    Decode(String),
    /// Provider returned a success status without usable output.
    #[error("provider returned an empty response: {0}")]
    EmptyResponse(String),
    /// All configured attempts failed; carries per-attempt diagnostics.
    #[error("{cause}")]
    RetriesExhausted {
        /// Diagnostics for each failed attempt.
        attempts: Vec<ProviderDiagnostics>,
        /// Final underlying error.
        cause: Box<ProviderError>,
    },
}

impl ProviderError {
    /// Returns whether the failure is retryable under provider retry semantics.
    ///
    /// Only HTTP 429, HTTP 5xx, and transport/timeout/connection failures are
    /// retryable. Other 4xx responses and decode/config errors are never retried.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Http { retryable, .. } | Self::Transport { retryable, .. } => *retryable,
            Self::RetriesExhausted { cause, .. } => cause.is_retryable(),
            Self::Cancelled
            | Self::InvalidConfig(_)
            | Self::MissingCredential(_)
            | Self::UnsupportedCredentialSource { .. }
            | Self::KeychainUnavailable(_)
            | Self::SecretManager(_)
            | Self::FileUnavailable(_)
            | Self::Decode(_)
            | Self::EmptyResponse(_) => false,
        }
    }

    /// Returns the HTTP status code associated with this failure, if any.
    pub fn status_code(&self) -> Option<u16> {
        match self {
            Self::Http { status, .. } => Some(*status),
            Self::RetriesExhausted { cause, .. } => cause.status_code(),
            _ => None,
        }
    }

    /// Returns a stable diagnostic error code for this failure.
    pub fn error_code(&self) -> String {
        match self {
            Self::Cancelled => "cancelled".into(),
            Self::InvalidConfig(_) => "invalid_config".into(),
            Self::MissingCredential(_) => "missing_credential".into(),
            Self::UnsupportedCredentialSource { .. } => "unsupported_credential_source".into(),
            Self::KeychainUnavailable(_) => "keychain_unavailable".into(),
            Self::SecretManager(_) => "secret_manager_error".into(),
            Self::FileUnavailable(_) => "credential_file_unavailable".into(),
            Self::Http { status, .. } => format!("http_{status}"),
            Self::Transport { .. } => "transport".into(),
            Self::Decode(_) => "decode".into(),
            Self::EmptyResponse(_) => "empty_response".into(),
            Self::RetriesExhausted { cause, .. } => cause.error_code(),
        }
    }

    /// Returns per-attempt diagnostics collected before a final failure.
    pub fn diagnostics(&self) -> &[ProviderDiagnostics] {
        match self {
            Self::RetriesExhausted { attempts, .. } => attempts,
            _ => &[],
        }
    }

    /// Returns the final underlying error, stripping the retry wrapper.
    pub fn cause(&self) -> &Self {
        match self {
            Self::RetriesExhausted { cause, .. } => cause.cause(),
            other => other,
        }
    }

    pub(crate) fn into_graph_with_node(self, node: Option<&NodeId>) -> GraphError {
        match self {
            Self::Cancelled => GraphError::NodeCancelled {
                node: node
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "model".to_owned()),
            },
            Self::RetriesExhausted { ref cause, .. }
                if matches!(cause.as_ref(), Self::Cancelled) =>
            {
                GraphError::NodeCancelled {
                    node: node
                        .map(ToString::to_string)
                        .unwrap_or_else(|| "model".to_owned()),
                }
            }
            other => other.into(),
        }
    }

    pub(crate) fn with_diagnostics(self, attempts: Vec<ProviderDiagnostics>) -> Self {
        if attempts.len() > 1 {
            Self::RetriesExhausted {
                attempts,
                cause: Box::new(self),
            }
        } else {
            self
        }
    }
}

impl From<ProviderError> for GraphError {
    fn from(error: ProviderError) -> Self {
        match error {
            ProviderError::InvalidConfig(message) => Self::InvalidPolicy(message),
            ProviderError::Decode(message) => Self::Serialization(message),
            ProviderError::EmptyResponse(message) => Self::InvalidChatHistory(message),
            ProviderError::Cancelled => Self::NodeCancelled {
                node: "model".into(),
            },
            other => Self::Internal(other.to_string()),
        }
    }
}
