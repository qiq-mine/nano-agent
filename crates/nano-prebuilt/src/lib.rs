//! Prebuilt chat components: messages, tools, model loops, and interrupts.
//!
//! This crate depends only on the stable graph, engine, and type APIs. It does
//! not bind any model provider; callers supply a [`ChatModel`] implementation
//! and a [`ToolRegistry`].

pub mod agent;
pub mod chat;
pub mod descriptor;
pub mod interrupt;
pub mod journal;
pub mod message;
pub mod model;
pub mod tool;

pub use agent::{AgentTool, invoke_once, nested_node_error};
pub use chat::{ChatLoop, DEFAULT_MODEL_NODE, DEFAULT_TOOL_NODE};
pub use descriptor::{
    DataClass, Effect, ExecutionLocation, Idempotency, Reversibility, TargetScope, ToolDescriptor,
};
pub use journal::{ToolJournal, ToolJournalLookup};
pub use message::{ChatState, Message, ToolCall};
pub use model::{
    ChatModel, FnModel, ModelContext, ModelNode, ModelOutput, ModelUsage, ProviderDiagnostics,
    ProviderUsageState,
};
pub use tool::{
    FnTool, Tool, ToolArtifact, ToolContext, ToolDefinition, ToolNode, ToolOutput, ToolRegistry,
};

/// Cooperative run cancellation token shared with model providers.
pub use nano_stream::CancellationToken;
