//! Anthropic Messages API provider model.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nano_prebuilt::{
    ChatModel, Message, ModelContext, ModelOutput, ModelUsage, ProviderUsageState, ToolCall,
    ToolDefinition,
};
use nano_stream::CancellationToken;
use nano_types::Result as GraphResult;
use serde_json::{Value, json};

use crate::config::{ProviderConfig, ProviderKind};
use crate::credential::{
    CredentialResolver, EnvCredentialResolver, SecretValue, redact_json_value, secret_strings,
};
use crate::error::ProviderError;
use crate::http::{JsonResponse, build_http_client, send_for_json_with_cancel, sensitive_header};
use crate::retry::{AttemptSuccess, RetryPolicy, execute_with_retry};

const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u32 = 1024;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// Anthropic Messages API [`ChatModel`] implementation.
pub struct AnthropicChatModel {
    config: ProviderConfig,
    credential: SecretValue,
    secrets: Vec<String>,
    client: reqwest::Client,
    base_url: String,
    timeout: Duration,
    max_tokens: u32,
}

impl fmt::Debug for AnthropicChatModel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AnthropicChatModel")
            .field("config", &self.config)
            .field("credential", &self.credential)
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("max_tokens", &self.max_tokens)
            .finish_non_exhaustive()
    }
}

impl AnthropicChatModel {
    /// Validates `config`, resolves its credential out-of-band, and builds the
    /// provider model. Missing credentials fail before any network request.
    pub fn new(
        config: ProviderConfig,
        resolver: Arc<dyn CredentialResolver>,
    ) -> Result<Self, ProviderError> {
        if config.provider != ProviderKind::Anthropic {
            return Err(ProviderError::InvalidConfig(
                "AnthropicChatModel requires provider = anthropic".into(),
            ));
        }
        config.validate()?;
        let reference = config.credential.as_ref().ok_or_else(|| {
            ProviderError::MissingCredential(
                "anthropic provider requires a credential reference".into(),
            )
        })?;
        let credential = resolver.resolve(reference)?;
        if credential.expose_secret().trim().is_empty() {
            return Err(ProviderError::MissingCredential(format!(
                "credential `{}` resolved to an empty value",
                reference.name
            )));
        }
        let secrets = secret_strings(std::slice::from_ref(&credential));
        let base_url = config.resolved_base_url()?;
        let client = build_http_client()?;
        Ok(Self {
            config,
            credential,
            secrets,
            client,
            base_url,
            timeout: DEFAULT_TIMEOUT,
            max_tokens: DEFAULT_MAX_TOKENS,
        })
    }

    /// Creates a model that resolves its credential from environment variables.
    pub fn with_env_credentials(config: ProviderConfig) -> Result<Self, ProviderError> {
        Self::new(config, Arc::new(EnvCredentialResolver))
    }

    /// Sets the per-request timeout.
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets `max_tokens` sent to the Messages API.
    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = max_tokens.max(1);
        self
    }

    /// Returns the model's provider configuration.
    pub fn config(&self) -> &ProviderConfig {
        &self.config
    }

    fn retry_policy(&self) -> &RetryPolicy {
        &self.config.retry
    }

    fn endpoint(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        if base.ends_with("/v1/messages") {
            base.to_owned()
        } else if base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        }
    }

    async fn invoke_provider(
        &self,
        messages: &[Message],
        tools: Vec<ToolDefinition>,
        cancel: &CancellationToken,
    ) -> Result<ModelOutput, ProviderError> {
        let body = Arc::new(build_request_body(
            &self.config.model,
            self.max_tokens,
            messages,
            &tools,
        ));
        let endpoint = self.endpoint();
        let client = self.client.clone();
        let credential = self.credential.expose_secret().to_owned();
        let secrets = self.secrets.clone();
        let timeout = self.timeout;
        let model_for_diag = self.config.model.clone();
        let config_retry = self.retry_policy().clone();
        let retry_cancel = cancel.clone();
        let operation_cancel = cancel.clone();

        let (parsed, mut diagnostics) = execute_with_retry(
            "anthropic",
            &model_for_diag,
            &config_retry,
            &retry_cancel,
            move |_attempt| {
                let client = client.clone();
                let endpoint = endpoint.clone();
                let body = Arc::clone(&body);
                let credential = credential.clone();
                let secrets = secrets.clone();
                let cancel = operation_cancel.clone();
                async move {
                    let request = client
                        .post(&endpoint)
                        .header("x-api-key", sensitive_header(&credential)?)
                        .header("anthropic-version", ANTHROPIC_VERSION)
                        .header(reqwest::header::CONTENT_TYPE, "application/json")
                        .header(reqwest::header::ACCEPT, "application/json")
                        .timeout(timeout)
                        .json(&*body);
                    let response =
                        send_for_json_with_cancel("anthropic", request, &secrets, &cancel).await?;
                    let parsed = parse_response(response, &secrets)?;
                    let usage_state = if parsed.usage.is_some() {
                        ProviderUsageState::Known
                    } else {
                        ProviderUsageState::Unknown
                    };
                    Ok(AttemptSuccess {
                        request_id: parsed.request_id.clone(),
                        finish_reason: parsed.finish_reason.clone(),
                        usage_state,
                        value: parsed,
                    })
                }
            },
        )
        .await?;

        diagnostics.model = parsed
            .model
            .clone()
            .unwrap_or_else(|| self.config.model.clone());
        Ok(ModelOutput {
            message: parsed.message,
            usage: parsed.usage,
            finish_reason: parsed.finish_reason,
            model: parsed.model,
            id: parsed.id,
            provider_diagnostics: Some(diagnostics),
        })
    }
}

#[async_trait]
impl ChatModel for AnthropicChatModel {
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
        ProviderKind::Anthropic.label()
    }

    fn definition_model_name(&self) -> &str {
        &self.config.model
    }

    fn definition_model_pin(&self) -> Option<&str> {
        self.config.pin.as_deref()
    }
}

struct ParsedResponse {
    message: Message,
    usage: Option<ModelUsage>,
    finish_reason: Option<String>,
    model: Option<String>,
    id: Option<String>,
    request_id: Option<String>,
}

fn parse_response(
    response: JsonResponse,
    secrets: &[String],
) -> Result<ParsedResponse, ProviderError> {
    let mut body = response.body;
    redact_json_value(&mut body, secrets);
    if let Some(error) = body.get("error").filter(|value| !value.is_null()) {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| error.to_string());
        return Err(ProviderError::Http {
            provider: "anthropic".into(),
            status: 502,
            message,
            retryable: false,
        });
    }
    let blocks = body
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ProviderError::EmptyResponse("anthropic response is missing `content` array".into())
        })?;
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut tool_calls = Vec::new();
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(value) = block.get("text").and_then(Value::as_str) {
                    text.push_str(value);
                }
            }
            Some("thinking") => {
                if let Some(value) = block.get("thinking").and_then(Value::as_str) {
                    reasoning.push_str(value);
                }
            }
            Some("tool_use") => {
                let id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("call")
                    .to_owned();
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProviderError::Decode("anthropic tool_use block is missing `name`".into())
                    })?
                    .to_owned();
                let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                tool_calls.push(ToolCall::new(id, name, input));
            }
            _ => {}
        }
    }
    let mut message = if tool_calls.is_empty() {
        Message::assistant(text)
    } else {
        Message::assistant_with_tool_calls(text, tool_calls)
    };
    if !reasoning.is_empty() {
        message = message.with_reasoning_content(reasoning);
    }
    let usage = body.get("usage").and_then(Value::as_object).map(|usage| {
        let prompt_tokens = usage
            .get("input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let completion_tokens = usage
            .get("output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        ModelUsage {
            prompt_tokens,
            completion_tokens,
            total_tokens: prompt_tokens.saturating_add(completion_tokens),
            raw: Some(Value::Object(usage.clone())),
        }
    });
    let finish_reason = body
        .get("stop_reason")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let id = body.get("id").and_then(Value::as_str).map(str::to_owned);
    let model = body.get("model").and_then(Value::as_str).map(str::to_owned);
    Ok(ParsedResponse {
        message,
        usage,
        finish_reason,
        model,
        request_id: id.clone().or(response.request_id),
        id,
    })
}

fn build_request_body(
    model: &str,
    max_tokens: u32,
    messages: &[Message],
    tools: &[ToolDefinition],
) -> Value {
    let mut system_parts = Vec::new();
    let mut wire_messages: Vec<Value> = Vec::new();
    for message in messages {
        match message {
            Message::System { content } => system_parts.push(content.clone()),
            Message::User { content } => {
                push_wire(
                    &mut wire_messages,
                    "user",
                    vec![json!({ "type": "text", "text": content })],
                );
            }
            Message::Assistant {
                content,
                tool_calls,
                ..
            } => {
                let mut blocks = Vec::new();
                if !content.is_empty() {
                    blocks.push(json!({ "type": "text", "text": content }));
                }
                for call in tool_calls {
                    let input = match &call.arguments {
                        Value::Object(_) => call.arguments.clone(),
                        other => json!({ "value": other }),
                    };
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": call.id,
                        "name": call.name,
                        "input": input,
                    }));
                }
                if blocks.is_empty() {
                    blocks.push(json!({ "type": "text", "text": "" }));
                }
                push_wire(&mut wire_messages, "assistant", blocks);
            }
            Message::Tool {
                tool_call_id,
                content,
                ..
            } => {
                let content = match content {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                push_wire(
                    &mut wire_messages,
                    "user",
                    vec![json!({
                        "type": "tool_result",
                        "tool_use_id": tool_call_id,
                        "content": content,
                    })],
                );
            }
        }
    }
    let mut body = json!({
        "model": model,
        "max_tokens": max_tokens,
        "messages": wire_messages,
    });
    let system = system_parts.join("\n\n");
    if !system.is_empty() {
        body["system"] = json!(system);
    }
    if !tools.is_empty() {
        let encoded: Vec<Value> = tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.parameters,
                })
            })
            .collect();
        body["tools"] = Value::Array(encoded);
    }
    body
}

fn push_wire(wire: &mut Vec<Value>, role: &str, blocks: Vec<Value>) {
    if let Some(last) = wire.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(content) = last.get_mut("content").and_then(Value::as_array_mut)
    {
        content.extend(blocks);
        return;
    }
    wire.push(json!({ "role": role, "content": blocks }));
}
