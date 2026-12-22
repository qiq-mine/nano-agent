//! Node function traits, output values, and execution specifications.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use nano_types::{
    CachePolicy, Goto, Interrupt, NodeId, RetryPolicy, Send as SendMessage, TimeoutPolicy,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::NodeContext;

/// Error returned by a node function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeError {
    /// The node failed with a human-readable message.
    Failed(String),
    /// The node paused execution and raised an interrupt.
    Interrupted(Interrupt),
    /// The node stopped cooperatively because the run was cancelled.
    Cancelled,
}

impl NodeError {
    /// Creates a failure error.
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }

    /// Creates an interrupt error.
    pub const fn interrupted(interrupt: Interrupt) -> Self {
        Self::Interrupted(interrupt)
    }

    /// Creates a cancellation error for cooperative node cancellation.
    pub const fn cancelled() -> Self {
        Self::Cancelled
    }
}

impl fmt::Display for NodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(message) => f.write_str(message),
            Self::Interrupted(_) => f.write_str("node interrupted"),
            Self::Cancelled => f.write_str("node cancelled"),
        }
    }
}

impl std::error::Error for NodeError {}

/// Result type returned by node functions.
pub type NodeResult<T> = std::result::Result<T, NodeError>;

/// Typed, asynchronous node function.
///
/// The engine drives JSON-based nodes via an erasure adapter; implement this
/// trait with `State = Value` and `Output = NodeOutput` to plug directly into
/// [`NodeSpec::new`].
#[async_trait]
pub trait NodeFn: Send + Sync {
    /// Input state passed to the node.
    type State;
    /// Output produced by the node.
    type Output;

    /// Runs the node for one task.
    async fn call(&self, ctx: &NodeContext, input: Self::State) -> NodeResult<Self::Output>;
}

/// Object-safe node function used internally by the engine.
#[async_trait]
pub trait ErasedNodeFn: Send + Sync {
    /// Runs the node with a JSON input and returns its structured output.
    async fn call(&self, ctx: &NodeContext, input: Value) -> NodeResult<NodeOutput>;
}

struct TypedNodeWrapper<N>(N);

#[async_trait]
impl<N> ErasedNodeFn for TypedNodeWrapper<N>
where
    N: NodeFn<State = Value, Output = NodeOutput>,
{
    async fn call(&self, ctx: &NodeContext, input: Value) -> NodeResult<NodeOutput> {
        self.0.call(ctx, input).await
    }
}

/// Adapter that turns a synchronous closure into a [`NodeFn`].
pub struct FnNode<F> {
    func: F,
}

impl<F> FnNode<F> {
    /// Wraps a closure taking a context and JSON input.
    pub fn new(func: F) -> Self {
        Self { func }
    }
}

#[async_trait]
impl<F> NodeFn for FnNode<F>
where
    F: Fn(&NodeContext, Value) -> NodeResult<NodeOutput> + Send + Sync,
{
    type State = Value;
    type Output = NodeOutput;

    async fn call(&self, ctx: &NodeContext, input: Value) -> NodeResult<NodeOutput> {
        (self.func)(ctx, input)
    }
}

struct AsyncFnNode<F> {
    func: F,
}

#[async_trait]
impl<F, Fut> NodeFn for AsyncFnNode<F>
where
    F: Fn(&NodeContext, Value) -> Fut + Send + Sync,
    Fut: Future<Output = NodeResult<NodeOutput>> + Send + 'static,
{
    type State = Value;
    type Output = NodeOutput;

    async fn call(&self, ctx: &NodeContext, input: Value) -> NodeResult<NodeOutput> {
        (self.func)(ctx, input).await
    }
}

/// Structured result produced by a node.
///
/// `updates` writes state channels, `goto` and `sends` route execution, and
/// `interrupts` pauses the run at a checkpoint.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeOutput {
    /// Channel name to update value mapping.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub updates: BTreeMap<String, Value>,
    /// Explicit routing targets; when non-empty they replace static and
    /// conditional outgoing edges of the node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub goto: Vec<Goto>,
    /// Dynamic sends appended to routing targets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sends: Vec<SendMessage>,
    /// Interrupts raised by the node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interrupts: Vec<Interrupt>,
}

impl NodeOutput {
    /// Creates an empty node output.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an output with a single channel update.
    pub fn update(channel: impl Into<String>, value: Value) -> Self {
        Self::new().with_update(channel, value)
    }

    /// Adds one channel update.
    pub fn with_update(mut self, channel: impl Into<String>, value: Value) -> Self {
        self.updates.insert(channel.into(), value);
        self
    }

    /// Appends an explicit routing target.
    pub fn with_goto(mut self, target: impl Into<Goto>) -> Self {
        self.goto.push(target.into());
        self
    }

    /// Appends a dynamic send.
    pub fn with_send(mut self, send: SendMessage) -> Self {
        self.sends.push(send);
        self
    }

    /// Appends an interrupt.
    pub fn with_interrupt(mut self, interrupt: Interrupt) -> Self {
        self.interrupts.push(interrupt);
        self
    }
}

/// Static description of a node in the execution engine.
pub struct NodeSpec {
    /// Unique node identifier.
    pub name: NodeId,
    /// Additional channels whose version updates trigger this node.
    pub triggers: Vec<String>,
    /// Channels projected into the node input. Empty means all readable state.
    pub reads: Vec<String>,
    /// Optional allow-list of channels the node may write.
    pub writes: Vec<String>,
    pub(crate) runnable: Arc<dyn ErasedNodeFn>,
    /// Retry policy applied to failing node attempts.
    pub retry: Option<RetryPolicy>,
    /// Timeout policy applied to individual node attempts.
    pub timeout: Option<TimeoutPolicy>,
    /// Result cache policy; enables node output reuse when a cache is attached.
    pub cache: Option<CachePolicy>,
    /// Whether this node runs a nested compiled graph.
    pub nested: bool,
}

impl NodeSpec {
    /// Creates a node from a JSON-based [`NodeFn`].
    pub fn new<N>(name: impl Into<NodeId>, node: N) -> Self
    where
        N: NodeFn<State = Value, Output = NodeOutput> + 'static,
    {
        Self::with_erased(name, Arc::new(TypedNodeWrapper(node)))
    }

    /// Creates a node from a synchronous closure.
    pub fn from_fn<F>(name: impl Into<NodeId>, func: F) -> Self
    where
        F: Fn(&NodeContext, Value) -> NodeResult<NodeOutput> + Send + Sync + 'static,
    {
        Self::new(name, FnNode::new(func))
    }

    /// Creates a node from a closure that returns a future.
    ///
    /// The future must be `'static`. Clone any data taken from `ctx` before
    /// the first `.await`; [`NodeContext`] is cheap to clone.
    ///
    /// ```
    /// use nano_engine::{NodeOutput, NodeSpec};
    ///
    /// let _spec = NodeSpec::from_async_fn("worker", |_ctx, _input| async {
    ///     Ok(NodeOutput::new())
    /// });
    /// ```
    pub fn from_async_fn<F, Fut>(name: impl Into<NodeId>, func: F) -> Self
    where
        F: Fn(&NodeContext, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = NodeResult<NodeOutput>> + Send + 'static,
    {
        Self::new(name, AsyncFnNode { func })
    }

    /// Creates a node from an already erased runnable.
    pub fn with_erased(name: impl Into<NodeId>, runnable: Arc<dyn ErasedNodeFn>) -> Self {
        Self {
            name: name.into(),
            triggers: Vec::new(),
            reads: Vec::new(),
            writes: Vec::new(),
            runnable,
            retry: None,
            timeout: None,
            cache: None,
            nested: false,
        }
    }

    /// Marks this node as a nested subgraph.
    pub fn with_nested(mut self) -> Self {
        self.nested = true;
        self
    }

    /// Adds explicit trigger channels for this node.
    pub fn with_triggers<I, S>(mut self, triggers: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.triggers = triggers.into_iter().map(Into::into).collect();
        self
    }

    /// Sets the channels projected into the node input.
    pub fn with_reads<I, S>(mut self, reads: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.reads = reads.into_iter().map(Into::into).collect();
        self
    }

    /// Sets the allow-list of writable state channels.
    pub fn with_writes<I, S>(mut self, writes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.writes = writes.into_iter().map(Into::into).collect();
        self
    }

    /// Attaches a retry policy.
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.retry = Some(policy);
        self
    }

    /// Attaches a timeout policy.
    pub fn with_timeout(mut self, policy: TimeoutPolicy) -> Self {
        self.timeout = Some(policy);
        self
    }

    /// Attaches a result cache policy.
    pub fn with_cache(mut self, policy: CachePolicy) -> Self {
        self.cache = Some(policy);
        self
    }
}

impl fmt::Debug for NodeSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeSpec")
            .field("name", &self.name)
            .field("triggers", &self.triggers)
            .field("reads", &self.reads)
            .field("writes", &self.writes)
            .field("retry", &self.retry)
            .field("timeout", &self.timeout)
            .field("cache", &self.cache)
            .field("nested", &self.nested)
            .finish_non_exhaustive()
    }
}

impl Clone for NodeSpec {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            triggers: self.triggers.clone(),
            reads: self.reads.clone(),
            writes: self.writes.clone(),
            runnable: Arc::clone(&self.runnable),
            retry: self.retry.clone(),
            timeout: self.timeout.clone(),
            cache: self.cache.clone(),
            nested: self.nested,
        }
    }
}
