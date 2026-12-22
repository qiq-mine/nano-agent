//! `/chat/completions` client (non-streaming + SSE streaming) and [`OpenAiChatModel`].

use std::collections::BTreeMap;

use async_trait::async_trait;
use nano_prebuilt::{
    ChatModel, Message, ModelContext, ModelOutput, ModelUsage, ProviderDiagnostics,
    ProviderUsageState, ToolCall, ToolDefinition,
};
use nano_stream::{CancellationToken, StreamMode};
use nano_types::{GraphError, NodeId, Result as GraphResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::client::OpenAiClient;
use crate::config::OpenAiConfig;
use crate::error::OpenAiError;
use crate::http::{
    MAX_CHAT_BODY_BYTES, http_error_from_response_with_cancel, map_reqwest_error,
    read_bounded_body_with_cancel,
};
use crate::sse::{SseEvent, SseParser};

/// Token usage summary returned by OpenAI-compatible chat and embedding endpoints.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    /// Prompt / input token count.
    pub prompt_tokens: u64,
    /// Completion / output token count.
    pub completion_tokens: u64,
    /// Total token count.
    pub total_tokens: u64,
    /// Raw upstream `usage` object (preserving vendor extensions such as cached tokens).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
}

impl TokenUsage {
    /// Parses an OpenAI-style `usage` JSON object leniently.
    pub fn from_json(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        let prompt_tokens = obj
            .get("prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let completion_tokens = obj
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total_tokens = obj
            .get("total_tokens")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| prompt_tokens.saturating_add(completion_tokens));
        Some(Self {
            prompt_tokens,
            completion_tokens,
            total_tokens,
            raw: Some(value.clone()),
        })
    }

    /// Sums token counts from another independent request (such as an embedding batch).
    pub fn accumulate(&mut self, other: &Self) {
        self.prompt_tokens = self.prompt_tokens.saturating_add(other.prompt_tokens);
        self.completion_tokens = self
            .completion_tokens
            .saturating_add(other.completion_tokens);
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens);
        self.raw = None;
    }
}

/// Request payload for `POST /chat/completions`.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatRequest {
    /// Target model identifier.
    pub model: String,
    /// Conversation history sent to the model.
    pub messages: Vec<Message>,
    /// Tool definitions exposed to the model for function calling.
    pub tools: Vec<ToolDefinition>,
    /// Optional per-request sampling temperature override.
    pub temperature: Option<f32>,
    /// Optional per-request completion token cap override.
    pub max_tokens: Option<u32>,
    /// Optional per-request override for `stream_options.include_usage`.
    pub stream_usage: Option<bool>,
    /// Optional per-request vendor-specific top-level fields.
    ///
    /// Merged after client defaults, without allowing override of `messages` or `stream`.
    pub extra_body: Option<Map<String, Value>>,
}

impl ChatRequest {
    /// Creates a chat completion request for `model` and `messages`.
    pub fn new(model: impl Into<String>, messages: Vec<Message>) -> Self {
        Self {
            model: model.into(),
            messages,
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
            stream_usage: None,
            extra_body: None,
        }
    }

    /// Attaches tool definitions to the request.
    pub fn with_tools(mut self, tools: Vec<ToolDefinition>) -> Self {
        self.tools = tools;
        self
    }

    /// Overrides the sampling temperature for this request.
    pub const fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// Overrides the maximum completion tokens for this request.
    pub const fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// Overrides whether streaming requests include `stream_options.include_usage`.
    pub const fn with_stream_usage(mut self, stream_usage: bool) -> Self {
        self.stream_usage = Some(stream_usage);
        self
    }

    /// Sets per-request extra vendor-specific top-level JSON fields.
    pub fn with_extra_body(mut self, extra_body: Map<String, Value>) -> Self {
        self.extra_body = Some(extra_body);
        self
    }
}

/// Completed assistant response from `/chat/completions` (non-streaming or accumulated stream).
#[derive(Clone, Debug, PartialEq)]
pub struct ChatResponse {
    /// Final assistant message (with any tool calls and `reasoning_content`).
    pub message: Message,
    /// Token usage reported by the provider (deduplicated to the final chunk for streams).
    pub usage: Option<TokenUsage>,
    /// Upstream `finish_reason` when reported.
    pub finish_reason: Option<String>,
    /// Upstream completion identifier when reported.
    pub id: Option<String>,
    /// Model name echoed by the provider when reported.
    pub model: Option<String>,
}

/// Incremental delta emitted during SSE streaming.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatDelta {
    /// Assistant content text delta.
    Text(String),
    /// Reasoning / thinking content delta (`reasoning_content` or `reasoning`).
    Reasoning(String),
    /// Incremental tool call fragment indexed by `index`.
    ToolCall {
        /// Position of the tool call in the response's `tool_calls` array.
        index: usize,
        /// Tool call identifier fragment when present.
        id: Option<String>,
        /// Tool / function name fragment when present.
        name: Option<String>,
        /// JSON arguments string fragment when present.
        arguments_delta: Option<String>,
    },
    /// Upstream finish reason reported on the choice.
    FinishReason(String),
}

impl OpenAiClient {
    /// Sends a non-streaming `POST /chat/completions` request.
    pub async fn chat_completion(&self, req: &ChatRequest) -> Result<ChatResponse, OpenAiError> {
        let cancel = CancellationToken::new();
        self.chat_completion_with_cancel(req, &cancel).await
    }

    /// Sends a non-streaming `POST /chat/completions` request that observes
    /// `cancel` while connecting, waiting for headers, or reading the body.
    pub async fn chat_completion_with_cancel(
        &self,
        req: &ChatRequest,
        cancel: &CancellationToken,
    ) -> Result<ChatResponse, OpenAiError> {
        let body = build_chat_request_body(req, self.config(), false)?;
        if cancel.is_cancelled() {
            return Err(OpenAiError::Cancelled);
        }
        let request = self
            .http()
            .post(self.config().chat_completions_url())
            .json(&body);
        let resp = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(OpenAiError::Cancelled),
            response = request.send() => response.map_err(map_reqwest_error)?,
        };
        if !resp.status().is_success() {
            return Err(http_error_from_response_with_cancel(resp, cancel).await);
        }
        let mut resp = resp;
        let bytes = read_bounded_body_with_cancel(&mut resp, MAX_CHAT_BODY_BYTES, cancel).await?;
        let payload: Value = serde_json::from_slice(&bytes)
            .map_err(|err| OpenAiError::Decode(format!("invalid chat response JSON: {err}")))?;
        parse_chat_response(&payload)
    }

    /// Sends a streaming SSE `POST /chat/completions` request, invoking `on_delta`
    /// for each incremental text, reasoning, tool call, or finish reason chunk.
    ///
    /// Cumulative `usage` objects repeated on intermediate SSE chunks are
    /// overwritten rather than summed so only the final reported total is returned.
    pub async fn chat_completion_stream<F>(
        &self,
        req: &ChatRequest,
        on_delta: F,
    ) -> Result<ChatResponse, OpenAiError>
    where
        F: FnMut(ChatDelta),
    {
        let cancel = CancellationToken::new();
        self.chat_completion_stream_with_cancel(req, &cancel, on_delta)
            .await
    }

    /// Cancel-aware variant of [`chat_completion_stream`](Self::chat_completion_stream).
    ///
    /// Cancellation drops the in-flight HTTP request/stream and returns
    /// [`OpenAiError::Cancelled`] instead of a partial response.
    pub async fn chat_completion_stream_with_cancel<F>(
        &self,
        req: &ChatRequest,
        cancel: &CancellationToken,
        mut on_delta: F,
    ) -> Result<ChatResponse, OpenAiError>
    where
        F: FnMut(ChatDelta),
    {
        let body = build_chat_request_body(req, self.config(), true)?;
        if cancel.is_cancelled() {
            return Err(OpenAiError::Cancelled);
        }
        let request = self
            .http()
            .post(self.config().chat_completions_url())
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .json(&body);
        let resp = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(OpenAiError::Cancelled),
            response = request.send() => response.map_err(map_reqwest_error)?,
        };
        let mut resp = resp;
        if !resp.status().is_success() {
            return Err(http_error_from_response_with_cancel(resp, cancel).await);
        }

        let mut parser = SseParser::new();
        let mut accumulator = StreamAccumulator::default();
        let mut done = false;

        loop {
            if cancel.is_cancelled() {
                return Err(OpenAiError::Cancelled);
            }
            let chunk = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(OpenAiError::Cancelled),
                chunk = resp.chunk() => chunk.map_err(map_reqwest_error)?,
            };
            let Some(chunk) = chunk else {
                break;
            };
            for event in parser.push(&chunk) {
                match event {
                    SseEvent::Done => {
                        done = true;
                        break;
                    }
                    SseEvent::Data(data) => {
                        accumulator.push_data(&data, &mut on_delta)?;
                    }
                }
            }
            if done {
                break;
            }
        }
        if !done {
            for event in parser.finish() {
                match event {
                    SseEvent::Done => break,
                    SseEvent::Data(data) => {
                        accumulator.push_data(&data, &mut on_delta)?;
                    }
                }
            }
        }

        Ok(accumulator.finish())
    }
}

/// [`ChatModel`] adapter backed by [`OpenAiClient`].
///
/// Inside a [`nano_prebuilt::ChatLoop`], tool definitions from the
/// registered [`nano_prebuilt::ToolRegistry`] are forwarded automatically.
/// When `StreamMode::Messages` is enabled (or `with_force_stream(true)` is set),
/// incremental deltas are streamed to the graph's `StreamWriter`.
#[derive(Clone, Debug)]
pub struct OpenAiChatModel {
    client: OpenAiClient,
    model: String,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    stream_usage: Option<bool>,
    extra_body: Option<Map<String, Value>>,
    force_stream: Option<bool>,
}

impl OpenAiChatModel {
    /// Builds a model adapter from `config`, requiring `config.model` to be set.
    pub fn new(config: OpenAiConfig) -> Result<Self, OpenAiError> {
        let model = config
            .model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .ok_or_else(|| {
                OpenAiError::InvalidConfig("OpenAiChatModel requires config.model to be set".into())
            })?;
        let client = OpenAiClient::new(config)?;
        Ok(Self {
            client,
            model,
            temperature: None,
            max_tokens: None,
            stream_usage: None,
            extra_body: None,
            force_stream: None,
        })
    }

    /// Builds a model adapter sharing an existing [`OpenAiClient`].
    pub fn from_client(
        client: OpenAiClient,
        model: impl Into<String>,
    ) -> Result<Self, OpenAiError> {
        let model = model.into().trim().to_owned();
        if model.is_empty() {
            return Err(OpenAiError::InvalidConfig("model must not be empty".into()));
        }
        Ok(Self {
            client,
            model,
            temperature: None,
            max_tokens: None,
            stream_usage: None,
            extra_body: None,
            force_stream: None,
        })
    }

    /// Returns the underlying client.
    pub const fn client(&self) -> &OpenAiClient {
        &self.client
    }

    /// Returns the target model identifier.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Forces streaming (`Some(true)`) or non-streaming (`Some(false)`) regardless
    /// of whether `StreamMode::Messages` is enabled.
    pub const fn with_force_stream(mut self, force_stream: bool) -> Self {
        self.force_stream = Some(force_stream);
        self
    }

    /// Overrides the sampling temperature for calls made by this model adapter.
    pub const fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// Overrides the maximum completion tokens for calls made by this model adapter.
    pub const fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// Overrides whether streaming requests include `stream_options.include_usage`.
    pub const fn with_stream_usage(mut self, stream_usage: bool) -> Self {
        self.stream_usage = Some(stream_usage);
        self
    }

    /// Sets extra vendor-specific top-level JSON fields for this model adapter.
    pub fn with_extra_body(mut self, extra_body: Map<String, Value>) -> Self {
        self.extra_body = Some(extra_body);
        self
    }

    fn build_request(&self, messages: &[Message], tools: Vec<ToolDefinition>) -> ChatRequest {
        ChatRequest {
            model: self.model.clone(),
            messages: messages.to_vec(),
            tools,
            temperature: self.temperature,
            max_tokens: self.max_tokens,
            stream_usage: self.stream_usage,
            extra_body: self.extra_body.clone(),
        }
    }
}

#[async_trait]
impl ChatModel for OpenAiChatModel {
    async fn invoke(&self, messages: &[Message]) -> GraphResult<Message> {
        let req = self.build_request(messages, Vec::new());
        let resp = self.client.chat_completion(&req).await?;
        Ok(resp.message)
    }

    async fn invoke_with_context(
        &self,
        messages: &[Message],
        ctx: &ModelContext<'_>,
    ) -> GraphResult<Message> {
        Ok(self.invoke_response(messages, ctx).await?.message)
    }

    async fn invoke_response(
        &self,
        messages: &[Message],
        ctx: &ModelContext<'_>,
    ) -> GraphResult<ModelOutput> {
        let started = std::time::Instant::now();
        let resp = self
            .complete(messages, ctx)
            .await
            .map_err(|error| openai_graph_error(error, ctx.node))?;
        let mut output = build_model_output(resp);
        let usage_state = if output.usage.is_some() {
            ProviderUsageState::Known
        } else {
            ProviderUsageState::Unknown
        };
        let model = output.model.clone().unwrap_or_else(|| self.model.clone());
        output.provider_diagnostics = Some(ProviderDiagnostics {
            provider: "openai-compatible".into(),
            model,
            request_id: output.id.clone(),
            attempt: 1,
            status_code: Some(200),
            retryable: false,
            latency_ms: started.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
            finish_reason: output.finish_reason.clone(),
            usage_state,
            error_code: None,
            error_message: None,
        });
        Ok(output)
    }

    fn definition_provider(&self) -> &str {
        "openai-compatible"
    }

    fn definition_model_name(&self) -> &str {
        &self.model
    }
}

impl OpenAiChatModel {
    async fn complete(
        &self,
        messages: &[Message],
        ctx: &ModelContext<'_>,
    ) -> Result<ChatResponse, crate::error::OpenAiError> {
        let req = self.build_request(messages, ctx.tools.to_vec());
        let should_stream = self
            .force_stream
            .unwrap_or_else(|| ctx.writer.enabled(StreamMode::Messages));
        let cancel = ctx.writer.cancel_token().clone();

        if !should_stream {
            return self.client.chat_completion_with_cancel(&req, &cancel).await;
        }

        let metadata = json!({
            "node": ctx.node.as_str(),
            "model": self.model,
        });
        let resp = self
            .client
            .chat_completion_stream_with_cancel(&req, &cancel, |delta| {
                let chunk = match delta {
                    ChatDelta::Text(text) => json!({
                        "role": "assistant",
                        "delta": text,
                    }),
                    ChatDelta::Reasoning(reasoning) => json!({
                        "role": "assistant",
                        "reasoning_delta": reasoning,
                    }),
                    ChatDelta::ToolCall {
                        index,
                        id,
                        name,
                        arguments_delta,
                    } => json!({
                        "role": "assistant",
                        "tool_call_delta": {
                            "index": index,
                            "id": id,
                            "name": name,
                            "arguments_delta": arguments_delta,
                        }
                    }),
                    ChatDelta::FinishReason(_) => return,
                };
                ctx.writer.send_message(chunk, metadata.clone());
            })
            .await?;

        if let Some(usage) = &resp.usage {
            ctx.writer.send_message(
                json!({
                    "role": "assistant",
                    "finish_reason": resp.finish_reason,
                    "usage": usage,
                }),
                metadata,
            );
        }
        Ok(resp)
    }
}

fn openai_graph_error(error: OpenAiError, node: &NodeId) -> GraphError {
    match error {
        OpenAiError::Cancelled => GraphError::NodeCancelled {
            node: node.to_string(),
        },
        other => other.into(),
    }
}

fn build_model_output(resp: ChatResponse) -> ModelOutput {
    ModelOutput {
        message: resp.message,
        usage: resp.usage.map(|usage| ModelUsage {
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            total_tokens: usage.total_tokens,
            raw: usage.raw,
        }),
        finish_reason: resp.finish_reason,
        model: resp.model,
        id: resp.id,
        provider_diagnostics: None,
    }
}

fn build_chat_request_body(
    req: &ChatRequest,
    config: &OpenAiConfig,
    stream: bool,
) -> Result<Value, OpenAiError> {
    let model = req.model.trim();
    if model.is_empty() {
        return Err(OpenAiError::InvalidConfig("model must not be empty".into()));
    }

    let mut body = Map::new();
    body.insert("model".into(), json!(model));
    body.insert(
        "messages".into(),
        Value::Array(req.messages.iter().map(encode_message).collect()),
    );
    body.insert("stream".into(), Value::Bool(stream));

    if !req.tools.is_empty() {
        let encoded_tools: Vec<Value> = req
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    }
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(encoded_tools));
    }

    if let Some(temperature) = req.temperature.or(config.temperature) {
        body.insert("temperature".into(), json!(temperature));
    }
    if let Some(max_tokens) = req.max_tokens.or(config.max_tokens) {
        body.insert("max_tokens".into(), json!(max_tokens));
    }

    let include_usage = req.stream_usage.unwrap_or(config.stream_usage);
    if stream && include_usage {
        body.insert("stream_options".into(), json!({ "include_usage": true }));
    }

    for extra in [config.extra_body.as_ref(), req.extra_body.as_ref()]
        .into_iter()
        .flatten()
    {
        for (key, value) in extra {
            if key == "messages" || key == "stream" {
                continue;
            }
            body.insert(key.clone(), value.clone());
        }
    }

    Ok(Value::Object(body))
}

fn encode_message(message: &Message) -> Value {
    match message {
        Message::System { content } => json!({ "role": "system", "content": content }),
        Message::User { content } => json!({ "role": "user", "content": content }),
        Message::Assistant {
            content,
            tool_calls,
            reasoning_content,
        } => {
            let mut obj = Map::new();
            obj.insert("role".into(), json!("assistant"));
            obj.insert("content".into(), json!(content));
            if let Some(reasoning) = reasoning_content {
                obj.insert("reasoning_content".into(), json!(reasoning));
            }
            if !tool_calls.is_empty() {
                let encoded: Vec<Value> = tool_calls
                    .iter()
                    .map(|call| {
                        json!({
                            "id": call.id,
                            "type": "function",
                            "function": {
                                "name": call.name,
                                "arguments": call.arguments.to_string(),
                            }
                        })
                    })
                    .collect();
                obj.insert("tool_calls".into(), Value::Array(encoded));
            }
            Value::Object(obj)
        }
        Message::Tool {
            tool_call_id,
            content,
            ..
        } => {
            let content_str = match content {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            json!({
                "role": "tool",
                "tool_call_id": tool_call_id,
                "content": content_str,
            })
        }
    }
}

fn parse_chat_response(payload: &Value) -> Result<ChatResponse, OpenAiError> {
    if let Some(err_val) = payload.get("error").filter(|v| !v.is_null()) {
        return Err(in_body_error(err_val));
    }
    let choice = payload
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .ok_or_else(|| {
            OpenAiError::EmptyResponse("chat completion response contains no choices".into())
        })?;
    let raw_msg = choice.get("message").ok_or_else(|| {
        OpenAiError::EmptyResponse("chat completion choice is missing `message`".into())
    })?;

    let content = match raw_msg.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    let reasoning = extract_reasoning(raw_msg).map(str::to_owned);

    let mut tool_calls = Vec::new();
    if let Some(raw_calls) = raw_msg.get("tool_calls").and_then(Value::as_array) {
        for raw in raw_calls {
            let id = raw
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("call")
                .to_owned();
            let function = raw.get("function");
            let name = function
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .ok_or_else(|| OpenAiError::Decode("tool call is missing `function.name`".into()))?
                .to_owned();
            let arguments = parse_tool_arguments(function.and_then(|f| f.get("arguments")));
            tool_calls.push(ToolCall::new(id, name, arguments));
        }
    }

    let mut message = if tool_calls.is_empty() {
        Message::assistant(content)
    } else {
        Message::assistant_with_tool_calls(content, tool_calls)
    };
    if let Some(text) = reasoning
        && !text.is_empty()
    {
        message = message.with_reasoning_content(text);
    }

    Ok(ChatResponse {
        message,
        usage: payload.get("usage").and_then(TokenUsage::from_json),
        finish_reason: choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .map(str::to_owned),
        id: payload.get("id").and_then(Value::as_str).map(str::to_owned),
        model: payload
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

fn extract_reasoning(obj: &Value) -> Option<&str> {
    obj.get("reasoning_content")
        .and_then(Value::as_str)
        .or_else(|| obj.get("reasoning").and_then(Value::as_str))
}

fn parse_tool_arguments(raw: Option<&Value>) -> Value {
    match raw {
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                json!({})
            } else {
                serde_json::from_str(trimmed).unwrap_or_else(|_| Value::String(text.clone()))
            }
        }
        Some(Value::Null) | None => json!({}),
        Some(other) => other.clone(),
    }
}

fn in_body_error(err_val: &Value) -> OpenAiError {
    let message = err_val
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| err_val.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| err_val.to_string());
    let status = err_val
        .get("code")
        .and_then(Value::as_u64)
        .and_then(|code| u16::try_from(code).ok())
        .filter(|code| (400..=599).contains(code))
        .unwrap_or(502);
    OpenAiError::Http {
        status,
        message,
        body: Some(err_val.clone()),
    }
}

#[derive(Default)]
struct PartialToolCall {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
struct StreamAccumulator {
    content: String,
    reasoning: String,
    tool_calls: BTreeMap<usize, PartialToolCall>,
    last_usage: Option<TokenUsage>,
    finish_reason: Option<String>,
    id: Option<String>,
    model: Option<String>,
}

impl StreamAccumulator {
    fn push_data<F>(&mut self, data: &str, on_delta: &mut F) -> Result<(), OpenAiError>
    where
        F: FnMut(ChatDelta),
    {
        let payload: Value = serde_json::from_str(data)
            .map_err(|err| OpenAiError::Decode(format!("invalid SSE JSON chunk: {err}")))?;
        if let Some(err_val) = payload.get("error").filter(|v| !v.is_null()) {
            return Err(in_body_error(err_val));
        }
        if let Some(id) = payload.get("id").and_then(Value::as_str) {
            self.id = Some(id.to_owned());
        }
        if let Some(model) = payload.get("model").and_then(Value::as_str) {
            self.model = Some(model.to_owned());
        }
        // Overwrite (never sum) cumulative usage repeated by compatible gateways.
        if let Some(usage) = payload.get("usage").and_then(TokenUsage::from_json) {
            self.last_usage = Some(usage);
        }

        let Some(choice) = payload
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return Ok(());
        };

        if let Some(delta) = choice.get("delta") {
            if let Some(reasoning) = extract_reasoning(delta)
                && !reasoning.is_empty()
            {
                self.reasoning.push_str(reasoning);
                on_delta(ChatDelta::Reasoning(reasoning.to_owned()));
            }
            if let Some(text) = delta.get("content").and_then(Value::as_str)
                && !text.is_empty()
            {
                self.content.push_str(text);
                on_delta(ChatDelta::Text(text.to_owned()));
            }
            if let Some(raw_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for (pos, raw) in raw_calls.iter().enumerate() {
                    let index = raw
                        .get("index")
                        .and_then(Value::as_u64)
                        .and_then(|idx| usize::try_from(idx).ok())
                        .unwrap_or(pos);
                    let entry = self.tool_calls.entry(index).or_default();
                    let id = raw.get("id").and_then(Value::as_str).map(str::to_owned);
                    if let Some(ref id_part) = id {
                        entry.id.push_str(id_part);
                    }
                    let function = raw.get("function");
                    let name = function
                        .and_then(|f| f.get("name"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    if let Some(ref name_part) = name {
                        entry.name.push_str(name_part);
                    }
                    let arguments_delta = function
                        .and_then(|f| f.get("arguments"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    if let Some(ref args_part) = arguments_delta {
                        entry.arguments.push_str(args_part);
                    }
                    on_delta(ChatDelta::ToolCall {
                        index,
                        id,
                        name,
                        arguments_delta,
                    });
                }
            }
        }

        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(reason.to_owned());
            on_delta(ChatDelta::FinishReason(reason.to_owned()));
        }
        Ok(())
    }

    fn finish(self) -> ChatResponse {
        let tool_calls: Vec<ToolCall> = self
            .tool_calls
            .into_iter()
            .map(|(index, partial)| {
                let id = if partial.id.is_empty() {
                    format!("call-{index}")
                } else {
                    partial.id
                };
                let args = parse_tool_arguments(Some(&Value::String(partial.arguments)));
                ToolCall::new(id, partial.name, args)
            })
            .collect();

        let mut message = if tool_calls.is_empty() {
            Message::assistant(self.content)
        } else {
            Message::assistant_with_tool_calls(self.content, tool_calls)
        };
        if !self.reasoning.is_empty() {
            message = message.with_reasoning_content(self.reasoning);
        }

        ChatResponse {
            message,
            usage: self.last_usage,
            finish_reason: self.finish_reason,
            id: self.id,
            model: self.model,
        }
    }
}
