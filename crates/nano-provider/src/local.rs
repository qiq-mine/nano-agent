//! Local in-process and local OpenAI-compatible provider models.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use nano_openai::OpenAiClient;
use nano_prebuilt::{
    ChatModel, FnModel, Message, ModelContext, ModelOutput, ProviderDiagnostics,
    ProviderUsageState, ToolDefinition,
};
use nano_stream::CancellationToken;
use nano_types::Result as GraphResult;

use crate::config::{ProviderConfig, ProviderKind};
use crate::error::ProviderError;
use crate::openai_compat::{build_openai_client, invoke_openai_chat};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

struct LocalHttp {
    config: ProviderConfig,
    client: OpenAiClient,
    secrets: Vec<String>,
}

enum LocalBackend {
    InProcess(Arc<dyn ChatModel>),
    Http(Box<LocalHttp>),
}

/// Local model adapter.
///
/// Wraps either an in-process [`ChatModel`] / [`FnModel`] or a local
/// OpenAI-compatible endpoint. Local models require no credential and report
/// provider label `local`.
pub struct LocalChatModel {
    backend: LocalBackend,
    model_name: String,
    pin: Option<String>,
    timeout: Duration,
}

impl fmt::Debug for LocalChatModel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let backend = match &self.backend {
            LocalBackend::InProcess(_) => "in_process",
            LocalBackend::Http(_) => "http",
        };
        formatter
            .debug_struct("LocalChatModel")
            .field("backend", &backend)
            .field("model_name", &self.model_name)
            .field("pin", &self.pin)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl LocalChatModel {
    /// Wraps an in-process [`ChatModel`].
    pub fn in_process<M>(model: M) -> Self
    where
        M: ChatModel + 'static,
    {
        Self::from_shared(Arc::new(model))
    }

    /// Wraps an already shared in-process [`ChatModel`].
    pub fn from_shared(model: Arc<dyn ChatModel>) -> Self {
        let inner_name = model.definition_model_name().trim();
        let model_name = if inner_name.is_empty() || inner_name == "unspecified" {
            "local".to_owned()
        } else {
            inner_name.to_owned()
        };
        let pin = model.definition_model_pin().map(ToOwned::to_owned);
        Self {
            backend: LocalBackend::InProcess(model),
            model_name,
            pin,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Wraps a synchronous closure [`FnModel`].
    pub fn from_fn<F>(func: F) -> Self
    where
        F: Fn(&[Message]) -> GraphResult<Message> + Send + Sync + 'static,
    {
        Self::in_process(FnModel::new(func))
    }

    /// Creates a local model backed by a local OpenAI-compatible HTTP endpoint.
    ///
    /// The configuration must set `base_url`; local models do not accept
    /// credentials.
    pub fn http(config: ProviderConfig) -> Result<Self, ProviderError> {
        if config.provider != ProviderKind::Local {
            return Err(ProviderError::InvalidConfig(
                "LocalChatModel::http requires provider = local".into(),
            ));
        }
        config.validate()?;
        if config.credential.is_some() {
            return Err(ProviderError::InvalidConfig(
                "local provider does not use credentials".into(),
            ));
        }
        let client = build_openai_client(&config, None, DEFAULT_TIMEOUT)?;
        let model_name = config.model.clone();
        let pin = config.pin.clone();
        Ok(Self {
            backend: LocalBackend::Http(Box::new(LocalHttp {
                config,
                client,
                secrets: Vec::new(),
            })),
            model_name,
            pin,
            timeout: DEFAULT_TIMEOUT,
        })
    }

    /// Sets the model pin recorded on definitions and diagnostics.
    pub fn with_pin(mut self, pin: impl Into<String>) -> Self {
        self.pin = Some(pin.into());
        self
    }

    /// Rebuilds an HTTP backend with a different request timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Result<Self, ProviderError> {
        self.timeout = timeout;
        if let LocalBackend::Http(http) = &mut self.backend {
            http.client = build_openai_client(&http.config, None, timeout)?;
        }
        Ok(self)
    }

    async fn invoke_http(
        &self,
        messages: &[Message],
        tools: Vec<ToolDefinition>,
        cancel: &CancellationToken,
    ) -> Result<ModelOutput, ProviderError> {
        match &self.backend {
            LocalBackend::Http(http) => {
                invoke_openai_chat(
                    &http.client,
                    ProviderKind::Local.label(),
                    &http.config.model,
                    &http.config.retry,
                    &http.secrets,
                    messages,
                    tools,
                    cancel,
                )
                .await
            }
            LocalBackend::InProcess(_) => Err(ProviderError::InvalidConfig(
                "in-process local model cannot be invoked over HTTP".into(),
            )),
        }
    }
}

#[async_trait]
impl ChatModel for LocalChatModel {
    async fn invoke(&self, messages: &[Message]) -> GraphResult<Message> {
        match &self.backend {
            LocalBackend::InProcess(model) => model.invoke(messages).await,
            LocalBackend::Http { .. } => {
                let cancel = CancellationToken::new();
                Ok(self
                    .invoke_http(messages, Vec::new(), &cancel)
                    .await?
                    .message)
            }
        }
    }

    async fn invoke_with_context(
        &self,
        messages: &[Message],
        ctx: &ModelContext<'_>,
    ) -> GraphResult<Message> {
        match &self.backend {
            LocalBackend::InProcess(model) => model.invoke_with_context(messages, ctx).await,
            LocalBackend::Http(_) => {
                let cancel = ctx.writer.cancel_token().clone();
                Ok(self
                    .invoke_http(messages, ctx.tools.to_vec(), &cancel)
                    .await
                    .map_err(|error| error.into_graph_with_node(Some(ctx.node)))?
                    .message)
            }
        }
    }

    async fn invoke_response(
        &self,
        messages: &[Message],
        ctx: &ModelContext<'_>,
    ) -> GraphResult<ModelOutput> {
        match &self.backend {
            LocalBackend::InProcess(model) => {
                let started = Instant::now();
                let mut output = model.invoke_response(messages, ctx).await?;
                let usage_state = if output.usage.is_some() {
                    ProviderUsageState::Known
                } else {
                    ProviderUsageState::Unknown
                };
                let response_model = output
                    .model
                    .clone()
                    .unwrap_or_else(|| self.model_name.clone());
                output.provider_diagnostics = Some(ProviderDiagnostics {
                    provider: ProviderKind::Local.label().into(),
                    model: response_model,
                    request_id: output.id.clone(),
                    attempt: 1,
                    status_code: None,
                    retryable: false,
                    latency_ms: started.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
                    finish_reason: output.finish_reason.clone(),
                    usage_state,
                    error_code: None,
                    error_message: None,
                });
                Ok(output)
            }
            LocalBackend::Http(_) => {
                let cancel = ctx.writer.cancel_token().clone();
                self.invoke_http(messages, ctx.tools.to_vec(), &cancel)
                    .await
                    .map_err(|error| error.into_graph_with_node(Some(ctx.node)))
            }
        }
    }

    fn definition_provider(&self) -> &str {
        ProviderKind::Local.label()
    }

    fn definition_model_name(&self) -> &str {
        &self.model_name
    }

    fn definition_model_pin(&self) -> Option<&str> {
        self.pin.as_deref()
    }
}
