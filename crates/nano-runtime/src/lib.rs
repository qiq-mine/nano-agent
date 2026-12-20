//! Product runtime for long-running agents: rewriteable history, middleware,
//! workspace backends, policy gates, and session facades.

#![warn(missing_docs)]

pub mod state;

pub use state::{
    apply_message_delta, CompactionRecord, HarnessState, MessageDelta, MessageRecord, TodoItem,
    TodoStatus, UsageTotals, VirtualFile,
};
