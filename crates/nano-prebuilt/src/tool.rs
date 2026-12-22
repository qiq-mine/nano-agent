//! Tool definitions, registry, and graph tool node.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nano_engine::{NodeContext, NodeError, NodeFn, NodeOutput, NodeResult, NodeSpec};
use nano_graph::GraphState;
use nano_stream::ToolStreamEvent;
use nano_types::{GraphError, NodeId, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::descriptor::{ExecutionLocation, ToolDescriptor};
use crate::journal::{ToolJournal, ToolJournalLookup};
use crate::message::{ChatState, Message, ToolCall};

/// Serializable schema description of a registered tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// Registered tool name.
    pub name: String,
    /// Human-readable tool description.
    pub description: String,
    /// JSON Schema describing the tool's input arguments object.
    pub parameters: Value,
}

/// Asynchronous tool callable by a [`ToolNode`].
#[async_trait]
pub trait Tool: Send + Sync {
    /// Registered name used in tool calls.
    fn name(&self) -> &str;

    /// Human-readable description exposed in tool definitions.
    fn description(&self) -> &str {
        ""
    }

    /// JSON Schema describing the arguments accepted by this tool.
    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    /// Structured descriptor used by Policy v2.
    ///
    /// The default marks effects as undeclared, which Policy v2 treats as
    /// `exec` plus `external`.
    fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor::undeclared(self.name(), self.description(), self.parameters())
    }

    /// Executes the tool with JSON arguments.
    async fn call(&self, arguments: Value) -> Result<Value>;

    /// Executes the tool with graph runtime context.
    ///
    /// The default implementation ignores `ctx` and wraps [`call`](Self::call)
    /// in a successful [`ToolOutput`].
    async fn call_with_context(
        &self,
        arguments: Value,
        ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput> {
        let _ = ctx;
        self.call(arguments).await.map(ToolOutput::ok)
    }

    /// Executes the tool as a graph node call, preserving interrupts.
    ///
    /// The default implementation delegates to
    /// [`call_with_context`](Self::call_with_context) and maps failures to
    /// [`NodeError::failed`]. Tools that pause the graph should override this
    /// method and call [`NodeContext::interrupt`].
    async fn call_node(&self, arguments: Value, ctx: &ToolContext<'_>) -> NodeResult<ToolOutput> {
        match self.call_with_context(arguments, ctx).await {
            Ok(output) => Ok(output),
            Err(GraphError::NodeCancelled { .. }) => Err(NodeError::Cancelled),
            Err(error) => Err(NodeError::failed(error.to_string())),
        }
    }
}

/// Optional artifact metadata produced by a tool call.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolArtifact {
    /// Artifact name.
    pub name: String,
    /// Artifact kind, such as `file` or `image`.
    pub kind: String,
    /// Optional filesystem or virtual path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Additional artifact metadata.
    #[serde(default)]
    pub metadata: Value,
}

/// Runtime context passed to [`Tool::call_with_context`] and [`Tool::call_node`].
pub struct ToolContext<'a> {
    /// Identifier of the current tool call.
    pub tool_call_id: &'a str,
    /// Graph node executing the tool call.
    pub node: &'a NodeId,
    /// Node context providing state, store, writer, and interrupt helpers.
    pub node_ctx: &'a NodeContext,
    /// Remaining timeout budget for this call, when a timeout is configured.
    pub remaining_timeout: Option<Duration>,
    /// Zero-based index of this call in the current model attempt.
    pub tool_call_index: u32,
}

impl ToolContext<'_> {
    /// Returns the run cancellation token shared with the graph and worker.
    ///
    /// A cancelled token can come from an explicit run cancel, a dropped
    /// stream/client, or a stale worker lease. Tools with side effects should
    /// check this before starting new work and before committing results.
    pub fn cancel_token(&self) -> &nano_stream::CancellationToken {
        self.node_ctx.cancel_token()
    }

    /// Returns `true` when the run has been cancelled or fenced stale.
    pub fn is_cancelled(&self) -> bool {
        self.node_ctx.is_cancelled()
    }

    /// Fails closed when cancellation was requested before a side effect.
    pub fn ensure_active(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(GraphError::NodeCancelled {
                node: self.node.to_string(),
            })
        } else {
            Ok(())
        }
    }
}

/// Structured result returned by a context-aware tool call.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// JSON content returned to the model.
    pub content: Value,
    /// Optional artifacts that should not be stuffed into model context.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<ToolArtifact>,
    /// Additional graph channel updates produced by the tool.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub state_updates: BTreeMap<String, Value>,
    /// Whether this result represents an error.
    #[serde(default)]
    pub is_error: bool,
}

impl ToolOutput {
    /// Creates a successful tool result.
    pub fn ok(content: Value) -> Self {
        Self {
            content,
            artifacts: Vec::new(),
            state_updates: BTreeMap::new(),
            is_error: false,
        }
    }

    /// Creates an error tool result with a message payload.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: json!({ "error": message.into() }),
            artifacts: Vec::new(),
            state_updates: BTreeMap::new(),
            is_error: true,
        }
    }

    /// Attaches an artifact to this result.
    pub fn with_artifact(mut self, artifact: ToolArtifact) -> Self {
        self.artifacts.push(artifact);
        self
    }

    /// Records a graph channel update produced by this tool.
    pub fn with_state_update(mut self, channel: impl Into<String>, value: Value) -> Self {
        self.state_updates.insert(channel.into(), value);
        self
    }
}

/// Synchronous closure-backed tool adapter.
pub struct FnTool<F> {
    name: String,
    description: String,
    parameters: Value,
    descriptor: Option<ToolDescriptor>,
    func: F,
}

impl<F> FnTool<F> {
    /// Wraps a synchronous closure as a tool.
    pub fn new(name: impl Into<String>, description: impl Into<String>, func: F) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters: json!({ "type": "object", "properties": {} }),
            descriptor: None,
            func,
        }
    }

    /// Sets the JSON Schema describing the arguments accepted by this tool.
    pub fn with_parameters(mut self, parameters: Value) -> Self {
        self.parameters = parameters;
        self
    }

    /// Sets the structured descriptor declared at registration.
    pub fn with_descriptor(mut self, descriptor: ToolDescriptor) -> Self {
        self.descriptor = Some(descriptor);
        self
    }

    /// Declares where this tool runs.
    pub fn with_execution_location(mut self, location: ExecutionLocation) -> Self {
        let mut descriptor = self.descriptor.take().unwrap_or_else(|| {
            ToolDescriptor::undeclared(&self.name, &self.description, self.parameters.clone())
        });
        descriptor.execution_location = location;
        self.descriptor = Some(descriptor);
        self
    }
}

#[async_trait]
impl<F> Tool for FnTool<F>
where
    F: Fn(Value) -> Result<Value> + Send + Sync,
{
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> Value {
        self.parameters.clone()
    }

    fn descriptor(&self) -> ToolDescriptor {
        let mut descriptor = self.descriptor.clone().unwrap_or_else(|| {
            ToolDescriptor::undeclared(self.name(), self.description(), self.parameters())
        });
        descriptor.name = self.name.clone();
        descriptor.description = self.description.clone();
        descriptor.parameters = self.parameters.clone();
        descriptor
    }

    async fn call(&self, arguments: Value) -> Result<Value> {
        (self.func)(arguments)
    }
}

/// Name-indexed collection of tools.
#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl ToolRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a tool, replacing any existing tool with the same name.
    pub fn insert(&mut self, tool: Arc<dyn Tool>) -> &mut Self {
        self.tools.insert(tool.name().to_owned(), tool);
        self
    }

    /// Registers an owned tool, replacing any existing tool with the same name.
    pub fn register<T>(&mut self, tool: T) -> &mut Self
    where
        T: Tool + 'static,
    {
        self.insert(Arc::new(tool))
    }

    /// Builder-style registration.
    pub fn with_tool<T>(mut self, tool: T) -> Self
    where
        T: Tool + 'static,
    {
        self.register(tool);
        self
    }

    /// Looks up a tool by name.
    pub fn get(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.tools.get(name)
    }

    /// Returns registered tool names in sorted order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.tools.keys().map(String::as_str)
    }

    /// Returns `true` when no tools are registered.
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Returns typed definitions for all registered tools.
    pub fn tool_definitions(&self) -> Vec<ToolDefinition> {
        self.tools
            .values()
            .map(|tool| ToolDefinition {
                name: tool.name().to_owned(),
                description: tool.description().to_owned(),
                parameters: tool.parameters(),
            })
            .collect()
    }

    /// Returns JSON descriptions for all registered tools.
    pub fn definitions(&self) -> Vec<Value> {
        self.tools
            .values()
            .map(|tool| {
                json!({
                    "name": tool.name(),
                    "description": tool.description(),
                    "parameters": tool.parameters(),
                })
            })
            .collect()
    }

    /// Invokes a registered tool by name.
    pub async fn invoke(&self, name: &str, arguments: Value) -> Result<Value> {
        let Some(tool) = self.tools.get(name) else {
            return Err(GraphError::InvalidGraph(format!("unknown tool `{name}`")));
        };
        tool.call(arguments).await
    }
}

/// Graph node that executes tool calls from the last assistant message.
#[derive(Clone)]
pub struct ToolNode {
    registry: Arc<ToolRegistry>,
    concurrency: usize,
    tool_timeout: Option<Duration>,
    journal: Option<Arc<dyn ToolJournal>>,
}

impl ToolNode {
    /// Creates a tool node sharing the given registry.
    pub fn new(registry: ToolRegistry) -> Self {
        Self::from_shared(Arc::new(registry))
    }

    /// Creates a tool node from an already shared registry.
    pub fn from_shared(registry: Arc<ToolRegistry>) -> Self {
        Self {
            registry,
            concurrency: 1,
            tool_timeout: None,
            journal: None,
        }
    }

    /// Consults `journal` before executing each tool call.
    pub fn with_journal(mut self, journal: Arc<dyn ToolJournal>) -> Self {
        self.journal = Some(journal);
        self
    }

    /// Sets the maximum number of tool calls executed concurrently.
    ///
    /// Values of `0` are treated as `1` to preserve deterministic sequential
    /// execution by default.
    pub fn with_concurrency(mut self, max: usize) -> Self {
        self.concurrency = max.max(1);
        self
    }

    /// Sets a per-tool timeout. Timed-out calls become structured error results.
    pub fn with_tool_timeout(mut self, timeout: Duration) -> Self {
        self.tool_timeout = Some(timeout);
        self
    }

    /// Returns the registry used by this node.
    pub fn registry(&self) -> &ToolRegistry {
        &self.registry
    }

    /// Wraps this node as a named engine node specification.
    pub fn into_spec(self, name: impl Into<NodeId>) -> NodeSpec {
        NodeSpec::new(name, self)
    }
}

#[async_trait]
impl NodeFn for ToolNode {
    type State = Value;
    type Output = NodeOutput;

    async fn call(&self, ctx: &NodeContext, _input: Value) -> NodeResult<NodeOutput> {
        let state = ChatState::from_state(ctx.state())
            .map_err(|error| NodeError::failed(error.to_string()))?;
        let calls = state.tool_calls().to_vec();
        if calls.is_empty() {
            return Ok(NodeOutput::new());
        }

        let outcome = execute_calls(
            Arc::clone(&self.registry),
            ctx,
            &calls,
            if ctx.resumed() { 1 } else { self.concurrency },
            self.tool_timeout,
            self.journal.clone(),
        )
        .await?;

        if !outcome.interrupts.is_empty() {
            let mut node_output = NodeOutput::new();
            for interrupt in outcome.interrupts {
                node_output = node_output.with_interrupt(interrupt);
            }
            return Ok(node_output);
        }

        let results = outcome.results;
        let mut messages = Vec::with_capacity(results.len());
        let mut merged_updates: BTreeMap<String, Value> = BTreeMap::new();
        for (call, output) in calls.iter().zip(results) {
            if output.state_updates.contains_key("messages") {
                return Err(NodeError::failed(
                    "tool state_updates must not overwrite the messages channel",
                ));
            }
            for (channel, value) in output.state_updates {
                merged_updates.insert(channel, value);
            }
            messages.push(Message::tool(
                call.id.clone(),
                call.name.clone(),
                output.content,
            ));
        }

        let mut node_output = NodeOutput::update("messages", json!(messages));
        for (channel, value) in merged_updates {
            node_output = node_output.with_update(channel, value);
        }
        Ok(node_output)
    }
}

struct ExecuteOutcome {
    results: Vec<ToolOutput>,
    interrupts: Vec<nano_types::Interrupt>,
}

async fn execute_calls(
    registry: Arc<ToolRegistry>,
    ctx: &NodeContext,
    calls: &[ToolCall],
    concurrency: usize,
    tool_timeout: Option<Duration>,
    journal: Option<Arc<dyn ToolJournal>>,
) -> NodeResult<ExecuteOutcome> {
    let semaphore = Arc::new(Semaphore::new(concurrency.max(1)));
    let mut join_set = JoinSet::new();
    for (index, call) in calls.iter().cloned().enumerate() {
        let registry = Arc::clone(&registry);
        let ctx = ctx.clone();
        let semaphore = Arc::clone(&semaphore);
        let journal = journal.clone();
        join_set.spawn(async move {
            let permit = semaphore
                .acquire_owned()
                .await
                .map_err(|_| NodeError::failed("tool concurrency semaphore closed"))?;
            let result = run_one_call(
                &registry,
                &ctx,
                &call,
                index as u32,
                tool_timeout,
                journal.clone(),
            )
            .await;
            drop(permit);
            match result {
                Ok(output) => Ok((index, Ok(output))),
                Err(error) => Ok((index, Err(error))),
            }
        });
    }

    let mut ordered = vec![None; calls.len()];
    let mut interrupts = Vec::new();
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok(Ok((index, Ok(output)))) => ordered[index] = Some(output),
            Ok(Ok((index, Err(NodeError::Interrupted(interrupt))))) => {
                interrupts.push((index, interrupt));
            }
            Ok(Ok((_, Err(error)))) => {
                join_set.abort_all();
                return Err(error);
            }
            Ok(Err(error)) => {
                join_set.abort_all();
                return Err(error);
            }
            Err(error) => {
                join_set.abort_all();
                return Err(NodeError::failed(format!("tool task failed: {error}")));
            }
        }
    }
    if !interrupts.is_empty() {
        interrupts.sort_by_key(|(index, _)| *index);
        return Ok(ExecuteOutcome {
            results: Vec::new(),
            interrupts: interrupts
                .into_iter()
                .map(|(_, interrupt)| interrupt)
                .collect(),
        });
    }

    let results = ordered
        .into_iter()
        .map(|output| output.ok_or_else(|| NodeError::failed("missing tool result")))
        .collect::<NodeResult<Vec<_>>>()?;
    Ok(ExecuteOutcome {
        results,
        interrupts: Vec::new(),
    })
}

/// Ensures a started journal call becomes `unknown` if the future is dropped
/// by graph cancellation before it can clean up explicitly.
struct StartedCallGuard {
    journal: Option<Arc<dyn ToolJournal>>,
    ctx: NodeContext,
    call: ToolCall,
    tool_call_index: u32,
    active: bool,
}

impl StartedCallGuard {
    fn new(
        journal: Option<Arc<dyn ToolJournal>>,
        ctx: &NodeContext,
        call: &ToolCall,
        tool_call_index: u32,
    ) -> Self {
        let active = journal.is_some();
        Self {
            journal,
            ctx: ctx.clone(),
            call: call.clone(),
            tool_call_index,
            active,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }

    async fn mark_unknown(&mut self) -> Result<()> {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        if let Some(journal) = &self.journal {
            journal
                .mark_unknown(&self.ctx, &self.call, self.tool_call_index)
                .await?;
        }
        Ok(())
    }
}

impl Drop for StartedCallGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let Some(journal) = self.journal.clone() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let ctx = self.ctx.clone();
        let call = self.call.clone();
        let index = self.tool_call_index;
        runtime.spawn(async move {
            let _ = journal.mark_unknown(&ctx, &call, index).await;
        });
    }
}

async fn run_one_call(
    registry: &ToolRegistry,
    ctx: &NodeContext,
    call: &ToolCall,
    tool_call_index: u32,
    tool_timeout: Option<Duration>,
    journal: Option<Arc<dyn ToolJournal>>,
) -> NodeResult<ToolOutput> {
    if ctx.is_cancelled() {
        return Err(NodeError::Cancelled);
    }
    let mut started = false;
    if let Some(journal) = journal.as_deref() {
        match journal
            .lookup(ctx, call, tool_call_index)
            .await
            .map_err(|error| NodeError::failed(error.to_string()))?
        {
            ToolJournalLookup::Replay(output) => return Ok(output),
            ToolJournalLookup::Unknown { execution_id } => {
                return Ok(ToolOutput {
                    content: json!({
                        "error": format!("unknown outcome for execution `{execution_id}`"),
                        "error_code": "UNKNOWN_OUTCOME",
                    }),
                    artifacts: Vec::new(),
                    state_updates: BTreeMap::new(),
                    is_error: true,
                });
            }
            ToolJournalLookup::Proceed => {
                if ctx.is_cancelled() {
                    journal
                        .mark_cancelled(ctx, call, tool_call_index)
                        .await
                        .map_err(|error| NodeError::failed(error.to_string()))?;
                    return Err(NodeError::Cancelled);
                }
                journal
                    .mark_started(ctx, call, tool_call_index)
                    .await
                    .map_err(|error| NodeError::failed(error.to_string()))?;
                started = true;
            }
        }
    }
    if ctx.is_cancelled() {
        if let Some(journal) = journal.as_deref() {
            if started {
                let _ = journal.mark_unknown(ctx, call, tool_call_index).await;
            } else {
                let _ = journal.mark_cancelled(ctx, call, tool_call_index).await;
            }
        }
        return Err(NodeError::Cancelled);
    }
    let mut guard = StartedCallGuard::new(
        if started { journal.clone() } else { None },
        ctx,
        call,
        tool_call_index,
    );
    ctx.writer().send_tool(ToolStreamEvent::ToolStarted {
        tool_call_id: call.id.clone(),
        tool_name: call.name.clone(),
        input: Some(call.arguments.clone()),
    });

    let Some(tool) = registry.get(&call.name) else {
        let output = ToolOutput::error(format!("unknown tool `{}`", call.name));
        ctx.writer().send_tool(ToolStreamEvent::ToolError {
            tool_call_id: call.id.clone(),
            message: format!("unknown tool `{}`", call.name),
        });
        if let Some(journal) = journal.as_deref() {
            journal
                .mark_finished(ctx, call, tool_call_index, &output)
                .await
                .map_err(|error| NodeError::failed(error.to_string()))?;
        }
        guard.disarm();
        return Ok(output);
    };

    let tool_ctx = ToolContext {
        tool_call_id: &call.id,
        node: ctx.node(),
        node_ctx: ctx,
        remaining_timeout: tool_timeout,
        tool_call_index,
    };

    let call_fut = tool.call_node(call.arguments.clone(), &tool_ctx);
    let result = if let Some(timeout) = tool_timeout {
        let timed = tokio::select! {
            biased;
            () = ctx.cancel_token().cancelled() => None,
            timed = tokio::time::timeout(timeout, call_fut) => Some(timed),
        };
        match timed {
            None => {
                let _ = guard.mark_unknown().await;
                return Err(NodeError::Cancelled);
            }
            Some(Ok(result)) => result,
            Some(Err(_)) => {
                let message = format!("tool `{}` timed out after {timeout:?}", call.name);
                ctx.writer().send_tool(ToolStreamEvent::ToolError {
                    tool_call_id: call.id.clone(),
                    message: message.clone(),
                });
                if journal.is_some() {
                    guard
                        .mark_unknown()
                        .await
                        .map_err(|error| NodeError::failed(error.to_string()))?;
                    return Ok(ToolOutput {
                        content: json!({
                            "error": message,
                            "error_code": "UNKNOWN_OUTCOME",
                        }),
                        artifacts: Vec::new(),
                        state_updates: BTreeMap::new(),
                        is_error: true,
                    });
                }
                return Ok(ToolOutput::error(message));
            }
        }
    } else {
        tokio::select! {
            biased;
            () = ctx.cancel_token().cancelled() => {
                let _ = guard.mark_unknown().await;
                return Err(NodeError::Cancelled);
            }
            result = call_fut => result,
        }
    };

    match result {
        Ok(output) => {
            if ctx.is_cancelled() {
                let _ = guard.mark_unknown().await;
                return Err(NodeError::Cancelled);
            }
            if output.content.get("error_code").and_then(Value::as_str) == Some("UNKNOWN_OUTCOME") {
                guard
                    .mark_unknown()
                    .await
                    .map_err(|error| NodeError::failed(error.to_string()))?;
                guard.disarm();
                let message = output
                    .content
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown outcome")
                    .to_owned();
                ctx.writer().send_tool(ToolStreamEvent::ToolError {
                    tool_call_id: call.id.clone(),
                    message,
                });
                return Ok(output);
            }
            if let Some(journal) = journal.as_deref() {
                journal
                    .mark_finished(ctx, call, tool_call_index, &output)
                    .await
                    .map_err(|error| NodeError::failed(error.to_string()))?;
            }
            guard.disarm();
            if output.is_error {
                let message = output
                    .content
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("tool error")
                    .to_owned();
                ctx.writer().send_tool(ToolStreamEvent::ToolError {
                    tool_call_id: call.id.clone(),
                    message,
                });
            } else {
                ctx.writer().send_tool(ToolStreamEvent::ToolFinished {
                    tool_call_id: call.id.clone(),
                    output: output.content.clone(),
                });
            }
            Ok(output)
        }
        Err(NodeError::Interrupted(interrupt)) => {
            guard.disarm();
            Err(NodeError::Interrupted(interrupt))
        }
        Err(NodeError::Cancelled) => {
            let _ = guard.mark_unknown().await;
            Err(NodeError::Cancelled)
        }
        Err(_) if ctx.is_cancelled() => {
            let _ = guard.mark_unknown().await;
            Err(NodeError::Cancelled)
        }
        Err(error) => {
            let message = error.to_string();
            ctx.writer().send_tool(ToolStreamEvent::ToolError {
                tool_call_id: call.id.clone(),
                message: message.clone(),
            });
            let output = ToolOutput::error(message);
            if let Some(journal) = journal.as_deref() {
                journal
                    .mark_finished(ctx, call, tool_call_index, &output)
                    .await
                    .map_err(|error| NodeError::failed(error.to_string()))?;
            }
            guard.disarm();
            Ok(output)
        }
    }
}

impl std::fmt::Debug for ToolNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolNode")
            .field("tools", &self.registry.names().collect::<Vec<_>>())
            .field("concurrency", &self.concurrency)
            .field("tool_timeout", &self.tool_timeout)
            .field("journal", &self.journal.is_some())
            .finish()
    }
}
