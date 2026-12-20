//! Configuration and endpoint URL resolution for OpenAI-compatible providers.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde_json::{Map, Value};

/// Default TCP/TLS connect timeout (aligned with OpenAI/Anthropic SDK defaults).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Default per-chunk idle read timeout for chat/streaming requests.
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(600);
/// Default request timeout for `/models` listing and connectivity probes.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// Default per-batch request timeout for `/embeddings`.
pub const DEFAULT_EMBEDDINGS_TIMEOUT: Duration = Duration::from_secs(30);

/// Outbound HTTP proxy policy.
///
/// The default is [`ProxyConfig::None`] so that environment variables such as
/// `HTTP_PROXY` cannot silently delegate DNS resolution to a proxy and bypass
/// the SSRF guard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ProxyConfig {
    /// Disable all proxies (default, enforces direct guarded DNS resolution).
    #[default]
    None,
    /// Honor standard `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` environment variables.
    ///
    /// Note: target DNS resolution is performed by the proxy in this mode.
    Env,
    /// Route requests through an explicit proxy URL.
    ///
    /// Note: target DNS resolution is performed by the proxy in this mode.
    Url(String),
}

/// Configuration for [`crate::OpenAiClient`] and [`crate::OpenAiChatModel`].
#[derive(Clone)]
pub struct OpenAiConfig {
    /// Base URL of the OpenAI-compatible endpoint (for example `https://api.openai.com/v1`).
    pub base_url: String,
    /// Optional Bearer API key. Redacted in [`fmt::Debug`] output.
    pub api_key: Option<String>,
    /// Default model identifier (required when constructing [`crate::OpenAiChatModel`]).
    pub model: Option<String>,
    /// TCP/TLS connect timeout.
    pub connect_timeout: Duration,
    /// Per-chunk idle read timeout applied to chat and SSE streaming requests.
    pub read_timeout: Duration,
    /// Per-request timeout applied to `/models` and `probe()`.
    pub probe_timeout: Duration,
    /// Per-batch request timeout applied to `/embeddings`.
    pub embeddings_timeout: Duration,
    /// Proxy handling policy.
    pub proxy: ProxyConfig,
    /// Additional default HTTP headers attached to every request.
    pub headers: BTreeMap<String, String>,
    /// Default sampling temperature for chat requests.
    pub temperature: Option<f32>,
    /// Default completion token cap for chat requests.
    pub max_tokens: Option<u32>,
    /// Whether streaming chat requests include `stream_options: {"include_usage": true}`.
    pub stream_usage: bool,
    /// Extra vendor-specific top-level fields merged into chat request bodies.
    pub extra_body: Option<Map<String, Value>>,
}

impl fmt::Debug for OpenAiConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiConfig")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("model", &self.model)
            .field("connect_timeout", &self.connect_timeout)
            .field("read_timeout", &self.read_timeout)
            .field("probe_timeout", &self.probe_timeout)
            .field("embeddings_timeout", &self.embeddings_timeout)
            .field("proxy", &self.proxy)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("temperature", &self.temperature)
            .field("max_tokens", &self.max_tokens)
            .field("stream_usage", &self.stream_usage)
            .field("has_extra_body", &self.extra_body.is_some())
            .finish()
    }
}

impl OpenAiConfig {
    /// Creates a new configuration pointing at `base_url` with safe defaults.
    pub fn new(base_url: impl Into<String>) -> Self {
        let normalized = normalize_base_url(&base_url.into());
        Self {
            base_url: normalized,
            api_key: None,
            model: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            read_timeout: DEFAULT_READ_TIMEOUT,
            probe_timeout: DEFAULT_PROBE_TIMEOUT,
            embeddings_timeout: DEFAULT_EMBEDDINGS_TIMEOUT,
            proxy: ProxyConfig::None,
            headers: BTreeMap::new(),
            temperature: None,
            max_tokens: None,
            stream_usage: true,
            extra_body: None,
        }
    }

    /// Sets the Bearer API key.
    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        let trimmed = api_key.into().trim().to_owned();
        self.api_key = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    /// Sets the default model identifier.
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        let trimmed = model.into().trim().to_owned();
        self.model = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    /// Overrides the connect timeout.
    pub const fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// Overrides the per-chunk idle read timeout for chat/streaming requests.
    pub const fn with_read_timeout(mut self, timeout: Duration) -> Self {
        self.read_timeout = timeout;
        self
    }

    /// Overrides the timeout used by `list_models()` and `probe()`.
    pub const fn with_probe_timeout(mut self, timeout: Duration) -> Self {
        self.probe_timeout = timeout;
        self
    }

    /// Overrides the per-batch timeout used by `embeddings()`.
    pub const fn with_embeddings_timeout(mut self, timeout: Duration) -> Self {
        self.embeddings_timeout = timeout;
        self
    }

    /// Routes outbound requests through an explicit proxy URL.
    pub fn with_proxy(mut self, proxy_url: impl Into<String>) -> Self {
        self.proxy = ProxyConfig::Url(proxy_url.into());
        self
    }

    /// Enables or disables reading proxy settings from environment variables.
    pub fn use_env_proxy(mut self, enabled: bool) -> Self {
        self.proxy = if enabled {
            ProxyConfig::Env
        } else {
            ProxyConfig::None
        };
        self
    }

    /// Inserts an extra default HTTP header.
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    /// Sets the default sampling temperature for chat requests.
    pub const fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// Sets the default completion token limit for chat requests.
    pub const fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// Controls whether streaming chat requests send `stream_options.include_usage`.
    pub const fn with_stream_usage(mut self, stream_usage: bool) -> Self {
        self.stream_usage = stream_usage;
        self
    }

    /// Merges extra vendor-specific top-level fields into chat request payloads.
    pub fn with_extra_body(mut self, extra_body: Map<String, Value>) -> Self {
        self.extra_body = Some(extra_body);
        self
    }

    /// Resolves the `POST /chat/completions` endpoint URL.
    pub fn chat_completions_url(&self) -> String {
        endpoint_url(&self.base_url, "/chat/completions")
    }

    /// Resolves the `POST /embeddings` endpoint URL.
    pub fn embeddings_url(&self) -> String {
        endpoint_url(&self.base_url, "/embeddings")
    }

    /// Resolves the `GET /models` endpoint URL.
    pub fn models_url(&self) -> String {
        endpoint_url(&self.base_url, "/models")
    }
}

fn normalize_base_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_owned()
}

fn endpoint_url(base_url: &str, suffix: &str) -> String {
    let base = normalize_base_url(base_url);
    if base.is_empty() {
        return String::new();
    }
    if base.ends_with(suffix) {
        base
    } else {
        format!("{base}{suffix}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_urls_normalize_trailing_slash_and_suffix() {
        let cfg = OpenAiConfig::new("  https://api.example.com/v1/  ");
        assert_eq!(cfg.base_url, "https://api.example.com/v1");
        assert_eq!(
            cfg.chat_completions_url(),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(
            cfg.embeddings_url(),
            "https://api.example.com/v1/embeddings"
        );
        assert_eq!(cfg.models_url(), "https://api.example.com/v1/models");

        let direct = OpenAiConfig::new("https://api.example.com/v1/chat/completions/");
        assert_eq!(
            direct.chat_completions_url(),
            "https://api.example.com/v1/chat/completions"
        );
        let direct_embed = OpenAiConfig::new("https://api.example.com/v1/embeddings");
        assert_eq!(
            direct_embed.embeddings_url(),
            "https://api.example.com/v1/embeddings"
        );
        let direct_models = OpenAiConfig::new("https://api.example.com/v1/models");
        assert_eq!(
            direct_models.models_url(),
            "https://api.example.com/v1/models"
        );
    }

    #[test]
    fn debug_output_redacts_api_key() {
        let cfg = OpenAiConfig::new("https://api.example.com/v1")
            .with_api_key("sk-super-secret-value")
            .with_header("x-api-token", "header-secret");
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("sk-super-secret-value"));
        assert!(!rendered.contains("header-secret"));
        assert!(rendered.contains("[REDACTED]"));
    }
}
