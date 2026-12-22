//! Shared OpenAI-compatible adapter backed by `nano-openai`.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nano_openai::{ChatRequest, ChatResponse, OpenAiClient, OpenAiConfig, OpenAiError};
use nano_prebuilt::{
    ChatModel, Message, ModelContext, ModelOutput, ModelUsage, ProviderUsageState, ToolDefinition,
};
use nano_stream::CancellationToken;
use nano_types::Result as GraphResult;

use crate::config::{ProviderConfig, ProviderKind};
use crate::credential::{
    CredentialResolver, EnvCredentialResolver, SecretValue, redact_json_value, redact_message,
    redact_text, secret_strings,
};
use crate::error::ProviderError;
use crate::http::is_retryable_status;
use crate::retry::{AttemptSuccess, RetryPolicy, execute_with_retry};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// OpenAI-compatible provider adapter backed by [`nano_openai`].
pub struct OpenAiCompatible {
    config: ProviderConfig,
    credential: Option<SecretValue>,
    secrets: Vec<String>,
    client: OpenAiClient,
}

impl fmt::Debug for OpenAiCompatible {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenAiCompatible")
            .field("config", &self.config)
            .field("credential", &self.credential.as_ref().map(|_| "***"))
            .finish_non_exhaustive()
    }
}

impl OpenAiCompatible {
    /// Validates `config`, optionally resolves its credential out-of-band, and
    /// builds the provider model.
    pub fn new(
        config: ProviderConfig,
        resolver: Arc<dyn CredentialResolver>,
    ) -> Result<Self, ProviderError> {
        if config.provider != ProviderKind::OpenAiCompatible {
            return Err(ProviderError::InvalidConfig(
                "OpenAiCompatible requires provider = openai_compatible".into(),
            ));
        }
        config.validate()?;
        let credential = match &config.credential {
            Some(reference) => {
                let secret = resolver.resolve(reference)?;
                if secret.expose_secret().trim().is_empty() {
                    return Err(ProviderError::MissingCredential(format!(
                        "credential `{}` resolved to an empty value",
                        reference.name
                    )));
                }
                Some(secret)
            }
            None => None,
        };
        let secrets = credential
            .as_ref()
            .map(|secret| secret_strings(std::slice::from_ref(secret)))
            .unwrap_or_default();
        let client = build_openai_client(&config, credential.as_ref(), DEFAULT_TIMEOUT)?;
        Ok(Self {
            config,
            credential,
            secrets,
            client,
        })
    }

    /// Creates a model that resolves its credential from environment variables.
    pub fn with_env_credentials(config: ProviderConfig) -> Result<Self, ProviderError> {
        Self::new(config, Arc::new(EnvCredentialResolver))
    }

    /// Rebuilds the underlying client with a different request timeout.
    pub fn with_timeout(self, timeout: Duration) -> Result<Self, ProviderError> {
        let client = build_openai_client(&self.config, self.credential.as_ref(), timeout)?;
        Ok(Self { client, ..self })
    }

    /// Returns the model's provider configuration.
    pub fn config(&self) -> &ProviderConfig {
        &self.config
    }

    async fn invoke_provider(
        &self,
        messages: &[Message],
        tools: Vec<ToolDefinition>,
        cancel: &CancellationToken,
    ) -> Result<ModelOutput, ProviderError> {
        invoke_openai_chat(
            &self.client,
            ProviderKind::OpenAiCompatible.label(),
            &self.config.model,
            &self.config.retry,
            &self.secrets,
            messages,
            tools,
            cancel,
        )
        .await
    }
}

pub(crate) fn build_openai_client(
    config: &ProviderConfig,
    credential: Option<&SecretValue>,
    timeout: Duration,
) -> Result<OpenAiClient, ProviderError> {
    let base_url = config.resolved_base_url()?;
    let mut openai_config = OpenAiConfig::new(base_url)
        .with_model(config.model.trim().to_owned())
        .with_connect_timeout(timeout)
        .with_read_timeout(timeout);
    if let Some(secret) = credential {
        if secret.expose_secret().trim().is_empty() {
            return Err(ProviderError::MissingCredential(
                "provider credential resolved to an empty value".into(),
            ));
        }
        openai_config = openai_config.with_api_key(secret.expose_secret());
    }
    OpenAiClient::new(openai_config).map_err(|error| {
        let secrets = credential
            .map(|secret| secret_strings(std::slice::from_ref(secret)))
            .unwrap_or_default();
        map_openai_error(config.provider.label(), error, &secrets)
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn invoke_openai_chat(
    client: &OpenAiClient,
    provider_label: &'static str,
    model: &str,
    retry: &RetryPolicy,
    secrets: &[String],
    messages: &[Message],
    tools: Vec<ToolDefinition>,
    cancel: &CancellationToken,
) -> Result<ModelOutput, ProviderError> {
    let client = client.clone();
    let model_owned = model.to_owned();
    let messages = messages.to_vec();
    let tools = tools.to_vec();
    let secrets_owned = secrets.to_vec();
    let retry = retry.clone();
    let retry_cancel = cancel.clone();
    let operation_cancel = cancel.clone();

    let (response, mut diagnostics) = execute_with_retry(
        provider_label,
        model,
        &retry,
        &retry_cancel,
        move |_attempt| {
            let client = client.clone();
            let model = model_owned.clone();
            let messages = messages.clone();
            let tools = tools.clone();
            let secrets = secrets_owned.clone();
            let cancel = operation_cancel.clone();
            async move {
                let request = ChatRequest::new(model, messages).with_tools(tools);
                let mut response = client
                    .chat_completion_with_cancel(&request, &cancel)
                    .await
                    .map_err(|error| map_openai_error(provider_label, error, &secrets))?;
                redact_message(&mut response.message, &secrets);
                response.id = response
                    .id
                    .as_deref()
                    .map(|value| redact_text(value, &secrets));
                response.model = response
                    .model
                    .as_deref()
                    .map(|value| redact_text(value, &secrets));
                response.finish_reason = response
                    .finish_reason
                    .as_deref()
                    .map(|value| redact_text(value, &secrets));
                if let Some(usage) = response.usage.as_mut()
                    && let Some(raw) = usage.raw.as_mut()
                {
                    redact_json_value(raw, &secrets);
                }
                let usage_state = if response.usage.is_some() {
                    ProviderUsageState::Known
                } else {
                    ProviderUsageState::Unknown
                };
                let request_id = response.id.clone();
                let finish_reason = response.finish_reason.clone();
                Ok(AttemptSuccess {
                    value: response,
                    request_id,
                    finish_reason,
                    usage_state,
                })
            }
        },
    )
    .await?;

    let response_model = response.model.clone();
    diagnostics.model = response_model.clone().unwrap_or_else(|| model.to_owned());
    Ok(output_from_chat_response(response, diagnostics))
}

fn output_from_chat_response(
    response: ChatResponse,
    diagnostics: nano_prebuilt::ProviderDiagnostics,
) -> ModelOutput {
    let usage = response.usage.map(|usage| ModelUsage {
        prompt_tokens: usage.prompt_tokens,
        completion_tokens: usage.completion_tokens,
        total_tokens: usage.total_tokens,
        raw: usage.raw,
    });
    ModelOutput {
        message: response.message,
        usage,
        finish_reason: response.finish_reason,
        model: response.model,
        id: response.id,
        provider_diagnostics: Some(diagnostics),
    }
}

pub(crate) fn map_openai_error(
    provider: &str,
    error: OpenAiError,
    secrets: &[String],
) -> ProviderError {
    match error {
        OpenAiError::Http {
            status, message, ..
        } => ProviderError::Http {
            provider: provider.to_owned(),
            status,
            message: redact_text(&message, secrets),
            retryable: is_retryable_status(status),
        },
        OpenAiError::Transport(message) => ProviderError::Transport {
            provider: provider.to_owned(),
            message: redact_text(&message, secrets),
            retryable: true,
        },
        OpenAiError::ForbiddenAddress(message) => ProviderError::InvalidConfig(format!(
            "forbidden outbound address: {}",
            redact_text(&message, secrets)
        )),
        OpenAiError::Decode(message) => ProviderError::Decode(redact_text(&message, secrets)),
        OpenAiError::EmptyResponse(message) => {
            ProviderError::EmptyResponse(redact_text(&message, secrets))
        }
        OpenAiError::InvalidConfig(message) => {
            ProviderError::InvalidConfig(redact_text(&message, secrets))
        }
        OpenAiError::Cancelled => ProviderError::Cancelled,
    }
}

#[async_trait]
impl ChatModel for OpenAiCompatible {
    async fn invoke(&self, messages: &[Message]) -> GraphResult<Message> {
        let cancel = CancellationToken::new();
        Ok(self
            .invoke_provider(messages, Vec::new(), &cancel)
            .await?
            .message)
    }

    async fn invoke_with_context(
        &self,
        messages: &[Message],
        ctx: &ModelContext<'_>,
    ) -> GraphResult<Message> {
        let cancel = ctx.writer.cancel_token().clone();
        Ok(self
            .invoke_provider(messages, ctx.tools.to_vec(), &cancel)
            .await
            .map_err(|error| error.into_graph_with_node(Some(ctx.node)))?
            .message)
    }

    async fn invoke_response(
        &self,
        messages: &[Message],
        ctx: &ModelContext<'_>,
    ) -> GraphResult<ModelOutput> {
        let cancel = ctx.writer.cancel_token().clone();
        self.invoke_provider(messages, ctx.tools.to_vec(), &cancel)
            .await
            .map_err(|error| error.into_graph_with_node(Some(ctx.node)))
    }

    fn definition_provider(&self) -> &str {
        ProviderKind::OpenAiCompatible.label()
    }

    fn definition_model_name(&self) -> &str {
        &self.config.model
    }

    fn definition_model_pin(&self) -> Option<&str> {
        self.config.pin.as_deref()
    }
}
