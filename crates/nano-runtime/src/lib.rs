//! Product runtime for long-running agents: rewriteable history, middleware,
//! workspace backends, policy gates, and session facades.

#![warn(missing_docs)]

pub mod agent;
pub mod approval;
pub mod audit;
pub mod backend;
pub mod batch_checkpoint;
pub mod builtin;
pub mod canonical;
pub mod clock;
pub mod commit;
pub mod definition;
pub mod environment;
pub mod evidence_api;
pub mod execution_batch;
pub mod execution_store;
pub mod execution_store_postgres;
pub mod execution_store_sqlite;
pub mod grant;
pub mod guardrail;
pub mod hard_floor;
pub mod intake;
pub mod journal;
pub mod journal_gate;
pub mod mcp;
pub mod memory;
pub mod middleware;
pub mod profile;
pub mod prompt;
pub mod provenance;
pub mod reviewer;
pub mod run;
pub mod session;
pub mod session_stream;
pub mod skills;
pub mod specialist;
pub mod state;
pub mod subagent;
pub mod trace;

pub use agent::{ATOMIC_BACKEND_PAIRING_ERROR, DeepAgent, DeepAgentBuilder, create_deep_agent};
pub use approval::{
    ApprovalAction, ApprovalRequest, ApprovalResponse, DEFAULT_APPROVAL_TTL_MS,
    DEFAULT_QUESTION_TTL_MS, PendingApproval, PendingInteraction, PendingQuestion, PendingStatus,
    QuestionRequest, QuestionResponse, QuestionStatus,
};
pub use audit::{
    AuditConfig, AuditEvent, AuditEventKind, AuditIdentity, audit_args_summary, hmac_sha256_hex,
};
pub use backend::{
    Backend, CompositeBackend, EditResult, ExecOutput, ExecRequest, FileInfo, GrepHit,
    HostExecBackend, LocalFsBackend, ReadResult, SandboxBackend, StateBackend, StoreBackend,
    WriteResult, normalize_virtual_path,
};
pub use batch_checkpoint::ExecutionCheckpointSaver;
pub use builtin::patch::patch_messages;
pub use builtin::{
    Attendance, FilesystemMiddleware, GrantMatcher, PatchToolCallsMiddleware, PolicyContext,
    PolicyDecision, PolicyDefinition, PolicyEngine, PolicyEvaluation, PolicyInput,
    PolicyMiddleware, PolicyOrigin, PolicyRule, PolicyRuleDecision, Principal, PrincipalKind,
    SubAgentMiddleware, SummarizationConfig, SummarizationMiddleware, TodoListMiddleware,
};
pub use canonical::{CanonicalCall, canonicalize_arguments};
pub use clock::{Clock, ManualClock, SystemClock};
pub use commit::{
    CommitOutcome, CommitResolution, ExecutionCommitter, FaultInjectingCommitter, FaultMode,
    StoreCommitter, resolve_commit,
};
pub use definition::{
    AgentDefinition, AgentDefinitionInput, AgentDefinitionModel, DEFAULT_DEFINITION_ID,
    DEFAULT_DEFINITION_VERSION, DefinitionMigration, RecordedDefinition,
};
pub use environment::{
    Environment, EnvironmentProvisioner, EnvironmentState, IsolationBoundary,
    MemoryEnvironmentProvisioner,
};
pub use evidence_api::{EvidenceApi, EvidenceServer};
pub use execution_batch::{CheckpointWrite, ExecutionBatch};
pub use execution_store::{ExecutionStore, MemoryExecutionStore};
pub use execution_store_postgres::PostgresExecutionStore;
pub use execution_store_sqlite::SqliteExecutionStore;
pub use grant::{DEFAULT_GRANT_TTL_MS, Grant, GrantScope, MAX_GRANT_TTL_MS, grant_matches};
pub use guardrail::GuardrailMiddleware;
pub use hard_floor::{enforce_exec, enforce_write_path, path_hits_hard_floor};
pub use intake::{
    EvalCase, EvalCaseResult, EvalRunResult, IntakeAssessment, IntakeRisk, IntakeVerdict,
    analyze_with_rules, assemble_eval_run, decide_verdict, detect_risk, eval_cases,
    evaluate_intake, group_eval_runs, run_eval_suite, score_assessment, workspace_members,
};
pub use journal::{
    CompletedTurnBinding, ExecutionIdentity, ReconcileOutcome, ReconcileRequest, SessionBinding,
    ToolExecution, ToolExecutionState, TurnIdentity, derive_turn_run_id, execution_id,
    fresh_submission_id,
};
pub use journal_gate::StoreToolJournal;
pub use mcp::McpMiddleware;
pub use memory::MemoryMiddleware;
pub use middleware::{
    BoundaryContext, HarnessContext, InputEvent, Middleware, MiddlewareStack, ModelCallRequest,
    OutputEvent, StateUpdates, ToolGate,
};
pub use nano_prebuilt::{ExecutionLocation, ProviderDiagnostics, ProviderUsageState};
pub use profile::{
    Mount, NetworkPolicy, PathAccess, ResourceLimits, RuntimeProfile, SecretInjection,
};
pub use prompt::build_harness_prompt;
pub use provenance::{
    ContentSource, MEMORY_CORPUS_KEY, ProvenanceSnapshot, args_clearly_from_untrusted,
};
pub use reviewer::{
    DEFAULT_REVIEWER_TIMEOUT_MS, REVIEWER_DENY_CIRCUIT_THRESHOLD, Reviewer, ReviewerCircuit,
    ReviewerDecision, ReviewerError,
};
pub use run::{RunHandle, RunOutcome, RunStatus};
pub use session::{Session, SessionManager};
pub use session_stream::{EnvelopeStream, dedup_envelopes};
pub use skills::{
    SkillChangeKind, SkillEvaluationCheck, SkillEvaluationReport, SkillEvaluator,
    SkillInstallRequest, SkillInstaller, SkillManifest, SkillMeta, SkillPermissions, SkillRecord,
    SkillRegistry, SkillsMiddleware,
};
pub use specialist::{
    EvalSuiteRef, SPECIALIST_MANIFEST_VERSION, Specialist, SpecialistDecision, SpecialistEvalCase,
    SpecialistEvalCaseReport, SpecialistEvalReport, SpecialistManifest, SpecialistManifestInput,
    SpecialistPolicySnapshot, security_reviewer_eval_cases, security_reviewer_manifest,
};
pub use state::{
    CompactionRecord, HarnessState, MessageDelta, MessageRecord, TodoItem, TodoStatus, UsageTotals,
    VirtualFile, apply_message_delta,
};
pub use subagent::{
    SubAgentBudgets, SubAgentCreationGrant, SubAgentInboxMessage, SubAgentInboxStatus,
    SubAgentManager, SubAgentRunResult, SubAgentSessionRecord, SubAgentSessionStatus, SubAgentSpec,
    SubAgentSpecSnapshot,
};
pub use trace::{
    TraceEvent, TraceEventKind, TraceStatus, TraceTreeNode, TraceUsage, build_trace_tree,
};
