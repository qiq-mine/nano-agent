//! Super-step execution engine: task preparation, scheduling, and write merging.
//!
//! The engine executes compiled graph definitions as asynchronous super-steps.
//! Pure scheduling helpers in [`schedule`] decide which nodes are ready from
//! channel versions and erase routing through internal branch channels, while
//! [`Engine`] runs ready tasks with bounded concurrency, retries, timeouts, and
//! checkpoint persistence.

pub mod context;
pub mod engine;
pub mod node;
pub mod schedule;

pub use context::NodeContext;
pub use engine::{
    ChannelFactory, DEFAULT_MAX_CONCURRENCY, DEFAULT_RECURSION_LIMIT, Engine, EngineBuilder,
    GraphInput, RouterFn,
};
pub use node::{ErasedNodeFn, FnNode, NodeError, NodeFn, NodeOutput, NodeResult, NodeSpec};
pub use schedule::{
    BRANCH_CHANNEL_PREFIX, PreparedTask, apply_input_values, apply_writes, branch_channel_name,
    collect_state_values, is_internal_channel, prepare_next_tasks,
};
