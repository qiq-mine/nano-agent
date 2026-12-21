//! Built-in harness middleware.

pub mod descriptors;
pub mod filesystem;
pub mod patch;
pub mod policy;
pub mod subagent;
pub mod summarization;
pub mod todo;

pub use descriptors::{builtin_descriptor, descriptor_for};
pub use filesystem::FilesystemMiddleware;
pub use patch::PatchToolCallsMiddleware;
pub use policy::{
    Attendance, GrantMatcher, PolicyContext, PolicyDecision, PolicyDefinition, PolicyEngine,
    PolicyEvaluation, PolicyInput, PolicyMiddleware, PolicyOrigin, PolicyRule, PolicyRuleDecision,
    Principal, PrincipalKind,
};
pub use subagent::{SubAgentBudgets, SubAgentMiddleware, SubAgentSpec};
pub use summarization::{SummarizationConfig, SummarizationMiddleware};
pub use todo::TodoListMiddleware;
