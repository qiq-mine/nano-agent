//! Product runtime for long-running agents: rewriteable history, middleware,
//! workspace backends, policy gates, and session facades.

#![warn(missing_docs)]

pub mod agent;
pub mod backend;
pub mod builtin;
pub mod memory;
pub mod middleware;
pub mod prompt;
pub mod session;
pub mod skills;
pub mod state;

pub use agent::{create_deep_agent, DeepAgent, DeepAgentBuilder};
pub use backend::{
    normalize_virtual_path, Backend, CompositeBackend, EditResult, ExecOutput, ExecRequest,
    FileInfo, GrepHit, LocalFsBackend, ReadResult, SandboxBackend, StateBackend, StoreBackend,
    WriteResult,
};
pub use builtin::patch::patch_messages;
pub use builtin::{
    FilesystemMiddleware, PatchToolCallsMiddleware, PolicyDecision, PolicyEngine, PolicyMiddleware,
    PolicyRule, SubAgentMiddleware, SubAgentSpec, SummarizationConfig, SummarizationMiddleware,
    TodoListMiddleware,
};
pub use memory::MemoryMiddleware;
pub use middleware::{
    HarnessContext, Middleware, MiddlewareStack, ModelCallRequest, StateUpdates, ToolGate,
};
pub use prompt::build_harness_prompt;
pub use session::{Session, SessionManager};
pub use skills::{SkillMeta, SkillsMiddleware};
pub use state::{
    apply_message_delta, CompactionRecord, HarnessState, MessageDelta, MessageRecord, TodoItem,
    TodoStatus, UsageTotals, VirtualFile,
};
