//! Unified error type and stable error codes for the graph engine.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Result alias used across the workspace.
pub type Result<T, E = GraphError> = std::result::Result<T, E>;

/// Stable, machine-readable error codes.
///
/// The string form of every code is part of the public contract and must not
/// change meaning once released. Serde serializes each code as its uppercase
/// string form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
pub enum ErrorCode {
    /// The graph exceeded its configured step limit.
    GraphRecursionLimit,
    /// Concurrent writes produced an invalid channel update.
    InvalidConcurrentGraphUpdate,
    /// A node returned a value that cannot be applied to the graph state.
    InvalidGraphNodeReturnValue,
    /// More than one subgraph was used where at most one is allowed.
    MultipleSubgraphs,
    /// Chat history input or output could not be processed.
    InvalidChatHistory,
    /// A channel was read before any value was written.
    EmptyChannel,
    /// The graph received an empty input.
    EmptyInput,
    /// A resume value did not match any pending interrupt.
    UnknownInterrupt,
    /// A node invocation exceeded its configured timeout.
    NodeTimeout,
    /// A node execution was cancelled.
    NodeCancelled,
    /// A value failed to serialize or deserialize.
    Serialization,
    /// An update could not be applied to the graph state.
    InvalidUpdate,
    /// An invalid graph definition or graph operation was requested.
    InvalidGraph,
    /// A policy value failed validation.
    InvalidPolicy,
    /// A tool call was denied by an explicit rule or effect default.
    PolicyDenied,
    /// A tool call hit a hard floor that cannot be bypassed.
    HardFloorDenied,
    /// Tool arguments could not be canonicalized or were out of range.
    InvalidToolArguments,
    /// An `ask` decision was denied because the session is unattended.
    UnattendedAskDenied,
    /// An attended `ask` required approval that was not supplied.
    ApprovalRequired,
    /// An approval expired before it was consumed.
    ApprovalExpired,
    /// An approval response did not match the pending request.
    ApprovalMismatch,
    /// An approval was already consumed.
    ApprovalAlreadyConsumed,
    /// A pending question was invalid, already answered, or the answer was rejected.
    QuestionInvalid,
    /// A grant was missing bindings, used the wrong session, or had an illegal scope.
    GrantInvalid,
    /// Journal is `started` or `unknown`; the tool must not be replayed automatically.
    UnknownOutcome,
    /// Reconcile was requested for a record that is not unknown, or the actor is not allowed.
    ReconcileRejected,
    /// A pre-execution audit or intent write failed; the side effect must not start.
    AuditWriteFailed,
    /// Restore found an incompatible definition hash and no explicit migration.
    SessionExecutionMismatch,
    /// A caller idempotency key was reused with a different request payload.
    IdempotencyConflict,
    /// A run identifier was reused by a different submission or request.
    RunConflict,
    /// An idempotent submission is still executing and has no stored result yet.
    IdempotencyInProgress,
    /// A duplicate idempotent stream cannot be replayed without durable events.
    IdempotencyReplayUnavailable,
    /// A referenced task could not be found.
    TaskNotFound,
    /// A sub-agent session exceeded one of its configured budgets.
    SubagentBudgetExceeded,
    /// A graph interrupt was raised while running a nested graph.
    GraphInterrupt,
    /// A command was addressed to a parent graph.
    ParentCommand,
    /// An internal invariant was violated.
    Internal,
}

impl ErrorCode {
    /// Returns the stable uppercase string form of this code.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GraphRecursionLimit => "GRAPH_RECURSION_LIMIT",
            Self::InvalidConcurrentGraphUpdate => "INVALID_CONCURRENT_GRAPH_UPDATE",
            Self::InvalidGraphNodeReturnValue => "INVALID_GRAPH_NODE_RETURN_VALUE",
            Self::MultipleSubgraphs => "MULTIPLE_SUBGRAPHS",
            Self::InvalidChatHistory => "INVALID_CHAT_HISTORY",
            Self::EmptyChannel => "EMPTY_CHANNEL",
            Self::EmptyInput => "EMPTY_INPUT",
            Self::UnknownInterrupt => "UNKNOWN_INTERRUPT",
            Self::NodeTimeout => "NODE_TIMEOUT",
            Self::NodeCancelled => "NODE_CANCELLED",
            Self::Serialization => "SERIALIZATION",
            Self::InvalidUpdate => "INVALID_UPDATE",
            Self::InvalidGraph => "INVALID_GRAPH",
            Self::InvalidPolicy => "INVALID_POLICY",
            Self::PolicyDenied => "POLICY_DENIED",
            Self::HardFloorDenied => "HARD_FLOOR_DENIED",
            Self::InvalidToolArguments => "INVALID_TOOL_ARGUMENTS",
            Self::UnattendedAskDenied => "UNATTENDED_ASK_DENIED",
            Self::ApprovalRequired => "APPROVAL_REQUIRED",
            Self::ApprovalExpired => "APPROVAL_EXPIRED",
            Self::ApprovalMismatch => "APPROVAL_MISMATCH",
            Self::ApprovalAlreadyConsumed => "APPROVAL_ALREADY_CONSUMED",
            Self::QuestionInvalid => "QUESTION_INVALID",
            Self::GrantInvalid => "GRANT_INVALID",
            Self::UnknownOutcome => "UNKNOWN_OUTCOME",
            Self::ReconcileRejected => "RECONCILE_REJECTED",
            Self::AuditWriteFailed => "AUDIT_WRITE_FAILED",
            Self::SessionExecutionMismatch => "SESSION_EXECUTION_MISMATCH",
            Self::IdempotencyConflict => "IDEMPOTENCY_CONFLICT",
            Self::RunConflict => "RUN_CONFLICT",
            Self::IdempotencyInProgress => "IDEMPOTENCY_IN_PROGRESS",
            Self::IdempotencyReplayUnavailable => "IDEMPOTENCY_REPLAY_UNAVAILABLE",
            Self::TaskNotFound => "TASK_NOT_FOUND",
            Self::SubagentBudgetExceeded => "SUBAGENT_BUDGET_EXCEEDED",
            Self::GraphInterrupt => "GRAPH_INTERRUPT",
            Self::ParentCommand => "PARENT_COMMAND",
            Self::Internal => "INTERNAL",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error returned when parsing an unknown error code string.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("unknown error code: {0}")]
pub struct UnknownErrorCode(pub String);

impl FromStr for ErrorCode {
    type Err = UnknownErrorCode;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        let code = match value {
            "GRAPH_RECURSION_LIMIT" => Self::GraphRecursionLimit,
            "INVALID_CONCURRENT_GRAPH_UPDATE" => Self::InvalidConcurrentGraphUpdate,
            "INVALID_GRAPH_NODE_RETURN_VALUE" => Self::InvalidGraphNodeReturnValue,
            "MULTIPLE_SUBGRAPHS" => Self::MultipleSubgraphs,
            "INVALID_CHAT_HISTORY" => Self::InvalidChatHistory,
            "EMPTY_CHANNEL" => Self::EmptyChannel,
            "EMPTY_INPUT" => Self::EmptyInput,
            "UNKNOWN_INTERRUPT" => Self::UnknownInterrupt,
            "NODE_TIMEOUT" => Self::NodeTimeout,
            "NODE_CANCELLED" => Self::NodeCancelled,
            "SERIALIZATION" => Self::Serialization,
            "INVALID_UPDATE" => Self::InvalidUpdate,
            "INVALID_GRAPH" => Self::InvalidGraph,
            "INVALID_POLICY" => Self::InvalidPolicy,
            "POLICY_DENIED" => Self::PolicyDenied,
            "HARD_FLOOR_DENIED" => Self::HardFloorDenied,
            "INVALID_TOOL_ARGUMENTS" => Self::InvalidToolArguments,
            "UNATTENDED_ASK_DENIED" => Self::UnattendedAskDenied,
            "APPROVAL_REQUIRED" => Self::ApprovalRequired,
            "APPROVAL_EXPIRED" => Self::ApprovalExpired,
            "APPROVAL_MISMATCH" => Self::ApprovalMismatch,
            "APPROVAL_ALREADY_CONSUMED" => Self::ApprovalAlreadyConsumed,
            "QUESTION_INVALID" => Self::QuestionInvalid,
            "GRANT_INVALID" => Self::GrantInvalid,
            "UNKNOWN_OUTCOME" => Self::UnknownOutcome,
            "RECONCILE_REJECTED" => Self::ReconcileRejected,
            "AUDIT_WRITE_FAILED" => Self::AuditWriteFailed,
            "SESSION_EXECUTION_MISMATCH" => Self::SessionExecutionMismatch,
            "IDEMPOTENCY_CONFLICT" => Self::IdempotencyConflict,
            "RUN_CONFLICT" => Self::RunConflict,
            "IDEMPOTENCY_IN_PROGRESS" => Self::IdempotencyInProgress,
            "IDEMPOTENCY_REPLAY_UNAVAILABLE" => Self::IdempotencyReplayUnavailable,
            "TASK_NOT_FOUND" => Self::TaskNotFound,
            "SUBAGENT_BUDGET_EXCEEDED" => Self::SubagentBudgetExceeded,
            "GRAPH_INTERRUPT" => Self::GraphInterrupt,
            "PARENT_COMMAND" => Self::ParentCommand,
            "INTERNAL" => Self::Internal,
            other => return Err(UnknownErrorCode(other.to_owned())),
        };
        Ok(code)
    }
}

/// Which timeout limit fired for a node attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeoutKind {
    /// The node made no observable progress within the idle timeout.
    Idle,
    /// The node exceeded the hard wall-clock limit for a single attempt.
    Run,
}

impl TimeoutKind {
    /// Returns the lowercase string form of this timeout kind.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Run => "run",
        }
    }
}

impl fmt::Display for TimeoutKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Unified error type for the graph engine and its crates.
#[derive(Clone, Debug, PartialEq, Eq, Error, Serialize, Deserialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
#[non_exhaustive]
pub enum GraphError {
    /// The graph exhausted the maximum number of steps.
    #[error("graph recursion limit of {limit} steps reached")]
    RecursionLimit {
        /// Configured step limit.
        limit: usize,
    },
    /// Concurrent writes produced an invalid channel update.
    #[error("invalid concurrent graph update: {0}")]
    InvalidConcurrentUpdate(String),
    /// A node returned a value that cannot be applied to the graph state.
    #[error("invalid graph node return value: {0}")]
    InvalidNodeReturnValue(String),
    /// More than one subgraph was used where at most one is allowed.
    #[error("multiple subgraphs are not supported in this position")]
    MultipleSubgraphs,
    /// Chat history input or output could not be processed.
    #[error("invalid chat history: {0}")]
    InvalidChatHistory(String),
    /// A channel was read before any value was written.
    #[error("channel `{channel}` has no value yet")]
    EmptyChannel {
        /// Name of the channel that was read.
        channel: String,
    },
    /// The graph received an empty input.
    #[error("graph input is empty")]
    EmptyInput,
    /// A resume value did not match any pending interrupt.
    #[error("no pending interrupt matches resume: {0}")]
    UnknownInterrupt(String),
    /// A node invocation exceeded its configured timeout.
    #[error("node `{node}` exceeded its {kind} timeout after {elapsed_ms} ms")]
    NodeTimeout {
        /// Name of the node that timed out.
        node: String,
        /// Which timeout limit fired.
        kind: TimeoutKind,
        /// Elapsed time in milliseconds.
        elapsed_ms: u64,
    },
    /// A node execution was cancelled.
    #[error("node `{node}` was cancelled")]
    NodeCancelled {
        /// Name of the node that was cancelled.
        node: String,
    },
    /// A value failed to serialize or deserialize.
    #[error("serialization error: {0}")]
    Serialization(String),
    /// An update could not be applied to the graph state.
    #[error("invalid state update: {0}")]
    InvalidUpdate(String),
    /// An invalid graph definition or graph operation was requested.
    #[error("invalid graph: {0}")]
    InvalidGraph(String),
    /// A policy value failed validation.
    #[error("invalid policy: {0}")]
    InvalidPolicy(String),
    /// A tool call was denied by an explicit rule or effect default.
    #[error("policy denied: {0}")]
    PolicyDenied(String),
    /// A tool call hit a hard floor that cannot be bypassed.
    #[error("hard floor denied: {0}")]
    HardFloorDenied(String),
    /// Tool arguments could not be canonicalized or were out of range.
    #[error("invalid tool arguments: {0}")]
    InvalidToolArguments(String),
    /// An `ask` decision was denied because the session is unattended.
    #[error("unattended ask denied: {0}")]
    UnattendedAskDenied(String),
    /// An attended `ask` required approval that was not supplied.
    #[error("approval required: {0}")]
    ApprovalRequired(String),
    /// An approval expired before it was consumed.
    #[error("approval expired: {0}")]
    ApprovalExpired(String),
    /// An approval response did not match the pending request.
    #[error("approval mismatch: {0}")]
    ApprovalMismatch(String),
    /// An approval was already consumed.
    #[error("approval already consumed: {0}")]
    ApprovalAlreadyConsumed(String),
    /// A pending question was invalid, already answered, or the answer was rejected.
    #[error("invalid question interaction: {0}")]
    QuestionInvalid(String),
    /// A grant was missing bindings, used the wrong session, or had an illegal scope.
    #[error("grant invalid: {0}")]
    GrantInvalid(String),
    /// Journal is `started` or `unknown`; the tool must not be replayed automatically.
    #[error("unknown outcome: {0}")]
    UnknownOutcome(String),
    /// Reconcile was requested for a record that is not unknown, or the actor is not allowed.
    #[error("reconcile rejected: {0}")]
    ReconcileRejected(String),
    /// A pre-execution audit or intent write failed; the side effect must not start.
    #[error("audit write failed: {0}")]
    AuditWriteFailed(String),
    /// Restore found an incompatible definition hash and no explicit migration.
    #[error("session execution mismatch: {0}")]
    SessionExecutionMismatch(String),
    /// A caller idempotency key was reused with a different request payload.
    #[error("idempotency conflict: {0}")]
    IdempotencyConflict(String),
    /// A run identifier was reused by a different submission or request.
    #[error("run conflict: {0}")]
    RunConflict(String),
    /// An idempotent submission is still executing and has no stored result yet.
    #[error("idempotency in progress: {0}")]
    IdempotencyInProgress(String),
    /// A duplicate idempotent stream cannot be replayed without durable events.
    #[error("idempotency replay unavailable: {0}")]
    IdempotencyReplayUnavailable(String),
    /// A referenced task could not be found.
    #[error("task not found: {0}")]
    TaskNotFound(String),
    /// A sub-agent session exceeded one of its configured budgets.
    #[error("subagent budget exceeded: {0}")]
    SubagentBudgetExceeded(String),
    /// A graph interrupt was raised while running a nested graph.
    #[error("graph interrupted")]
    Interrupt,
    /// A command was addressed to a parent graph.
    #[error("parent command cannot be handled by the current graph")]
    ParentCommand,
    /// An internal invariant was violated.
    #[error("internal error: {0}")]
    Internal(String),
}

impl GraphError {
    /// Maps this error to its stable error code.
    pub fn error_code(&self) -> ErrorCode {
        match self {
            Self::RecursionLimit { .. } => ErrorCode::GraphRecursionLimit,
            Self::InvalidConcurrentUpdate(_) => ErrorCode::InvalidConcurrentGraphUpdate,
            Self::InvalidNodeReturnValue(_) => ErrorCode::InvalidGraphNodeReturnValue,
            Self::MultipleSubgraphs => ErrorCode::MultipleSubgraphs,
            Self::InvalidChatHistory(_) => ErrorCode::InvalidChatHistory,
            Self::EmptyChannel { .. } => ErrorCode::EmptyChannel,
            Self::EmptyInput => ErrorCode::EmptyInput,
            Self::UnknownInterrupt(_) => ErrorCode::UnknownInterrupt,
            Self::NodeTimeout { .. } => ErrorCode::NodeTimeout,
            Self::NodeCancelled { .. } => ErrorCode::NodeCancelled,
            Self::Serialization(_) => ErrorCode::Serialization,
            Self::InvalidUpdate(_) => ErrorCode::InvalidUpdate,
            Self::InvalidGraph(_) => ErrorCode::InvalidGraph,
            Self::InvalidPolicy(_) => ErrorCode::InvalidPolicy,
            Self::PolicyDenied(_) => ErrorCode::PolicyDenied,
            Self::HardFloorDenied(_) => ErrorCode::HardFloorDenied,
            Self::InvalidToolArguments(_) => ErrorCode::InvalidToolArguments,
            Self::UnattendedAskDenied(_) => ErrorCode::UnattendedAskDenied,
            Self::ApprovalRequired(_) => ErrorCode::ApprovalRequired,
            Self::ApprovalExpired(_) => ErrorCode::ApprovalExpired,
            Self::ApprovalMismatch(_) => ErrorCode::ApprovalMismatch,
            Self::ApprovalAlreadyConsumed(_) => ErrorCode::ApprovalAlreadyConsumed,
            Self::QuestionInvalid(_) => ErrorCode::QuestionInvalid,
            Self::GrantInvalid(_) => ErrorCode::GrantInvalid,
            Self::UnknownOutcome(_) => ErrorCode::UnknownOutcome,
            Self::ReconcileRejected(_) => ErrorCode::ReconcileRejected,
            Self::AuditWriteFailed(_) => ErrorCode::AuditWriteFailed,
            Self::SessionExecutionMismatch(_) => ErrorCode::SessionExecutionMismatch,
            Self::IdempotencyConflict(_) => ErrorCode::IdempotencyConflict,
            Self::RunConflict(_) => ErrorCode::RunConflict,
            Self::IdempotencyInProgress(_) => ErrorCode::IdempotencyInProgress,
            Self::IdempotencyReplayUnavailable(_) => ErrorCode::IdempotencyReplayUnavailable,
            Self::TaskNotFound(_) => ErrorCode::TaskNotFound,
            Self::SubagentBudgetExceeded(_) => ErrorCode::SubagentBudgetExceeded,
            Self::Interrupt => ErrorCode::GraphInterrupt,
            Self::ParentCommand => ErrorCode::ParentCommand,
            Self::Internal(_) => ErrorCode::Internal,
        }
    }
}

impl From<serde_json::Error> for GraphError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_errors() -> Vec<GraphError> {
        vec![
            GraphError::RecursionLimit { limit: 25 },
            GraphError::InvalidConcurrentUpdate("last value expects one write".into()),
            GraphError::InvalidNodeReturnValue("expected object".into()),
            GraphError::MultipleSubgraphs,
            GraphError::InvalidChatHistory("bad role".into()),
            GraphError::EmptyChannel {
                channel: "messages".into(),
            },
            GraphError::EmptyInput,
            GraphError::UnknownInterrupt("not pending".into()),
            GraphError::NodeTimeout {
                node: "planner".into(),
                kind: TimeoutKind::Idle,
                elapsed_ms: 1500,
            },
            GraphError::NodeCancelled {
                node: "worker".into(),
            },
            GraphError::Serialization("unexpected token".into()),
            GraphError::InvalidUpdate("unknown channel".into()),
            GraphError::InvalidGraph("edge references missing node".into()),
            GraphError::InvalidPolicy("max_attempts must be at least 1".into()),
            GraphError::PolicyDenied("rule matched".into()),
            GraphError::HardFloorDenied("protected path".into()),
            GraphError::InvalidToolArguments("path contains NUL".into()),
            GraphError::UnattendedAskDenied("write requires approval".into()),
            GraphError::ApprovalRequired("write requires approval".into()),
            GraphError::ApprovalExpired("approval-1".into()),
            GraphError::ApprovalMismatch("nonce".into()),
            GraphError::ApprovalAlreadyConsumed("approval-1".into()),
            GraphError::QuestionInvalid("question-1".into()),
            GraphError::GrantInvalid("missing args_hash and scope".into()),
            GraphError::UnknownOutcome("exec-1".into()),
            GraphError::ReconcileRejected("not unknown".into()),
            GraphError::AuditWriteFailed("intent".into()),
            GraphError::SessionExecutionMismatch("definition hash".into()),
            GraphError::IdempotencyConflict("key reused".into()),
            GraphError::RunConflict("run reused".into()),
            GraphError::IdempotencyInProgress("turn pending".into()),
            GraphError::IdempotencyReplayUnavailable("stream started".into()),
            GraphError::TaskNotFound("task-1".into()),
            GraphError::SubagentBudgetExceeded("max_model_calls".into()),
            GraphError::Interrupt,
            GraphError::ParentCommand,
            GraphError::Internal("unreachable".into()),
        ]
    }

    #[test]
    fn graph_error_json_roundtrip() {
        for error in sample_errors() {
            let json = serde_json::to_string(&error).expect("serialize error");
            let decoded: GraphError = serde_json::from_str(&json).expect("deserialize error");
            assert_eq!(decoded, error, "roundtrip failed for {json}");
        }
    }

    #[test]
    fn graph_error_maps_to_stable_code() {
        for error in sample_errors() {
            let code = error.error_code();
            assert_eq!(code.as_str().parse::<ErrorCode>(), Ok(code));
            let json = serde_json::to_string(&code).expect("serialize code");
            assert_eq!(json, format!("\"{}\"", code.as_str()));
            let decoded: ErrorCode = serde_json::from_str(&json).expect("deserialize code");
            assert_eq!(decoded, code);
        }
    }

    #[test]
    fn error_code_is_stable() {
        assert_eq!(
            ErrorCode::GraphRecursionLimit.as_str(),
            "GRAPH_RECURSION_LIMIT"
        );
        assert_eq!(
            ErrorCode::InvalidConcurrentGraphUpdate.as_str(),
            "INVALID_CONCURRENT_GRAPH_UPDATE"
        );
        assert_eq!(
            ErrorCode::InvalidGraphNodeReturnValue.as_str(),
            "INVALID_GRAPH_NODE_RETURN_VALUE"
        );
        assert_eq!(ErrorCode::MultipleSubgraphs.as_str(), "MULTIPLE_SUBGRAPHS");
        assert_eq!(
            ErrorCode::InvalidChatHistory.as_str(),
            "INVALID_CHAT_HISTORY"
        );
        assert_eq!(ErrorCode::PolicyDenied.as_str(), "POLICY_DENIED");
        assert_eq!(ErrorCode::HardFloorDenied.as_str(), "HARD_FLOOR_DENIED");
        assert_eq!(
            ErrorCode::InvalidToolArguments.as_str(),
            "INVALID_TOOL_ARGUMENTS"
        );
        assert_eq!(
            ErrorCode::UnattendedAskDenied.as_str(),
            "UNATTENDED_ASK_DENIED"
        );
        assert_eq!(ErrorCode::ApprovalRequired.as_str(), "APPROVAL_REQUIRED");
        assert_eq!(ErrorCode::ApprovalExpired.as_str(), "APPROVAL_EXPIRED");
        assert_eq!(ErrorCode::ApprovalMismatch.as_str(), "APPROVAL_MISMATCH");
        assert_eq!(
            ErrorCode::ApprovalAlreadyConsumed.as_str(),
            "APPROVAL_ALREADY_CONSUMED"
        );
        assert_eq!(ErrorCode::GrantInvalid.as_str(), "GRANT_INVALID");
        assert_eq!(ErrorCode::UnknownOutcome.as_str(), "UNKNOWN_OUTCOME");
        assert_eq!(ErrorCode::ReconcileRejected.as_str(), "RECONCILE_REJECTED");
        assert_eq!(ErrorCode::AuditWriteFailed.as_str(), "AUDIT_WRITE_FAILED");
        assert_eq!(
            ErrorCode::SessionExecutionMismatch.as_str(),
            "SESSION_EXECUTION_MISMATCH"
        );
        assert_eq!(
            ErrorCode::IdempotencyConflict.as_str(),
            "IDEMPOTENCY_CONFLICT"
        );
        assert_eq!(ErrorCode::RunConflict.as_str(), "RUN_CONFLICT");
        assert_eq!(
            ErrorCode::IdempotencyInProgress.as_str(),
            "IDEMPOTENCY_IN_PROGRESS"
        );
        assert_eq!(
            ErrorCode::IdempotencyReplayUnavailable.as_str(),
            "IDEMPOTENCY_REPLAY_UNAVAILABLE"
        );
        assert_eq!(
            "NOT_A_CODE".parse::<ErrorCode>(),
            Err(UnknownErrorCode("NOT_A_CODE".into()))
        );
    }

    #[test]
    fn timeout_kind_json_roundtrip() {
        for kind in [TimeoutKind::Idle, TimeoutKind::Run] {
            let json = serde_json::to_string(&kind).expect("serialize kind");
            assert_eq!(json, format!("\"{}\"", kind.as_str()));
            let decoded: TimeoutKind = serde_json::from_str(&json).expect("deserialize kind");
            assert_eq!(decoded, kind);
        }
    }

    #[test]
    fn serde_json_error_converts_to_serialization_error() {
        let err: GraphError = serde_json::from_str::<serde_json::Value>("{")
            .unwrap_err()
            .into();
        assert_eq!(err.error_code(), ErrorCode::Serialization);
    }
}
