//! Core error and shared value types of the graph orchestration engine.
//!
//! ```
//! use nano_types::{Command, NodeId, Send};
//! use serde_json::json;
//!
//! let command = Command::update(json!({ "status": "ready" }))
//!     .goto(Send::new(NodeId::new("worker"), json!({ "item": 1 })));
//! assert_eq!(command.goto.len(), 1);
//! ```

pub mod command;
pub mod config;
pub mod constants;
pub mod errors;
pub mod ids;
pub mod interrupt;
pub mod policy;
pub mod send;
pub mod snapshot;
pub mod stream;

pub use command::{Command, Goto, GraphTarget, Resume};
pub use config::RunnableConfig;
pub use constants::{END, START};
pub use errors::{ErrorCode, GraphError, Result, TimeoutKind, UnknownErrorCode};
pub use ids::NodeId;
pub use interrupt::{DEFAULT_INTERRUPT_ID, Interrupt};
pub use policy::{CachePolicy, RefreshOn, RetryPolicy, TimeoutPolicy};
pub use send::Send;
pub use snapshot::{StateSnapshot, TaskSnapshot};
pub use stream::{
    CheckpointPayload, DebugEvent, DebugEventKind, StreamEnvelope, StreamMode, StreamPart,
    TaskPayload, TaskResultPayload, TaskStreamEvent, ToolStreamEvent, UnknownStreamMode,
    stream_commit_flags,
};
