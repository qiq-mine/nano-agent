//! Model abstraction and graph model node.

use std::sync::Arc;

use async_trait::async_trait;
use nano_engine::{NodeContext, NodeError, NodeFn, NodeOutput, NodeResult, NodeSpec};
use nano_graph::GraphState;
use nano_stream::{CancellationToken, StreamWriter};
use nano_types::{NodeId, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::message::{ChatState, Message};
use crate::tool::{ToolDefinition, ToolRegistry};

/// Token usage reported by a model provider.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelUsage {
    /// Prompt / input token count.
    pub prompt_tokens: u64,
    /// Completion / output token count.
    pub completion_tokens: u64,
    /// Total token count.
    pub total_tokens: u64,
    /// Raw upstream usage object, when the provider supplied one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
}

impl ModelUsage {
    /// Adds token counts from another independent model call.
    pub fn accumulate(&mut self, other: &Self) {
        self.prompt_tokens = self.prompt_tokens.saturating_add(other.prompt_tokens);
        self.completion_tokens = self
            .completion_tokens
            .saturating_add(other.completion_tokens);
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens);
        self.raw = None;
    }
}

/// Whether a provider reported token usage for an attempt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderUsageState {
    /// The provider omitted usage, so token counts are unknown.
    #[default]
    Unknown,
    /// The provider reported usage, including an explicit zero count.
    Known,
}

/// One provider attempt's diagnostics. Credentials must never be included.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderDiagnostics {
    /// Provider label, such as `openai-compatible`, `anthropic`, or `local`.
    #[serde(default)]
    pub provider: String,
    /// Model identifier.
    #[serde(default)]
    pub model: String,
    /// Provider request / trace identifier when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// One-based attempt number.
    #[serde(default = "default_attempt")]
    pub attempt: u32,
    /// HTTP status code when an HTTP provider was used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    /// Whether the failure is considered safe to retry.
    #[serde(default)]
    pub retryable: bool,
    /// Attempt latency in milliseconds.
    #[serde(default)]
    pub latency_ms: u64,
    /// Provider finish reason when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    /// Whether usage was reported for this attempt.
    #[serde(default)]
    pub usage_state: ProviderUsageState,
    /// Stable error code for a failed attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// Redacted error message for a failed attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

fn default_attempt() -> u32 {
    1
}

/// Full model response, including optional usage and provider metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelOutput {
    /// Assistant message produced by the model.
    pub message: Message,
    /// Token usage when the provider reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ModelUsage>,
    /// Provider finish reason when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    /// Model identifier echoed by the provider when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Provider completion identifier when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Redacted diagnostics for the provider attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_diagnostics: Option<ProviderDiagnostics>,
}

impl ModelOutput {
    /// Wraps a message with no usage or provider metadata.
    pub fn new(message: Message) -> Self {
        Self {
            message,
            usage: None,
            finish_reason: None,
            model: None,
            id: None,
            provider_diagnostics: None,
        }
    }
}

/// Runtime metadata passed to [`ChatModel::invoke_with_context`].
pub struct ModelContext<'a> {
    /// Name of the graph node invoking the model.
    pub node: &'a NodeId,
    /// Definitions of tools registered alongside the model node.
    pub tools: &'a [ToolDefinition],
    /// Mode-aware stream writer for emitting token deltas.
    pub writer: &'a StreamWriter,
}

impl ModelContext<'_> {
    /// Returns the run's cooperative cancellation token.
    ///
    /// The token is carried by [`StreamWriter`] so existing model context
    /// construction stays source compatible. HTTP providers select on it while
    /// connecting, reading response bodies/SSE chunks, and waiting between
    /// retry attempts.
    pub fn cancel_token(&self) -> &CancellationToken {
        self.writer.cancel_token()
    }
}

/// Asynchronous conversational model.
#[async_trait]
pub trait ChatModel: Send + Sync {
    /// Produces the next assistant message from the current history.
    async fn invoke(&self, messages: &[Message]) -> Result<Message>;

    /// Produces the next assistant message with access to node metadata,
    /// registered tool definitions, and the stream writer.
    ///
    /// Implementations that do not need tool schemas or streaming inherit the
    /// default fallback to [`invoke`](Self::invoke).
    async fn invoke_with_context(
        &self,
        messages: &[Message],
        ctx: &ModelContext<'_>,
    ) -> Result<Message> {
        let _ = ctx;
        self.invoke(messages).await
    }

    /// Produces a full model response, including usage and provider metadata.
    ///
    /// The default implementation delegates to
    /// [`invoke_with_context`](Self::invoke_with_context) and wraps the message
    /// with empty metadata so existing models remain compatible.
    async fn invoke_response(
        &self,
        messages: &[Message],
        ctx: &ModelContext<'_>,
    ) -> Result<ModelOutput> {
        let message = self.invoke_with_context(messages, ctx).await?;
        Ok(ModelOutput::new(message))
    }

    /// Provider label recorded on the compiled agent definition.
    ///
    /// The default keeps existing models compatible. Changing the returned
    /// value produces a new definition hash.
    fn definition_provider(&self) -> &str {
        "unspecified"
    }

    /// Model name recorded on the compiled agent definition.
    fn definition_model_name(&self) -> &str {
        "unspecified"
    }

    /// Optional model pin recorded on the compiled agent definition.
    fn definition_model_pin(&self) -> Option<&str> {
        None
    }
}

/// Closure-backed model adapter.
pub struct FnModel<F> {
    func: F,
}

impl<F> FnModel<F> {
    /// Wraps a synchronous closure as a model.
    pub fn new(func: F) -> Self {
        Self { func }
    }
}

#[async_trait]
impl<F> ChatModel for FnModel<F>
where
    F: Fn(&[Message]) -> Result<Message> + Send + Sync,
{
    async fn invoke(&self, messages: &[Message]) -> Result<Message> {
        (self.func)(messages)
    }
}

/// Graph node invoking a [`ChatModel`] and appending its response.
#[derive(Clone)]
pub struct ModelNode {
    model: Arc<dyn ChatModel>,
    tools: Option<Arc<ToolRegistry>>,
}

impl ModelNode {
    /// Creates a model node sharing the given model.
    pub fn new<M>(model: M) -> Self
    where
        M: ChatModel + 'static,
    {
        Self {
            model: Arc::new(model),
            tools: None,
        }
    }

    /// Creates a model node from an already shared model.
    pub fn from_shared(model: Arc<dyn ChatModel>) -> Self {
        Self { model, tools: None }
    }

    /// Attaches a tool registry whose definitions are passed to
    /// [`ChatModel::invoke_with_context`].
    pub fn with_tools(mut self, registry: Arc<ToolRegistry>) -> Self {
        self.tools = Some(registry);
        self
    }

    /// Wraps this node as a named engine node specification.
    pub fn into_spec(self, name: impl Into<NodeId>) -> NodeSpec {
        NodeSpec::new(name, self)
    }
}

#[async_trait]
impl NodeFn for ModelNode {
    type State = Value;
    type Output = NodeOutput;

    async fn call(&self, ctx: &NodeContext, _input: Value) -> NodeResult<NodeOutput> {
        let state = ChatState::from_state(ctx.state())
            .map_err(|error| NodeError::failed(error.to_string()))?;
        let tools = self
            .tools
            .as_deref()
            .map(ToolRegistry::tool_definitions)
            .unwrap_or_default();
        let model_ctx = ModelContext {
            node: ctx.node(),
            tools: &tools,
            writer: ctx.writer(),
        };
        let response = match self
            .model
            .invoke_with_context(&state.messages, &model_ctx)
            .await
        {
            Ok(response) => response,
            Err(error) if error.error_code() == nano_types::ErrorCode::NodeCancelled => {
                return Err(NodeError::Cancelled);
            }
            Err(error) => return Err(NodeError::failed(error.to_string())),
        };
        Ok(NodeOutput::update("messages", json!(response)))
    }
}

impl std::fmt::Debug for ModelNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelNode").finish_non_exhaustive()
    }
}
