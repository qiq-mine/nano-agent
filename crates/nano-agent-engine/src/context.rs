//! Per-task execution context passed to node functions.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use nano_agent_stream::StreamWriter;
use nano_agent_types::{NodeId, RunnableConfig};
use serde_json::Value;
use tokio::sync::Notify;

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
    pub(crate) heartbeat: Heartbeat,
}

impl NodeContext {
    /// Returns the identifier of the node being executed.
    pub fn node(&self) -> &NodeId {
        &self.node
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

    /// Returns the stream writer scoped to this node execution.
    ///
    /// Writes made with [`StreamWriter::send`] are emitted in `custom` mode
    /// when enabled for the run.
    pub fn writer(&self) -> &StreamWriter {
        &self.writer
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
            .finish_non_exhaustive()
    }
}
