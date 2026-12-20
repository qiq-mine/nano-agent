//! Chat loop template wiring model and tool nodes into a graph.

use std::sync::Arc;

use nano_agent_graph::{CompileOptions, CompiledGraph, Next, StateGraph};
use nano_agent_types::constants::START;
use nano_agent_types::{NodeId, Result};

use crate::message::ChatState;
use crate::model::{ChatModel, ModelNode};
use crate::tool::{ToolNode, ToolRegistry};

/// Default model node name.
pub const DEFAULT_MODEL_NODE: &str = "model";
/// Default tool node name.
pub const DEFAULT_TOOL_NODE: &str = "tools";

/// Builder for the model -> tool -> model conversation loop.
///
/// The model node runs until it emits an assistant message without tool calls.
/// When tool calls are present the router sends execution to the tool node,
/// which appends tool result messages and routes back to the model.
pub struct ChatLoop {
    model: Arc<dyn ChatModel>,
    tools: ToolRegistry,
    model_node: String,
    tool_node: String,
}

impl ChatLoop {
    /// Creates a chat loop from a model and tool registry.
    pub fn new<M>(model: M, tools: ToolRegistry) -> Self
    where
        M: ChatModel + 'static,
    {
        Self {
            model: Arc::new(model),
            tools,
            model_node: DEFAULT_MODEL_NODE.to_owned(),
            tool_node: DEFAULT_TOOL_NODE.to_owned(),
        }
    }

    /// Creates a chat loop from an already shared model.
    pub fn from_shared(model: Arc<dyn ChatModel>, tools: ToolRegistry) -> Self {
        Self {
            model,
            tools,
            model_node: DEFAULT_MODEL_NODE.to_owned(),
            tool_node: DEFAULT_TOOL_NODE.to_owned(),
        }
    }

    /// Overrides the model and tool node names.
    pub fn with_node_names(
        mut self,
        model_node: impl Into<String>,
        tool_node: impl Into<String>,
    ) -> Self {
        self.model_node = model_node.into();
        self.tool_node = tool_node.into();
        self
    }

    /// Compiles the chat loop with the supplied graph options.
    pub fn compile(self, options: CompileOptions) -> Result<CompiledGraph<ChatState>> {
        let model_node = self.model_node;
        let tool_node = self.tool_node;
        let route_tool = tool_node.clone();
        let tools = Arc::new(self.tools);
        let model_spec = ModelNode::from_shared(self.model)
            .with_tools(Arc::clone(&tools))
            .into_spec(model_node.clone());
        let tool_spec = ToolNode::from_shared(tools).into_spec(tool_node.clone());
        StateGraph::<ChatState>::new()
            .add_node_spec(model_spec)
            .add_node_spec(tool_spec)
            .add_edge(START, model_node.clone())
            .add_edge(tool_node, model_node.clone())
            .add_conditional_edges(model_node, move |state: &ChatState| {
                if state.has_tool_calls() {
                    Next::node(NodeId::new(route_tool.clone()))
                } else {
                    Next::end()
                }
            })
            .compile(options)
    }
}
