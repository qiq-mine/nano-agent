//! Provider selection and configuration.

use serde::{Deserialize, Serialize};

use crate::credential::CredentialRef;
use crate::error::ProviderError;
use crate::retry::RetryPolicy;

/// Supported provider families.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// OpenAI-compatible `/chat/completions` endpoint.
    OpenAiCompatible,
    /// Anthropic Messages API.
    Anthropic,
    /// Google Gemini generateContent API.
    Gemini,
    /// In-process model or local OpenAI-compatible endpoint.
    Local,
}

impl ProviderKind {
    /// Returns the stable configuration string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai_compatible",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Local => "local",
        }
    }

    /// Returns the provider label recorded on diagnostics and agent definitions.
    ///
    /// This matches the historical OpenAI-compatible label used by
    /// `nano-openai` and existing traces.
    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai-compatible",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Local => "local",
        }
    }

    /// Returns whether this provider requires an explicit credential reference.
    pub const fn requires_credential(self) -> bool {
        matches!(self, Self::Anthropic | Self::Gemini)
    }
}

/// Declarative provider configuration.
///
/// Contains only a [`CredentialRef`] (never plaintext). Call a model
/// constructor with a [`crate::CredentialResolver`] to resolve credentials
/// out-of-band.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Provider family.
    pub provider: ProviderKind,
    /// Model identifier.
    pub model: String,
    /// Optional model pin (revision, digest, or deployment version).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
    /// Optional provider base URL override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Optional credential reference resolved out-of-band.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<CredentialRef>,
    /// Retry policy applied to provider HTTP attempts.
    #[serde(default)]
    pub retry: RetryPolicy,
}

impl ProviderConfig {
    /// Creates a config for `provider` and `model` with default retry policy.
    pub fn new(provider: ProviderKind, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into().trim().to_owned(),
            pin: None,
            base_url: None,
            credential: None,
            retry: RetryPolicy::default(),
        }
    }

    /// Sets the model pin.
    pub fn with_pin(mut self, pin: impl Into<String>) -> Self {
        self.pin = Some(pin.into());
        self
    }

    /// Sets the provider base URL.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Sets the credential reference.
    pub fn with_credential(mut self, credential: CredentialRef) -> Self {
        self.credential = Some(credential);
        self
    }

    /// Sets the retry policy.
    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Validates configuration shape without resolving credentials or making
    /// network requests.
    pub fn validate(&self) -> Result<(), ProviderError> {
        if self.model.trim().is_empty() {
            return Err(ProviderError::InvalidConfig(
                "provider model must not be empty".into(),
            ));
        }
        if let Some(pin) = &self.pin
            && pin.trim().is_empty()
        {
            return Err(ProviderError::InvalidConfig(
                "provider pin must not be empty".into(),
            ));
        }
        if let Some(base_url) = &self.base_url {
            let trimmed = base_url.trim();
            if trimmed.is_empty() {
                return Err(ProviderError::InvalidConfig(
                    "provider base_url must not be empty".into(),
                ));
            }
            let url = reqwest::Url::parse(trimmed).map_err(|error| {
                ProviderError::InvalidConfig(format!("invalid provider base_url: {error}"))
            })?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(ProviderError::InvalidConfig(
                    "provider base_url must use http or https".into(),
                ));
            }
            if url.host_str().is_none() {
                return Err(ProviderError::InvalidConfig(
                    "provider base_url must contain a host".into(),
                ));
            }
            if !url.username().is_empty() || url.password().is_some() {
                return Err(ProviderError::InvalidConfig(
                    "provider base_url must not embed credentials; use credential".into(),
                ));
            }
        }
        if let Some(credential) = &self.credential {
            credential.validate()?;
        }
        self.retry.validate()?;
        Ok(())
    }

    /// Resolves the base URL from config or the provider default.
    ///
    /// `Local` has no default endpoint and requires `base_url`.
    pub fn resolved_base_url(&self) -> Result<String, ProviderError> {
        if let Some(base_url) = &self.base_url {
            return Ok(base_url.trim().trim_end_matches('/').to_owned());
        }
        let default = match self.provider {
            ProviderKind::OpenAiCompatible => "https://api.openai.com/v1",
            ProviderKind::Anthropic => "https://api.anthropic.com",
            ProviderKind::Gemini => "https://generativelanguage.googleapis.com",
            ProviderKind::Local => {
                return Err(ProviderError::InvalidConfig(
                    "local provider requires base_url for an HTTP endpoint".into(),
                ));
            }
        };
        Ok(default.to_owned())
    }
}
