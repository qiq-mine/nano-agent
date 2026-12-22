//! Per-task execution context passed to node functions.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_cache::Cache;
use nano_checkpoint::CheckpointSaver;
use nano_store::Store;
use nano_stream::{CancellationToken, StreamWriter};
use nano_types::{Interrupt, NodeId, RunnableConfig};
use serde_json::Value;
use tokio::sync::Notify;

use crate::node::{NodeError, NodeResult};

#[derive(Clone)]
pub(crate) struct Heartbeat {
    notify: Arc<Notify>,
}

impl Heartbeat {
    pub(crate) fn new() -> Self {
        Self {
            notify: Arc::new(Notify::new()),
        }
    }

    pub(crate) fn beat(&self) {
        self.notify.notify_one();
    }

    pub(crate) fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

/// Read-only view of the graph state and runtime metadata for one node call.
#[derive(Clone)]
pub struct NodeContext {
    pub(crate) node: NodeId,
    pub(crate) step: usize,
    pub(crate) attempt: u32,
    pub(crate) config: RunnableConfig,
    pub(crate) state: Arc<BTreeMap<String, Value>>,
    pub(crate) send_arg: Option<Value>,
    pub(crate) resumed: bool,
    pub(crate) writer: StreamWriter,
    pub(crate) cancel_token: CancellationToken,
    pub(crate) heartbeat: Heartbeat,
    pub(crate) resume_values: Arc<Vec<Value>>,
    pub(crate) interrupt_calls: Arc<AtomicUsize>,
    pub(crate) interrupt_prefix: String,
    pub(crate) store: Option<Arc<dyn Store>>,
    pub(crate) checkpointer: Option<Arc<dyn CheckpointSaver>>,
    pub(crate) cache: Option<Arc<dyn Cache>>,
}

impl NodeContext {
    /// Returns the identifier of the node being executed.
    pub fn node(&self) -> &NodeId {
        &self.node
    }

    /// Returns the deterministic task identifier for this node execution.
    pub fn task_id(&self) -> &str {
        &self.interrupt_prefix
    }

    /// Returns the zero-based super-step index of this execution.
    pub const fn step(&self) -> usize {
        self.step
    }

    /// Returns the one-based attempt number for the current node call.
    pub const fn attempt(&self) -> u32 {
        self.attempt
    }

    /// Returns the runtime configuration for this graph run.
    pub fn config(&self) -> &RunnableConfig {
        &self.config
    }

    /// Returns all readable graph state channels.
    pub fn state(&self) -> &BTreeMap<String, Value> {
        &self.state
    }

    /// Reads a single state channel value when it is available.
    pub fn get(&self, channel: &str) -> Option<&Value> {
        self.state.get(channel)
    }

    /// Returns the custom payload of a dynamic send, when the task was
    /// triggered by one.
    pub fn send_arg(&self) -> Option<&Value> {
        self.send_arg.as_ref()
    }

    /// Returns `true` when this call re-executes a previously interrupted
    /// node after resuming from a checkpoint.
    pub const fn resumed(&self) -> bool {
        self.resumed
    }

    /// Returns the resume values delivered to the current node execution.
    pub fn resume_values(&self) -> &[Value] {
        &self.resume_values
    }

    /// Raises an interrupt for human or external input.
    ///
    /// On the first execution with no matching resume value, this returns
    /// [`NodeError::Interrupted`] carrying `value` as the interrupt payload.
    /// When the node is re-executed with `nano_types::Command::resume`,
    /// the matching answer is returned as `Ok` so the node can continue.
    /// Interrupt identifiers are `{task_id}:{call}`. `task_id` is the
    /// deterministic id of this task (`{step}:{node}:{index}`) and `call` is
    /// the zero-based index of [`interrupt`](Self::interrupt) inside that
    /// task, so tasks that share a node do not collide.
    pub fn interrupt(&self, value: impl Into<Value>) -> NodeResult<Value> {
        self.interrupt_inner(value.into(), None)
    }

    /// Raises an interrupt that declares the JSON Schema of its resume value.
    ///
    /// This is [`interrupt`](Self::interrupt) with a
    /// [`Interrupt::with_response_schema`] payload so transports can validate
    /// untrusted resume input before resuming the node.
    pub fn interrupt_with_response_schema(
        &self,
        value: impl Into<Value>,
        schema: Value,
    ) -> NodeResult<Value> {
        self.interrupt_inner(value.into(), Some(schema))
    }

    /// Returns the zero-based index of the next interrupt this call will raise.
    ///
    /// A replayed node can compare this with
    /// [`resume_values`](Self::resume_values) to tell whether the upcoming
    /// `interrupt` call was already answered, without suppressing unrelated
    /// later interactions in the same node.
    pub fn interrupt_call_index(&self) -> usize {
        self.interrupt_calls.load(Ordering::SeqCst)
    }

    fn interrupt_inner(&self, value: Value, schema: Option<Value>) -> NodeResult<Value> {
        let call = self.interrupt_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(answer) = self.resume_values.get(call) {
            return Ok(answer.clone());
        }
        let mut interrupt =
            Interrupt::new(value).with_id(format!("{}:{call}", self.interrupt_prefix));
        if let Some(schema) = schema {
            interrupt = interrupt.with_response_schema(schema);
        }
        Err(NodeError::Interrupted(interrupt))
    }

    /// Returns the shared store attached to the engine, when configured.
    pub fn store(&self) -> Option<&dyn Store> {
        self.store.as_deref()
    }

    /// Returns the shared store handle attached to the engine, when configured.
    pub fn store_shared(&self) -> Option<Arc<dyn Store>> {
        self.store.clone()
    }

    /// Returns the checkpoint saver attached to the current engine run.
    pub fn checkpointer(&self) -> Option<Arc<dyn CheckpointSaver>> {
        self.checkpointer.clone()
    }

    /// Returns the result cache attached to the current engine run.
    pub fn cache(&self) -> Option<Arc<dyn Cache>> {
        self.cache.clone()
    }

    /// Returns the stream writer scoped to this node execution.
    ///
    /// Writes made with [`StreamWriter::send`] are emitted in `custom` mode
    /// when enabled for the run. The writer also carries the run's
    /// [`CancellationToken`] for model/client cancellation.
    pub fn writer(&self) -> &StreamWriter {
        &self.writer
    }

    /// Returns the cancellation token shared by this graph run.
    pub fn cancel_token(&self) -> &CancellationToken {
        &self.cancel_token
    }

    /// Returns `true` once cancellation has been requested for this run.
    pub fn is_cancelled(&self) -> bool {
        self.cancel_token.is_cancelled()
    }

    /// Signals liveness so that an idle timeout can be refreshed.
    pub fn heartbeat(&self) {
        self.heartbeat.beat();
    }
}

impl fmt::Debug for NodeContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeContext")
            .field("node", &self.node)
            .field("step", &self.step)
            .field("attempt", &self.attempt)
            .field("state_channels", &self.state.len())
            .field("resumed", &self.resumed)
            .field("has_store", &self.store.is_some())
            .field("cancelled", &self.cancel_token.is_cancelled())
            .finish_non_exhaustive()
    }
}
