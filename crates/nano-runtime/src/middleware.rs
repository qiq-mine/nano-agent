//! Composable middleware protocol and ordered execution stack.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use nano_engine::{NodeContext, NodeResult};
use nano_prebuilt::{ModelOutput, Tool, ToolCall, ToolContext, ToolDefinition, ToolOutput};
use nano_types::{Result, StreamEnvelope};
use serde_json::Value;

use crate::provenance::ContentSource;
use crate::state::{HarnessState, MessageDelta};

/// Runtime context shared by middleware hooks.
pub struct HarnessContext<'a> {
    /// Graph node context for the current step.
    pub node_ctx: &'a NodeContext,
    /// Current harness state snapshot.
    pub state: &'a HarnessState,
    /// Optional conversation thread identifier.
    pub thread_id: Option<&'a str>,
}

/// Mutable model request assembled before a model call.
#[derive(Clone, Debug, Default)]
pub struct ModelCallRequest {
    /// Messages sent to the model.
    pub messages: Vec<nano_prebuilt::Message>,
    /// Tool definitions exposed to the model.
    pub tools: Vec<ToolDefinition>,
    /// System prompt fragments contributed by middleware.
    pub system_prompts: Vec<String>,
}

/// State mutations collected after model or tool hooks.
#[derive(Clone, Debug, Default)]
pub struct StateUpdates {
    /// Message history mutations.
    pub message_deltas: Vec<MessageDelta>,
    /// Other channel updates.
    pub channel_updates: BTreeMap<String, Value>,
}

/// Decision returned by [`Middleware::before_tool`].
#[derive(Clone, Debug)]
pub enum ToolGate {
    /// Continue executing the tool.
    Proceed,
    /// Skip tool execution and use this result.
    ShortCircuit(ToolOutput),
}

/// Input presented at the session boundary.
#[derive(Clone, Debug)]
pub struct InputEvent {
    /// Raw input text.
    pub text: String,
    /// Declared content source.
    pub source: ContentSource,
}

/// Output presented before it is committed to the client.
#[derive(Clone, Debug)]
pub struct OutputEvent {
    /// Output text or serialized payload.
    pub text: String,
    /// Declared content source.
    pub source: ContentSource,
}

/// Context for input, output, and event guardrail hooks.
pub struct BoundaryContext<'a> {
    /// Session identifier, when known.
    pub session_id: Option<&'a str>,
    /// Current harness state snapshot.
    pub state: &'a HarnessState,
}

/// Composable unit of harness behavior.
#[async_trait]
pub trait Middleware: Send + Sync {
    /// Stable middleware name.
    fn name(&self) -> &str;

    /// Tools contributed by this middleware.
    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        Vec::new()
    }

    /// Optional system prompt fragment.
    fn system_prompt(&self, _ctx: &HarnessContext<'_>) -> Option<String> {
        None
    }

    /// Hook invoked before a model call.
    async fn before_model(
        &self,
        _ctx: &HarnessContext<'_>,
        _req: &mut ModelCallRequest,
    ) -> Result<()> {
        Ok(())
    }

    /// Hook invoked after a model call.
    async fn after_model(
        &self,
        _ctx: &HarnessContext<'_>,
        _output: &mut ModelOutput,
        _updates: &mut StateUpdates,
    ) -> Result<()> {
        Ok(())
    }

    /// Hook invoked before a tool call.
    async fn before_tool(
        &self,
        _ctx: &ToolContext<'_>,
        _call: &mut ToolCall,
    ) -> NodeResult<ToolGate> {
        Ok(ToolGate::Proceed)
    }

    /// Hook invoked after a tool call.
    async fn after_tool(
        &self,
        _ctx: &ToolContext<'_>,
        _call: &ToolCall,
        _output: &mut ToolOutput,
    ) -> Result<()> {
        Ok(())
    }

    /// Hook invoked before session input is accepted.
    ///
    /// Guardrails must be safe to run more than once for cancel, reconnect, and
    /// restore checks.
    async fn before_input(
        &self,
        _ctx: &BoundaryContext<'_>,
        _input: &mut InputEvent,
    ) -> Result<()> {
        Ok(())
    }

    /// Hook invoked before output is released to the client.
    async fn before_output(
        &self,
        _ctx: &BoundaryContext<'_>,
        _output: &mut OutputEvent,
    ) -> Result<()> {
        Ok(())
    }

    /// Hook invoked for each stream envelope.
    async fn on_event(&self, _ctx: &BoundaryContext<'_>, _event: &StreamEnvelope) -> Result<()> {
        Ok(())
    }
}

/// Ordered middleware collection.
#[derive(Clone, Default)]
pub struct MiddlewareStack {
    middlewares: Vec<Arc<dyn Middleware>>,
}

impl MiddlewareStack {
    /// Creates an empty stack.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a middleware.
    pub fn push<M>(&mut self, middleware: M)
    where
        M: Middleware + 'static,
    {
        self.middlewares.push(Arc::new(middleware));
    }

    /// Appends a shared middleware.
    pub fn push_shared(&mut self, middleware: Arc<dyn Middleware>) {
        self.middlewares.push(middleware);
    }

    /// Inserts a middleware at the front of the stack.
    pub fn push_front<M>(&mut self, middleware: M)
    where
        M: Middleware + 'static,
    {
        self.middlewares.insert(0, Arc::new(middleware));
    }

    /// Returns registered middleware in insertion order.
    pub fn middlewares(&self) -> &[Arc<dyn Middleware>] {
        &self.middlewares
    }

    /// Returns middleware names in registration order.
    pub fn names(&self) -> Vec<String> {
        self.middlewares
            .iter()
            .map(|middleware| middleware.name().to_owned())
            .collect()
    }

    /// Collects tools from every middleware in registration order.
    pub fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.middlewares
            .iter()
            .flat_map(|middleware| middleware.tools())
            .collect()
    }

    /// Collects system prompt fragments in registration order.
    pub fn system_prompts(&self, ctx: &HarnessContext<'_>) -> Vec<String> {
        self.middlewares
            .iter()
            .filter_map(|middleware| middleware.system_prompt(ctx))
            .collect()
    }

    /// Runs `before_model` in registration order.
    pub async fn before_model(
        &self,
        ctx: &HarnessContext<'_>,
        req: &mut ModelCallRequest,
    ) -> Result<()> {
        for middleware in &self.middlewares {
            middleware.before_model(ctx, req).await?;
        }
        Ok(())
    }

    /// Runs `after_model` in reverse registration order.
    pub async fn after_model(
        &self,
        ctx: &HarnessContext<'_>,
        output: &mut ModelOutput,
        updates: &mut StateUpdates,
    ) -> Result<()> {
        for middleware in self.middlewares.iter().rev() {
            middleware.after_model(ctx, output, updates).await?;
        }
        Ok(())
    }

    /// Runs `before_tool` in registration order, stopping on short-circuit.
    pub async fn before_tool(
        &self,
        ctx: &ToolContext<'_>,
        call: &mut ToolCall,
    ) -> NodeResult<ToolGate> {
        for middleware in &self.middlewares {
            match middleware.before_tool(ctx, call).await? {
                ToolGate::Proceed => {}
                short => return Ok(short),
            }
        }
        Ok(ToolGate::Proceed)
    }

    /// Runs `after_tool` in reverse registration order.
    pub async fn after_tool(
        &self,
        ctx: &ToolContext<'_>,
        call: &ToolCall,
        output: &mut ToolOutput,
    ) -> Result<()> {
        for middleware in self.middlewares.iter().rev() {
            middleware.after_tool(ctx, call, output).await?;
        }
        Ok(())
    }

    /// Runs `before_input` in registration order.
    pub async fn before_input(
        &self,
        ctx: &BoundaryContext<'_>,
        input: &mut InputEvent,
    ) -> Result<()> {
        for middleware in &self.middlewares {
            middleware.before_input(ctx, input).await?;
        }
        Ok(())
    }

    /// Runs `before_output` in reverse registration order.
    pub async fn before_output(
        &self,
        ctx: &BoundaryContext<'_>,
        output: &mut OutputEvent,
    ) -> Result<()> {
        for middleware in self.middlewares.iter().rev() {
            middleware.before_output(ctx, output).await?;
        }
        Ok(())
    }

    /// Runs `on_event` in registration order.
    pub async fn on_event(&self, ctx: &BoundaryContext<'_>, event: &StreamEnvelope) -> Result<()> {
        for middleware in &self.middlewares {
            middleware.on_event(ctx, event).await?;
        }
        Ok(())
    }
}
