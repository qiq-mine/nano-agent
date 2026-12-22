//! Deep agent builder and compiled runtime.

use std::collections::BTreeMap;
use std::sync::Arc;

use nano_checkpoint::CheckpointSaver;
use nano_engine::{NodeContext, NodeError, NodeOutput, NodeResult};
use nano_graph::{CompileOptions, CompiledGraph, Next, StateGraph};
use nano_prebuilt::{
    ChatModel, Message, ModelContext, ToolCall, ToolContext, ToolOutput, ToolRegistry,
};
use nano_store::Store;
use nano_stream::ToolStreamEvent;
use nano_types::Result;
use nano_types::constants::{END, START};
use serde_json::{Value, json};

use crate::audit::{AuditConfig, AuditEvent, AuditEventKind, AuditIdentity, audit_write_failed};
use crate::backend::{Backend, HostExecBackend, SandboxBackend, StateBackend};
use crate::batch_checkpoint::ExecutionCheckpointSaver;
use crate::builtin::{
    Attendance, FilesystemMiddleware, PatchToolCallsMiddleware, PolicyContext, PolicyEngine,
    PolicyMiddleware, Principal, SubAgentMiddleware, SubAgentSpec, SummarizationConfig,
    SummarizationMiddleware, TodoListMiddleware,
};
use crate::canonical::sha256_hex;
use crate::clock::{Clock, SystemClock};
use crate::definition::{
    AgentDefinition, AgentDefinitionModel, DEFAULT_DEFINITION_ID, DEFAULT_DEFINITION_VERSION,
    policy_hash,
};
use crate::environment::Environment;
use crate::execution_batch::{ExecutionBatch, ExecutionTransition};
use crate::execution_store::{ExecutionStore, MemoryExecutionStore};
use crate::guardrail::GuardrailMiddleware;
use crate::journal::{ExecutionIdentity, ToolExecutionState, summary_from_output};
use crate::journal_gate::{
    JournalDecision, args_hash_for, identity_for_call, lookup_or_propose, mark_approved,
    mark_terminal, mark_unknown, unknown_output,
};
use crate::middleware::{
    BoundaryContext, HarnessContext, InputEvent, Middleware, MiddlewareStack, ModelCallRequest,
    OutputEvent, StateUpdates, ToolGate,
};
use crate::profile::RuntimeProfile;
use crate::prompt::build_harness_prompt;
use crate::provenance::{ContentSource, MEMORY_CORPUS_KEY};
use crate::reviewer::Reviewer;
use crate::run::ActiveRuns;
use crate::state::{HarnessState, MessageDelta, MessageRecord, UsageTotals};
use crate::subagent::SubAgentManager;
use crate::trace::{TraceEvent, TraceEventKind, TraceStatus, TraceUsage};

/// Builder for [`DeepAgent`].
pub struct DeepAgentBuilder {
    model: Arc<dyn ChatModel>,
    system_prompt: Option<String>,
    tools: ToolRegistry,
    backend: Option<Arc<dyn Backend>>,
    host_exec: Option<Arc<dyn HostExecBackend>>,
    sandbox: Option<Arc<dyn SandboxBackend>>,
    runtime_profile: Option<RuntimeProfile>,
    environment: Option<Environment>,
    subagents: Vec<SubAgentSpec>,
    stack: MiddlewareStack,
    policy: Option<PolicyEngine>,
    attendance: Attendance,
    policy_bypass: bool,
    reviewer: Option<Arc<dyn Reviewer>>,
    reviewer_enabled: bool,
    reviewer_timeout_ms: Option<u64>,
    principal: Principal,
    workspace_roots: Vec<String>,
    checkpointer: Option<Arc<dyn CheckpointSaver>>,
    store: Option<Arc<dyn Store>>,
    execution_store: Option<Arc<dyn ExecutionStore>>,
    clock: Option<Arc<dyn Clock>>,
    audit_config: AuditConfig,
    max_steps: usize,
    defaults: bool,
    definition_id: String,
    definition_version: String,
    model_identity: Option<AgentDefinitionModel>,
    manifest_hash: Option<String>,
    tool_allowlist: Option<Vec<String>>,
    trace_parent_event_id: Option<String>,
}

impl DeepAgentBuilder {
    /// Creates a builder for `model`.
    pub fn new(model: Arc<dyn ChatModel>) -> Self {
        Self {
            model,
            system_prompt: None,
            tools: ToolRegistry::new(),
            backend: None,
            host_exec: None,
            sandbox: None,
            runtime_profile: None,
            environment: None,
            subagents: Vec::new(),
            stack: MiddlewareStack::new(),
            policy: None,
            attendance: Attendance::Attended,
            policy_bypass: false,
            reviewer: None,
            reviewer_enabled: false,
            reviewer_timeout_ms: None,
            principal: Principal::default(),
            workspace_roots: Vec::new(),
            checkpointer: None,
            store: None,
            execution_store: None,
            clock: None,
            audit_config: AuditConfig::default(),
            max_steps: 32,
            defaults: false,
            definition_id: DEFAULT_DEFINITION_ID.into(),
            definition_version: DEFAULT_DEFINITION_VERSION.into(),
            model_identity: None,
            manifest_hash: None,
            tool_allowlist: None,
            trace_parent_event_id: None,
        }
    }

    /// Sets the caller system prompt.
    pub fn system_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.system_prompt = Some(prompt.into());
        self
    }

    /// Sets the compile-time definition id recorded on sessions.
    pub fn definition_id(mut self, definition_id: impl Into<String>) -> Self {
        self.definition_id = definition_id.into();
        self
    }

    /// Sets the definition version recorded on the compiled agent.
    pub fn definition_version(mut self, definition_version: impl Into<String>) -> Self {
        self.definition_version = definition_version.into();
        self
    }

    /// Overrides the model identity included in the definition hash.
    pub fn model_identity(mut self, model: AgentDefinitionModel) -> Self {
        self.model_identity = Some(model);
        self
    }

    /// Binds a specialist manifest hash into the compiled definition.
    pub fn manifest_hash(mut self, manifest_hash: impl Into<String>) -> Self {
        self.manifest_hash = Some(manifest_hash.into());
        self
    }

    /// Attaches a parent trace event for events recorded by this runtime.
    pub fn trace_parent_event_id(mut self, event_id: impl Into<String>) -> Self {
        self.trace_parent_event_id = Some(event_id.into());
        self
    }

    pub(crate) fn set_tool_allowlist(mut self, tools: Vec<String>) -> Self {
        self.tool_allowlist = Some(tools);
        self
    }

    pub(crate) fn set_attendance(mut self, attendance: Attendance) -> Self {
        self.attendance = attendance;
        self
    }

    pub(crate) fn current_model_identity(&self) -> AgentDefinitionModel {
        AgentDefinitionModel::from_chat_model(self.model.as_ref())
    }

    pub(crate) fn registered_tool_names(&self) -> Vec<String> {
        let mut names = std::collections::BTreeSet::new();
        names.extend(self.tools.names().map(ToOwned::to_owned));
        for tool in self.stack.tools() {
            names.insert(tool.name().to_owned());
        }
        names.into_iter().collect()
    }

    /// Adds caller tools.
    pub fn tools(mut self, tools: ToolRegistry) -> Self {
        self.tools = tools;
        self
    }

    /// Sets the workspace backend.
    pub fn backend(mut self, backend: Arc<dyn Backend>) -> Self {
        self.backend = Some(backend);
        self
    }

    /// Sets host process execution for `execute`.
    ///
    /// Host execution is not a sandbox. Path confinement stays confinement.
    pub fn host_exec(mut self, host_exec: Arc<dyn HostExecBackend>) -> Self {
        self.host_exec = Some(host_exec);
        self
    }

    /// Sets isolated sandbox execution for `execute`.
    ///
    /// [`crate::LocalFsBackend`] cannot be passed here. Isolated execution is
    /// provided by a sandbox adapter such as `nano-sandbox-docker`. Compile
    /// requires a ready isolated [`Environment`].
    pub fn sandbox(mut self, sandbox: Arc<dyn SandboxBackend>) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    /// Sets the declarative [`RuntimeProfile`].
    ///
    /// A profile is not an execution environment. Isolated execution still
    /// requires a provisioned [`Environment`].
    pub fn runtime_profile(mut self, profile: RuntimeProfile) -> Self {
        self.runtime_profile = Some(profile);
        self
    }

    /// Sets the provisioned [`Environment`].
    ///
    /// The environment must be ready. Isolation is required only when
    /// [`Self::sandbox`] is also set.
    pub fn environment(mut self, environment: Environment) -> Self {
        self.environment = Some(environment);
        self
    }

    /// Registers a sub-agent.
    pub fn subagent(mut self, spec: SubAgentSpec) -> Self {
        self.subagents.push(spec);
        self
    }

    /// Adds custom middleware.
    pub fn middleware<M: Middleware + 'static>(mut self, middleware: M) -> Self {
        self.stack.push(middleware);
        self
    }

    /// Sets the policy engine.
    pub fn policy(mut self, policy: PolicyEngine) -> Self {
        self.policy = Some(policy);
        self
    }

    /// Marks the session as unattended. `ask` becomes `deny`.
    pub fn unattended(mut self) -> Self {
        self.attendance = Attendance::Unattended;
        self
    }

    /// Enables explicit policy bypass. Hard floors still apply.
    pub fn policy_bypass(mut self, bypass: bool) -> Self {
        self.policy_bypass = bypass;
        self
    }

    /// Attaches a reviewer implementation. The reviewer stays off until
    /// [`Self::enable_reviewer`] is called.
    pub fn reviewer(mut self, reviewer: Arc<dyn Reviewer>) -> Self {
        self.reviewer = Some(reviewer);
        self
    }

    /// Explicitly enables the LLM reviewer. Default is off.
    pub fn enable_reviewer(mut self) -> Self {
        self.reviewer_enabled = true;
        self
    }

    /// Sets the reviewer timeout in milliseconds.
    pub fn reviewer_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.reviewer_timeout_ms = Some(timeout_ms);
        self
    }

    /// Sets the caller principal recorded on policy input.
    pub fn principal(mut self, principal: Principal) -> Self {
        self.principal = principal;
        self
    }

    /// Sets workspace roots used for path canonicalization.
    pub fn workspace_roots(mut self, roots: Vec<String>) -> Self {
        self.workspace_roots = roots;
        self
    }

    /// Attaches a checkpointer.
    ///
    /// A checkpointer is accepted only when it commits through the configured
    /// execution store and its reader addresses the same physical backend.
    /// Prefer [`Self::atomic_backend`], which constructs that pair and fails at
    /// compile time with `ATOMIC_BACKEND_PAIRING` when the identities differ.
    pub fn checkpointer(mut self, saver: Arc<dyn CheckpointSaver>) -> Self {
        self.checkpointer = Some(saver);
        self
    }

    /// Attaches `store` and a checkpoint `reader` as one atomic backend.
    ///
    /// Checkpoint writes from the graph are routed through
    /// [`ExecutionCheckpointSaver`] so they share [`ExecutionStore::commit_batch`]
    /// with journal, pending, and audit writes. `reader` or the execution store
    /// must address the same SQLite file, Postgres database/schema, or shared
    /// in-memory store; `compile` rejects unknown or mismatched identities with
    /// a stable `ATOMIC_BACKEND_PAIRING` error.
    pub fn atomic_backend(
        mut self,
        store: Arc<dyn ExecutionStore>,
        reader: Arc<dyn CheckpointSaver>,
    ) -> Self {
        let checkpointer = Arc::new(ExecutionCheckpointSaver::new(Arc::clone(&store), reader));
        self.execution_store = Some(store);
        self.checkpointer = Some(checkpointer);
        self
    }

    /// Attaches a store.
    pub fn store(mut self, store: Arc<dyn Store>) -> Self {
        self.store = Some(store);
        self
    }

    /// Attaches the execution store used for grants and approvals.
    pub fn execution_store(mut self, store: Arc<dyn ExecutionStore>) -> Self {
        self.execution_store = Some(store);
        self
    }

    /// Overrides the clock used for grant and approval expiry.
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Sets audit capture, retention, and export configuration.
    pub fn audit_config(mut self, config: AuditConfig) -> Self {
        self.audit_config = config;
        self
    }

    /// Sets the recursion limit.
    pub fn max_steps(mut self, limit: usize) -> Self {
        self.max_steps = limit;
        self
    }

    /// Mounts the default middleware stack.
    pub fn with_defaults(mut self) -> Self {
        self.defaults = true;
        self
    }

    /// Compiles the deep agent.
    pub fn compile(mut self) -> Result<DeepAgent> {
        let mut policy = self.policy.clone().unwrap_or_default();
        policy = policy.with_attendance(self.attendance);
        if self.policy_bypass {
            policy = policy.with_bypass(true);
        }
        if let Some(reviewer) = &self.reviewer {
            policy = policy.with_reviewer(Arc::clone(reviewer));
        }
        if self.reviewer_enabled {
            policy = policy.enable_reviewer();
        }
        if let Some(timeout_ms) = self.reviewer_timeout_ms {
            policy = policy.with_reviewer_timeout_ms(timeout_ms);
        }
        let execution_store = self
            .execution_store
            .clone()
            .unwrap_or_else(|| Arc::new(MemoryExecutionStore::new()) as Arc<dyn ExecutionStore>);
        if let Some(checkpointer) = &self.checkpointer {
            validate_atomic_backend_pairing(&execution_store, checkpointer)?;
        }
        let clock = self
            .clock
            .clone()
            .unwrap_or_else(|| Arc::new(SystemClock) as Arc<dyn Clock>);

        let mut subagent_manager: Option<Arc<SubAgentManager>> = None;
        if self.defaults {
            self.stack.push(PatchToolCallsMiddleware::new());
            let backend = self
                .backend
                .clone()
                .unwrap_or_else(|| Arc::new(StateBackend::new()) as Arc<dyn Backend>);
            self.stack.push(SummarizationMiddleware::new(
                Arc::clone(&self.model),
                Arc::clone(&backend),
                SummarizationConfig::default(),
            ));
            self.stack.push(TodoListMiddleware::new());
            let mut filesystem = FilesystemMiddleware::new(Arc::clone(&backend));
            if self.host_exec.is_some() && self.sandbox.is_some() {
                return Err(nano_types::GraphError::InvalidGraph(
                    "execute accepts either HostExecBackend or SandboxBackend, not both".into(),
                ));
            }
            if let Some(host_exec) = &self.host_exec {
                filesystem = filesystem.with_host_exec(Arc::clone(host_exec));
            }
            if let Some(sandbox) = &self.sandbox {
                filesystem = filesystem.with_sandbox(Arc::clone(sandbox));
            }
            self.stack.push(filesystem);
            if self.subagents.is_empty() {
                self.subagents
                    .push(crate::builtin::subagent::default_subagent_spec());
            }
            let manager = Arc::new(SubAgentManager::new(
                Arc::clone(&self.model),
                self.subagents.clone(),
                policy.clone(),
                Arc::clone(&execution_store),
                Arc::clone(&clock),
                self.principal.clone(),
                self.workspace_roots.clone(),
                self.audit_config.clone(),
                self.definition_id.clone(),
                self.definition_version.clone(),
            ));
            self.stack
                .push(SubAgentMiddleware::from_manager(Arc::clone(&manager)));
            subagent_manager = Some(manager);
        }

        let mut registry = self.tools.clone();
        for tool in self.stack.tools() {
            registry.insert(tool);
        }
        if let Some(allowlist) = &self.tool_allowlist {
            let mut filtered = ToolRegistry::new();
            for name in allowlist {
                if let Some(tool) = registry.get(name) {
                    filtered.insert(Arc::clone(tool));
                }
            }
            registry = filtered;
        }

        let mut descriptors = BTreeMap::new();
        let names: Vec<String> = registry.names().map(ToOwned::to_owned).collect();
        for name in names {
            if let Some(tool) = registry.get(&name) {
                descriptors.insert(name, tool.descriptor());
            }
        }
        let runtime_profile_hash = resolve_runtime_profile_hash(
            self.runtime_profile.as_ref(),
            self.environment.as_ref(),
            self.sandbox.is_some(),
        )?;
        let mut middleware_names = vec!["guardrail".to_owned(), "policy".to_owned()];
        middleware_names.extend(self.stack.names());
        middleware_names.dedup();
        let model_identity = self
            .model_identity
            .clone()
            .unwrap_or_else(|| AgentDefinitionModel::from_chat_model(self.model.as_ref()));
        let definition = AgentDefinition::compile_with_manifest(
            crate::definition::AgentDefinitionInput {
                definition_id: self.definition_id.clone(),
                definition_version: self.definition_version.clone(),
                instructions: self.system_prompt.clone().unwrap_or_default(),
                model: model_identity,
                tools: descriptors.values().cloned().collect(),
                policy_hash: policy_hash(&policy)?,
                middleware: middleware_names,
                runtime_profile_hash: runtime_profile_hash.clone(),
            },
            self.manifest_hash.clone(),
        )?;
        let definition_hash = definition.definition_hash.clone();
        let audit_identity = AuditIdentity {
            actor: self.principal.clone(),
            definition_id: definition.definition_id.clone(),
            definition_hash: definition_hash.clone(),
            policy_version: policy.version(),
        };
        if let Some(manager) = &subagent_manager {
            manager.set_audit_identity(audit_identity.clone());
        }
        let mut middleware = PolicyMiddleware::new(policy)
            .with_descriptors(descriptors.clone())
            .with_execution_store(Arc::clone(&execution_store))
            .with_clock(Arc::clone(&clock))
            .with_audit_identity(audit_identity.clone())
            .with_audit_config(self.audit_config.clone());
        middleware = middleware.with_context(PolicyContext {
            principal: self.principal.clone(),
            definition: crate::builtin::PolicyDefinition {
                definition_id: definition.definition_id.clone(),
                definition_version: definition.definition_version.clone(),
                definition_hash: definition_hash.clone(),
            },
            session_id: String::new(),
            workspace_roots: self.workspace_roots.clone(),
            attendance: self.attendance,
            bypass: self.policy_bypass,
            content_sources: Vec::new(),
            untrusted_content: Vec::new(),
            trusted_content: Vec::new(),
        });
        self.stack.push_front(middleware);
        self.stack.push_front(GuardrailMiddleware::new());

        let runtime = Arc::new(AgentRuntime {
            model: Arc::clone(&self.model),
            tools: registry,
            stack: self.stack.clone(),
            system_prompt: self.system_prompt.clone(),
            execution_store: Arc::clone(&execution_store),
            clock: Arc::clone(&clock),
            definition_hash: definition_hash.clone(),
            audit_identity,
            audit_config: self.audit_config.clone(),
            subagent_manager: subagent_manager.clone(),
            trace_parent_event_id: self.trace_parent_event_id.clone(),
        });

        let mut options = CompileOptions::new();
        if let Some(checkpointer) = self.checkpointer.clone() {
            options = options.with_checkpointer(checkpointer);
        }
        if let Some(store) = self.store.clone() {
            options = options.with_store(store);
        }

        let graph = StateGraph::<HarnessState>::new()
            .add_async_node("model", {
                let runtime = Arc::clone(&runtime);
                move |ctx, state| {
                    let runtime = Arc::clone(&runtime);
                    let ctx = ctx.clone();
                    async move { runtime.call_model(&ctx, state).await }
                }
            })
            .add_async_node("tools", {
                let runtime = Arc::clone(&runtime);
                move |ctx, state| {
                    let runtime = Arc::clone(&runtime);
                    let ctx = ctx.clone();
                    async move { runtime.call_tools(&ctx, state).await }
                }
            })
            .add_edge(START, "model")
            .add_edge("tools", "model")
            .add_conditional_edges("model", |state: &HarnessState| {
                if last_tool_calls(state).is_empty() {
                    Next::node(END)
                } else {
                    Next::node("tools")
                }
            });

        let compiled = graph.compile(options)?;
        Ok(DeepAgent {
            graph: compiled,
            checkpointer: self.checkpointer,
            store: self.store,
            execution_store: runtime.execution_store.clone(),
            clock: runtime.clock.clone(),
            definition_id: definition.definition_id.clone(),
            definition_hash,
            definition,
            runtime_profile_hash,
            active_runs: Arc::new(ActiveRuns::new()),
            environment: self.environment,
            principal: self.principal,
            max_steps: self.max_steps,
            stack: self.stack.clone(),
            subagent_manager,
        })
    }
}

/// Compiled deep agent.
#[derive(Clone)]
pub struct DeepAgent {
    graph: CompiledGraph<HarnessState>,
    checkpointer: Option<Arc<dyn CheckpointSaver>>,
    store: Option<Arc<dyn Store>>,
    execution_store: Arc<dyn ExecutionStore>,
    clock: Arc<dyn Clock>,
    definition_id: String,
    definition_hash: String,
    definition: AgentDefinition,
    runtime_profile_hash: Option<String>,
    active_runs: Arc<ActiveRuns>,
    environment: Option<Environment>,
    principal: crate::builtin::Principal,
    max_steps: usize,
    stack: MiddlewareStack,
    subagent_manager: Option<Arc<SubAgentManager>>,
}

impl DeepAgent {
    /// Returns the compiled graph.
    pub fn graph(&self) -> &CompiledGraph<HarnessState> {
        &self.graph
    }

    pub(crate) fn active_runs(&self) -> &Arc<ActiveRuns> {
        &self.active_runs
    }

    /// Returns the attached checkpointer.
    pub fn checkpointer(&self) -> Option<&Arc<dyn CheckpointSaver>> {
        self.checkpointer.as_ref()
    }

    /// Returns the attached store.
    pub fn store(&self) -> Option<&Arc<dyn Store>> {
        self.store.as_ref()
    }

    /// Returns the configured step limit.
    pub const fn max_steps(&self) -> usize {
        self.max_steps
    }

    /// Returns the execution store used for grants, approvals, and journal.
    pub fn execution_store(&self) -> &Arc<dyn ExecutionStore> {
        &self.execution_store
    }

    /// Returns the clock used for journal timestamps.
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// Returns the definition id recorded on sessions.
    pub fn definition_id(&self) -> &str {
        &self.definition_id
    }

    /// Returns the definition hash recorded on sessions.
    pub fn definition_hash(&self) -> &str {
        &self.definition_hash
    }

    /// Returns the compiled [`AgentDefinition`].
    pub fn definition(&self) -> &AgentDefinition {
        &self.definition
    }

    /// Returns the definition version recorded on sessions.
    pub fn definition_version(&self) -> &str {
        &self.definition.definition_version
    }

    /// Returns the runtime profile hash included in [`Self::definition_hash`].
    pub fn runtime_profile_hash(&self) -> Option<&str> {
        self.runtime_profile_hash.as_deref()
    }

    /// Returns the provisioned environment, if one was attached.
    pub fn environment(&self) -> Option<&Environment> {
        self.environment.as_ref()
    }

    /// Returns the caller principal.
    pub fn principal(&self) -> &crate::builtin::Principal {
        &self.principal
    }

    /// Returns the compiled middleware stack, including policy and guardrails.
    pub fn stack(&self) -> &MiddlewareStack {
        &self.stack
    }

    /// Returns the persistent sub-agent manager when defaults enable `task`.
    pub fn subagent_manager(&self) -> Option<&Arc<SubAgentManager>> {
        self.subagent_manager.as_ref()
    }

    /// Runs repeatable input guardrails.
    pub async fn guard_input(
        &self,
        session_id: &str,
        state: &HarnessState,
        text: impl Into<String>,
        source: ContentSource,
    ) -> Result<()> {
        let ctx = BoundaryContext {
            session_id: Some(session_id),
            state,
        };
        let mut input = InputEvent {
            text: text.into(),
            source,
        };
        self.stack.before_input(&ctx, &mut input).await
    }

    /// Runs repeatable output guardrails.
    pub async fn guard_output(
        &self,
        session_id: &str,
        state: &HarnessState,
        text: impl Into<String>,
        source: ContentSource,
    ) -> Result<()> {
        let ctx = BoundaryContext {
            session_id: Some(session_id),
            state,
        };
        let mut output = OutputEvent {
            text: text.into(),
            source,
        };
        self.stack.before_output(&ctx, &mut output).await
    }

    /// Runs repeatable stream-event guardrails.
    pub async fn guard_event(
        &self,
        session_id: &str,
        state: &HarnessState,
        event: &nano_types::StreamEnvelope,
    ) -> Result<()> {
        let ctx = BoundaryContext {
            session_id: Some(session_id),
            state,
        };
        self.stack.on_event(&ctx, event).await
    }
}

/// Stable error-code prefix for an unsupported checkpointer/execution-store
/// pairing detected by [`DeepAgentBuilder::compile`].
pub const ATOMIC_BACKEND_PAIRING_ERROR: &str = "ATOMIC_BACKEND_PAIRING";

fn atomic_backend_pairing_error(detail: impl Into<String>) -> nano_types::GraphError {
    nano_types::GraphError::InvalidGraph(format!(
        "{ATOMIC_BACKEND_PAIRING_ERROR}: {}",
        detail.into()
    ))
}

fn validate_atomic_backend_pairing(
    store: &Arc<dyn ExecutionStore>,
    saver: &Arc<dyn CheckpointSaver>,
) -> Result<()> {
    let Some(store_id) = store.backend_identity() else {
        return Err(atomic_backend_pairing_error(
            "execution store does not report a backend identity",
        ));
    };
    let Some(saver_store_id) = saver.atomic_store_identity() else {
        return Err(atomic_backend_pairing_error(
            "checkpointer does not commit through the execution store; use DeepAgentBuilder::atomic_backend",
        ));
    };
    if saver_store_id != store_id {
        return Err(atomic_backend_pairing_error(format!(
            "checkpointer commits through `{saver_store_id}` but execution_store is `{store_id}`"
        )));
    }
    let Some(reader_id) = saver.backend_identity() else {
        return Err(atomic_backend_pairing_error(
            "checkpoint reader does not report a backend identity",
        ));
    };
    if reader_id != store_id {
        return Err(atomic_backend_pairing_error(format!(
            "checkpoint reader is `{reader_id}` but execution_store is `{store_id}`"
        )));
    }
    Ok(())
}

/// Creates a [`DeepAgentBuilder`].
pub fn create_deep_agent(model: Arc<dyn ChatModel>) -> DeepAgentBuilder {
    DeepAgentBuilder::new(model)
}

struct AgentRuntime {
    model: Arc<dyn ChatModel>,
    tools: ToolRegistry,
    stack: MiddlewareStack,
    system_prompt: Option<String>,
    execution_store: Arc<dyn ExecutionStore>,
    clock: Arc<dyn Clock>,
    definition_hash: String,
    audit_identity: AuditIdentity,
    audit_config: AuditConfig,
    subagent_manager: Option<Arc<SubAgentManager>>,
    trace_parent_event_id: Option<String>,
}

impl AgentRuntime {
    async fn record_trace(&self, event: TraceEvent) {
        if let Err(error) = self.execution_store.append_trace(event.clone()).await {
            let mut audit = AuditEvent::new(
                AuditEventKind::TraceDegraded,
                &self.audit_identity,
                event.session_id.clone(),
                self.clock.now_ms(),
                "degraded",
                "trace",
            );
            audit.submission_id = event.submission_id.clone();
            audit.attempt_id = event.attempt_id.clone();
            audit.execution_id = event.execution_id.clone();
            audit.error_code = Some("TRACE_DEGRADED".into());
            audit.result_summary = Some(json!({
                "kind": event.kind.as_str(),
                "name": event.name,
                "error": error.to_string(),
            }));
            let _ = self.execution_store.append_audit(audit).await;
            eprintln!(
                "trace_degraded kind={} name={} error={error}",
                event.kind.as_str(),
                event.name
            );
        }
    }

    async fn call_model(&self, ctx: &NodeContext, state: HarnessState) -> NodeResult<NodeOutput> {
        let harness_ctx = HarnessContext {
            node_ctx: ctx,
            state: &state,
            thread_id: ctx.config().thread_id.as_deref(),
        };
        let mut req = ModelCallRequest {
            messages: state.chat_messages(),
            tools: self.tools.tool_definitions(),
            system_prompts: Vec::new(),
        };
        self.stack
            .before_model(&harness_ctx, &mut req)
            .await
            .map_err(|error| NodeError::failed(error.to_string()))?;
        let memory_corpus: Vec<String> = req
            .system_prompts
            .iter()
            .filter(|prompt| prompt.starts_with("Memory from "))
            .cloned()
            .collect();
        let prompt = build_harness_prompt(self.system_prompt.as_deref(), &harness_ctx, &self.stack);
        let mut model_messages = vec![Message::system(prompt)];
        model_messages.extend(req.system_prompts.iter().cloned().map(Message::system));
        model_messages.extend(req.messages.clone());

        let model_ctx = ModelContext {
            node: ctx.node(),
            tools: &req.tools,
            writer: ctx.writer(),
        };
        let attempt_id = format!(
            "attempt-{}",
            sha256_hex(
                format!(
                    "{}:{}:{}",
                    ctx.config().thread_id.as_deref().unwrap_or("thread"),
                    ctx.task_id(),
                    ctx.step()
                )
                .as_bytes()
            )
        );
        let session_id = ctx.config().thread_id.clone().unwrap_or_default();
        let model_started_at_ms = self.clock.now_ms();
        let mut output = match self
            .model
            .invoke_response(&model_messages, &model_ctx)
            .await
        {
            Ok(output) => output,
            Err(error) => {
                let cancelled = ctx.is_cancelled()
                    || error.error_code() == nano_types::ErrorCode::NodeCancelled;
                let finished_at_ms = self.clock.now_ms();
                let mut event = TraceEvent::started(
                    TraceEventKind::Model,
                    self.model.definition_model_name(),
                    session_id.clone(),
                    finished_at_ms,
                );
                event.status = if cancelled {
                    TraceStatus::Cancelled
                } else {
                    TraceStatus::Failed
                };
                if !state.submission_id.is_empty() {
                    event.submission_id = Some(state.submission_id.clone());
                }
                event.attempt_id = Some(attempt_id.clone());
                event.parent_event_id = self.trace_parent_event_id.clone();
                event.duration_ms = Some(finished_at_ms.saturating_sub(model_started_at_ms));
                event.attributes = json!({
                    "provider": self.model.definition_provider(),
                    "model": self.model.definition_model_name(),
                    "error_code": if cancelled {
                        "NODE_CANCELLED"
                    } else {
                        error.error_code().as_str()
                    },
                    "usage_state": "unknown",
                });
                self.record_trace(event).await;
                return if cancelled {
                    Err(NodeError::Cancelled)
                } else {
                    Err(NodeError::failed(error.to_string()))
                };
            }
        };
        let model_finished_at_ms = self.clock.now_ms();
        let trace_model = output
            .model
            .clone()
            .unwrap_or_else(|| self.model.definition_model_name().to_owned());
        let trace_provider = output
            .provider_diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.provider.clone())
            .filter(|provider| !provider.is_empty())
            .unwrap_or_else(|| self.model.definition_provider().to_owned());
        let usage = TraceUsage::from_model_usage(output.usage.as_ref());
        let mut model_event = TraceEvent::started(
            TraceEventKind::Model,
            trace_model.clone(),
            session_id.clone(),
            model_finished_at_ms,
        );
        model_event.status = TraceStatus::Succeeded;
        if !state.submission_id.is_empty() {
            model_event.submission_id = Some(state.submission_id.clone());
        }
        model_event.attempt_id = Some(attempt_id.clone());
        model_event.parent_event_id = self.trace_parent_event_id.clone();
        model_event.duration_ms = Some(model_finished_at_ms.saturating_sub(model_started_at_ms));
        model_event.usage = usage;
        model_event.retry_count = output
            .provider_diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.attempt.saturating_sub(1))
            .unwrap_or(0);
        model_event.diagnostics = output.provider_diagnostics.clone();
        model_event.attributes = json!({
            "provider": trace_provider,
            "model": trace_model,
            "finish_reason": output.finish_reason.clone(),
            "request_id": output.id.clone(),
            "usage_state": if usage.is_unknown() { "unknown" } else { "known" },
            "message_count": model_messages.len(),
            "tool_count": req.tools.len(),
        });
        self.record_trace(model_event).await;

        let mut updates = StateUpdates::default();
        self.stack
            .after_model(&harness_ctx, &mut output, &mut updates)
            .await
            .map_err(|error| NodeError::failed(error.to_string()))?;

        let mut node_output = NodeOutput::new();
        if req.messages != state.chat_messages() {
            let rewritten = req
                .messages
                .iter()
                .enumerate()
                .map(|(index, message)| {
                    MessageRecord::new(format!("rewrite-{index}"), message.clone()).with_source(
                        if message
                            .text()
                            .is_some_and(|text| text.starts_with("Summary:"))
                        {
                            "summary"
                        } else {
                            "patch"
                        },
                    )
                })
                .collect::<Vec<_>>();
            node_output =
                node_output.with_update("messages", json!(MessageDelta::ReplaceAll(rewritten)));
            if req
                .messages
                .first()
                .and_then(Message::text)
                .is_some_and(|text| text.starts_with("Summary:"))
            {
                node_output = node_output.with_update(
                    "compactions",
                    json!(crate::state::CompactionRecord {
                        archive_path: format!(
                            "/conversation_history/{}/{:04}.md",
                            ctx.config().thread_id.as_deref().unwrap_or("thread"),
                            state.compactions.len() + 1
                        ),
                        compacted_count: state.messages.len().saturating_sub(req.messages.len()),
                        summary_id: "summary".into(),
                        created_at_ms: crate::backend::now_ms_public(),
                    }),
                );
            }
        }
        let record = MessageRecord::new(
            format!("msg-{}", state.messages.len() + 1),
            output.message.clone(),
        )
        .with_source(ContentSource::System);
        node_output = node_output.with_update("messages", json!(MessageDelta::Append(record)));
        if !memory_corpus.is_empty() {
            node_output =
                node_output.with_update("extra", json!({ MEMORY_CORPUS_KEY: memory_corpus }));
        }
        if let Some(text) = output.message.text() {
            let boundary = BoundaryContext {
                session_id: ctx.config().thread_id.as_deref(),
                state: &state,
            };
            let mut released = OutputEvent {
                text: text.to_owned(),
                source: ContentSource::System,
            };
            self.stack
                .before_output(&boundary, &mut released)
                .await
                .map_err(|error| NodeError::failed(error.to_string()))?;
        }
        let mut usage = UsageTotals {
            model_calls: 1,
            ..UsageTotals::default()
        };
        if let Some(model_usage) = &output.usage {
            usage.usage_reported = true;
            usage.prompt_tokens = model_usage.prompt_tokens;
            usage.completion_tokens = model_usage.completion_tokens;
            usage.total_tokens = model_usage.total_tokens;
        }
        node_output = node_output.with_update("usage", json!(usage));
        node_output = node_output.with_update("attempt_id", json!(attempt_id));
        if state.definition_hash.is_empty() {
            node_output =
                node_output.with_update("definition_hash", json!(self.definition_hash.clone()));
        }
        for delta in updates.message_deltas {
            node_output = node_output.with_update("messages", json!(delta));
        }
        for (channel, value) in updates.channel_updates {
            node_output = node_output.with_update(channel, value);
        }
        Ok(node_output)
    }

    async fn commit_started(
        &self,
        identity: &ExecutionIdentity,
        call: &ToolCall,
    ) -> nano_types::Result<()> {
        let execution_id = identity.execution_id();
        let mut record = self
            .execution_store
            .get_execution(&execution_id)
            .await?
            .ok_or_else(|| {
                audit_write_failed(format!("missing journal record `{execution_id}`"))
            })?;
        let now = self.clock.now_ms();
        let mut batch = ExecutionBatch::new();
        if record.state == ToolExecutionState::Proposed {
            let from = record.state;
            record.state = ToolExecutionState::Approved;
            record.updated_at_ms = now;
            batch.transition_executions.push(ExecutionTransition {
                execution_id: execution_id.clone(),
                from,
                record: record.clone(),
            });
        }
        if record.state != ToolExecutionState::Started {
            let from = record.state;
            record.state = ToolExecutionState::Started;
            record.updated_at_ms = now;
            record.started_at_ms = Some(now);
            batch.transition_executions.push(ExecutionTransition {
                execution_id: execution_id.clone(),
                from,
                record: record.clone(),
            });
        }
        let mut event = AuditEvent::new(
            AuditEventKind::ExecutionStarted,
            &self.audit_identity,
            identity.session_id.clone(),
            now,
            "allow",
            record
                .decision_origin
                .clone()
                .unwrap_or_else(|| "policy".into()),
        );
        event.submission_id = Some(identity.submission_id.clone());
        event.attempt_id = Some(identity.attempt_id.clone());
        event.execution_id = Some(execution_id);
        event.call_id = Some(identity.call_id.clone());
        event.tool_name = Some(call.name.clone());
        event.args_hash = Some(record.args_hash.clone());
        event.execution_state = Some(ToolExecutionState::Started);
        batch.audit_events.push(event);
        self.execution_store
            .commit_batch(batch)
            .await
            .map_err(audit_write_failed)
    }

    async fn commit_finished(
        &self,
        identity: &ExecutionIdentity,
        call: &ToolCall,
        output: &ToolOutput,
    ) -> nano_types::Result<()> {
        let execution_id = identity.execution_id();
        let mut record = self
            .execution_store
            .get_execution(&execution_id)
            .await?
            .ok_or_else(|| {
                nano_types::GraphError::UnknownOutcome(format!(
                    "missing journal record `{execution_id}`"
                ))
            })?;
        let from = record.state;
        let now = self.clock.now_ms();
        record.state = if output.is_error {
            ToolExecutionState::Failed
        } else {
            ToolExecutionState::Committed
        };
        record.result_summary = Some(summary_from_output(output));
        record.error_code = output
            .content
            .get("error_code")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        record.updated_at_ms = now;
        record.finished_at_ms = Some(now);
        let duration_ms = record
            .started_at_ms
            .map(|started| now.saturating_sub(started));
        let hmac_key = self.execution_store.hmac_key().await?;
        let mut event = AuditEvent::new(
            AuditEventKind::ExecutionFinished,
            &self.audit_identity,
            identity.session_id.clone(),
            now,
            if output.is_error {
                "failed"
            } else {
                "committed"
            },
            record
                .decision_origin
                .clone()
                .unwrap_or_else(|| "policy".into()),
        );
        event.submission_id = Some(identity.submission_id.clone());
        event.attempt_id = Some(identity.attempt_id.clone());
        event.execution_id = Some(execution_id.clone());
        event.call_id = Some(identity.call_id.clone());
        event.tool_name = Some(call.name.clone());
        event.args_hash = Some(record.args_hash.clone());
        event.execution_state = Some(record.state);
        event.result_summary = Some(crate::audit::audit_result_summary(
            &output.content,
            &hmac_key,
            self.audit_config.capture_content,
        ));
        event.duration_ms = duration_ms;
        event.error_code = record.error_code.clone();
        let mut batch = ExecutionBatch::new();
        batch.transition_executions.push(ExecutionTransition {
            execution_id,
            from,
            record,
        });
        batch.audit_events.push(event);
        self.execution_store.commit_batch(batch).await
    }

    async fn mark_post_exec_unknown(
        &self,
        identity: &ExecutionIdentity,
        call: &ToolCall,
    ) -> nano_types::Result<()> {
        mark_post_exec_unknown_inner(
            self.execution_store.as_ref(),
            self.clock.as_ref(),
            &self.audit_identity,
            identity,
            call,
        )
        .await
    }

    async fn cancel_tool_execution(
        &self,
        identity: &ExecutionIdentity,
        call: &ToolCall,
    ) -> NodeResult<()> {
        let execution_id = identity.execution_id();
        let Some(record) = self
            .execution_store
            .get_execution(&execution_id)
            .await
            .map_err(|error| NodeError::failed(error.to_string()))?
        else {
            return Ok(());
        };
        match record.state {
            ToolExecutionState::Started => {
                let _ = self.mark_post_exec_unknown(identity, call).await;
            }
            ToolExecutionState::Proposed | ToolExecutionState::Approved => {
                let output = cancelled_tool_output();
                mark_terminal(
                    self.execution_store.as_ref(),
                    self.clock.as_ref(),
                    &execution_id,
                    ToolExecutionState::Cancelled,
                    &output,
                    Some("cancel".into()),
                )
                .await
                .map_err(|error| NodeError::failed(error.to_string()))?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn call_tools(&self, ctx: &NodeContext, state: HarnessState) -> NodeResult<NodeOutput> {
        let calls = last_tool_calls(&state);
        if calls.is_empty() {
            return Ok(NodeOutput::new());
        }
        let mut messages = Vec::new();
        let mut node_output = NodeOutput::new();
        let usage = UsageTotals {
            tool_calls: calls.len() as u64,
            ..UsageTotals::default()
        };
        for (index, call) in calls.into_iter().enumerate() {
            if ctx.is_cancelled() {
                return Err(NodeError::Cancelled);
            }
            ctx.writer().send_tool(ToolStreamEvent::ToolStarted {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                input: Some(call.arguments.clone()),
            });
            let tool_ctx = ToolContext {
                tool_call_id: &call.id,
                node: ctx.node(),
                node_ctx: ctx,
                remaining_timeout: None,
                tool_call_index: index as u32,
            };
            let mut call_mut = call.clone();
            let identity = identity_for_call(ctx, &call, index as u32);
            let execution_id = identity.execution_id();
            let tool_started_at_ms = self.clock.now_ms();
            let session_id = ctx.config().thread_id.clone().unwrap_or_default();
            let mut pending_task_trace = if call.name == "task" {
                let subagent_type = call
                    .arguments
                    .get("subagent_type")
                    .and_then(Value::as_str)
                    .unwrap_or("general-purpose")
                    .to_owned();
                let tool_event = TraceEvent::started(
                    TraceEventKind::Tool,
                    call.name.clone(),
                    session_id.clone(),
                    tool_started_at_ms,
                );
                let mut subagent_event = TraceEvent::started(
                    TraceEventKind::Subagent,
                    subagent_type,
                    session_id.clone(),
                    tool_started_at_ms,
                );
                subagent_event.parent_event_id = Some(tool_event.event_id.clone());
                Some((tool_event, subagent_event))
            } else {
                None
            };
            let args_hash = args_hash_for(&call);
            let execution_location = self
                .tools
                .get(&call.name)
                .map(|tool| tool.descriptor().execution_location)
                .unwrap_or(nano_prebuilt::ExecutionLocation::ApplicationCallback);
            let decision = lookup_or_propose(
                self.execution_store.as_ref(),
                self.clock.as_ref(),
                &identity,
                &call,
                &args_hash,
                ctx.resumed(),
            )
            .await
            .map_err(|error| NodeError::failed(audit_write_failed(error).to_string()))?;
            let output = match decision {
                JournalDecision::Replay(output) => output,
                JournalDecision::Unknown { execution_id } => unknown_output(&execution_id),
                JournalDecision::Proceed {
                    state: journal_state,
                } => {
                    if ctx.is_cancelled() {
                        self.cancel_tool_execution(&identity, &call).await?;
                        return Err(NodeError::Cancelled);
                    }
                    match self.stack.before_tool(&tool_ctx, &mut call_mut).await {
                        Ok(ToolGate::ShortCircuit(output)) => {
                            let terminal = if output
                                .content
                                .get("error_code")
                                .and_then(|value| value.as_str())
                                == Some("APPROVAL_EXPIRED")
                            {
                                crate::journal::ToolExecutionState::Expired
                            } else {
                                crate::journal::ToolExecutionState::Denied
                            };
                            mark_terminal(
                                self.execution_store.as_ref(),
                                self.clock.as_ref(),
                                &execution_id,
                                terminal,
                                &output,
                                Some("policy".into()),
                            )
                            .await
                            .map_err(|error| NodeError::failed(error.to_string()))?;
                            output
                        }
                        Ok(ToolGate::Proceed) => {
                            if ctx.is_cancelled() {
                                self.cancel_tool_execution(&identity, &call).await?;
                                return Err(NodeError::Cancelled);
                            }
                            if journal_state == crate::journal::ToolExecutionState::Proposed {
                                mark_approved(
                                    self.execution_store.as_ref(),
                                    self.clock.as_ref(),
                                    &execution_id,
                                    Some("policy".into()),
                                )
                                .await
                                .map_err(|error| NodeError::failed(error.to_string()))?;
                            }
                            if ctx.is_cancelled() {
                                self.cancel_tool_execution(&identity, &call).await?;
                                return Err(NodeError::Cancelled);
                            }
                            self.commit_started(&identity, &call_mut)
                                .await
                                .map_err(|error| NodeError::failed(error.to_string()))?;
                            let mut guard = ToolCommitGuard::new(
                                Arc::clone(&self.execution_store),
                                Arc::clone(&self.clock),
                                self.audit_identity.clone(),
                                identity.clone(),
                                call_mut.clone(),
                            );
                            if ctx.is_cancelled() {
                                guard.mark_unknown().await;
                                return Err(NodeError::Cancelled);
                            }
                            if let Some((_, subagent_event)) = pending_task_trace.as_ref()
                                && let Some(manager) = &self.subagent_manager
                            {
                                manager.register_pending_task_event(
                                    &session_id,
                                    &call_mut.id,
                                    &subagent_event.event_id,
                                );
                            }
                            let tool_result: NodeResult<ToolOutput> = if let Some(tool) =
                                self.tools.get(&call_mut.name)
                            {
                                let call_result = tokio::select! {
                                    biased;
                                    () = ctx.cancel_token().cancelled() => Err(NodeError::Cancelled),
                                    result = tool.call_node(call_mut.arguments.clone(), &tool_ctx) => result,
                                };
                                match call_result {
                                    Ok(output) => {
                                        if ctx.is_cancelled() {
                                            guard.mark_unknown().await;
                                            Err(NodeError::Cancelled)
                                        } else if is_unknown_tool_output(&output) {
                                            guard.mark_unknown().await;
                                            guard.disarm();
                                            Ok(unknown_output(&identity.execution_id()))
                                        } else {
                                            match self
                                                .commit_finished(&identity, &call_mut, &output)
                                                .await
                                            {
                                                Ok(()) => {
                                                    guard.disarm();
                                                    Ok(output)
                                                }
                                                Err(_) => {
                                                    let _ = self
                                                        .mark_post_exec_unknown(
                                                            &identity, &call_mut,
                                                        )
                                                        .await;
                                                    guard.disarm();
                                                    Ok(unknown_output(&identity.execution_id()))
                                                }
                                            }
                                        }
                                    }
                                    Err(NodeError::Interrupted(interrupt)) => {
                                        guard.disarm();
                                        Err(NodeError::Interrupted(interrupt))
                                    }
                                    Err(NodeError::Cancelled) => {
                                        guard.mark_unknown().await;
                                        Err(NodeError::Cancelled)
                                    }
                                    Err(_) if ctx.is_cancelled() => {
                                        guard.mark_unknown().await;
                                        Err(NodeError::Cancelled)
                                    }
                                    Err(error) => {
                                        let output = ToolOutput::error(error.to_string());
                                        match self
                                            .commit_finished(&identity, &call_mut, &output)
                                            .await
                                        {
                                            Ok(()) => {
                                                guard.disarm();
                                                Ok(output)
                                            }
                                            Err(_) => {
                                                let _ = self
                                                    .mark_post_exec_unknown(&identity, &call_mut)
                                                    .await;
                                                guard.disarm();
                                                Ok(unknown_output(&identity.execution_id()))
                                            }
                                        }
                                    }
                                }
                            } else {
                                let output =
                                    ToolOutput::error(format!("unknown tool `{}`", call_mut.name));
                                match self.commit_finished(&identity, &call_mut, &output).await {
                                    Ok(()) => {
                                        guard.disarm();
                                        Ok(output)
                                    }
                                    Err(_) => {
                                        let _ =
                                            self.mark_post_exec_unknown(&identity, &call_mut).await;
                                        guard.disarm();
                                        Ok(unknown_output(&identity.execution_id()))
                                    }
                                }
                            };
                            if let Some(manager) = &self.subagent_manager {
                                manager.clear_pending_task_event(&session_id, &call_mut.id);
                            }
                            match tool_result {
                                Ok(_) if ctx.is_cancelled() => {
                                    return Err(NodeError::Cancelled);
                                }
                                Ok(output) => output,
                                Err(error) => return Err(error),
                            }
                        }
                        Err(NodeError::Interrupted(interrupt)) => {
                            return Err(NodeError::Interrupted(interrupt));
                        }
                        Err(NodeError::Cancelled) => {
                            self.cancel_tool_execution(&identity, &call).await?;
                            return Err(NodeError::Cancelled);
                        }
                        Err(error) => return Err(error),
                    }
                }
            };
            if ctx.is_cancelled() {
                return Err(NodeError::Cancelled);
            }
            let mut output = output;
            self.stack
                .after_tool(&tool_ctx, &call_mut, &mut output)
                .await
                .map_err(|error| NodeError::failed(error.to_string()))?;
            let tool_finished_at_ms = self.clock.now_ms();
            let error_code = output
                .content
                .get("error_code")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let tool_status = if error_code.as_deref() == Some("UNKNOWN_OUTCOME") {
                TraceStatus::Unknown
            } else if output.is_error {
                TraceStatus::Failed
            } else {
                TraceStatus::Succeeded
            };
            let (mut tool_event, pending_subagent_event) = match pending_task_trace.take() {
                Some((tool_event, subagent_event)) => (tool_event, Some(subagent_event)),
                None => (
                    TraceEvent::started(
                        TraceEventKind::Tool,
                        call_mut.name.clone(),
                        session_id.clone(),
                        tool_finished_at_ms,
                    ),
                    None,
                ),
            };
            tool_event.status = tool_status;
            if !state.submission_id.is_empty() {
                tool_event.submission_id = Some(state.submission_id.clone());
            }
            tool_event.attempt_id = Some(identity.attempt_id.clone());
            tool_event.execution_id = Some(execution_id.clone());
            tool_event.parent_event_id = self.trace_parent_event_id.clone();
            tool_event.duration_ms = Some(tool_finished_at_ms.saturating_sub(tool_started_at_ms));
            tool_event.attributes = json!({
                "execution_location": execution_location.as_str(),
                "args_hash": args_hash,
                "is_error": output.is_error,
                "error_code": error_code,
            });
            let tool_event_id = tool_event.event_id.clone();
            self.record_trace(tool_event).await;
            if call_mut.name == "task" {
                let subagent_type = call_mut
                    .arguments
                    .get("subagent_type")
                    .and_then(Value::as_str)
                    .unwrap_or("general-purpose")
                    .to_owned();
                let mut subagent_event = pending_subagent_event.unwrap_or_else(|| {
                    let mut event = TraceEvent::started(
                        TraceEventKind::Subagent,
                        subagent_type.clone(),
                        session_id.clone(),
                        tool_finished_at_ms,
                    );
                    event.parent_event_id = Some(tool_event_id.clone());
                    event
                });
                subagent_event.status = tool_status;
                if !state.submission_id.is_empty() {
                    subagent_event.submission_id = Some(state.submission_id.clone());
                }
                subagent_event.attempt_id = Some(identity.attempt_id.clone());
                subagent_event.execution_id = Some(execution_id.clone());
                subagent_event.parent_event_id = Some(tool_event_id.clone());
                subagent_event.duration_ms =
                    Some(tool_finished_at_ms.saturating_sub(tool_started_at_ms));
                subagent_event.attributes = json!({
                    "parent_session_id": session_id,
                    "parent_tool_event_id": tool_event_id,
                    "subagent_type": subagent_type,
                });
                self.record_trace(subagent_event).await;
            }
            if output.is_error {
                ctx.writer().send_tool(ToolStreamEvent::ToolError {
                    tool_call_id: call.id.clone(),
                    message: output.content.to_string(),
                });
            } else {
                ctx.writer().send_tool(ToolStreamEvent::ToolFinished {
                    tool_call_id: call.id.clone(),
                    output: output.content.clone(),
                });
            }
            for (channel, value) in output.state_updates {
                if channel != "messages" {
                    node_output = node_output.with_update(channel, value);
                }
            }
            messages.push(MessageDelta::Append(
                MessageRecord::new(
                    format!("tool-{}", call.id),
                    Message::tool(call.id.clone(), call_mut.name.clone(), output.content),
                )
                .with_source(if call_mut.name == "task" {
                    ContentSource::Subagent
                } else {
                    ContentSource::Tool
                }),
            ));
        }
        node_output = node_output.with_update("messages", json!(messages));
        node_output = node_output.with_update("usage", json!(usage));
        Ok(node_output)
    }
}

fn is_unknown_tool_output(output: &ToolOutput) -> bool {
    output.content.get("error_code").and_then(Value::as_str)
        == Some(nano_types::ErrorCode::UnknownOutcome.as_str())
}

fn cancelled_tool_output() -> ToolOutput {
    ToolOutput {
        content: json!({
            "error": "node cancelled",
            "error_code": nano_types::ErrorCode::NodeCancelled.as_str(),
        }),
        artifacts: Vec::new(),
        state_updates: BTreeMap::new(),
        is_error: true,
    }
}

async fn mark_post_exec_unknown_inner(
    execution_store: &dyn ExecutionStore,
    clock: &dyn Clock,
    audit_identity: &AuditIdentity,
    identity: &ExecutionIdentity,
    call: &ToolCall,
) -> nano_types::Result<()> {
    let execution_id = identity.execution_id();
    let _ = mark_unknown(execution_store, clock, &execution_id).await;
    let mut event = AuditEvent::new(
        AuditEventKind::AuditDegraded,
        audit_identity,
        identity.session_id.clone(),
        clock.now_ms(),
        "unknown",
        "audit",
    );
    event.execution_id = Some(execution_id.clone());
    event.call_id = Some(identity.call_id.clone());
    event.tool_name = Some(call.name.clone());
    event.execution_state = Some(ToolExecutionState::Unknown);
    event.error_code = Some("UNKNOWN_OUTCOME".into());
    let _ = execution_store.append_audit(event.clone()).await;
    event.kind = AuditEventKind::ExecutionUnknown;
    event.event_id = format!("{}-unknown", event.event_id);
    let _ = execution_store.append_audit(event).await;
    Ok(())
}

/// Guards a started tool's journal record against cancellation/stale commits.
struct ToolCommitGuard {
    execution_store: Arc<dyn ExecutionStore>,
    clock: Arc<dyn Clock>,
    audit_identity: AuditIdentity,
    identity: ExecutionIdentity,
    call: ToolCall,
    active: bool,
}

impl ToolCommitGuard {
    fn new(
        execution_store: Arc<dyn ExecutionStore>,
        clock: Arc<dyn Clock>,
        audit_identity: AuditIdentity,
        identity: ExecutionIdentity,
        call: ToolCall,
    ) -> Self {
        Self {
            execution_store,
            clock,
            audit_identity,
            identity,
            call,
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }

    async fn mark_unknown(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let _ = mark_post_exec_unknown_inner(
            self.execution_store.as_ref(),
            self.clock.as_ref(),
            &self.audit_identity,
            &self.identity,
            &self.call,
        )
        .await;
    }
}

impl Drop for ToolCommitGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let execution_store = Arc::clone(&self.execution_store);
        let clock = Arc::clone(&self.clock);
        let audit_identity = self.audit_identity.clone();
        let identity = self.identity.clone();
        let call = self.call.clone();
        runtime.spawn(async move {
            let _ = mark_post_exec_unknown_inner(
                execution_store.as_ref(),
                clock.as_ref(),
                &audit_identity,
                &identity,
                &call,
            )
            .await;
        });
    }
}

fn resolve_runtime_profile_hash(
    profile: Option<&RuntimeProfile>,
    environment: Option<&Environment>,
    sandbox_requested: bool,
) -> Result<Option<String>> {
    if let Some(environment) = environment {
        if !environment.is_ready() {
            return Err(nano_types::GraphError::InvalidGraph(format!(
                "environment `{}` is {}; compile requires a provisioned ready environment",
                environment.environment_id(),
                environment.state().as_str()
            )));
        }
        if let Some(profile) = profile {
            let expected = profile.runtime_profile_hash()?;
            if expected != environment.profile_hash() {
                return Err(nano_types::GraphError::InvalidGraph(
                    "runtime profile hash does not match the provisioned environment".into(),
                ));
            }
        }
        if sandbox_requested {
            environment.require_isolated_ready()?;
        }
        return Ok(Some(environment.profile_hash().to_owned()));
    }
    if sandbox_requested {
        return Err(nano_types::GraphError::InvalidGraph(
            "sandbox execution requires a provisioned isolated environment; a runtime profile is not an environment".into(),
        ));
    }
    match profile {
        Some(profile) => Ok(Some(profile.runtime_profile_hash()?)),
        None => Ok(None),
    }
}

fn last_tool_calls(state: &HarnessState) -> Vec<ToolCall> {
    state
        .messages
        .last()
        .map(|record| record.message.tool_calls().to_vec())
        .unwrap_or_default()
}
