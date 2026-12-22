//! Helpers that call a compiled chat graph as a tool or nested node.

use nano_engine::NodeError;
use nano_graph::CompiledGraph;
use nano_types::constants::INTERRUPT;
use nano_types::{GraphError, Result, RunnableConfig};
use serde_json::{Value, json};

use crate::message::{ChatState, Message};
use crate::tool::{Tool, ToolContext, ToolOutput};

/// Invokes `graph` once and rejects a paused run.
///
/// Nested `invoke` does not lift child interrupts into the parent graph. When
/// the child returns [`INTERRUPT`], this helper fails so callers do not write
/// the interrupt payload back as successful state. Use a subgraph node when
/// the child must pause and resume with the parent.
pub async fn invoke_once<S>(
    graph: &CompiledGraph<S>,
    input: Value,
    config: &RunnableConfig,
) -> Result<Value> {
    let output = graph.invoke(input, config).await?;
    reject_interrupt(&output)?;
    Ok(output)
}

/// [`Tool`] that runs a compiled [`ChatState`] graph to completion.
///
/// Tool calls cannot surface graph interrupts. If the child graph pauses,
/// [`Tool::call`] returns [`GraphError::Interrupt`].
#[derive(Clone)]
pub struct AgentTool {
    name: String,
    description: String,
    parameters: Value,
    graph: CompiledGraph<ChatState>,
    config: RunnableConfig,
}

impl AgentTool {
    /// Wraps `graph` as a tool named `name`.
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        graph: CompiledGraph<ChatState>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters: default_parameters(),
            graph,
            config: RunnableConfig::new(),
        }
    }

    /// Replaces the JSON Schema advertised for this tool.
    pub fn with_parameters(mut self, parameters: Value) -> Self {
        self.parameters = parameters;
        self
    }

    /// Sets the runnable config used when invoking the child graph.
    pub fn with_config(mut self, config: RunnableConfig) -> Self {
        self.config = config;
        self
    }

    fn child_config(&self, ctx: &ToolContext<'_>) -> RunnableConfig {
        let mut config = self.config.clone();
        if config.thread_id.is_none() {
            config.thread_id = ctx.node_ctx.config().thread_id.clone();
        }
        if config.checkpoint_ns.is_none() {
            let parent_ns = ctx.node_ctx.config().checkpoint_ns();
            let derived = if parent_ns.is_empty() {
                format!("{}:{}", self.name, ctx.tool_call_id)
            } else {
                format!("{parent_ns}|{}:{}", self.name, ctx.tool_call_id)
            };
            config.checkpoint_ns = Some(derived);
        }
        config
    }
}

#[async_trait::async_trait]
impl Tool for AgentTool {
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
        let input = child_input(arguments)?;
        let output = invoke_once(&self.graph, input, &self.config).await?;
        Ok(tool_result(&output))
    }

    async fn call_with_context(
        &self,
        arguments: Value,
        ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput> {
        let input = child_input(arguments)?;
        let config = self.child_config(ctx);
        let writer = ctx.node_ctx.writer().with_namespace(self.name.clone());
        let engine = self.graph.engine().with_runtime(
            ctx.node_ctx
                .checkpointer()
                .or_else(|| self.graph.engine().checkpointer().cloned()),
            ctx.node_ctx
                .store_shared()
                .or_else(|| self.graph.engine().store().cloned()),
            ctx.node_ctx
                .cache()
                .or_else(|| self.graph.engine().cache().cloned()),
        );
        let output = engine.invoke_with_writer(input, &config, &writer).await?;
        reject_interrupt(&output)?;
        Ok(ToolOutput::ok(tool_result(&output)))
    }
}

impl std::fmt::Debug for AgentTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentTool")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Maps a node-facing nested invoke failure onto [`NodeError`].
pub fn nested_node_error(error: GraphError) -> NodeError {
    match error {
        GraphError::NodeCancelled { .. } => NodeError::Cancelled,
        other => NodeError::failed(other.to_string()),
    }
}

fn default_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "task": {
                "type": "string",
                "description": "Task for the sub-agent"
            }
        },
        "required": ["task"]
    })
}

fn child_input(arguments: Value) -> Result<Value> {
    match arguments {
        Value::String(task) => Ok(json!({ "messages": [Message::user(task)] })),
        Value::Object(map) => {
            if let Some(messages) = map.get("messages") {
                return Ok(json!({ "messages": messages }));
            }
            for key in ["task", "input", "query"] {
                if let Some(Value::String(task)) = map.get(key) {
                    return Ok(json!({ "messages": [Message::user(task.clone())] }));
                }
            }
            Err(GraphError::InvalidGraph(
                "agent tool arguments must include `task`, `input`, `query`, or `messages`".into(),
            ))
        }
        other => Err(GraphError::InvalidGraph(format!(
            "agent tool arguments must be a string or object, got {other}"
        ))),
    }
}

fn reject_interrupt(output: &Value) -> Result<()> {
    if output.get(INTERRUPT).is_some() {
        return Err(GraphError::Interrupt);
    }
    Ok(())
}

fn tool_result(output: &Value) -> Value {
    let Ok(state) = serde_json::from_value::<ChatState>(output.clone()) else {
        return output.clone();
    };
    state
        .messages
        .iter()
        .rev()
        .find_map(|message| match message {
            Message::Assistant { content, .. } if !content.is_empty() => {
                Some(Value::String(content.clone()))
            }
            _ => None,
        })
        .unwrap_or_else(|| output.clone())
}
