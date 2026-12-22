//! Persistent, budgeted sub-agent sessions and creation grants.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use nano_engine::NodeResult;
use nano_prebuilt::{ChatModel, Message, ModelOutput, ToolCall, ToolRegistry};
use nano_stream::CancellationToken;
use nano_types::{GraphError, Result, RunnableConfig, constants::INTERRUPT};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::agent::{DeepAgent, create_deep_agent};
use crate::audit::{
    AuditConfig, AuditEvent, AuditEventKind, AuditIdentity, DEFAULT_POLICY_VERSION,
};
use crate::builtin::{PolicyEngine, Principal};
use crate::canonical::sha256_hex;
use crate::clock::Clock;
use crate::execution_store::ExecutionStore;
use crate::middleware::{HarnessContext, Middleware, ModelCallRequest, StateUpdates, ToolGate};
use crate::provenance::ContentSource;
use crate::state::{HarnessState, MessageRecord, UsageTotals};
use crate::trace::{TraceEvent, TraceEventKind, TraceStatus};

static SUBAGENT_ID_COUNTER: AtomicU64 = AtomicU64::new(1);
static SUBAGENT_RUN_COUNTER: AtomicU64 = AtomicU64::new(1);
const DEFAULT_AUTO_GRANT_TTL_MS: u64 = 60 * 60 * 1000;

fn new_subagent_id(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let counter = SUBAGENT_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        "{prefix}-{}",
        &sha256_hex(format!("{prefix}:{nanos}:{counter}").as_bytes())[..16]
    )
}

/// Budget limits for one sub-agent session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubAgentBudgets {
    /// Maximum concurrent active child sessions in the tree.
    pub max_concurrent: u32,
    /// Maximum total child sessions in the tree, including closed ones.
    pub max_total: u32,
    /// Maximum nesting depth. Direct children of a root session are depth 1.
    pub max_depth: u32,
    /// Maximum model calls for this sub-agent session.
    pub max_model_calls: u32,
    /// Maximum tool calls for this sub-agent session.
    pub max_tool_calls: u32,
    /// Optional cumulative token budget. Missing usage fails closed when set.
    pub max_tokens: Option<u64>,
    /// Optional wall-clock budget in milliseconds from session creation.
    pub max_time_ms: Option<u64>,
}

impl Default for SubAgentBudgets {
    fn default() -> Self {
        Self {
            max_concurrent: 2,
            max_total: 4,
            max_depth: 2,
            max_model_calls: 8,
            max_tool_calls: 16,
            max_tokens: None,
            max_time_ms: Some(300_000),
        }
    }
}

/// Specification for one named sub-agent.
#[derive(Clone)]
pub struct SubAgentSpec {
    /// Sub-agent name used as `subagent_type`.
    pub name: String,
    /// Description shown to the parent model.
    pub description: String,
    /// System prompt for the sub-agent.
    pub system_prompt: String,
    /// Tools available to the sub-agent.
    pub tools: ToolRegistry,
    /// Optional model override.
    pub model: Option<Arc<dyn ChatModel>>,
    /// Optional step limit.
    pub max_steps: Option<usize>,
    /// Budget limits for child sessions created from this spec.
    pub budgets: SubAgentBudgets,
}

impl SubAgentSpec {
    /// Builds a serializable snapshot of the spec without runtime tool/model handles.
    pub fn snapshot(&self) -> SubAgentSpecSnapshot {
        SubAgentSpecSnapshot {
            name: self.name.clone(),
            description: self.description.clone(),
            system_prompt: self.system_prompt.clone(),
            tool_names: self.tools.names().map(ToOwned::to_owned).collect(),
            max_steps: self.max_steps,
            budgets: self.budgets.clone(),
        }
    }
}

/// Serializable spec snapshot persisted with a sub-agent session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubAgentSpecSnapshot {
    /// Sub-agent name.
    pub name: String,
    /// Description.
    pub description: String,
    /// System prompt.
    pub system_prompt: String,
    /// Restricted tool names exposed to the child.
    #[serde(default)]
    pub tool_names: Vec<String>,
    /// Step limit.
    #[serde(default)]
    pub max_steps: Option<usize>,
    /// Budget limits.
    #[serde(default)]
    pub budgets: SubAgentBudgets,
}

/// Explicit creation grant for child sessions owned by a parent session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubAgentCreationGrant {
    /// Stable grant identifier.
    pub grant_id: String,
    /// Parent session that owns this creation grant.
    pub parent_session_id: String,
    /// Sub-agent types this grant allows.
    pub allowed_types: Vec<String>,
    /// Maximum child sessions created under this grant.
    pub max_children: u32,
    /// Maximum nesting depth allowed by this grant.
    pub max_depth: u32,
    /// Upper bounds for child budgets.
    pub budgets_cap: SubAgentBudgets,
    /// Principal that issued the grant.
    pub issued_by: Principal,
    /// Expiry timestamp in milliseconds.
    pub expires_at_ms: u64,
    /// Revocation timestamp, when revoked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at_ms: Option<u64>,
}

impl SubAgentCreationGrant {
    /// Creates a new creation grant with a generated id.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        parent_session_id: impl Into<String>,
        allowed_types: Vec<String>,
        max_children: u32,
        max_depth: u32,
        budgets_cap: SubAgentBudgets,
        issued_by: Principal,
        expires_at_ms: u64,
    ) -> Self {
        Self {
            grant_id: new_subagent_id("subgrant"),
            parent_session_id: parent_session_id.into(),
            allowed_types,
            max_children,
            max_depth,
            budgets_cap,
            issued_by,
            expires_at_ms,
            revoked_at_ms: None,
        }
    }

    /// Returns `true` when the grant is active at `now_ms`.
    pub fn is_active(&self, now_ms: u64) -> bool {
        self.revoked_at_ms.is_none() && now_ms < self.expires_at_ms
    }
}

/// Lifecycle state of a persisted sub-agent session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubAgentSessionStatus {
    /// Idle and available for messages or runs.
    Active,
    /// A run or model/tool call is in progress.
    Running,
    /// Cancelled; no new messages or model calls are accepted.
    Cancelled,
    /// Closed; no new messages or model calls are accepted.
    Closed,
}

impl SubAgentSessionStatus {
    /// Returns the stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Running => "running",
            Self::Cancelled => "cancelled",
            Self::Closed => "closed",
        }
    }

    /// Returns `true` for terminal states.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Cancelled | Self::Closed)
    }
}

/// Persisted state for one sub-agent child session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubAgentSessionRecord {
    /// Child session identifier.
    pub session_id: String,
    /// Direct parent session identifier.
    pub parent_session_id: String,
    /// Root session identifier for tree-wide budget accounting.
    pub root_session_id: String,
    /// Nesting depth; direct children of the root are depth 1.
    pub depth: u32,
    /// Sub-agent type.
    pub subagent_type: String,
    /// Creation grant that authorized this session.
    pub grant_id: String,
    /// Current lifecycle state.
    pub status: SubAgentSessionStatus,
    /// Immutable spec snapshot.
    pub spec: SubAgentSpecSnapshot,
    /// Effective budgets after grant cap and depth limits.
    pub budgets: SubAgentBudgets,
    /// Compiled child definition hash.
    pub definition_hash: String,
    /// Model identifier used by the child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Cumulative model/tool/token usage.
    #[serde(default)]
    pub usage: UsageTotals,
    /// Whether at least one model response omitted usage.
    #[serde(default)]
    pub usage_unknown: bool,
    /// Creation timestamp.
    pub created_at_ms: u64,
    /// Last update timestamp.
    pub updated_at_ms: u64,
    /// Close timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at_ms: Option<u64>,
    /// Cancellation timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled_at_ms: Option<u64>,
}

/// Delivery status of a durable inbox message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubAgentInboxStatus {
    /// Waiting to be delivered.
    Queued,
    /// Delivered to a run but not yet consumed.
    Delivered,
    /// Consumed by a completed run.
    Consumed,
}

impl SubAgentInboxStatus {
    /// Returns the stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Delivered => "delivered",
            Self::Consumed => "consumed",
        }
    }
}

/// One durable inbox message for a sub-agent session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubAgentInboxMessage {
    /// Stable message identifier.
    pub message_id: String,
    /// Owning child session id.
    pub session_id: String,
    /// Monotonic sequence within the session.
    pub seq: u64,
    /// Message role (`user`, `assistant`, ...).
    pub role: String,
    /// Text content.
    pub content: String,
    /// Delivery state.
    pub status: SubAgentInboxStatus,
    /// Creation timestamp.
    pub created_at_ms: u64,
    /// Delivery timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at_ms: Option<u64>,
    /// Consumption timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_at_ms: Option<u64>,
}

/// Result of running one sub-agent session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubAgentRunResult {
    /// Child session id.
    pub session_id: String,
    /// Final assistant text returned to the parent.
    pub response: String,
    /// Cumulative usage after the run.
    pub usage: UsageTotals,
    /// Current session status after the run.
    pub status: SubAgentSessionStatus,
    /// Persisted session record after the run.
    pub record: SubAgentSessionRecord,
}

/// Manager for persistent sub-agent sessions, grants, budgets, and inboxes.
pub struct SubAgentManager {
    default_model: Arc<dyn ChatModel>,
    specs: Vec<SubAgentSpec>,
    policy: PolicyEngine,
    execution_store: Arc<dyn ExecutionStore>,
    clock: Arc<dyn Clock>,
    principal: Principal,
    workspace_roots: Vec<String>,
    audit_config: AuditConfig,
    definition_id: String,
    definition_version: String,
    audit_identity: Arc<OnceLock<AuditIdentity>>,
    pending_task_events: Mutex<HashMap<(String, String), String>>,
    run_trace_parents: Mutex<HashMap<String, String>>,
    active_runs: Mutex<HashMap<String, Vec<ActiveChildRun>>>,
    cancel_lock: tokio::sync::Mutex<()>,
}

#[derive(Clone)]
struct ActiveChildRun {
    run_id: u64,
    token: CancellationToken,
}

impl SubAgentManager {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        default_model: Arc<dyn ChatModel>,
        specs: Vec<SubAgentSpec>,
        policy: PolicyEngine,
        execution_store: Arc<dyn ExecutionStore>,
        clock: Arc<dyn Clock>,
        principal: Principal,
        workspace_roots: Vec<String>,
        audit_config: AuditConfig,
        definition_id: String,
        definition_version: String,
    ) -> Self {
        Self {
            default_model,
            specs,
            policy,
            execution_store,
            clock,
            principal,
            workspace_roots,
            audit_config,
            definition_id,
            definition_version,
            audit_identity: Arc::new(OnceLock::new()),
            pending_task_events: Mutex::new(HashMap::new()),
            run_trace_parents: Mutex::new(HashMap::new()),
            active_runs: Mutex::new(HashMap::new()),
            cancel_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub(crate) fn set_audit_identity(&self, identity: AuditIdentity) {
        let _ = self.audit_identity.set(identity);
    }

    /// Returns configured sub-agent specs.
    pub fn specs(&self) -> &[SubAgentSpec] {
        &self.specs
    }

    /// Returns the underlying execution store.
    pub fn execution_store(&self) -> &Arc<dyn ExecutionStore> {
        &self.execution_store
    }

    /// Registers a creation grant for a parent session.
    pub async fn put_creation_grant(
        &self,
        mut grant: SubAgentCreationGrant,
    ) -> Result<SubAgentCreationGrant> {
        if grant.grant_id.trim().is_empty() {
            grant.grant_id = new_subagent_id("subgrant");
        }
        if grant.parent_session_id.trim().is_empty() {
            return Err(GraphError::InvalidPolicy(
                "subagent creation grant requires parent_session_id".into(),
            ));
        }
        if grant
            .allowed_types
            .iter()
            .any(|kind| kind.trim().is_empty())
        {
            return Err(GraphError::InvalidPolicy(
                "subagent creation grant allowed_types must not contain empty names".into(),
            ));
        }
        let now_ms = self.clock.now_ms();
        self.execution_store
            .put_subagent_creation_grant(grant.clone())
            .await?;
        let mut event = self.audit_event(
            AuditEventKind::SubAgentGrantIssued,
            &grant.parent_session_id,
            now_ms,
            "allow",
            "subagent_grant",
        );
        event.grant_id = Some(grant.grant_id.clone());
        event.result_summary = Some(json!({
            "allowed_types": grant.allowed_types,
            "max_children": grant.max_children,
            "max_depth": grant.max_depth,
            "expires_at_ms": grant.expires_at_ms,
        }));
        self.execution_store.append_audit(event).await?;
        Ok(grant)
    }

    /// Lists creation grants for a parent session.
    pub async fn list_creation_grants(
        &self,
        parent_session_id: &str,
    ) -> Result<Vec<SubAgentCreationGrant>> {
        self.execution_store
            .list_subagent_creation_grants(parent_session_id)
            .await
    }

    /// Returns the configured spec for `subagent_type`.
    pub fn spec(&self, subagent_type: &str) -> Option<&SubAgentSpec> {
        self.specs.iter().find(|spec| spec.name == subagent_type)
    }

    /// Creates a persistent child session after checking the parent's creation grant.
    pub async fn create_subagent(
        self: &Arc<Self>,
        parent_session_id: &str,
        subagent_type: &str,
        initial_prompt: Option<&str>,
    ) -> Result<SubAgentSessionRecord> {
        let spec = self.spec(subagent_type).cloned().ok_or_else(|| {
            GraphError::InvalidGraph(format!("unknown subagent_type `{subagent_type}`"))
        })?;
        let now_ms = self.clock.now_ms();
        let all_grants = self
            .execution_store
            .list_subagent_creation_grants(parent_session_id)
            .await?;
        let grant = if let Some(grant) = all_grants
            .iter()
            .find(|grant| {
                grant.is_active(now_ms)
                    && grant.parent_session_id == parent_session_id
                    && grant
                        .allowed_types
                        .iter()
                        .any(|allowed| allowed == subagent_type)
            })
            .cloned()
        {
            grant
        } else if all_grants.is_empty() && subagent_type == "general-purpose" {
            self.issue_default_grant(parent_session_id, &spec).await?
        } else {
            return Err(GraphError::PolicyDenied(format!(
                "subagent creation requires an active creation grant for parent `{parent_session_id}` and type `{subagent_type}`"
            )));
        };

        let parent_record = self
            .execution_store
            .get_subagent_session(parent_session_id)
            .await?;
        let (depth, root_session_id, parent_budgets) = match &parent_record {
            Some(parent) => (
                parent.depth.saturating_add(1),
                parent.root_session_id.clone(),
                Some(&parent.budgets),
            ),
            None => (1, parent_session_id.to_owned(), None),
        };
        let inherited_cap = parent_budgets
            .map(|parent| effective_budgets(&grant.budgets_cap, parent))
            .unwrap_or_else(|| grant.budgets_cap.clone());
        let max_depth = grant.max_depth.min(spec.budgets.max_depth).min(
            parent_budgets
                .map(|budgets| budgets.max_depth)
                .unwrap_or(u32::MAX),
        );
        if depth > max_depth {
            let error = GraphError::SubagentBudgetExceeded(format!(
                "max_depth exceeded: depth {depth} exceeds allowed depth {max_depth}"
            ));
            self.record_creation_budget_denial(parent_session_id, subagent_type, &error)
                .await;
            return Err(error);
        }
        let mut budgets = effective_budgets(&spec.budgets, &inherited_cap);
        budgets.max_depth = budgets.max_depth.min(max_depth);
        let child_id = new_subagent_id("child");
        let session_id = format!("{parent_session_id}/subagents/{child_id}");
        let model = spec
            .model
            .clone()
            .unwrap_or_else(|| Arc::clone(&self.default_model));
        let model_name = model.definition_model_name().to_owned();
        let child_agent = self.compile_child_agent(&spec, None)?;
        let definition_hash = child_agent.definition_hash().to_owned();
        let record = SubAgentSessionRecord {
            session_id: session_id.clone(),
            parent_session_id: parent_session_id.to_owned(),
            root_session_id,
            depth,
            subagent_type: subagent_type.to_owned(),
            grant_id: grant.grant_id.clone(),
            status: SubAgentSessionStatus::Active,
            spec: spec.snapshot(),
            budgets,
            definition_hash,
            model: Some(model_name),
            usage: UsageTotals::default(),
            usage_unknown: false,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            closed_at_ms: None,
            cancelled_at_ms: None,
        };
        match self
            .execution_store
            .create_subagent_session(record.clone(), grant.max_children)
            .await
        {
            Ok(_) => {
                let mut event = self.audit_event(
                    AuditEventKind::SubAgentCreated,
                    parent_session_id,
                    now_ms,
                    "allow",
                    "subagent",
                );
                event.result_summary = Some(json!({
                    "subagent_session_id": session_id,
                    "subagent_type": subagent_type,
                    "grant_id": grant.grant_id,
                    "depth": depth,
                    "definition_hash": record.definition_hash,
                }));
                self.execution_store.append_audit(event).await?;
                if let Some(prompt) = initial_prompt {
                    self.append_inbox_message(&session_id, "user", prompt, now_ms)
                        .await?;
                }
                Ok(record)
            }
            Err(error) => {
                if matches!(error, GraphError::SubagentBudgetExceeded(_)) {
                    self.record_creation_budget_denial(parent_session_id, subagent_type, &error)
                        .await;
                }
                Err(error)
            }
        }
    }

    /// Appends a follow-up user message to a child session's durable inbox.
    pub async fn follow_up(&self, session_id: &str, text: &str) -> Result<SubAgentInboxMessage> {
        let record = self.require_record(session_id).await?;
        ensure_record_active(&record)?;
        self.append_inbox_message(session_id, "user", text, self.clock.now_ms())
            .await
    }

    /// Runs one child session until the model produces a final answer.
    pub async fn run_subagent(self: &Arc<Self>, session_id: &str) -> Result<SubAgentRunResult> {
        self.run_subagent_with_trace_cancel(session_id, None, None)
            .await
    }

    /// Runs one child session with a caller-owned cancellation token.
    ///
    /// Cancelling the token cancels the child graph/model/tool work, marks the
    /// child session `cancelled`, and rejects later messages/runs. If the
    /// token is already cancelled no child model or tool call starts.
    pub async fn run_subagent_with_cancel(
        self: &Arc<Self>,
        session_id: &str,
        cancel: CancellationToken,
    ) -> Result<SubAgentRunResult> {
        self.run_subagent_with_trace_cancel(session_id, None, Some(cancel))
            .await
    }

    pub(crate) async fn run_subagent_with_trace_cancel(
        self: &Arc<Self>,
        session_id: &str,
        trace_parent: Option<String>,
        cancel: Option<CancellationToken>,
    ) -> Result<SubAgentRunResult> {
        let record = self.require_record(session_id).await?;
        ensure_record_active(&record)?;
        if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            let _ = self.cancel(session_id).await;
            return Err(GraphError::NodeCancelled {
                node: "subagent".into(),
            });
        }
        let spec = self.spec(&record.subagent_type).cloned().ok_or_else(|| {
            GraphError::InvalidGraph(format!("unknown subagent_type `{}`", record.subagent_type))
        })?;
        let now_ms = self.clock.now_ms();
        let unknown = self
            .execution_store
            .recover_started(session_id, now_ms)
            .await?;
        if !unknown.is_empty() {
            let mut event = self.audit_event(
                AuditEventKind::ExecutionUnknown,
                session_id,
                now_ms,
                "deny",
                "subagent",
            );
            event.error_code = Some("UNKNOWN_OUTCOME".into());
            event.result_summary = Some(json!({
                "unknown_executions": unknown
                    .iter()
                    .map(|record| record.execution_id.clone())
                    .collect::<Vec<_>>(),
            }));
            self.execution_store.append_audit(event).await?;
            return Err(GraphError::UnknownOutcome(format!(
                "subagent session `{session_id}` has {} unknown tool execution(s); reconcile before replay",
                unknown.len()
            )));
        }
        if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            let _ = self.cancel(session_id).await;
            return Err(GraphError::NodeCancelled {
                node: "subagent".into(),
            });
        }
        let mut inbox = self.execution_store.list_subagent_inbox(session_id).await?;
        for message in &mut inbox {
            if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
                let _ = self.cancel(session_id).await;
                return Err(GraphError::NodeCancelled {
                    node: "subagent".into(),
                });
            }
            if message.status == SubAgentInboxStatus::Queued {
                self.execution_store
                    .update_subagent_inbox_status(
                        &message.message_id,
                        SubAgentInboxStatus::Delivered,
                        now_ms,
                    )
                    .await?;
                message.status = SubAgentInboxStatus::Delivered;
                message.delivered_at_ms = Some(now_ms);
            }
        }
        let current = self.require_record(session_id).await?;
        ensure_record_active(&current)?;
        if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            let _ = self.cancel(session_id).await;
            return Err(GraphError::NodeCancelled {
                node: "subagent".into(),
            });
        }
        let history: Vec<Message> = inbox
            .iter()
            .filter(|message| {
                matches!(
                    message.status,
                    SubAgentInboxStatus::Delivered | SubAgentInboxStatus::Consumed
                )
            })
            .filter_map(message_from_inbox)
            .collect();
        if history.is_empty() {
            return Err(GraphError::InvalidGraph(format!(
                "subagent session `{session_id}` has no messages to run"
            )));
        }
        let child_agent = self.compile_child_agent(&spec, trace_parent.clone())?;
        let last_seq = inbox.last().map(|message| message.seq).unwrap_or(0);
        let run_id = format!(
            "run-{}",
            &sha256_hex(format!("{session_id}:{last_seq}").as_bytes())[..16]
        );
        let records: Vec<MessageRecord> = history
            .iter()
            .enumerate()
            .map(|(index, message)| {
                let source = if matches!(message, Message::User { .. }) {
                    ContentSource::User
                } else {
                    ContentSource::System
                };
                MessageRecord::new(format!("{session_id}-msg-{index}"), message.clone())
                    .with_source(source)
            })
            .collect();
        let input = json!({
            "messages": records,
            "submission_id": run_id,
            "definition_hash": child_agent.definition_hash(),
        });
        let config = RunnableConfig::new()
            .with_thread_id(session_id.to_owned())
            .with_recursion_limit(spec.max_steps.unwrap_or(8));
        let run_token = CancellationToken::new();
        let mut guard =
            ActiveChildRunGuard::new(self, session_id, run_token.clone(), trace_parent.as_deref());
        let current = self.require_record(session_id).await?;
        if current.status == SubAgentSessionStatus::Cancelled
            || cancel.as_ref().is_some_and(CancellationToken::is_cancelled)
        {
            let _ = self.cancel(session_id).await;
            guard.release();
            return Err(GraphError::NodeCancelled {
                node: "subagent".into(),
            });
        }
        let result = {
            let graph_future = child_agent
                .graph()
                .invoke_with_cancel(input, &config, &run_token);
            tokio::pin!(graph_future);
            match cancel.as_ref() {
                Some(parent_cancel) => {
                    tokio::select! {
                        biased;
                        () = parent_cancel.cancelled() => {
                            run_token.cancel();
                            Err(GraphError::NodeCancelled {
                                node: "subagent".into(),
                            })
                        }
                        result = &mut graph_future => result,
                    }
                }
                None => graph_future.await,
            }
        };
        let now_after = self.clock.now_ms();
        let outcome = match result {
            Ok(value) => match self
                .finish_child_success(session_id, &inbox, value, now_after, &run_token)
                .await
            {
                Ok(result) => Ok(result),
                Err(error) => {
                    let error = self
                        .fail_child_run(session_id, now_after, error, &run_token)
                        .await;
                    Err(error)
                }
            },
            Err(error) => {
                let error = self
                    .fail_child_run(session_id, now_after, error, &run_token)
                    .await;
                Err(error)
            }
        };
        guard.release();
        outcome
    }

    async fn finish_child_success(
        &self,
        session_id: &str,
        inbox: &[SubAgentInboxMessage],
        value: serde_json::Value,
        now_after: u64,
        run_token: &CancellationToken,
    ) -> Result<SubAgentRunResult> {
        let _cancel_guard = self.cancel_lock.lock().await;
        let cancelled = |session_id: &str| GraphError::NodeCancelled {
            node: format!("subagent `{session_id}`"),
        };
        if run_token.is_cancelled() {
            return Err(cancelled(session_id));
        }
        let current = self.require_record(session_id).await?;
        if current.status == SubAgentSessionStatus::Cancelled {
            return Err(cancelled(session_id));
        }
        let mut value = value;
        if let Some(object) = value.as_object_mut() {
            object.remove(INTERRUPT);
        }
        let state: HarnessState = serde_json::from_value(value)?;
        if run_token.is_cancelled() {
            return Err(cancelled(session_id));
        }
        let response = state
            .messages
            .iter()
            .rev()
            .find_map(|record| record.message.text().map(ToOwned::to_owned))
            .unwrap_or_default();
        for message in inbox {
            if message.status == SubAgentInboxStatus::Delivered {
                self.execution_store
                    .update_subagent_inbox_status(
                        &message.message_id,
                        SubAgentInboxStatus::Consumed,
                        now_after,
                    )
                    .await?;
            }
        }
        let assistant = self
            .append_inbox_message(session_id, "assistant", &response, now_after)
            .await?;
        self.execution_store
            .update_subagent_inbox_status(
                &assistant.message_id,
                SubAgentInboxStatus::Consumed,
                now_after,
            )
            .await?;
        let updated = self
            .execution_store
            .finish_subagent_run(session_id, now_after)
            .await?;
        Ok(SubAgentRunResult {
            session_id: session_id.to_owned(),
            response,
            usage: updated.usage.clone(),
            status: updated.status,
            record: updated,
        })
    }

    async fn fail_child_run(
        &self,
        session_id: &str,
        now_after: u64,
        error: GraphError,
        run_token: &CancellationToken,
    ) -> GraphError {
        let cancelled =
            matches!(error, GraphError::NodeCancelled { .. }) || run_token.is_cancelled();
        if cancelled {
            let _ = self.cancel(session_id).await;
        }
        let _ = self
            .execution_store
            .finish_subagent_run(session_id, now_after)
            .await;
        if cancelled {
            GraphError::NodeCancelled {
                node: "subagent".into(),
            }
        } else {
            error
        }
    }

    fn release_active_run(&self, session_id: &str, run_id: u64, clear_trace_parent: bool) {
        let mut no_active_runs = true;
        if let Ok(mut runs) = self.active_runs.lock()
            && let Some(active) = runs.get_mut(session_id)
        {
            active.retain(|run| run.run_id != run_id);
            if active.is_empty() {
                runs.remove(session_id);
            } else {
                no_active_runs = false;
            }
        }
        if clear_trace_parent
            && no_active_runs
            && let Ok(mut parents) = self.run_trace_parents.lock()
        {
            parents.remove(session_id);
        }
    }

    /// Cancels a child session; in-flight child graph/model/tool work is
    /// cancelled and later messages and model/tool calls are rejected.
    pub async fn cancel(&self, session_id: &str) -> Result<SubAgentSessionRecord> {
        let _guard = self.cancel_lock.lock().await;
        let now_ms = self.clock.now_ms();
        let previous = self.require_record(session_id).await?;
        let active_tokens: Vec<CancellationToken> = self
            .active_runs
            .lock()
            .ok()
            .and_then(|runs| {
                runs.get(session_id)
                    .map(|list| list.iter().map(|run| run.token.clone()).collect())
            })
            .unwrap_or_default();
        for token in active_tokens {
            token.cancel();
        }
        let record = self
            .execution_store
            .cancel_subagent_session(session_id, now_ms)
            .await?;
        if previous.status != SubAgentSessionStatus::Cancelled {
            let mut event = self.audit_event(
                AuditEventKind::SubAgentCancelled,
                &record.parent_session_id,
                now_ms,
                "cancel",
                "subagent",
            );
            event.result_summary = Some(json!({
                "subagent_session_id": session_id,
                "parent_session_id": record.parent_session_id,
                "subagent_type": record.subagent_type,
            }));
            self.execution_store.append_audit(event).await?;
        }
        Ok(record)
    }

    /// Closes a child session; later messages and model/tool calls are rejected.
    pub async fn close(&self, session_id: &str) -> Result<SubAgentSessionRecord> {
        let now_ms = self.clock.now_ms();
        let record = self
            .execution_store
            .close_subagent_session(session_id, now_ms)
            .await?;
        let mut event = self.audit_event(
            AuditEventKind::SubAgentClosed,
            &record.parent_session_id,
            now_ms,
            "close",
            "subagent",
        );
        event.result_summary = Some(json!({
            "subagent_session_id": session_id,
            "parent_session_id": record.parent_session_id,
            "subagent_type": record.subagent_type,
        }));
        self.execution_store.append_audit(event).await?;
        Ok(record)
    }

    /// Returns the current persisted record for a child session.
    pub async fn status(&self, session_id: &str) -> Result<SubAgentSessionRecord> {
        self.require_record(session_id).await
    }

    /// Returns the durable inbox for a child session.
    pub async fn inbox(&self, session_id: &str) -> Result<Vec<SubAgentInboxMessage>> {
        self.require_record(session_id).await?;
        self.execution_store.list_subagent_inbox(session_id).await
    }

    /// Returns persisted trace events recorded under a child session id.
    pub async fn trace(&self, session_id: &str) -> Result<Vec<TraceEvent>> {
        self.require_record(session_id).await?;
        self.execution_store.list_trace(session_id).await
    }

    /// Lists direct child sessions of `parent_session_id`.
    pub async fn list_subagents(
        &self,
        parent_session_id: &str,
    ) -> Result<Vec<SubAgentSessionRecord>> {
        self.execution_store
            .list_subagent_sessions(parent_session_id)
            .await
    }

    pub(crate) fn register_pending_task_event(
        &self,
        parent_session_id: &str,
        call_id: &str,
        event_id: &str,
    ) {
        if let Ok(mut pending) = self.pending_task_events.lock() {
            pending.insert(
                (parent_session_id.to_owned(), call_id.to_owned()),
                event_id.to_owned(),
            );
        }
    }

    pub(crate) fn clear_pending_task_event(&self, parent_session_id: &str, call_id: &str) {
        if let Ok(mut pending) = self.pending_task_events.lock() {
            pending.remove(&(parent_session_id.to_owned(), call_id.to_owned()));
        }
    }

    pub(crate) fn take_pending_task_event(
        &self,
        parent_session_id: &str,
        call_id: &str,
    ) -> Option<String> {
        self.pending_task_events
            .lock()
            .ok()
            .and_then(|mut pending| {
                pending.remove(&(parent_session_id.to_owned(), call_id.to_owned()))
            })
    }

    async fn issue_default_grant(
        &self,
        parent_session_id: &str,
        spec: &SubAgentSpec,
    ) -> Result<SubAgentCreationGrant> {
        let now_ms = self.clock.now_ms();
        let grant = SubAgentCreationGrant::new(
            parent_session_id,
            vec![spec.name.clone()],
            spec.budgets.max_total.max(1),
            spec.budgets.max_depth,
            spec.budgets.clone(),
            self.principal.clone(),
            now_ms.saturating_add(DEFAULT_AUTO_GRANT_TTL_MS),
        );
        self.execution_store
            .put_subagent_creation_grant(grant.clone())
            .await?;
        Ok(grant)
    }

    async fn append_inbox_message(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        now_ms: u64,
    ) -> Result<SubAgentInboxMessage> {
        let message = SubAgentInboxMessage {
            message_id: new_subagent_id("msg"),
            session_id: session_id.to_owned(),
            seq: 0,
            role: role.to_owned(),
            content: content.to_owned(),
            status: SubAgentInboxStatus::Queued,
            created_at_ms: now_ms,
            delivered_at_ms: None,
            consumed_at_ms: None,
        };
        self.execution_store.append_subagent_inbox(message).await
    }

    async fn require_record(&self, session_id: &str) -> Result<SubAgentSessionRecord> {
        self.execution_store
            .get_subagent_session(session_id)
            .await?
            .ok_or_else(|| {
                GraphError::TaskNotFound(format!("subagent session `{session_id}` was not found"))
            })
    }

    fn compile_child_agent(
        self: &Arc<Self>,
        spec: &SubAgentSpec,
        trace_parent: Option<String>,
    ) -> Result<DeepAgent> {
        let model = spec
            .model
            .clone()
            .unwrap_or_else(|| Arc::clone(&self.default_model));
        let mut builder = create_deep_agent(model)
            .system_prompt(spec.system_prompt.clone())
            .tools(spec.tools.clone())
            .policy(self.policy.clone())
            .execution_store(Arc::clone(&self.execution_store))
            .clock(Arc::clone(&self.clock))
            .principal(self.principal.clone())
            .workspace_roots(self.workspace_roots.clone())
            .audit_config(self.audit_config.clone())
            .max_steps(spec.max_steps.unwrap_or(8))
            .middleware(SubAgentBudgetMiddleware::new(Arc::clone(self)))
            .definition_id(format!("{}:subagent:{}", self.definition_id, spec.name))
            .definition_version(self.definition_version.clone());
        if self.policy.attendance() == crate::builtin::Attendance::Unattended {
            builder = builder.unattended();
        }
        if let Some(parent) = trace_parent {
            builder = builder.trace_parent_event_id(parent);
        }
        builder.compile()
    }

    fn audit_identity(&self) -> AuditIdentity {
        if let Some(identity) = self.audit_identity.get() {
            return identity.clone();
        }
        AuditIdentity {
            actor: self.principal.clone(),
            definition_id: self.definition_id.clone(),
            definition_hash: String::new(),
            policy_version: DEFAULT_POLICY_VERSION.into(),
        }
    }

    fn audit_event(
        &self,
        kind: AuditEventKind,
        session_id: &str,
        ts_ms: u64,
        decision: &str,
        decision_origin: &str,
    ) -> AuditEvent {
        let identity = self.audit_identity();
        let mut event = AuditEvent::new(
            kind,
            &identity,
            session_id.to_owned(),
            ts_ms,
            decision,
            decision_origin,
        );
        event.actor = self.principal.clone();
        event.result_summary = Some(json!({"session_id": session_id}));
        event
    }

    async fn record_creation_budget_denial(
        &self,
        parent_session_id: &str,
        subagent_type: &str,
        error: &GraphError,
    ) {
        let now_ms = self.clock.now_ms();
        let code = error.error_code().as_str().to_owned();
        let message = error.to_string();
        let mut event = self.audit_event(
            AuditEventKind::SubAgentBudgetExceeded,
            parent_session_id,
            now_ms,
            "deny",
            "subagent_budget",
        );
        event.error_code = Some(code.clone());
        event.result_summary = Some(json!({
            "operation": "create",
            "subagent_type": subagent_type,
            "error_code": code,
            "message": message,
        }));
        let _ = self.execution_store.append_audit(event).await;
        let mut trace = TraceEvent::started(
            TraceEventKind::Subagent,
            subagent_type.to_owned(),
            parent_session_id.to_owned(),
            now_ms,
        );
        trace.status = TraceStatus::Failed;
        trace.attributes = json!({
            "operation": "create",
            "error_code": code,
            "message": message,
        });
        let _ = self.execution_store.append_trace(trace).await;
    }

    async fn record_call_failure(&self, session_id: &str, operation: &str, error: &GraphError) {
        let now_ms = self.clock.now_ms();
        let code = error.error_code().as_str().to_owned();
        let message = error.to_string();
        let kind = if matches!(error, GraphError::SubagentBudgetExceeded(_)) {
            AuditEventKind::SubAgentBudgetExceeded
        } else {
            AuditEventKind::PolicyDecision
        };
        let mut event = self.audit_event(kind, session_id, now_ms, "deny", "subagent_budget");
        event.error_code = Some(code.clone());
        event.result_summary = Some(json!({
            "operation": operation,
            "error_code": code,
            "message": message,
        }));
        let _ = self.execution_store.append_audit(event).await;
        if matches!(error, GraphError::SubagentBudgetExceeded(_)) {
            let parent_event = self
                .run_trace_parents
                .lock()
                .ok()
                .and_then(|parents| parents.get(session_id).cloned());
            let mut trace = TraceEvent::started(
                TraceEventKind::Subagent,
                "budget_exceeded",
                session_id.to_owned(),
                now_ms,
            );
            trace.status = TraceStatus::Failed;
            trace.parent_event_id = parent_event;
            trace.attributes = json!({
                "operation": operation,
                "error_code": code,
                "message": message,
            });
            let _ = self.execution_store.append_trace(trace).await;
        }
    }
}

struct ActiveChildRunGuard {
    manager: Arc<SubAgentManager>,
    session_id: String,
    run_id: u64,
    token: CancellationToken,
    clear_trace_parent: bool,
    released: bool,
}

impl ActiveChildRunGuard {
    fn new(
        manager: &Arc<SubAgentManager>,
        session_id: &str,
        token: CancellationToken,
        trace_parent: Option<&str>,
    ) -> Self {
        let run_id = SUBAGENT_RUN_COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        if let Ok(mut runs) = manager.active_runs.lock() {
            runs.entry(session_id.to_owned())
                .or_default()
                .push(ActiveChildRun {
                    run_id,
                    token: token.clone(),
                });
        }
        if let Some(parent) = trace_parent
            && let Ok(mut parents) = manager.run_trace_parents.lock()
        {
            parents.insert(session_id.to_owned(), parent.to_owned());
        }
        Self {
            manager: Arc::clone(manager),
            session_id: session_id.to_owned(),
            run_id,
            token,
            clear_trace_parent: trace_parent.is_some(),
            released: false,
        }
    }

    fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        self.manager
            .release_active_run(&self.session_id, self.run_id, self.clear_trace_parent);
    }
}

impl Drop for ActiveChildRunGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        self.token.cancel();
        let manager = Arc::clone(&self.manager);
        let session_id = self.session_id.clone();
        let run_id = self.run_id;
        let clear_trace_parent = self.clear_trace_parent;
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = manager.cancel(&session_id).await;
                manager.release_active_run(&session_id, run_id, clear_trace_parent);
            });
        } else {
            manager.release_active_run(&session_id, run_id, clear_trace_parent);
        }
    }
}

struct SubAgentBudgetMiddleware {
    manager: Arc<SubAgentManager>,
}

impl SubAgentBudgetMiddleware {
    fn new(manager: Arc<SubAgentManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Middleware for SubAgentBudgetMiddleware {
    fn name(&self) -> &str {
        "subagent_budget"
    }

    async fn before_model(
        &self,
        ctx: &HarnessContext<'_>,
        _req: &mut ModelCallRequest,
    ) -> Result<()> {
        let session_id = ctx.thread_id.unwrap_or_default();
        if let Err(error) = self
            .manager
            .execution_store
            .reserve_subagent_model_call(session_id, self.manager.clock.now_ms())
            .await
        {
            self.manager
                .record_call_failure(session_id, "model", &error)
                .await;
            return Err(error);
        }
        Ok(())
    }

    async fn after_model(
        &self,
        ctx: &HarnessContext<'_>,
        output: &mut ModelOutput,
        _updates: &mut StateUpdates,
    ) -> Result<()> {
        let session_id = ctx.thread_id.unwrap_or_default();
        let now_ms = self.manager.clock.now_ms();
        let (prompt, completion, total, reported) = match &output.usage {
            Some(usage) => (
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.total_tokens,
                true,
            ),
            None => (0, 0, 0, false),
        };
        let record = self
            .manager
            .execution_store
            .record_subagent_usage(session_id, prompt, completion, total, reported, now_ms)
            .await?;
        if let Some(limit) = record.budgets.max_tokens {
            if !reported {
                let error = GraphError::SubagentBudgetExceeded(format!(
                    "usage_unknown: subagent `{session_id}` token budget requires provider usage"
                ));
                self.manager
                    .record_call_failure(session_id, "model_usage", &error)
                    .await;
                return Err(error);
            }
            if record.usage.total_tokens > limit {
                let error = GraphError::SubagentBudgetExceeded(format!(
                    "token budget exceeded: {} > {limit}",
                    record.usage.total_tokens
                ));
                self.manager
                    .record_call_failure(session_id, "model_usage", &error)
                    .await;
                return Err(error);
            }
        }
        Ok(())
    }

    async fn before_tool(
        &self,
        ctx: &nano_prebuilt::ToolContext<'_>,
        _call: &mut ToolCall,
    ) -> NodeResult<ToolGate> {
        let session_id = ctx.node_ctx.config().thread_id.clone().unwrap_or_default();
        if let Err(error) = self
            .manager
            .execution_store
            .reserve_subagent_tool_call(&session_id, self.manager.clock.now_ms())
            .await
        {
            self.manager
                .record_call_failure(&session_id, "tool", &error)
                .await;
            return Err(nano_engine::NodeError::failed(error.to_string()));
        }
        Ok(ToolGate::Proceed)
    }
}

fn ensure_record_active(record: &SubAgentSessionRecord) -> Result<()> {
    match record.status {
        SubAgentSessionStatus::Cancelled => Err(GraphError::PolicyDenied(format!(
            "subagent session `{}` is cancelled",
            record.session_id
        ))),
        SubAgentSessionStatus::Closed => Err(GraphError::PolicyDenied(format!(
            "subagent session `{}` is closed",
            record.session_id
        ))),
        SubAgentSessionStatus::Active | SubAgentSessionStatus::Running => Ok(()),
    }
}

fn min_option_limit(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn effective_budgets(requested: &SubAgentBudgets, cap: &SubAgentBudgets) -> SubAgentBudgets {
    SubAgentBudgets {
        max_concurrent: requested.max_concurrent.min(cap.max_concurrent),
        max_total: requested.max_total.min(cap.max_total),
        max_depth: requested.max_depth.min(cap.max_depth),
        max_model_calls: requested.max_model_calls.min(cap.max_model_calls),
        max_tool_calls: requested.max_tool_calls.min(cap.max_tool_calls),
        max_tokens: min_option_limit(requested.max_tokens, cap.max_tokens),
        max_time_ms: min_option_limit(requested.max_time_ms, cap.max_time_ms),
    }
}

fn message_from_inbox(message: &SubAgentInboxMessage) -> Option<Message> {
    match message.role.as_str() {
        "user" | "application" => Some(Message::user(message.content.clone())),
        "assistant" | "model" => Some(Message::assistant(message.content.clone())),
        _ => None,
    }
}

/// Checks and reserves one model/tool call budget slot on a persisted record.
pub(crate) fn reserve_subagent_call(
    record: &mut SubAgentSessionRecord,
    model_call: bool,
    now_ms: u64,
) -> Result<()> {
    ensure_record_active(record)?;
    if let Some(limit) = record.budgets.max_time_ms
        && now_ms.saturating_sub(record.created_at_ms) >= limit
    {
        return Err(GraphError::SubagentBudgetExceeded(format!(
            "wall time budget exceeded after {limit} ms"
        )));
    }
    if let Some(limit) = record.budgets.max_tokens {
        if record.usage_unknown {
            return Err(GraphError::SubagentBudgetExceeded(
                "usage_unknown: token budget cannot be enforced".into(),
            ));
        }
        if record.usage.total_tokens >= limit {
            return Err(GraphError::SubagentBudgetExceeded(format!(
                "token budget exhausted: {} >= {limit}",
                record.usage.total_tokens
            )));
        }
    }
    if model_call {
        if record.usage.model_calls >= u64::from(record.budgets.max_model_calls) {
            return Err(GraphError::SubagentBudgetExceeded(format!(
                "max_model_calls {} exceeded",
                record.budgets.max_model_calls
            )));
        }
        record.usage.model_calls = record.usage.model_calls.saturating_add(1);
    } else {
        if record.usage.tool_calls >= u64::from(record.budgets.max_tool_calls) {
            return Err(GraphError::SubagentBudgetExceeded(format!(
                "max_tool_calls {} exceeded",
                record.budgets.max_tool_calls
            )));
        }
        record.usage.tool_calls = record.usage.tool_calls.saturating_add(1);
    }
    record.status = SubAgentSessionStatus::Running;
    record.updated_at_ms = now_ms;
    Ok(())
}

/// Applies one model usage observation to a persisted record.
pub(crate) fn apply_subagent_usage(
    record: &mut SubAgentSessionRecord,
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    usage_reported: bool,
    now_ms: u64,
) {
    if usage_reported {
        record.usage.prompt_tokens = record.usage.prompt_tokens.saturating_add(prompt_tokens);
        record.usage.completion_tokens = record
            .usage
            .completion_tokens
            .saturating_add(completion_tokens);
        record.usage.total_tokens = record.usage.total_tokens.saturating_add(total_tokens);
        record.usage.usage_reported = true;
    } else {
        record.usage_unknown = true;
    }
    record.updated_at_ms = now_ms;
}

/// Finishes a run, returning a non-terminal session to `active`.
pub(crate) fn finish_subagent_run_record(record: &mut SubAgentSessionRecord, now_ms: u64) {
    if record.status == SubAgentSessionStatus::Running {
        record.status = SubAgentSessionStatus::Active;
    }
    record.updated_at_ms = now_ms;
}

/// Marks a record cancelled.
pub(crate) fn cancel_subagent_record(
    record: &mut SubAgentSessionRecord,
    now_ms: u64,
) -> Result<()> {
    match record.status {
        SubAgentSessionStatus::Closed => Err(GraphError::PolicyDenied(format!(
            "subagent session `{}` is already closed",
            record.session_id
        ))),
        SubAgentSessionStatus::Cancelled => Ok(()),
        SubAgentSessionStatus::Active | SubAgentSessionStatus::Running => {
            record.status = SubAgentSessionStatus::Cancelled;
            record.cancelled_at_ms = Some(now_ms);
            record.updated_at_ms = now_ms;
            Ok(())
        }
    }
}

/// Marks a record closed.
pub(crate) fn close_subagent_record(record: &mut SubAgentSessionRecord, now_ms: u64) -> Result<()> {
    if record.status != SubAgentSessionStatus::Closed {
        record.status = SubAgentSessionStatus::Closed;
        record.closed_at_ms = Some(now_ms);
        record.updated_at_ms = now_ms;
    }
    Ok(())
}

/// Validates creation limits for a new child session record.
pub(crate) fn validate_subagent_creation_record(record: &SubAgentSessionRecord) -> Result<()> {
    if record.depth > record.budgets.max_depth {
        return Err(GraphError::SubagentBudgetExceeded(format!(
            "max_depth {} exceeded",
            record.budgets.max_depth
        )));
    }
    if record.budgets.max_total == 0 {
        return Err(GraphError::SubagentBudgetExceeded(
            "max_total 0 denies subagent creation".into(),
        ));
    }
    if record.budgets.max_concurrent == 0 {
        return Err(GraphError::SubagentBudgetExceeded(
            "max_concurrent 0 denies subagent creation".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::execution_store::MemoryExecutionStore;
    use nano_prebuilt::FnModel;

    #[tokio::test]
    async fn active_child_run_guard_releases_registries_on_release_and_drop() {
        let store = Arc::new(MemoryExecutionStore::new());
        let manager = Arc::new(SubAgentManager::new(
            Arc::new(FnModel::new(|_messages: &[Message]| {
                Ok(Message::assistant("ok"))
            })),
            Vec::new(),
            PolicyEngine::default(),
            store,
            Arc::new(ManualClock::new(1_000)),
            Principal::default(),
            Vec::new(),
            AuditConfig::default(),
            "test".into(),
            "0.2.0".into(),
        ));

        let token = CancellationToken::new();
        let mut guard = ActiveChildRunGuard::new(
            &manager,
            "child-release",
            token.clone(),
            Some("parent-event"),
        );
        assert!(
            manager
                .active_runs
                .lock()
                .expect("runs")
                .contains_key("child-release")
        );
        assert_eq!(
            manager
                .run_trace_parents
                .lock()
                .expect("parents")
                .get("child-release")
                .map(String::as_str),
            Some("parent-event")
        );
        guard.release();
        assert!(
            !manager
                .active_runs
                .lock()
                .expect("runs")
                .contains_key("child-release")
        );
        assert!(
            !manager
                .run_trace_parents
                .lock()
                .expect("parents")
                .contains_key("child-release")
        );

        let drop_token = CancellationToken::new();
        let guard = ActiveChildRunGuard::new(
            &manager,
            "child-drop",
            drop_token.clone(),
            Some("parent-event-drop"),
        );
        drop(guard);
        assert!(drop_token.is_cancelled());
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            let released = {
                let runs = manager.active_runs.lock().expect("runs");
                let parents = manager.run_trace_parents.lock().expect("parents");
                !runs.contains_key("child-drop") && !parents.contains_key("child-drop")
            };
            if released {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "drop guard must release registries after cancellation cleanup"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
}
