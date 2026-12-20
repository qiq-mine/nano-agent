//! Product runtime for long-running agents: rewriteable history, middleware,
//! workspace backends, policy gates, and session facades.

#![warn(missing_docs)]

pub mod backend;
pub mod builtin;
pub mod middleware;
pub mod state;

pub use backend::{
    normalize_virtual_path, Backend, CompositeBackend, EditResult, ExecOutput, ExecRequest,
    FileInfo, GrepHit, LocalFsBackend, ReadResult, SandboxBackend, StateBackend, StoreBackend,
    WriteResult,
};
pub use builtin::patch::patch_messages;
pub use builtin::{
    FilesystemMiddleware, PatchToolCallsMiddleware, PolicyDecision, PolicyEngine, PolicyMiddleware,
    PolicyRule, SummarizationConfig, SummarizationMiddleware, TodoListMiddleware,
};
pub use middleware::{
    HarnessContext, Middleware, MiddlewareStack, ModelCallRequest, StateUpdates, ToolGate,
};
pub use state::{
    apply_message_delta, CompactionRecord, HarnessState, MessageDelta, MessageRecord, TodoItem,
    TodoStatus, UsageTotals, VirtualFile,
};
