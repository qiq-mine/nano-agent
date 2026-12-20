//! Tool definitions, registry, and graph tool node.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use nano_agent_engine::{NodeContext, NodeError, NodeFn, NodeOutput, NodeResult, NodeSpec};
use nano_agent_graph::GraphState;
use nano_agent_types::{GraphError, NodeId, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::message::{ChatState, Message};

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

    /// Executes the tool with JSON arguments.
    async fn call(&self, arguments: Value) -> Result<Value>;
}

/// Synchronous closure-backed tool adapter.
pub struct FnTool<F> {
    name: String,
    description: String,
    parameters: Value,
    func: F,
}

impl<F> FnTool<F> {
    /// Wraps a synchronous closure as a tool.
    pub fn new(name: impl Into<String>, description: impl Into<String>, func: F) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters: json!({ "type": "object", "properties": {} }),
            func,
        }
    }

    /// Sets the JSON Schema describing the arguments accepted by this tool.
    pub fn with_parameters(mut self, parameters: Value) -> Self {
        self.parameters = parameters;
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
}

impl ToolNode {
    /// Creates a tool node sharing the given registry.
    pub fn new(registry: ToolRegistry) -> Self {
        Self {
            registry: Arc::new(registry),
        }
    }

    /// Creates a tool node from an already shared registry.
    pub fn from_shared(registry: Arc<ToolRegistry>) -> Self {
        Self { registry }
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
        let calls = state.tool_calls();
        if calls.is_empty() {
            return Ok(NodeOutput::new());
        }
        let mut outputs = Vec::with_capacity(calls.len());
        for call in calls {
            let content = match self
                .registry
                .invoke(&call.name, call.arguments.clone())
                .await
            {
                Ok(value) => value,
                Err(error) => json!({ "error": error.to_string() }),
            };
            outputs.push(Message::tool(call.id.clone(), call.name.clone(), content));
        }
        Ok(NodeOutput::update("messages", json!(outputs)))
    }
}

impl std::fmt::Debug for ToolNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolNode")
            .field("tools", &self.registry.names().collect::<Vec<_>>())
            .finish()
    }
}
