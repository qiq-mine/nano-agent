//! State graph builder, validation, and compilation.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;

use nano_cache::Cache;
use nano_checkpoint::{CheckpointSaver, ListOpts};
use nano_engine::{
    Engine, GraphInput, NodeContext, NodeError, NodeOutput, NodeResult, NodeSpec,
    is_internal_channel,
};
use nano_store::Store;
use nano_stream::{CancellationToken, StreamHandle, StreamModes};
use nano_types::constants::{END, INTERRUPT, START, is_reserved_node_name};
use nano_types::{Goto, GraphError, NodeId, Result, RunnableConfig, StateSnapshot};
use serde_json::Value;

use crate::next::Next;
use crate::schema::{GraphState, StateSchema};
use crate::subgraph::subgraph_spec;

type ErasedRouter = Arc<dyn Fn(&BTreeMap<String, Value>) -> Result<Vec<Goto>> + Send + Sync>;

/// Options controlling how a [`StateGraph`] is compiled.
#[derive(Clone, Default)]
pub struct CompileOptions {
    /// Optional checkpoint saver attached to the compiled engine.
    pub checkpointer: Option<Arc<dyn CheckpointSaver>>,
    /// Optional override for the engine's maximum task concurrency.
    pub max_concurrency: Option<usize>,
    /// Nodes that pause execution before running.
    pub interrupt_before: Vec<NodeId>,
    /// Nodes that pause execution after finishing.
    pub interrupt_after: Vec<NodeId>,
    /// Optional cross-thread store exposed to nodes.
    pub store: Option<Arc<dyn Store>>,
    /// Optional result cache consulted by nodes with a cache policy.
    pub cache: Option<Arc<dyn Cache>>,
}

impl CompileOptions {
    /// Creates compile options with no checkpointer and default concurrency.
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches a checkpoint saver.
    pub fn with_checkpointer(mut self, checkpointer: Arc<dyn CheckpointSaver>) -> Self {
        self.checkpointer = Some(checkpointer);
        self
    }

    /// Sets the maximum number of concurrently executing tasks.
    pub const fn with_max_concurrency(mut self, max_concurrency: usize) -> Self {
        self.max_concurrency = Some(max_concurrency);
        self
    }

    /// Sets nodes that should pause execution before running.
    pub fn with_interrupt_before<I, S>(mut self, nodes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<NodeId>,
    {
        self.interrupt_before = nodes.into_iter().map(Into::into).collect();
        self
    }

    /// Sets nodes that should pause execution after finishing.
    pub fn with_interrupt_after<I, S>(mut self, nodes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<NodeId>,
    {
        self.interrupt_after = nodes.into_iter().map(Into::into).collect();
        self
    }

    /// Attaches a cross-thread store exposed to nodes through the node context.
    pub fn with_store(mut self, store: Arc<dyn Store>) -> Self {
        self.store = Some(store);
        self
    }

    /// Attaches a result cache consulted by nodes with a cache policy.
    pub fn with_cache(mut self, cache: Arc<dyn Cache>) -> Self {
        self.cache = Some(cache);
        self
    }
}

impl fmt::Debug for CompileOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompileOptions")
            .field("has_checkpointer", &self.checkpointer.is_some())
            .field("max_concurrency", &self.max_concurrency)
            .field("interrupt_before", &self.interrupt_before)
            .field("interrupt_after", &self.interrupt_after)
            .field("has_store", &self.store.is_some())
            .field("has_cache", &self.cache.is_some())
            .finish()
    }
}

/// Typed builder that validates and compiles a graph definition.
pub struct StateGraph<S> {
    schema: StateSchema,
    nodes: Vec<NodeSpec>,
    subgraphs: Vec<(NodeId, CompiledGraph<S>)>,
    edges: Vec<(NodeId, NodeId)>,
    conditional_edges: Vec<(NodeId, ErasedRouter)>,
    _marker: PhantomData<fn() -> S>,
}

impl<S> fmt::Debug for StateGraph<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateGraph")
            .field("channels", &self.schema)
            .field(
                "nodes",
                &self.nodes.iter().map(|spec| &spec.name).collect::<Vec<_>>(),
            )
            .field(
                "subgraphs",
                &self
                    .subgraphs
                    .iter()
                    .map(|(name, _)| name)
                    .collect::<Vec<_>>(),
            )
            .field("edges", &self.edges)
            .field("conditional_sources", &self.conditional_sources())
            .finish()
    }
}

impl<S> StateGraph<S> {
    fn conditional_sources(&self) -> Vec<&NodeId> {
        self.conditional_edges
            .iter()
            .map(|(source, _)| source)
            .collect()
    }
}

impl<S> Default for StateGraph<S>
where
    S: GraphState,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<S> StateGraph<S>
where
    S: GraphState,
{
    /// Creates an empty graph using the channel schema of `S`.
    pub fn new() -> Self {
        Self::with_schema(S::schema())
    }

    /// Creates an empty graph with an explicit channel schema.
    pub fn with_schema(schema: StateSchema) -> Self {
        Self {
            schema,
            nodes: Vec::new(),
            subgraphs: Vec::new(),
            edges: Vec::new(),
            conditional_edges: Vec::new(),
            _marker: PhantomData,
        }
    }

    /// Returns the schema used for this graph.
    pub const fn schema(&self) -> &StateSchema {
        &self.schema
    }

    /// Adds a typed node function receiving the context and decoded state.
    pub fn add_node<F>(mut self, name: impl Into<NodeId>, func: F) -> Self
    where
        F: Fn(&NodeContext, S) -> NodeResult<NodeOutput> + Send + Sync + 'static,
    {
        let name = name.into();
        let runnable = move |ctx: &NodeContext, _input: Value| {
            let state = S::from_state(ctx.state()).map_err(|error| {
                NodeError::failed(format!("failed to decode graph state: {error}"))
            })?;
            func(ctx, state)
        };
        self.nodes.push(NodeSpec::from_fn(name, runnable));
        self
    }

    /// Adds a node whose body returns a future.
    ///
    /// Existing synchronous [`add_node`](Self::add_node) closures are unchanged.
    /// The future must be `'static`, so clone [`NodeContext`] before the first
    /// `.await` when the body needs it across an await point.
    ///
    /// ```
    /// use nano_engine::NodeOutput;
    /// use nano_graph::{GraphState, StateGraph, StateSchema};
    /// use serde::{Deserialize, Serialize};
    ///
    /// #[derive(Clone, Debug, Default, Serialize, Deserialize)]
    /// struct Unit;
    ///
    /// impl GraphState for Unit {
    ///     fn schema() -> StateSchema {
    ///         StateSchema::new()
    ///     }
    /// }
    ///
    /// let _graph = StateGraph::<Unit>::new().add_async_node("worker", |_ctx, _state| async {
    ///     Ok(NodeOutput::new())
    /// });
    /// ```
    pub fn add_async_node<F, Fut>(mut self, name: impl Into<NodeId>, func: F) -> Self
    where
        S: 'static,
        F: Fn(&NodeContext, S) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = NodeResult<NodeOutput>> + Send + 'static,
    {
        let name = name.into();
        let runnable = move |ctx: &NodeContext, _input: Value| {
            let started = match S::from_state(ctx.state()) {
                Ok(state) => Ok(func(ctx, state)),
                Err(error) => Err(NodeError::failed(format!(
                    "failed to decode graph state: {error}"
                ))),
            };
            async move {
                match started {
                    Ok(future) => future.await,
                    Err(error) => Err(error),
                }
            }
        };
        self.nodes.push(NodeSpec::from_async_fn(name, runnable));
        self
    }

    /// Adds a node from a pre-built engine [`NodeSpec`].
    pub fn add_node_spec(mut self, spec: NodeSpec) -> Self {
        self.nodes.push(spec);
        self
    }

    /// Adds a compiled graph as a nested subgraph node.
    ///
    /// Nested execution uses the parent graph's checkpointer, store, and cache.
    /// The child checkpoint namespace is `{parent_ns}|{name}:{task_id}`, or
    /// `{name}:{task_id}` at the root.
    pub fn add_subgraph(mut self, name: impl Into<NodeId>, child: CompiledGraph<S>) -> Self {
        self.subgraphs.push((name.into(), child));
        self
    }

    /// Adds a static edge from a node (or [`START`]) to a node (or [`END`]).
    pub fn add_edge(mut self, from: impl Into<NodeId>, to: impl Into<NodeId>) -> Self {
        self.edges.push((from.into(), to.into()));
        self
    }

    /// Routes the graph entry to `node` through [`START`].
    pub fn set_entry_point(self, node: impl Into<NodeId>) -> Self {
        self.add_edge(START, node)
    }

    /// Routes `node` to [`END`].
    pub fn set_finish_point(self, node: impl Into<NodeId>) -> Self {
        self.add_edge(node, END)
    }

    /// Adds a chain of static edges between consecutive nodes.
    ///
    /// The sequence does not register an entry or finish point by itself.
    pub fn add_sequence<I, N>(mut self, nodes: I) -> Self
    where
        I: IntoIterator<Item = N>,
        N: Into<NodeId>,
    {
        let sequence: Vec<NodeId> = nodes.into_iter().map(Into::into).collect();
        for pair in sequence.windows(2) {
            if let [from, to] = pair {
                self.edges.push((from.clone(), to.clone()));
            }
        }
        self
    }

    /// Adds a conditional edge evaluated against the decoded state.
    ///
    /// The router always returns a [`Next`] value; returning [`Next::Nodes`]
    /// with an empty list ends that route. Targets are validated at runtime by
    /// the engine when routing.
    pub fn add_conditional_edges<F>(mut self, source: impl Into<NodeId>, router: F) -> Self
    where
        F: Fn(&S) -> Next + Send + Sync + 'static,
    {
        let source = source.into();
        let router = Arc::new(move |state: &BTreeMap<String, Value>| {
            let state = S::from_state(state)?;
            Ok(router(&state).into_gotos())
        });
        self.conditional_edges.push((source, router));
        self
    }

    /// Validates channels, nodes, edges, entry reachability, and finish reachability.
    pub fn validate(&self) -> Result<()> {
        if self.nodes.is_empty() && self.subgraphs.is_empty() {
            return Err(GraphError::InvalidGraph(
                "graph must contain at least one node".into(),
            ));
        }

        let mut channel_names = BTreeSet::new();
        for (name, _) in self.schema.channels() {
            if name.is_empty() || is_internal_channel(name) || name == INTERRUPT {
                return Err(GraphError::InvalidGraph(format!(
                    "invalid channel name `{name}`"
                )));
            }
            if !channel_names.insert(name.as_str()) {
                return Err(GraphError::InvalidGraph(format!(
                    "duplicate channel `{name}`"
                )));
            }
        }

        let mut node_names: BTreeSet<NodeId> = BTreeSet::new();
        for spec in &self.nodes {
            if is_reserved_node_name(spec.name.as_str()) {
                return Err(GraphError::InvalidGraph(format!(
                    "node name `{}` is reserved",
                    spec.name
                )));
            }
            if !node_names.insert(spec.name.clone()) {
                return Err(GraphError::InvalidGraph(format!(
                    "duplicate node `{}`",
                    spec.name
                )));
            }
            for channel in spec
                .triggers
                .iter()
                .chain(spec.reads.iter())
                .chain(spec.writes.iter())
            {
                if !channel_names.contains(channel.as_str()) {
                    return Err(GraphError::InvalidGraph(format!(
                        "node `{}` references unknown channel `{channel}`",
                        spec.name
                    )));
                }
            }
        }

        for (name, child) in &self.subgraphs {
            if is_reserved_node_name(name.as_str()) {
                return Err(GraphError::InvalidGraph(format!(
                    "node name `{name}` is reserved"
                )));
            }
            if !node_names.insert(name.clone()) {
                return Err(GraphError::InvalidGraph(format!("duplicate node `{name}`")));
            }
            for channel in child.engine().channel_names() {
                if !channel_names.contains(channel) {
                    return Err(GraphError::InvalidGraph(format!(
                        "subgraph `{name}` references unknown channel `{channel}`"
                    )));
                }
            }
        }

        for (from, to) in &self.edges {
            validate_edge_source(from, &node_names)?;
            validate_edge_target(to, &node_names)?;
        }
        for (source, _) in &self.conditional_edges {
            validate_edge_source(source, &node_names)?;
        }

        let has_entry = self
            .conditional_edges
            .iter()
            .any(|(source, _)| source.is_start())
            || self.edges.iter().any(|(from, _)| from.is_start());
        if !has_entry {
            return Err(GraphError::InvalidGraph(
                "graph has no entry point; add an edge from the start node".into(),
            ));
        }

        let mut reachable: BTreeSet<NodeId> = BTreeSet::new();
        let mut seen_sources: BTreeSet<NodeId> = BTreeSet::new();
        let mut queue: VecDeque<NodeId> = VecDeque::new();
        queue.push_back(NodeId::start());
        let mut reach_end = false;
        while let Some(source) = queue.pop_front() {
            if !seen_sources.insert(source.clone()) {
                continue;
            }
            for (from, to) in &self.edges {
                if from != &source {
                    continue;
                }
                if to.is_end() {
                    reach_end = true;
                } else if node_names.contains(to) {
                    reachable.insert(to.clone());
                    queue.push_back(to.clone());
                }
            }
            if self
                .conditional_edges
                .iter()
                .any(|(conditional_source, _)| conditional_source == &source)
            {
                reach_end = true;
                for node in &node_names {
                    reachable.insert(node.clone());
                    queue.push_back(node.clone());
                }
            }
        }

        if !reach_end {
            return Err(GraphError::InvalidGraph(
                "graph has no reachable end node; add an edge to the end node".into(),
            ));
        }
        for node in &node_names {
            if !reachable.contains(node) {
                return Err(GraphError::InvalidGraph(format!(
                    "node `{node}` is unreachable from the start node"
                )));
            }
        }
        Ok(())
    }

    /// Validates the graph and compiles it into an executable [`CompiledGraph`].
    pub fn compile(self, options: CompileOptions) -> Result<CompiledGraph<S>> {
        self.validate()?;
        let mut node_names: BTreeSet<NodeId> =
            self.nodes.iter().map(|spec| spec.name.clone()).collect();
        node_names.extend(self.subgraphs.iter().map(|(name, _)| name.clone()));
        for (boundary, nodes) in [
            ("interrupt_before", &options.interrupt_before),
            ("interrupt_after", &options.interrupt_after),
        ] {
            for node in nodes {
                if !node_names.contains(node) {
                    return Err(GraphError::InvalidGraph(format!(
                        "{boundary} references unknown node `{node}`"
                    )));
                }
            }
        }
        let parent_channels: BTreeSet<String> =
            self.schema.channel_names().map(str::to_owned).collect();
        let accumulating_topics = self.schema.accumulating_topics().clone();
        let mut builder = Engine::builder();
        for (name, factory) in self.schema.clone().into_channels() {
            builder = builder.add_channel(name, move || (factory)());
        }
        for spec in self.nodes {
            builder = builder.add_node(spec);
        }
        for (name, child) in self.subgraphs {
            let engine = child.engine().with_runtime(
                options.checkpointer.clone(),
                options.store.clone(),
                options.cache.clone(),
            );
            builder = builder.add_node(subgraph_spec(
                name,
                engine,
                parent_channels.clone(),
                accumulating_topics.clone(),
            ));
        }
        for (from, to) in self.edges {
            builder = builder.add_edge(from, to);
        }
        for (source, router) in self.conditional_edges {
            builder = builder.add_conditional_edges(source, move |state| router(state));
        }
        if !options.interrupt_before.is_empty() {
            builder = builder.with_interrupt_before(options.interrupt_before);
        }
        if !options.interrupt_after.is_empty() {
            builder = builder.with_interrupt_after(options.interrupt_after);
        }
        if let Some(store) = options.store {
            builder = builder.with_store(store);
        }
        if let Some(cache) = options.cache {
            builder = builder.with_cache(cache);
        }
        if let Some(checkpointer) = options.checkpointer {
            builder = builder.with_checkpointer(checkpointer);
        }
        if let Some(max_concurrency) = options.max_concurrency {
            builder = builder.with_max_concurrency(max_concurrency);
        }
        Ok(CompiledGraph {
            engine: builder.build()?,
            _marker: PhantomData,
        })
    }
}

fn validate_edge_source(source: &NodeId, nodes: &BTreeSet<NodeId>) -> Result<()> {
    if source.is_start() {
        return Ok(());
    }
    if source.is_end() {
        return Err(GraphError::InvalidGraph(
            "edges cannot originate from the end node".into(),
        ));
    }
    if !nodes.contains(source) {
        return Err(GraphError::InvalidGraph(format!(
            "edge references unknown source node `{source}`"
        )));
    }
    Ok(())
}

fn validate_edge_target(target: &NodeId, nodes: &BTreeSet<NodeId>) -> Result<()> {
    if target.is_start() {
        return Err(GraphError::InvalidGraph(
            "edges cannot target the start node".into(),
        ));
    }
    if target.is_end() || nodes.contains(target) {
        return Ok(());
    }
    Err(GraphError::InvalidGraph(format!(
        "edge references unknown target node `{target}`"
    )))
}

/// Executable graph compiled from a [`StateGraph`].
pub struct CompiledGraph<S> {
    engine: Engine,
    _marker: PhantomData<fn() -> S>,
}

impl<S> Clone for CompiledGraph<S> {
    fn clone(&self) -> Self {
        Self {
            engine: self.engine.clone(),
            _marker: PhantomData,
        }
    }
}

impl<S> fmt::Debug for CompiledGraph<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompiledGraph")
            .field("engine", &self.engine)
            .finish()
    }
}

impl<S> CompiledGraph<S> {
    /// Returns the underlying engine.
    pub const fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Consumes the compiled graph and returns its engine.
    pub fn into_engine(self) -> Engine {
        self.engine
    }

    /// Invokes the compiled graph with JSON input or a command and returns
    /// final state JSON.
    pub async fn invoke(
        &self,
        input: impl Into<GraphInput>,
        config: &RunnableConfig,
    ) -> Result<Value> {
        self.engine.invoke(input, config).await
    }

    /// Invokes the graph with an explicit cancellation token.
    pub async fn invoke_with_cancel(
        &self,
        input: impl Into<GraphInput>,
        config: &RunnableConfig,
        cancel_token: &CancellationToken,
    ) -> Result<Value> {
        self.engine
            .invoke_with_cancel(input, config, cancel_token)
            .await
    }

    /// Invokes the graph while emitting stream events through `writer`.
    ///
    /// Cancellation is controlled by the writer's [`CancellationToken`].
    pub async fn invoke_with_writer(
        &self,
        input: impl Into<GraphInput>,
        config: &RunnableConfig,
        writer: &nano_stream::StreamWriter,
    ) -> Result<Value> {
        self.engine.invoke_with_writer(input, config, writer).await
    }

    /// Streams mode-filtered events for a compiled graph run.
    ///
    /// Dropping or cancelling the returned [`StreamHandle`] cancels the run.
    pub async fn stream(
        &self,
        input: impl Into<GraphInput>,
        config: &RunnableConfig,
        modes: impl Into<StreamModes>,
    ) -> Result<StreamHandle> {
        self.engine.stream(input, config, modes).await
    }

    /// Streams a graph run sharing an explicit cancellation token.
    pub async fn stream_with_cancel(
        &self,
        input: impl Into<GraphInput>,
        config: &RunnableConfig,
        modes: impl Into<StreamModes>,
        cancel_token: &CancellationToken,
    ) -> Result<StreamHandle> {
        self.engine
            .stream_with_cancel(input, config, modes, cancel_token)
            .await
    }

    /// Fetches the latest (or configured) state snapshot.
    pub async fn get_state(&self, config: &RunnableConfig) -> Result<StateSnapshot> {
        self.engine.get_state(config).await
    }

    /// Lists historical state snapshots.
    pub async fn get_state_history(
        &self,
        config: &RunnableConfig,
        opts: ListOpts,
    ) -> Result<Vec<StateSnapshot>> {
        self.engine.get_state_history(config, opts).await
    }

    /// Applies a manual state update as a new checkpoint.
    pub async fn update_state(
        &self,
        config: &RunnableConfig,
        values: Value,
    ) -> Result<RunnableConfig> {
        self.engine.update_state(config, values).await
    }
}

impl<S> CompiledGraph<S>
where
    S: GraphState,
{
    /// Invokes the graph with a typed state value serialized as JSON input.
    pub async fn invoke_state(&self, input: &S, config: &RunnableConfig) -> Result<Value> {
        let values = input.to_state()?;
        self.invoke(Value::Object(values.into_iter().collect()), config)
            .await
    }
}
