//! Super-step execution engine and its builder.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nano_cache::{Cache, hash_key};
use nano_channels::{ErasedChannel, Topic};
use nano_checkpoint::{
    ChannelVersions, Checkpoint, CheckpointMetadata, CheckpointSaver, CheckpointSource,
    CheckpointTuple, ListOpts, now_iso8601,
};
use nano_store::Store;
use nano_stream::{
    CancellationToken, CheckpointPayload, DebugEvent, DebugEventKind, StreamHandle, StreamMode,
    StreamModes, StreamWriter, TaskPayload, TaskResultPayload, stream_channel,
};
use nano_types::constants::{INTERRUPT, is_reserved_node_name};
use nano_types::{
    CachePolicy, Command, Goto, GraphError, GraphTarget, Interrupt, NodeId, Result, Resume,
    RetryPolicy, RunnableConfig, StateSnapshot, TaskSnapshot, TimeoutKind, TimeoutPolicy,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::context::{Heartbeat, NodeContext};
use crate::node::{NodeError, NodeOutput, NodeResult, NodeSpec};
use crate::schedule::{
    append_route_writes, apply_branch_writes, apply_branch_writes_preserving, apply_input_values,
    apply_user_writes, apply_writes, branch_channel_name, collect_state_values, evaluate_edges,
    internal_node_name, is_internal_channel, prepare_next_tasks, project_state_input,
};

/// Default maximum number of super-steps before failing.
pub const DEFAULT_RECURSION_LIMIT: usize = 25;

/// Default maximum number of nodes executed concurrently.
pub const DEFAULT_MAX_CONCURRENCY: usize = 16;

const ENGINE_EXT_KEY: &str = "__engine__";

/// Factory creating a fresh configured channel instance.
pub type ChannelFactory = Arc<dyn Fn() -> ErasedChannel + Send + Sync>;

/// Conditional edge router evaluated against readable user state.
pub type RouterFn = Arc<dyn Fn(&BTreeMap<String, Value>) -> Result<Vec<Goto>> + Send + Sync>;

/// Input accepted by graph invocations.
#[derive(Clone, Debug, PartialEq)]
pub enum GraphInput {
    /// Plain state values written to channels before the first step.
    Values(Value),
    /// A control command carrying updates, routing, or resume values.
    Command(Command),
}

impl From<Value> for GraphInput {
    fn from(value: Value) -> Self {
        Self::Values(value)
    }
}

impl From<Command> for GraphInput {
    fn from(command: Command) -> Self {
        Self::Command(command)
    }
}

struct EngineDefinition {
    channels: BTreeMap<String, ChannelFactory>,
    nodes: BTreeMap<NodeId, NodeSpec>,
    edges: BTreeMap<NodeId, Vec<NodeId>>,
    conditional_edges: BTreeMap<NodeId, Vec<RouterFn>>,
    interrupt_before: BTreeSet<NodeId>,
    interrupt_after: BTreeSet<NodeId>,
    max_concurrency: usize,
}

/// Builder assembling channels, nodes, edges, and a checkpointer into an
/// [`Engine`].
pub struct EngineBuilder {
    channels: Vec<(String, ChannelFactory)>,
    nodes: Vec<NodeSpec>,
    edges: Vec<(NodeId, NodeId)>,
    conditional_edges: Vec<(NodeId, RouterFn)>,
    interrupt_before: BTreeSet<NodeId>,
    interrupt_after: BTreeSet<NodeId>,
    checkpointer: Option<Arc<dyn CheckpointSaver>>,
    store: Option<Arc<dyn Store>>,
    cache: Option<Arc<dyn Cache>>,
    max_concurrency: usize,
}

impl EngineBuilder {
    /// Creates an empty builder with default concurrency.
    pub fn new() -> Self {
        Self {
            channels: Vec::new(),
            nodes: Vec::new(),
            edges: Vec::new(),
            conditional_edges: Vec::new(),
            interrupt_before: BTreeSet::new(),
            interrupt_after: BTreeSet::new(),
            checkpointer: None,
            store: None,
            cache: None,
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
        }
    }

    /// Registers a state channel and its factory.
    pub fn add_channel<F>(mut self, name: impl Into<String>, factory: F) -> Self
    where
        F: Fn() -> ErasedChannel + Send + Sync + 'static,
    {
        self.channels.push((name.into(), Arc::new(factory)));
        self
    }

    /// Registers a node.
    pub fn add_node(mut self, spec: NodeSpec) -> Self {
        self.nodes.push(spec);
        self
    }

    /// Adds a static edge from `from` (a node or the virtual start node).
    pub fn add_edge(mut self, from: impl Into<NodeId>, to: impl Into<NodeId>) -> Self {
        self.edges.push((from.into(), to.into()));
        self
    }

    /// Adds a conditional edge from `from` returning routing targets.
    pub fn add_conditional_edges<F>(mut self, from: impl Into<NodeId>, router: F) -> Self
    where
        F: Fn(&BTreeMap<String, Value>) -> Result<Vec<Goto>> + Send + Sync + 'static,
    {
        self.conditional_edges.push((from.into(), Arc::new(router)));
        self
    }

    /// Registers nodes that should interrupt before executing.
    pub fn with_interrupt_before<I, S>(mut self, nodes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<NodeId>,
    {
        self.interrupt_before = nodes.into_iter().map(Into::into).collect();
        self
    }

    /// Registers nodes that should interrupt after executing.
    pub fn with_interrupt_after<I, S>(mut self, nodes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<NodeId>,
    {
        self.interrupt_after = nodes.into_iter().map(Into::into).collect();
        self
    }

    /// Attaches a checkpoint saver.
    pub fn with_checkpointer(mut self, checkpointer: Arc<dyn CheckpointSaver>) -> Self {
        self.checkpointer = Some(checkpointer);
        self
    }

    /// Attaches a cross-thread store exposed to nodes through
    /// [`NodeContext::store`].
    pub fn with_store(mut self, store: Arc<dyn Store>) -> Self {
        self.store = Some(store);
        self
    }

    /// Attaches a result cache consulted by nodes configured with a cache
    /// policy.
    pub fn with_cache(mut self, cache: Arc<dyn Cache>) -> Self {
        self.cache = Some(cache);
        self
    }

    /// Sets the maximum number of nodes executed concurrently.
    pub fn with_max_concurrency(mut self, max_concurrency: usize) -> Self {
        self.max_concurrency = max_concurrency;
        self
    }

    /// Validates the graph definition and builds the engine.
    pub fn build(self) -> Result<Engine> {
        if self.max_concurrency == 0 {
            return Err(GraphError::InvalidGraph(
                "max_concurrency must be at least 1".into(),
            ));
        }
        if self.nodes.is_empty() {
            return Err(GraphError::InvalidGraph(
                "graph must contain at least one node".into(),
            ));
        }

        let mut channels = BTreeMap::new();
        for (name, factory) in self.channels {
            if name.is_empty() || is_internal_channel(&name) || name == INTERRUPT {
                return Err(GraphError::InvalidGraph(format!(
                    "invalid channel name `{name}`"
                )));
            }
            if channels.insert(name.clone(), factory).is_some() {
                return Err(GraphError::InvalidGraph(format!(
                    "duplicate channel `{name}`"
                )));
            }
        }

        let mut nodes = BTreeMap::new();
        for spec in self.nodes {
            if is_reserved_node_name(spec.name.as_str()) {
                return Err(GraphError::InvalidGraph(format!(
                    "node name `{}` is reserved",
                    spec.name
                )));
            }
            if let Some(retry) = &spec.retry {
                retry.validate()?;
            }
            if let Some(timeout) = &spec.timeout {
                timeout.validate()?;
            }
            for channel in spec
                .triggers
                .iter()
                .chain(spec.reads.iter())
                .chain(spec.writes.iter())
            {
                if !channels.contains_key(channel) {
                    return Err(GraphError::InvalidGraph(format!(
                        "node `{}` references unknown channel `{channel}`",
                        spec.name
                    )));
                }
            }
            if nodes.contains_key(&spec.name) {
                return Err(GraphError::InvalidGraph(format!(
                    "duplicate node `{}`",
                    spec.name
                )));
            }
            nodes.insert(spec.name.clone(), spec);
        }

        let mut edges: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
        for (from, to) in self.edges {
            validate_edge_source(&from, &nodes)?;
            validate_edge_target(&to, &nodes)?;
            edges.entry(from).or_default().push(to);
        }

        let mut conditional_edges: BTreeMap<NodeId, Vec<RouterFn>> = BTreeMap::new();
        for (from, router) in self.conditional_edges {
            validate_edge_source(&from, &nodes)?;
            conditional_edges.entry(from).or_default().push(router);
        }

        for (boundary, nodes_to_check) in [
            ("interrupt_before", &self.interrupt_before),
            ("interrupt_after", &self.interrupt_after),
        ] {
            for node in nodes_to_check {
                if node.is_start() || node.is_end() || !nodes.contains_key(node) {
                    return Err(GraphError::InvalidGraph(format!(
                        "{boundary} references unknown node `{node}`"
                    )));
                }
            }
        }

        Ok(Engine {
            definition: Arc::new(EngineDefinition {
                channels,
                nodes,
                edges,
                conditional_edges,
                interrupt_before: self.interrupt_before,
                interrupt_after: self.interrupt_after,
                max_concurrency: self.max_concurrency,
            }),
            checkpointer: self.checkpointer,
            store: self.store,
            cache: self.cache,
        })
    }
}

impl Default for EngineBuilder {
    fn default() -> Self {
        Self::new()
    }
}

fn validate_edge_source(source: &NodeId, nodes: &BTreeMap<NodeId, NodeSpec>) -> Result<()> {
    if source.is_start() {
        return Ok(());
    }
    if source.is_end() {
        return Err(GraphError::InvalidGraph(
            "edges cannot originate from the end node".into(),
        ));
    }
    if !nodes.contains_key(source) {
        return Err(GraphError::InvalidGraph(format!(
            "edge references unknown source node `{source}`"
        )));
    }
    Ok(())
}

fn validate_edge_target(target: &NodeId, nodes: &BTreeMap<NodeId, NodeSpec>) -> Result<()> {
    if target.is_start() {
        return Err(GraphError::InvalidGraph(
            "edges cannot target the start node".into(),
        ));
    }
    if target.is_end() || nodes.contains_key(target) {
        return Ok(());
    }
    Err(GraphError::InvalidGraph(format!(
        "edge references unknown target node `{target}`"
    )))
}

/// One task that must be rebuilt on resume. Identity is the task id, not the
/// node name: several sends to the same node stay distinct.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct PendingTaskRecord {
    id: String,
    node: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    send_arg: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    interrupts: Vec<Interrupt>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct EngineExt {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    interrupts: Vec<Interrupt>,
    /// Tasks to re-execute, in task-id order. Empty when the pause is only
    /// `interrupt_after` and execution should continue with the next super-step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_tasks: Vec<PendingTaskRecord>,
    /// Resume answers keyed by task id, in interrupt-call order.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    resumes: BTreeMap<String, Vec<Value>>,
    /// Legacy node-keyed fields written before task ids were checkpointed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    interrupted_nodes: Vec<NodeId>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    node_interrupts: BTreeMap<NodeId, Vec<Interrupt>>,
}

impl EngineExt {
    fn is_empty(&self) -> bool {
        self.interrupts.is_empty()
            && self.pending_tasks.is_empty()
            && self.resumes.is_empty()
            && self.interrupted_nodes.is_empty()
            && self.node_interrupts.is_empty()
    }

    fn from_metadata(metadata: &CheckpointMetadata) -> Result<Self> {
        let mut ext = match metadata.extra.get(ENGINE_EXT_KEY) {
            Some(value) if !value.is_null() => {
                serde_json::from_value(value.clone()).map_err(|error| {
                    GraphError::Serialization(format!(
                        "invalid engine checkpoint metadata: {error}"
                    ))
                })?
            }
            _ => Self::default(),
        };
        ext.normalize_legacy();
        Ok(ext)
    }

    fn attach_to(&self, metadata: &mut CheckpointMetadata) -> Result<()> {
        if !self.is_empty() {
            metadata
                .extra
                .insert(ENGINE_EXT_KEY.to_owned(), serde_json::to_value(self)?);
        }
        Ok(())
    }

    /// Rebuilds task records from checkpoints that stored only node names.
    fn normalize_legacy(&mut self) {
        if !self.pending_tasks.is_empty() || self.interrupted_nodes.is_empty() {
            return;
        }
        let nodes = std::mem::take(&mut self.interrupted_nodes);
        let node_interrupts = std::mem::take(&mut self.node_interrupts);
        let old_resumes = std::mem::take(&mut self.resumes);
        let sole = nodes.len() <= 1;
        for node in nodes {
            let interrupts = match node_interrupts.get(&node) {
                Some(interrupts) => interrupts.clone(),
                None if sole => self.interrupts.clone(),
                None => Vec::new(),
            };
            let id = format!("legacy:{}", node.as_str());
            if let Some(values) = old_resumes.get(node.as_str()) {
                self.resumes.insert(id.clone(), values.clone());
            }
            self.pending_tasks.push(PendingTaskRecord {
                id,
                node,
                send_arg: None,
                interrupts,
            });
        }
    }

    fn from_pending(
        pending_tasks: Vec<PendingTaskRecord>,
        boundary_interrupts: Vec<Interrupt>,
        resumes: &mut BTreeMap<String, Vec<Value>>,
    ) -> Self {
        let pending_ids: BTreeSet<String> =
            pending_tasks.iter().map(|task| task.id.clone()).collect();
        resumes.retain(|id, _| pending_ids.contains(id));
        let mut interrupts = Vec::new();
        for task in &pending_tasks {
            interrupts.extend(task.interrupts.iter().cloned());
        }
        interrupts.extend(boundary_interrupts);
        Self {
            interrupts,
            pending_tasks,
            resumes: resumes.clone(),
            interrupted_nodes: Vec::new(),
            node_interrupts: BTreeMap::new(),
        }
    }
}

struct RestoredState {
    channels: BTreeMap<String, ErasedChannel>,
    channel_versions: ChannelVersions,
    versions_seen: BTreeMap<String, ChannelVersions>,
    ext: EngineExt,
}

struct CheckpointDraft<'a> {
    channels: &'a BTreeMap<String, ErasedChannel>,
    channel_versions: &'a ChannelVersions,
    versions_seen: &'a BTreeMap<String, ChannelVersions>,
    metadata: CheckpointMetadata,
    new_versions: ChannelVersions,
    updated_channels: Option<Vec<String>>,
}

struct LoopCheckpoint<'a> {
    config: &'a mut RunnableConfig,
    checkpoint_id: &'a mut Option<String>,
    channels: &'a BTreeMap<String, ErasedChannel>,
    channel_versions: &'a ChannelVersions,
    versions_seen: &'a BTreeMap<String, ChannelVersions>,
    metadata: CheckpointMetadata,
    new_versions: ChannelVersions,
    updated_channels: Option<Vec<String>>,
    pending_tasks: &'a [PendingTaskRecord],
}

struct TaskResult {
    task: crate::schedule::PreparedTask,
    output: NodeOutput,
}

struct TaskResources {
    config: RunnableConfig,
    step: usize,
    writer: StreamWriter,
    cancel_token: CancellationToken,
    cache: Option<Arc<dyn Cache>>,
    store: Option<Arc<dyn Store>>,
    checkpointer: Option<Arc<dyn CheckpointSaver>>,
}

struct CachePlan {
    policy: CachePolicy,
    cache: Arc<dyn Cache>,
    namespace: Vec<String>,
    key: String,
}

/// Super-step graph execution engine.
#[derive(Clone)]
pub struct Engine {
    definition: Arc<EngineDefinition>,
    checkpointer: Option<Arc<dyn CheckpointSaver>>,
    store: Option<Arc<dyn Store>>,
    cache: Option<Arc<dyn Cache>>,
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine")
            .field("nodes", &self.definition.nodes.keys().collect::<Vec<_>>())
            .field("has_checkpointer", &self.checkpointer.is_some())
            .field("has_store", &self.store.is_some())
            .field("has_cache", &self.cache.is_some())
            .field("max_concurrency", &self.definition.max_concurrency)
            .finish()
    }
}

impl Engine {
    /// Creates an empty engine builder.
    pub fn builder() -> EngineBuilder {
        EngineBuilder::new()
    }

    /// Returns the checkpoint saver attached to this engine, if any.
    pub fn checkpointer(&self) -> Option<&Arc<dyn CheckpointSaver>> {
        self.checkpointer.as_ref()
    }

    /// Returns the store attached to this engine, if any.
    pub fn store(&self) -> Option<&Arc<dyn Store>> {
        self.store.as_ref()
    }

    /// Returns the cache attached to this engine, if any.
    pub fn cache(&self) -> Option<&Arc<dyn Cache>> {
        self.cache.as_ref()
    }

    /// Returns the user channel names declared on this engine.
    pub fn channel_names(&self) -> impl Iterator<Item = &str> {
        self.definition.channels.keys().map(String::as_str)
    }

    /// Clones this engine with a replacement checkpointer, store, and cache.
    ///
    /// Nested subgraphs use this to run with the parent graph's runtime
    /// resources while keeping the child definition.
    pub fn with_runtime(
        &self,
        checkpointer: Option<Arc<dyn CheckpointSaver>>,
        store: Option<Arc<dyn Store>>,
        cache: Option<Arc<dyn Cache>>,
    ) -> Self {
        Self {
            definition: Arc::clone(&self.definition),
            checkpointer,
            store,
            cache,
        }
    }

    /// Invokes the graph and returns its final state.
    ///
    /// Input can be a JSON value or a [`GraphInput`] / [`Command`]. A non-null
    /// JSON value must be an object mapping channel names to update values.
    /// Passing `null` resumes from the latest checkpoint of the configured
    /// thread, continuing interrupted nodes or pending triggers. A command may
    /// update state, route to explicit targets, or carry resume values for
    /// pending interrupts. Resuming an interrupt requires a checkpointer.
    ///
    /// When a run pauses on interrupts, the returned object includes the
    /// pending interrupt list under `__interrupt__`.
    pub async fn invoke(
        &self,
        input: impl Into<GraphInput>,
        config: &RunnableConfig,
    ) -> Result<Value> {
        let writer = StreamWriter::noop();
        self.run(input.into(), config, &writer).await
    }

    /// Invokes the graph with an explicit cancellation token.
    ///
    /// Cancellation stops tasks at cooperative boundaries, drops in-flight node
    /// futures (including model HTTP requests), and returns
    /// [`GraphError::NodeCancelled`]. Already committed checkpoints are kept.
    pub async fn invoke_with_cancel(
        &self,
        input: impl Into<GraphInput>,
        config: &RunnableConfig,
        cancel_token: &CancellationToken,
    ) -> Result<Value> {
        let writer = StreamWriter::noop().with_cancel_token(cancel_token.clone());
        self.run(input.into(), config, &writer).await
    }

    /// Invokes the graph while emitting stream events through `writer`.
    ///
    /// The writer's [`CancellationToken`] (see
    /// [`StreamWriter::with_cancel_token`]) controls cancellation.
    pub async fn invoke_with_writer(
        &self,
        input: impl Into<GraphInput>,
        config: &RunnableConfig,
        writer: &StreamWriter,
    ) -> Result<Value> {
        self.run(input.into(), config, writer).await
    }

    /// Streams events for a graph run while executing it in the background.
    ///
    /// Events are filtered by `modes`. Input accepts the same values and
    /// commands as [`invoke`](Self::invoke). The returned handle yields
    /// [`nano_types::StreamPart`] values and resolves its final state
    /// through [`StreamHandle::collect`] or [`StreamHandle::finish`].
    ///
    /// Dropping or calling [`StreamHandle::cancel`] cancels the background run.
    pub async fn stream(
        &self,
        input: impl Into<GraphInput>,
        config: &RunnableConfig,
        modes: impl Into<StreamModes>,
    ) -> Result<StreamHandle> {
        let cancel_token = CancellationToken::new();
        self.stream_with_cancel(input, config, modes, &cancel_token)
            .await
    }

    /// Streams a graph run sharing an explicit cancellation token.
    pub async fn stream_with_cancel(
        &self,
        input: impl Into<GraphInput>,
        config: &RunnableConfig,
        modes: impl Into<StreamModes>,
        cancel_token: &CancellationToken,
    ) -> Result<StreamHandle> {
        let input = input.into();
        let (writer, receiver) = stream_channel(modes);
        let cancel_token = cancel_token.clone();
        let writer = writer.with_cancel_token(cancel_token.clone());
        let engine = self.clone();
        let config = config.clone();
        let task_writer = writer.clone();
        drop(writer);
        let completion =
            tokio::spawn(async move { engine.run(input, &config, &task_writer).await });
        Ok(StreamHandle::new_with_cancel(
            receiver,
            completion,
            cancel_token,
        ))
    }

    async fn run(
        &self,
        input: GraphInput,
        config: &RunnableConfig,
        writer: &StreamWriter,
    ) -> Result<Value> {
        let cancel_token = writer.cancel_token().clone();
        if cancel_token.is_cancelled() {
            return Err(run_cancelled());
        }
        let (input_values, command) = match input {
            GraphInput::Values(values) => (Some(values), None),
            GraphInput::Command(command) => {
                if command.graph == Some(GraphTarget::Parent) {
                    return Err(GraphError::ParentCommand);
                }
                (None, Some(command))
            }
        };
        let loaded = match &self.checkpointer {
            Some(saver) => saver.get_tuple(config).await?,
            None => None,
        };
        let loaded_state = match &loaded {
            Some(tuple) => Some(self.restore_state(tuple)?),
            None => None,
        };

        let mut channels;
        let mut channel_versions;
        let mut versions_seen;
        let ext;
        let mut current_checkpoint_id;
        let mut latest_config;
        let mut pending_sends;
        let from_checkpoint = loaded.is_some();

        match loaded_state {
            Some(state) => {
                channels = state.channels;
                channel_versions = state.channel_versions;
                versions_seen = state.versions_seen;
                ext = state.ext;
                current_checkpoint_id = loaded.as_ref().map(|tuple| tuple.checkpoint.id.clone());
                latest_config = loaded
                    .as_ref()
                    .map(|tuple| tuple.config.clone())
                    .unwrap_or_else(|| config.clone());
                pending_sends = loaded
                    .as_ref()
                    .map(|tuple| tuple.checkpoint.pending_sends.clone())
                    .unwrap_or_default();
            }
            None => {
                channels = self.fresh_channels();
                channel_versions = BTreeMap::new();
                versions_seen = BTreeMap::new();
                ext = EngineExt::default();
                current_checkpoint_id = None;
                latest_config = config.clone();
                pending_sends = Vec::new();
            }
        }

        let metadata_step = loaded.as_ref().and_then(|tuple| tuple.metadata.step);
        let mut step = 0usize;
        let mut resumed_tasks = None;
        let mut resume_history = ext.resumes.clone();
        let mut resume_goto = Vec::new();
        let mut resume_updated_channels = BTreeSet::new();
        let mut start_input = false;
        let mut input_update = None;
        let mut explicit_goto = None;

        if let Some(command) = command {
            if let Some(resume) = &command.resume {
                if self.checkpointer.is_none() {
                    return Err(GraphError::InvalidGraph(
                        "resuming an interrupt requires a checkpointer".into(),
                    ));
                }
                if !from_checkpoint {
                    return Err(GraphError::UnknownInterrupt(
                        "no checkpoint exists for the configured thread".into(),
                    ));
                }
                let answers = resolve_resume_answers(&ext, resume)?;
                for (task_id, values) in answers {
                    resume_history.entry(task_id).or_default().extend(values);
                }
                pending_sends.clear();
                if let Some(update) = &command.update {
                    if let Some(object) = update.as_object() {
                        resume_updated_channels.extend(object.keys().cloned());
                    }
                    apply_input_values(&mut channels, &mut channel_versions, update.clone())?;
                }
                if !command.goto.is_empty() {
                    resume_goto = command.goto.clone();
                    let mut branch_writes = BTreeMap::new();
                    self.append_routes(command.goto.iter().cloned(), &mut branch_writes)?;
                    apply_branch_writes(&mut channels, &branch_writes, &mut channel_versions)?;
                }
                if !ext.pending_tasks.is_empty() {
                    step = paused_step(metadata_step);
                    resumed_tasks =
                        Some(self.prepare_resumed_tasks(&channels, &ext.pending_tasks)?);
                } else {
                    step = next_step(metadata_step);
                }
            } else {
                if command.update.is_none() && command.goto.is_empty() {
                    return Err(GraphError::EmptyInput);
                }
                pending_sends.clear();
                input_update = command.update;
                if !command.goto.is_empty() {
                    explicit_goto = Some(command.goto);
                }
                start_input = true;
            }
        } else if let Some(values) = input_values {
            if values.is_null() {
                if !from_checkpoint {
                    return Err(GraphError::EmptyInput);
                }
                if !ext.pending_tasks.is_empty() {
                    step = paused_step(metadata_step);
                    resumed_tasks =
                        Some(self.prepare_resumed_tasks(&channels, &ext.pending_tasks)?);
                } else {
                    step = next_step(metadata_step);
                }
            } else {
                pending_sends.clear();
                input_update = Some(values);
                start_input = true;
            }
        }

        if start_input {
            let mut new_versions = BTreeMap::new();
            if let Some(update) = input_update {
                new_versions.extend(apply_input_values(
                    &mut channels,
                    &mut channel_versions,
                    update,
                )?);
            }
            let mut branch_writes = BTreeMap::new();
            match explicit_goto {
                Some(routes) => self.append_routes(routes, &mut branch_writes)?,
                None => {
                    let state_map = collect_state_values(&channels)?;
                    let routes = evaluate_edges(
                        &self.definition.edges,
                        &self.definition.conditional_edges,
                        &NodeId::start(),
                        None,
                        &state_map,
                    )?;
                    self.append_routes(routes, &mut branch_writes)?;
                }
            }
            let branch_changed =
                apply_branch_writes(&mut channels, &branch_writes, &mut channel_versions)?;
            new_versions.extend(branch_changed);
            let updated = user_updated_channels(&new_versions);
            let metadata = CheckpointMetadata::new()
                .with_source(CheckpointSource::Input)
                .with_step(-1);
            let metadata_value = serde_json::to_value(&metadata)?;
            let initial_values =
                Value::Object(collect_state_values(&channels)?.into_iter().collect());
            let (next, task_snapshots) =
                self.describe_pending(0, &channels, &channel_versions, &versions_seen, &[], &[])?;
            let parent_config = current_checkpoint_id
                .as_ref()
                .map(|_| latest_config.clone());
            let draft = CheckpointDraft {
                channels: &channels,
                channel_versions: &channel_versions,
                versions_seen: &versions_seen,
                metadata,
                new_versions,
                updated_channels: updated,
            };
            if let Some(stored) = self
                .persist_checkpoint(&latest_config, current_checkpoint_id.as_deref(), draft)
                .await?
            {
                let payload = CheckpointPayload {
                    config: Some(stored.clone()),
                    metadata: metadata_value,
                    values: initial_values.clone(),
                    next,
                    parent_config,
                    tasks: task_snapshots,
                };
                emit_checkpoint(writer, payload, 0);
                current_checkpoint_id = stored.checkpoint_id.clone();
                latest_config = stored;
            }
            writer.send_values(initial_values, Vec::new());
            step = 0;
        }

        let recursion_limit = config.recursion_limit.unwrap_or(DEFAULT_RECURSION_LIMIT);

        loop {
            if step >= recursion_limit {
                return Err(GraphError::RecursionLimit {
                    limit: recursion_limit,
                });
            }
            let (tasks, preserve_pending_routes) = match resumed_tasks.take() {
                Some(mut tasks) => {
                    if !resume_goto.is_empty() || !resume_updated_channels.is_empty() {
                        let ready = prepare_next_tasks(
                            step,
                            &self.definition.nodes,
                            &channels,
                            &channel_versions,
                            &versions_seen,
                            &pending_sends,
                        )?;
                        pending_sends.clear();
                        let mut occupied: BTreeSet<String> =
                            tasks.iter().map(|task| task.id.clone()).collect();
                        for mut task in ready {
                            let already = tasks.iter().any(|existing| {
                                existing.node == task.node && existing.send_arg == task.send_arg
                            });
                            if already {
                                continue;
                            }
                            let from_goto = goto_schedules_task(&resume_goto, &task);
                            let from_update = task
                                .triggers
                                .iter()
                                .any(|trigger| resume_updated_channels.contains(trigger));
                            if from_goto || from_update {
                                task.id = unique_task_id(step, &task.node, &occupied);
                                occupied.insert(task.id.clone());
                                tasks.push(task);
                            }
                        }
                    }
                    resume_goto.clear();
                    resume_updated_channels.clear();
                    (tasks, true)
                }
                None => {
                    let tasks = prepare_next_tasks(
                        step,
                        &self.definition.nodes,
                        &channels,
                        &channel_versions,
                        &versions_seen,
                        &pending_sends,
                    )?;
                    pending_sends.clear();
                    (tasks, false)
                }
            };
            if tasks.is_empty() {
                break;
            }
            if cancel_token.is_cancelled() {
                return Err(GraphError::NodeCancelled {
                    node: tasks
                        .first()
                        .map(|task| task.node.to_string())
                        .unwrap_or_else(|| RUN_CANCELLED_NODE.to_owned()),
                });
            }

            let before_tasks: Vec<crate::schedule::PreparedTask> = tasks
                .iter()
                .filter(|task| {
                    !task.resumed && self.definition.interrupt_before.contains(&task.node)
                })
                .cloned()
                .collect();
            if !before_tasks.is_empty() {
                if self.checkpointer.is_none() {
                    return Err(GraphError::InvalidGraph(
                        "interrupt_before requires a checkpointer".into(),
                    ));
                }
                let mut pending_tasks: Vec<PendingTaskRecord> = before_tasks
                    .iter()
                    .map(|task| PendingTaskRecord {
                        id: task.id.clone(),
                        node: task.node.clone(),
                        send_arg: task.send_arg.clone(),
                        interrupts: Vec::new(),
                    })
                    .collect();
                for task in tasks.iter().filter(|task| task.resumed) {
                    if pending_tasks.iter().any(|pending| pending.id == task.id) {
                        continue;
                    }
                    pending_tasks.push(PendingTaskRecord {
                        id: task.id.clone(),
                        node: task.node.clone(),
                        send_arg: task.send_arg.clone(),
                        interrupts: Vec::new(),
                    });
                }
                let current_ext =
                    EngineExt::from_pending(pending_tasks, Vec::new(), &mut resume_history);
                let mut metadata = CheckpointMetadata::new()
                    .with_source(CheckpointSource::Loop)
                    .with_step(i64::try_from(step).unwrap_or(i64::MAX));
                current_ext.attach_to(&mut metadata)?;
                let state_value = self
                    .save_loop_checkpoint(
                        step,
                        LoopCheckpoint {
                            config: &mut latest_config,
                            checkpoint_id: &mut current_checkpoint_id,
                            channels: &channels,
                            channel_versions: &channel_versions,
                            versions_seen: &versions_seen,
                            metadata,
                            new_versions: BTreeMap::new(),
                            updated_channels: None,
                            pending_tasks: &current_ext.pending_tasks,
                        },
                        writer,
                    )
                    .await?;
                writer.send_values(state_value.clone(), Vec::new());
                return Ok(state_value);
            }

            for task in &tasks {
                versions_seen.insert(task.node.to_string(), channel_versions.clone());
            }

            let state_snapshot = Arc::new(collect_state_values(&channels)?);
            let results = self
                .execute_tasks(
                    tasks,
                    state_snapshot,
                    &latest_config,
                    step,
                    writer,
                    &cancel_token,
                    &resume_history,
                )
                .await?;
            if cancel_token.is_cancelled() {
                return Err(run_cancelled());
            }

            let mut writes: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            let mut pending_tasks: Vec<PendingTaskRecord> = Vec::new();
            let mut boundary_only: Vec<Interrupt> = Vec::new();
            for result in &results {
                if !result.output.interrupts.is_empty() {
                    let mut interrupts = result.output.interrupts.clone();
                    if self.definition.interrupt_after.contains(&result.task.node) {
                        interrupts.push(boundary_interrupt(
                            "after",
                            &result.task.node,
                            &result.task.id,
                        ));
                    }
                    pending_tasks.push(PendingTaskRecord {
                        id: result.task.id.clone(),
                        node: result.task.node.clone(),
                        send_arg: result.task.send_arg.clone(),
                        interrupts,
                    });
                } else if self.definition.interrupt_after.contains(&result.task.node) {
                    boundary_only.push(boundary_interrupt(
                        "after",
                        &result.task.node,
                        &result.task.id,
                    ));
                }
                let spec = self
                    .definition
                    .nodes
                    .get(&result.task.node)
                    .ok_or_else(|| GraphError::TaskNotFound(result.task.node.to_string()))?;
                for (channel, value) in &result.output.updates {
                    if is_internal_channel(channel) {
                        return Err(GraphError::InvalidNodeReturnValue(format!(
                            "node `{}` cannot write internal channel `{channel}`",
                            spec.name
                        )));
                    }
                    if !self.definition.channels.contains_key(channel) {
                        return Err(GraphError::InvalidNodeReturnValue(format!(
                            "node `{}` wrote unknown channel `{channel}`",
                            spec.name
                        )));
                    }
                    if !spec.writes.is_empty() && !spec.writes.contains(channel) {
                        return Err(GraphError::InvalidNodeReturnValue(format!(
                            "node `{}` wrote undeclared channel `{channel}`",
                            spec.name
                        )));
                    }
                    writes
                        .entry(channel.clone())
                        .or_default()
                        .push(value.clone());
                }
            }

            if (!pending_tasks.is_empty() || !boundary_only.is_empty())
                && self.checkpointer.is_none()
            {
                return Err(GraphError::InvalidGraph(
                    "node interrupts require a checkpointer".into(),
                ));
            }

            // A resumed super-step re-runs only the interrupted tasks. Branch
            // payloads written by siblings that already finished (or that have
            // not run yet, in the interrupt_before case) must stay pending.
            let changed = if preserve_pending_routes {
                apply_user_writes(&mut channels, &writes, &mut channel_versions)?
            } else {
                apply_writes(&mut channels, &writes, &mut channel_versions)?
            };
            for (name, version) in &changed {
                if let Some(node_name) = internal_node_name(name) {
                    versions_seen
                        .entry(node_name.to_owned())
                        .or_default()
                        .insert(name.clone(), *version);
                }
            }

            let state_after = collect_state_values(&channels)?;
            let mut branch_writes: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            for result in &results {
                if !result.output.interrupts.is_empty() {
                    continue;
                }
                let routes = evaluate_edges(
                    &self.definition.edges,
                    &self.definition.conditional_edges,
                    &result.task.node,
                    Some(&result.output),
                    &state_after,
                )?;
                self.append_routes(routes, &mut branch_writes)?;
            }

            let branch_changed = if preserve_pending_routes {
                apply_branch_writes_preserving(
                    &mut channels,
                    &branch_writes,
                    &mut channel_versions,
                )?
            } else {
                apply_branch_writes(&mut channels, &branch_writes, &mut channel_versions)?
            };
            let mut new_versions = changed;
            new_versions.extend(branch_changed);
            let updated = user_updated_channels(&new_versions);

            for result in &results {
                if result.output.updates.is_empty() {
                    continue;
                }
                let data = BTreeMap::from([(
                    result.task.node.to_string(),
                    Value::Object(result.output.updates.clone().into_iter().collect()),
                )]);
                writer.send_updates(data);
            }

            let current_ext =
                EngineExt::from_pending(pending_tasks, boundary_only, &mut resume_history);
            let interrupts = current_ext.interrupts.clone();
            let mut metadata = CheckpointMetadata::new()
                .with_source(CheckpointSource::Loop)
                .with_step(i64::try_from(step).unwrap_or(i64::MAX));
            current_ext.attach_to(&mut metadata)?;
            let state_value = self
                .save_loop_checkpoint(
                    step,
                    LoopCheckpoint {
                        config: &mut latest_config,
                        checkpoint_id: &mut current_checkpoint_id,
                        channels: &channels,
                        channel_versions: &channel_versions,
                        versions_seen: &versions_seen,
                        metadata,
                        new_versions,
                        updated_channels: updated,
                        pending_tasks: &current_ext.pending_tasks,
                    },
                    writer,
                )
                .await?;

            writer.send_values(state_value, interrupts.clone());

            if !interrupts.is_empty() {
                return self.output_with_interrupts(&channels, &interrupts);
            }
            step += 1;
        }

        let values = collect_state_values(&channels)?;
        Ok(Value::Object(values.into_iter().collect()))
    }

    /// Fetches the latest (or configured) state snapshot from the checkpointer.
    pub async fn get_state(&self, config: &RunnableConfig) -> Result<StateSnapshot> {
        let saver = self
            .checkpointer
            .as_ref()
            .ok_or_else(|| GraphError::InvalidGraph("get_state requires a checkpointer".into()))?;
        let Some(tuple) = saver.get_tuple(config).await? else {
            return Ok(StateSnapshot {
                values: Value::Object(serde_json::Map::new()),
                next: Vec::new(),
                config: config.clone(),
                metadata: None,
                created_at: None,
                parent_config: None,
                tasks: Vec::new(),
                interrupts: Vec::new(),
            });
        };
        self.snapshot_from_tuple(&tuple)
    }

    /// Lists historical state snapshots matching the config and list options.
    pub async fn get_state_history(
        &self,
        config: &RunnableConfig,
        opts: ListOpts,
    ) -> Result<Vec<StateSnapshot>> {
        let saver = self.checkpointer.as_ref().ok_or_else(|| {
            GraphError::InvalidGraph("get_state_history requires a checkpointer".into())
        })?;
        let tuples = saver.list(config, opts).await?;
        let mut snapshots = Vec::with_capacity(tuples.len());
        for tuple in &tuples {
            snapshots.push(self.snapshot_from_tuple(tuple)?);
        }
        Ok(snapshots)
    }

    /// Applies a manual state update as a new checkpoint.
    pub async fn update_state(
        &self,
        config: &RunnableConfig,
        values: Value,
    ) -> Result<RunnableConfig> {
        let saver = self.checkpointer.as_ref().ok_or_else(|| {
            GraphError::InvalidGraph("update_state requires a checkpointer".into())
        })?;
        let tuple = saver.get_tuple(config).await?.ok_or_else(|| {
            GraphError::TaskNotFound("checkpoint for the configured thread".into())
        })?;
        let mut restored = self.restore_state(&tuple)?;
        let changed = apply_input_values(
            &mut restored.channels,
            &mut restored.channel_versions,
            values,
        )?;
        let updated = user_updated_channels(&changed);
        let mut metadata = CheckpointMetadata::new()
            .with_source(CheckpointSource::Update)
            .with_step(tuple.metadata.step.unwrap_or(-1));
        restored.ext.attach_to(&mut metadata)?;
        let draft = CheckpointDraft {
            channels: &restored.channels,
            channel_versions: &restored.channel_versions,
            versions_seen: &restored.versions_seen,
            metadata,
            new_versions: changed,
            updated_channels: updated,
        };
        self.persist_checkpoint(config, Some(&tuple.checkpoint.id), draft)
            .await?
            .ok_or_else(|| GraphError::Internal("checkpointer disappeared".into()))
    }

    fn append_routes(
        &self,
        routes: impl IntoIterator<Item = Goto>,
        branch_writes: &mut BTreeMap<String, Vec<Value>>,
    ) -> Result<()> {
        for route in routes {
            if let Goto::Node(target) = &route
                && !target.is_end()
                && !target.is_start()
                && !self.definition.nodes.contains_key(target)
            {
                return Err(GraphError::InvalidGraph(format!(
                    "route references unknown node `{target}`"
                )));
            }
            if let Goto::Send(send) = &route
                && !send.node.is_end()
                && !send.node.is_start()
                && !self.definition.nodes.contains_key(&send.node)
            {
                return Err(GraphError::InvalidGraph(format!(
                    "route references unknown node `{}`",
                    send.node
                )));
            }
            append_route_writes(branch_writes, route)?;
        }
        Ok(())
    }

    async fn save_loop_checkpoint(
        &self,
        step: usize,
        checkpoint: LoopCheckpoint<'_>,
        writer: &StreamWriter,
    ) -> Result<Value> {
        let state_value = Value::Object(
            collect_state_values(checkpoint.channels)?
                .into_iter()
                .collect(),
        );
        let (next, task_snapshots) = self.describe_pending(
            step.saturating_add(1),
            checkpoint.channels,
            checkpoint.channel_versions,
            checkpoint.versions_seen,
            checkpoint.pending_tasks,
            &[],
        )?;
        let metadata_value = serde_json::to_value(&checkpoint.metadata)?;
        let parent_config = checkpoint
            .checkpoint_id
            .as_ref()
            .map(|_| (*checkpoint.config).clone());
        let parent_id = checkpoint.checkpoint_id.clone();
        let draft = CheckpointDraft {
            channels: checkpoint.channels,
            channel_versions: checkpoint.channel_versions,
            versions_seen: checkpoint.versions_seen,
            metadata: checkpoint.metadata,
            new_versions: checkpoint.new_versions,
            updated_channels: checkpoint.updated_channels,
        };
        if let Some(stored) = self
            .persist_checkpoint(checkpoint.config, parent_id.as_deref(), draft)
            .await?
        {
            let payload = CheckpointPayload {
                config: Some(stored.clone()),
                metadata: metadata_value,
                values: state_value.clone(),
                next,
                parent_config,
                tasks: task_snapshots,
            };
            emit_checkpoint(writer, payload, step);
            *checkpoint.checkpoint_id = stored.checkpoint_id.clone();
            *checkpoint.config = stored;
        }
        Ok(state_value)
    }

    fn fresh_channels(&self) -> BTreeMap<String, ErasedChannel> {
        let mut channels = BTreeMap::new();
        for (name, factory) in &self.definition.channels {
            channels.insert(name.clone(), factory());
        }
        for node in self.definition.nodes.keys() {
            channels.insert(
                branch_channel_name(node),
                ErasedChannel::new(Topic::<Value>::new()),
            );
        }
        channels
    }

    fn restore_channels(&self, checkpoint: &Checkpoint) -> Result<BTreeMap<String, ErasedChannel>> {
        let mut channels = self.fresh_channels();
        for (name, channel) in channels.iter_mut() {
            if let Some(value) = checkpoint.channel_values.get(name) {
                let restored = channel
                    .restore(value.clone())
                    .map_err(|error| error.into_graph_error(name.clone()))?;
                *channel = restored;
            }
        }
        Ok(channels)
    }

    fn restore_state(&self, tuple: &CheckpointTuple) -> Result<RestoredState> {
        Ok(RestoredState {
            channels: self.restore_channels(&tuple.checkpoint)?,
            channel_versions: tuple.checkpoint.channel_versions.clone(),
            versions_seen: tuple.checkpoint.versions_seen.clone(),
            ext: EngineExt::from_metadata(&tuple.metadata)?,
        })
    }

    fn checkpoint_values(
        &self,
        channels: &BTreeMap<String, ErasedChannel>,
    ) -> Result<BTreeMap<String, Value>> {
        let mut values = BTreeMap::new();
        for (name, channel) in channels {
            let value = channel
                .checkpoint()
                .map_err(|error| error.into_graph_error(name.clone()))?;
            values.insert(name.clone(), value);
        }
        Ok(values)
    }

    async fn persist_checkpoint(
        &self,
        base_config: &RunnableConfig,
        parent_checkpoint_id: Option<&str>,
        draft: CheckpointDraft<'_>,
    ) -> Result<Option<RunnableConfig>> {
        let Some(saver) = &self.checkpointer else {
            return Ok(None);
        };
        let channel_values = self.checkpoint_values(draft.channels)?;
        let mut checkpoint = Checkpoint::new(channel_values, draft.channel_versions.clone());
        checkpoint.versions_seen = draft.versions_seen.clone();
        checkpoint.updated_channels = draft.updated_channels;
        let mut storage_config = base_config.clone();
        storage_config.checkpoint_id = parent_checkpoint_id.map(str::to_owned);
        let stored = saver
            .put(
                &storage_config,
                checkpoint,
                draft.metadata,
                draft.new_versions,
            )
            .await?;
        Ok(Some(stored))
    }

    fn prepare_resumed_tasks(
        &self,
        channels: &BTreeMap<String, ErasedChannel>,
        pending: &[PendingTaskRecord],
    ) -> Result<Vec<crate::schedule::PreparedTask>> {
        let mut tasks = Vec::with_capacity(pending.len());
        for record in pending {
            let spec = self.definition.nodes.get(&record.node).ok_or_else(|| {
                GraphError::InvalidGraph(format!(
                    "interrupted node `{}` is not defined in this engine",
                    record.node
                ))
            })?;
            let input = match &record.send_arg {
                Some(arg) => arg.clone(),
                None => project_state_input(spec, channels)?,
            };
            tasks.push(crate::schedule::PreparedTask {
                id: record.id.clone(),
                node: record.node.clone(),
                input,
                triggers: vec!["resume".to_owned()],
                send_arg: record.send_arg.clone(),
                resumed: true,
            });
        }
        Ok(tasks)
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_tasks(
        &self,
        mut tasks: Vec<crate::schedule::PreparedTask>,
        state: Arc<BTreeMap<String, Value>>,
        config: &RunnableConfig,
        step: usize,
        writer: &StreamWriter,
        cancel_token: &CancellationToken,
        resume_history: &BTreeMap<String, Vec<Value>>,
    ) -> Result<Vec<TaskResult>> {
        tasks.sort_by(|left, right| left.id.cmp(&right.id));
        let cancellation_node = tasks
            .first()
            .map(|task| task.node.to_string())
            .unwrap_or_else(|| RUN_CANCELLED_NODE.to_owned());
        if cancel_token.is_cancelled() {
            return Err(GraphError::NodeCancelled {
                node: cancellation_node,
            });
        }
        let semaphore = Arc::new(Semaphore::new(self.definition.max_concurrency));
        let mut join_set = JoinSet::new();
        let mut started: Vec<(String, NodeId)> = Vec::with_capacity(tasks.len());
        for task in tasks {
            if cancel_token.is_cancelled() {
                join_set.abort_all();
                return Err(GraphError::NodeCancelled {
                    node: cancellation_node,
                });
            }
            let spec = self
                .definition
                .nodes
                .get(&task.node)
                .cloned()
                .ok_or_else(|| GraphError::TaskNotFound(task.node.to_string()))?;
            emit_task_started(
                writer,
                step,
                TaskPayload {
                    id: task.id.clone(),
                    name: task.node.clone(),
                    input: task.input.clone(),
                    triggers: task.triggers.clone(),
                },
            );
            let task_id = task.id.clone();
            let task_node = task.node.clone();
            started.push((task_id.clone(), task_node.clone()));
            let resume_values = resume_history.get(&task.id).cloned().unwrap_or_default();
            let state = Arc::clone(&state);
            let semaphore = Arc::clone(&semaphore);
            let resources = TaskResources {
                config: config.clone(),
                step,
                writer: writer.clone(),
                cancel_token: cancel_token.clone(),
                cache: self.cache.clone(),
                store: self.store.clone(),
                checkpointer: self.checkpointer.clone(),
            };
            join_set.spawn(async move {
                let outcome = match semaphore.acquire_owned().await {
                    Ok(_permit) => execute_task(task, spec, state, resume_values, resources).await,
                    Err(_) => Err(GraphError::Internal("concurrency semaphore closed".into())),
                };
                (task_id, task_node, outcome)
            });
        }

        let mut outcomes = Vec::new();
        let mut first_error = None;
        let mut cancel_triggered = false;
        loop {
            let joined = if first_error.is_some() {
                join_set.join_next().await
            } else {
                tokio::select! {
                    biased;
                    () = cancel_token.cancelled() => {
                        cancel_triggered = true;
                        first_error = Some(GraphError::NodeCancelled {
                            node: cancellation_node.clone(),
                        });
                        join_set.abort_all();
                        continue;
                    }
                    joined = join_set.join_next() => joined,
                }
            };
            let Some(joined) = joined else {
                break;
            };
            match joined {
                Ok((id, node, result)) => {
                    if let Err(error) = &result
                        && first_error.is_none()
                    {
                        first_error = Some(error.clone());
                        join_set.abort_all();
                    }
                    outcomes.push((id, node, result));
                }
                Err(join_error) => {
                    if !cancel_triggered && first_error.is_none() {
                        first_error = Some(GraphError::Internal(format!(
                            "task join error: {join_error}"
                        )));
                        join_set.abort_all();
                    }
                }
            }
        }

        outcomes.sort_by(|left, right| left.0.cmp(&right.0));
        let completed_ids: BTreeSet<String> =
            outcomes.iter().map(|(id, _, _)| id.clone()).collect();
        let mut results = Vec::new();
        for (id, node, outcome) in outcomes {
            match outcome {
                Ok(result) => {
                    emit_task_finished(
                        writer,
                        step,
                        TaskResultPayload {
                            id,
                            name: node,
                            error: None,
                            interrupts: result.output.interrupts.clone(),
                            result: result.output.updates.clone(),
                        },
                    );
                    results.push(result);
                }
                Err(error) => {
                    emit_task_finished(
                        writer,
                        step,
                        TaskResultPayload {
                            id,
                            name: node,
                            error: Some(error.to_string()),
                            interrupts: Vec::new(),
                            result: BTreeMap::new(),
                        },
                    );
                }
            }
        }
        if cancel_triggered {
            for (id, node) in &started {
                if completed_ids.contains(id) {
                    continue;
                }
                let error = GraphError::NodeCancelled {
                    node: node.to_string(),
                };
                emit_task_finished(
                    writer,
                    step,
                    TaskResultPayload {
                        id: id.clone(),
                        name: node.clone(),
                        error: Some(error.to_string()),
                        interrupts: Vec::new(),
                        result: BTreeMap::new(),
                    },
                );
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(results)
    }

    fn output_with_interrupts(
        &self,
        channels: &BTreeMap<String, ErasedChannel>,
        interrupts: &[Interrupt],
    ) -> Result<Value> {
        let values = collect_state_values(channels)?;
        let mut object: serde_json::Map<String, Value> = values.into_iter().collect();
        let encoded = interrupts
            .iter()
            .map(serde_json::to_value)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        object.insert(INTERRUPT.to_owned(), Value::Array(encoded));
        Ok(Value::Object(object))
    }

    fn describe_pending(
        &self,
        step: usize,
        channels: &BTreeMap<String, ErasedChannel>,
        channel_versions: &ChannelVersions,
        versions_seen: &BTreeMap<String, ChannelVersions>,
        pending_tasks: &[PendingTaskRecord],
        pending_sends: &[nano_types::Send],
    ) -> Result<(Vec<NodeId>, Vec<TaskSnapshot>)> {
        let pending_nodes: BTreeSet<NodeId> =
            pending_tasks.iter().map(|task| task.node.clone()).collect();
        let mut next = BTreeSet::new();
        let mut tasks = Vec::new();
        for task in pending_tasks {
            next.insert(task.node.clone());
            tasks.push(TaskSnapshot {
                id: task.id.clone(),
                name: task.node.clone(),
                path: self.task_path(&task.node),
                error: None,
                interrupts: task.interrupts.clone(),
                state: task.send_arg.clone(),
                result: None,
            });
        }
        let prepared = prepare_next_tasks(
            step,
            &self.definition.nodes,
            channels,
            channel_versions,
            versions_seen,
            pending_sends,
        )?;
        for task in prepared {
            if pending_nodes.contains(&task.node) {
                continue;
            }
            next.insert(task.node.clone());
            tasks.push(TaskSnapshot {
                id: task.id,
                name: task.node.clone(),
                path: self.task_path(&task.node),
                error: None,
                interrupts: Vec::new(),
                state: Some(task.input),
                result: None,
            });
        }
        Ok((next.into_iter().collect(), tasks))
    }

    fn task_path(&self, node: &NodeId) -> Vec<String> {
        if self
            .definition
            .nodes
            .get(node)
            .is_some_and(|spec| spec.nested)
        {
            vec![node.to_string()]
        } else {
            Vec::new()
        }
    }

    fn snapshot_from_tuple(&self, tuple: &CheckpointTuple) -> Result<StateSnapshot> {
        let restored = self.restore_state(tuple)?;
        let values = collect_state_values(&restored.channels)?;
        let (next, task_snapshots) = self.describe_pending(
            0,
            &restored.channels,
            &restored.channel_versions,
            &restored.versions_seen,
            &restored.ext.pending_tasks,
            &tuple.checkpoint.pending_sends,
        )?;
        Ok(StateSnapshot {
            values: Value::Object(values.into_iter().collect()),
            next,
            config: tuple.config.clone(),
            metadata: Some(serde_json::to_value(&tuple.metadata)?),
            created_at: Some(tuple.checkpoint.ts.clone()),
            parent_config: tuple.parent_config.clone(),
            tasks: task_snapshots,
            interrupts: restored.ext.interrupts,
        })
    }
}

fn paused_step(metadata_step: Option<i64>) -> usize {
    let step = metadata_step.unwrap_or(0).max(0).unsigned_abs();
    usize::try_from(step).unwrap_or(usize::MAX)
}

fn next_step(metadata_step: Option<i64>) -> usize {
    let step = metadata_step
        .map(|step| step.saturating_add(1))
        .unwrap_or(0)
        .max(0);
    usize::try_from(step).unwrap_or(usize::MAX)
}

fn boundary_interrupt(kind: &str, node: &NodeId, task_id: &str) -> Interrupt {
    Interrupt::new(serde_json::json!({
        "type": format!("interrupt_{kind}"),
        "node": node.as_str(),
    }))
    .with_id(format!("interrupt_{kind}:{task_id}"))
}

fn resolve_resume_answers(
    ext: &EngineExt,
    resume: &Resume,
) -> Result<BTreeMap<String, Vec<Value>>> {
    let mut pending: BTreeMap<String, &Interrupt> = BTreeMap::new();
    for interrupt in &ext.interrupts {
        if pending.insert(interrupt.id.clone(), interrupt).is_some() {
            return Err(GraphError::UnknownInterrupt(format!(
                "interrupt id `{}` is ambiguous",
                interrupt.id
            )));
        }
    }
    if pending.is_empty() {
        return Err(GraphError::UnknownInterrupt(
            "no pending interrupts on the configured thread".into(),
        ));
    }

    let answers = match resume {
        Resume::Single(value) => {
            if pending.len() > 1 {
                return Err(GraphError::UnknownInterrupt(
                    "multiple pending interrupts are ambiguous; resume with a map keyed by interrupt id"
                        .into(),
                ));
            }
            let id = pending.keys().next().cloned().unwrap_or_default();
            BTreeMap::from([(id, value.clone())])
        }
        Resume::ById(map) => {
            if map.is_empty() {
                return Err(GraphError::UnknownInterrupt("resume map is empty".into()));
            }
            for id in map.keys() {
                if !pending.contains_key(id) {
                    return Err(GraphError::UnknownInterrupt(format!(
                        "interrupt `{id}` is not pending"
                    )));
                }
            }
            for interrupt in &ext.interrupts {
                if !map.contains_key(&interrupt.id) {
                    return Err(GraphError::UnknownInterrupt(format!(
                        "missing resume value for interrupt `{}`",
                        interrupt.id
                    )));
                }
            }
            map.clone()
        }
    };

    let mut resolved = BTreeMap::new();
    for task in &ext.pending_tasks {
        let mut values = Vec::with_capacity(task.interrupts.len());
        for interrupt in &task.interrupts {
            let value = answers.get(&interrupt.id).ok_or_else(|| {
                GraphError::UnknownInterrupt(format!(
                    "missing resume value for interrupt `{}` on task `{}`",
                    interrupt.id, task.id
                ))
            })?;
            values.push(value.clone());
        }
        if !values.is_empty() {
            resolved.insert(task.id.clone(), values);
        }
    }
    Ok(resolved)
}

fn goto_schedules_task(gotos: &[Goto], task: &crate::schedule::PreparedTask) -> bool {
    gotos.iter().any(|goto| match goto {
        Goto::Node(node) => task.node == *node && task.send_arg.is_none(),
        Goto::Send(send) => task.node == send.node && task.send_arg.as_ref() == Some(&send.arg),
    })
}

fn unique_task_id(step: usize, node: &NodeId, occupied: &BTreeSet<String>) -> String {
    let mut counter = 0usize;
    loop {
        let id = format!("{step}:{node}:{counter}");
        if !occupied.contains(&id) {
            return id;
        }
        counter += 1;
    }
}

fn user_updated_channels(changes: &ChannelVersions) -> Option<Vec<String>> {
    let channels: Vec<String> = changes
        .keys()
        .filter(|name| !is_internal_channel(name))
        .cloned()
        .collect();
    if channels.is_empty() {
        None
    } else {
        Some(channels)
    }
}

fn emit_checkpoint(writer: &StreamWriter, payload: CheckpointPayload, step: usize) {
    if !writer.enabled(StreamMode::Checkpoints) && !writer.enabled(StreamMode::Debug) {
        return;
    }
    writer.send_checkpoint(payload.clone());
    writer.send_debug(DebugEvent {
        step,
        timestamp: now_iso8601(),
        event: DebugEventKind::Checkpoint(Box::new(payload)),
    });
}

fn emit_task_started(writer: &StreamWriter, step: usize, payload: TaskPayload) {
    if !writer.enabled(StreamMode::Tasks) && !writer.enabled(StreamMode::Debug) {
        return;
    }
    writer.send_task_started(payload.clone());
    writer.send_debug(DebugEvent {
        step,
        timestamp: now_iso8601(),
        event: DebugEventKind::Task(payload),
    });
}

fn emit_task_finished(writer: &StreamWriter, step: usize, payload: TaskResultPayload) {
    if !writer.enabled(StreamMode::Tasks) && !writer.enabled(StreamMode::Debug) {
        return;
    }
    writer.send_task_finished(payload.clone());
    writer.send_debug(DebugEvent {
        step,
        timestamp: now_iso8601(),
        event: DebugEventKind::TaskResult(payload),
    });
}

async fn execute_task(
    task: crate::schedule::PreparedTask,
    spec: NodeSpec,
    state: Arc<BTreeMap<String, Value>>,
    resume_values: Vec<Value>,
    resources: TaskResources,
) -> Result<TaskResult> {
    let TaskResources {
        config,
        step,
        writer,
        cancel_token,
        cache,
        store,
        checkpointer,
    } = resources;
    if cancel_token.is_cancelled() {
        return Err(GraphError::NodeCancelled {
            node: spec.name.to_string(),
        });
    }
    let cache_plan = if !task.resumed && resume_values.is_empty() {
        match (spec.cache.as_ref(), cache.as_ref()) {
            (Some(policy), Some(cache)) => {
                let namespace = vec![spec.name.to_string()];
                let key = hash_key(&serde_json::json!({
                    "node": spec.name.as_str(),
                    "input": &task.input,
                    "send_arg": &task.send_arg,
                }))?;
                if let Some(value) = cache.get(&namespace, &key).await? {
                    let output: NodeOutput = serde_json::from_value(value)?;
                    return Ok(TaskResult { task, output });
                }
                Some(CachePlan {
                    policy: policy.clone(),
                    cache: Arc::clone(cache),
                    namespace,
                    key,
                })
            }
            _ => None,
        }
    } else {
        None
    };
    let max_attempts = spec
        .retry
        .as_ref()
        .map(|policy| policy.max_attempts)
        .unwrap_or(1)
        .max(1);
    let mut attempt = 1u32;
    loop {
        if cancel_token.is_cancelled() {
            return Err(GraphError::NodeCancelled {
                node: spec.name.to_string(),
            });
        }
        let heartbeat = Heartbeat::new();
        let ctx = NodeContext {
            node: task.node.clone(),
            step,
            attempt,
            config: config.clone(),
            state: Arc::clone(&state),
            send_arg: task.send_arg.clone(),
            resumed: task.resumed,
            writer: writer.clone(),
            cancel_token: cancel_token.clone(),
            heartbeat: heartbeat.clone(),
            resume_values: Arc::new(resume_values.clone()),
            interrupt_calls: Arc::new(AtomicUsize::new(0)),
            interrupt_prefix: task.id.clone(),
            store: store.clone(),
            checkpointer: checkpointer.clone(),
            cache: cache.clone(),
        };
        let call = spec.runnable.call(&ctx, task.input.clone());
        let outcome = call_with_timeout(
            &spec.name,
            spec.timeout.as_ref(),
            &heartbeat,
            &cancel_token,
            call,
        )
        .await;
        match outcome {
            Ok(Ok(output)) => {
                if cancel_token.is_cancelled() {
                    return Err(GraphError::NodeCancelled {
                        node: spec.name.to_string(),
                    });
                }
                if output.interrupts.is_empty()
                    && let Some(plan) = &cache_plan
                {
                    let value = serde_json::to_value(&output)?;
                    let ttl = plan.policy.ttl.map(Duration::from_secs);
                    plan.cache
                        .put(&plan.namespace, &plan.key, value, ttl)
                        .await?;
                }
                return Ok(TaskResult { task, output });
            }
            Ok(Err(NodeError::Interrupted(interrupt))) => {
                return Ok(TaskResult {
                    task,
                    output: NodeOutput::new().with_interrupt(interrupt),
                });
            }
            Ok(Err(NodeError::Cancelled)) => {
                return Err(GraphError::NodeCancelled {
                    node: spec.name.to_string(),
                });
            }
            Ok(Err(NodeError::Failed(message))) => {
                if cancel_token.is_cancelled() {
                    return Err(GraphError::NodeCancelled {
                        node: spec.name.to_string(),
                    });
                }
                if attempt >= max_attempts {
                    return Err(GraphError::Internal(format!(
                        "node `{}` failed after {attempt} attempt(s): {message}",
                        spec.name
                    )));
                }
            }
            Err(timeout_error) => {
                if cancel_token.is_cancelled() {
                    return Err(GraphError::NodeCancelled {
                        node: spec.name.to_string(),
                    });
                }
                if attempt >= max_attempts {
                    return Err(timeout_error);
                }
            }
        }
        if let Some(policy) = spec.retry.as_ref() {
            let delay = retry_delay(policy, attempt);
            if !delay.is_zero() {
                tokio::select! {
                    biased;
                    () = cancel_token.cancelled() => {
                        return Err(GraphError::NodeCancelled {
                            node: spec.name.to_string(),
                        });
                    }
                    () = tokio::time::sleep(delay) => {}
                }
            }
        }
        attempt += 1;
    }
}

async fn call_with_timeout<F>(
    node: &NodeId,
    policy: Option<&TimeoutPolicy>,
    heartbeat: &Heartbeat,
    cancel_token: &CancellationToken,
    future: F,
) -> Result<NodeResult<NodeOutput>>
where
    F: Future<Output = NodeResult<NodeOutput>>,
{
    let (run_limit, idle_limit) = match policy {
        Some(policy) => (
            policy.run_timeout.map(Duration::from_secs_f64),
            policy.idle_timeout.map(Duration::from_secs_f64),
        ),
        None => (None, None),
    };
    let started = tokio::time::Instant::now();
    tokio::pin!(future);
    let run_future = async {
        match run_limit {
            Some(limit) => tokio::time::sleep(limit).await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::pin!(run_future);
    let idle_future = async {
        match idle_limit {
            Some(limit) => loop {
                let sleep = tokio::time::sleep(limit);
                tokio::pin!(sleep);
                tokio::select! {
                    () = &mut sleep => break,
                    _ = heartbeat.notified() => {}
                }
            },
            None => std::future::pending::<()>().await,
        }
    };
    tokio::pin!(idle_future);
    let cancel_future = cancel_token.cancelled();
    tokio::pin!(cancel_future);
    tokio::select! {
        biased;
        () = &mut cancel_future => Err(GraphError::NodeCancelled {
            node: node.to_string(),
        }),
        result = &mut future => Ok(result),
        () = &mut run_future => Err(GraphError::NodeTimeout {
            node: node.to_string(),
            kind: TimeoutKind::Run,
            elapsed_ms: elapsed_ms(started),
        }),
        () = &mut idle_future => Err(GraphError::NodeTimeout {
            node: node.to_string(),
            kind: TimeoutKind::Idle,
            elapsed_ms: elapsed_ms(started),
        }),
    }
}

const RUN_CANCELLED_NODE: &str = "run";

fn run_cancelled() -> GraphError {
    GraphError::NodeCancelled {
        node: RUN_CANCELLED_NODE.to_owned(),
    }
}

fn elapsed_ms(started: tokio::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn retry_delay(policy: &RetryPolicy, attempt: u32) -> Duration {
    let base = policy.delay(attempt);
    if !policy.jitter {
        return base;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    let fraction = f64::from(nanos % 1_000) / 1_000.0;
    Duration::from_secs_f64(base.as_secs_f64() * (0.5 + fraction))
}
