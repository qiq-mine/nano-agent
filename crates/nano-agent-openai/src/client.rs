//! Shared OpenAI-compatible HTTP client handle.

use std::fmt;

use reqwest::Client;

use crate::config::OpenAiConfig;
use crate::error::OpenAiError;
use crate::http::build_http_client;

/// Reusable HTTP/SSE client for OpenAI-compatible `/chat/completions`,
/// `/embeddings`, and `/models` endpoints.
#[derive(Clone)]
pub struct OpenAiClient {
    config: OpenAiConfig,
    http: Client,
}

impl fmt::Debug for OpenAiClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiClient")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl OpenAiClient {
    /// Validates `config` and constructs a guarded HTTP client.
    pub fn new(config: OpenAiConfig) -> Result<Self, OpenAiError> {
        let http = build_http_client(&config)?;
        Ok(Self { config, http })
    }

    /// Returns the configuration backing this client.
    pub const fn config(&self) -> &OpenAiConfig {
        &self.config
    }

    pub(crate) const fn http(&self) -> &Client {
        &self.http
    }
}
