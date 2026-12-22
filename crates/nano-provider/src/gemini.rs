//! Google Gemini generateContent API provider model.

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

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// Google Gemini `generateContent` [`ChatModel`] implementation.
pub struct GeminiChatModel {
    config: ProviderConfig,
    credential: SecretValue,
    secrets: Vec<String>,
    client: reqwest::Client,
    base_url: String,
    timeout: Duration,
}

impl fmt::Debug for GeminiChatModel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GeminiChatModel")
            .field("config", &self.config)
            .field("credential", &self.credential)
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl GeminiChatModel {
    /// Validates `config`, resolves its credential out-of-band, and builds the
    /// provider model. Missing credentials fail before any network request.
    pub fn new(
        config: ProviderConfig,
        resolver: Arc<dyn CredentialResolver>,
    ) -> Result<Self, ProviderError> {
        if config.provider != ProviderKind::Gemini {
            return Err(ProviderError::InvalidConfig(
                "GeminiChatModel requires provider = gemini".into(),
            ));
        }
        config.validate()?;
        let reference = config.credential.as_ref().ok_or_else(|| {
            ProviderError::MissingCredential(
                "gemini provider requires a credential reference".into(),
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

    /// Returns the model's provider configuration.
    pub fn config(&self) -> &ProviderConfig {
        &self.config
    }

    fn retry_policy(&self) -> &RetryPolicy {
        &self.config.retry
    }

    fn endpoint(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        let model = self
            .config
            .model
            .trim()
            .strip_prefix("models/")
            .unwrap_or(self.config.model.trim());
        if base.ends_with(":generateContent") {
            return base.to_owned();
        }
        let suffix = format!("models/{model}:generateContent");
        if base.ends_with("/v1beta") || base.ends_with("/v1") {
            format!("{base}/{suffix}")
        } else if base.ends_with("/models") {
            format!("{base}/{model}:generateContent")
        } else {
            format!("{base}/v1beta/{suffix}")
        }
    }

    async fn invoke_provider(
        &self,
        messages: &[Message],
        tools: Vec<ToolDefinition>,
        cancel: &CancellationToken,
    ) -> Result<ModelOutput, ProviderError> {
        let body = Arc::new(build_request_body(messages, &tools));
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
            "gemini",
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
                        .header("x-goog-api-key", sensitive_header(&credential)?)
                        .header(reqwest::header::CONTENT_TYPE, "application/json")
                        .header(reqwest::header::ACCEPT, "application/json")
                        .timeout(timeout)
                        .json(&*body);
                    let response =
                        send_for_json_with_cancel("gemini", request, &secrets, &cancel).await?;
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
impl ChatModel for GeminiChatModel {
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
        ProviderKind::Gemini.label()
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
            provider: "gemini".into(),
            status: 502,
            message,
            retryable: false,
        });
    }
    let candidate = body
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|candidates| candidates.first())
        .ok_or_else(|| {
            ProviderError::EmptyResponse("gemini response is missing `candidates`".into())
        })?;
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut tool_calls = Vec::new();
    if let Some(parts) = candidate
        .get("content")
        .and_then(|content| content.get("parts"))
        .and_then(Value::as_array)
    {
        for part in parts {
            if let Some(function_call) = part.get("functionCall") {
                let name = function_call
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProviderError::Decode("gemini functionCall is missing `name`".into())
                    })?
                    .to_owned();
                let args = function_call
                    .get("args")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let id = format!("call-{}", tool_calls.len());
                tool_calls.push(ToolCall::new(id, name, args));
                continue;
            }
            if let Some(value) = part.get("text").and_then(Value::as_str) {
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    reasoning.push_str(value);
                } else {
                    text.push_str(value);
                }
            }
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
    let usage = body
        .get("usageMetadata")
        .and_then(Value::as_object)
        .map(|usage| {
            let prompt_tokens = usage
                .get("promptTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let completion_tokens = usage
                .get("candidatesTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let total_tokens = usage
                .get("totalTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| prompt_tokens.saturating_add(completion_tokens));
            ModelUsage {
                prompt_tokens,
                completion_tokens,
                total_tokens,
                raw: Some(Value::Object(usage.clone())),
            }
        });
    let finish_reason = candidate
        .get("finishReason")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let id = body
        .get("responseId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let model = body
        .get("modelVersion")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(ParsedResponse {
        message,
        usage,
        finish_reason,
        model,
        request_id: id.clone().or(response.request_id),
        id,
    })
}

fn build_request_body(messages: &[Message], tools: &[ToolDefinition]) -> Value {
    let mut system_parts = Vec::new();
    let mut contents: Vec<Value> = Vec::new();
    for message in messages {
        match message {
            Message::System { content } => system_parts.push(content.clone()),
            Message::User { content } => {
                push_content(&mut contents, "user", vec![json!({ "text": content })]);
            }
            Message::Assistant {
                content,
                tool_calls,
                ..
            } => {
                let mut parts = Vec::new();
                if !content.is_empty() {
                    parts.push(json!({ "text": content }));
                }
                for call in tool_calls {
                    let args = match &call.arguments {
                        Value::Object(_) => call.arguments.clone(),
                        other => json!({ "value": other }),
                    };
                    parts.push(json!({
                        "functionCall": {
                            "name": call.name,
                            "args": args,
                        }
                    }));
                }
                if parts.is_empty() {
                    parts.push(json!({ "text": "" }));
                }
                push_content(&mut contents, "model", parts);
            }
            Message::Tool { name, content, .. } => {
                let response = match content {
                    Value::Object(_) => content.clone(),
                    other => json!({ "result": other }),
                };
                push_content(
                    &mut contents,
                    "user",
                    vec![json!({
                        "functionResponse": {
                            "name": name,
                            "response": response,
                        }
                    })],
                );
            }
        }
    }
    let mut body = json!({
        "contents": contents,
    });
    let system = system_parts.join("\n\n");
    if !system.is_empty() {
        body["systemInstruction"] = json!({ "parts": [{ "text": system }] });
    }
    if !tools.is_empty() {
        let declarations: Vec<Value> = tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                })
            })
            .collect();
        body["tools"] = json!([{ "functionDeclarations": declarations }]);
    }
    body
}

fn push_content(contents: &mut Vec<Value>, role: &str, parts: Vec<Value>) {
    if let Some(last) = contents.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(existing) = last.get_mut("parts").and_then(Value::as_array_mut)
    {
        existing.extend(parts);
        return;
    }
    contents.push(json!({ "role": role, "parts": parts }));
}
