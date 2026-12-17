//! Model abstraction and graph model node.

use std::sync::Arc;

use async_trait::async_trait;
use nano_agent_engine::{NodeContext, NodeError, NodeFn, NodeOutput, NodeResult, NodeSpec};
use nano_agent_graph::GraphState;
use nano_agent_types::{NodeId, Result};
use serde_json::{Value, json};

use crate::message::{ChatState, Message};

/// Asynchronous conversational model.
#[async_trait]
pub trait ChatModel: Send + Sync {
    /// Produces the next assistant message from the current history.
    async fn invoke(&self, messages: &[Message]) -> Result<Message>;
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
}

impl ModelNode {
    /// Creates a model node sharing the given model.
    pub fn new<M>(model: M) -> Self
    where
        M: ChatModel + 'static,
    {
        Self {
            model: Arc::new(model),
        }
    }

    /// Creates a model node from an already shared model.
    pub fn from_shared(model: Arc<dyn ChatModel>) -> Self {
        Self { model }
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
        let response = self
            .model
            .invoke(&state.messages)
            .await
            .map_err(|error| NodeError::failed(error.to_string()))?;
        Ok(NodeOutput::update("messages", json!(response)))
    }
}

impl std::fmt::Debug for ModelNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelNode").finish_non_exhaustive()
    }
}
