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
use serde_json::json;

use crate::backend::{Backend, SandboxBackend, StateBackend};
use crate::builtin::{
    Attendance, FilesystemMiddleware, PatchToolCallsMiddleware, PolicyContext, PolicyEngine,
    PolicyMiddleware, Principal, SubAgentMiddleware, SubAgentSpec, SummarizationConfig,
    SummarizationMiddleware, TodoListMiddleware,
};
use crate::clock::{Clock, SystemClock};
use crate::execution_store::{ExecutionStore, MemoryExecutionStore};
use crate::middleware::{
    HarnessContext, Middleware, MiddlewareStack, ModelCallRequest, StateUpdates, ToolGate,
};
use crate::prompt::build_harness_prompt;
use crate::state::{HarnessState, MessageDelta, MessageRecord, UsageTotals};

/// Builder for [`DeepAgent`].
pub struct DeepAgentBuilder {
    model: Arc<dyn ChatModel>,
    system_prompt: Option<String>,
    tools: ToolRegistry,
    backend: Option<Arc<dyn Backend>>,
    sandbox: Option<Arc<dyn SandboxBackend>>,
    subagents: Vec<SubAgentSpec>,
    stack: MiddlewareStack,
    policy: Option<PolicyEngine>,
    attendance: Attendance,
    policy_bypass: bool,
    principal: Principal,
    workspace_roots: Vec<String>,
    checkpointer: Option<Arc<dyn CheckpointSaver>>,
    store: Option<Arc<dyn Store>>,
    execution_store: Option<Arc<dyn ExecutionStore>>,
    clock: Option<Arc<dyn Clock>>,
    max_steps: usize,
    defaults: bool,
}

impl DeepAgentBuilder {
    /// Creates a builder for `model`.
    pub fn new(model: Arc<dyn ChatModel>) -> Self {
        Self {
            model,
            system_prompt: None,
            tools: ToolRegistry::new(),
            backend: None,
            sandbox: None,
            subagents: Vec::new(),
            stack: MiddlewareStack::new(),
            policy: None,
            attendance: Attendance::Attended,
            policy_bypass: false,
            principal: Principal::default(),
            workspace_roots: Vec::new(),
            checkpointer: None,
            store: None,
            execution_store: None,
            clock: None,
            max_steps: 32,
            defaults: false,
        }
    }

    /// Sets the caller system prompt.
    pub fn system_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.system_prompt = Some(prompt.into());
        self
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

    /// Sets the optional sandbox backend.
    pub fn sandbox(mut self, sandbox: Arc<dyn SandboxBackend>) -> Self {
        self.sandbox = Some(sandbox);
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
    pub fn checkpointer(mut self, saver: Arc<dyn CheckpointSaver>) -> Self {
        self.checkpointer = Some(saver);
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
            if let Some(sandbox) = &self.sandbox {
                filesystem = filesystem.with_sandbox(Arc::clone(sandbox));
            }
            self.stack.push(filesystem);
            if self.subagents.is_empty() {
                self.subagents
                    .push(crate::builtin::subagent::default_subagent_spec());
            }
            self.stack.push(SubAgentMiddleware::new(
                Arc::clone(&self.model),
                self.subagents.clone(),
            ));
        }

        let mut registry = self.tools.clone();
        for tool in self.stack.tools() {
            registry.insert(tool);
        }

        let mut descriptors = BTreeMap::new();
        let names: Vec<String> = registry.names().map(ToOwned::to_owned).collect();
        for name in names {
            if let Some(tool) = registry.get(&name) {
                descriptors.insert(name, tool.descriptor());
            }
        }
        let mut policy = self.policy.clone().unwrap_or_default();
        policy = policy.with_attendance(self.attendance);
        if self.policy_bypass {
            policy = policy.with_bypass(true);
        }
        let execution_store = self
            .execution_store
            .clone()
            .unwrap_or_else(|| Arc::new(MemoryExecutionStore::new()) as Arc<dyn ExecutionStore>);
        let clock = self
            .clock
            .clone()
            .unwrap_or_else(|| Arc::new(SystemClock) as Arc<dyn Clock>);
        let mut middleware = PolicyMiddleware::new(policy)
            .with_descriptors(descriptors)
            .with_execution_store(execution_store)
            .with_clock(clock);
        middleware = middleware.with_context(PolicyContext {
            principal: self.principal.clone(),
            workspace_roots: self.workspace_roots.clone(),
            attendance: self.attendance,
            bypass: self.policy_bypass,
            ..PolicyContext::default()
        });
        if let Some(store) = &self.store {
            middleware = middleware.with_audit_store(Arc::clone(store));
        }
        self.stack.push_front(middleware);

        let runtime = Arc::new(AgentRuntime {
            model: Arc::clone(&self.model),
            tools: registry,
            stack: self.stack.clone(),
            system_prompt: self.system_prompt.clone(),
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
            max_steps: self.max_steps,
        })
    }
}

/// Compiled deep agent.
#[derive(Clone)]
pub struct DeepAgent {
    graph: CompiledGraph<HarnessState>,
    checkpointer: Option<Arc<dyn CheckpointSaver>>,
    store: Option<Arc<dyn Store>>,
    max_steps: usize,
}

impl DeepAgent {
    /// Returns the compiled graph.
    pub fn graph(&self) -> &CompiledGraph<HarnessState> {
        &self.graph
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
}

impl AgentRuntime {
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
        let prompt = build_harness_prompt(self.system_prompt.as_deref(), &harness_ctx, &self.stack);
        let mut model_messages = vec![Message::system(prompt)];
        model_messages.extend(req.system_prompts.iter().cloned().map(Message::system));
        model_messages.extend(req.messages.clone());

        let model_ctx = ModelContext {
            node: ctx.node(),
            tools: &req.tools,
            writer: ctx.writer(),
        };
        let mut output = self
            .model
            .invoke_response(&model_messages, &model_ctx)
            .await
            .map_err(|error| NodeError::failed(error.to_string()))?;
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
        .with_source("model");
        node_output = node_output.with_update("messages", json!(MessageDelta::Append(record)));
        let mut usage = UsageTotals {
            model_calls: 1,
            ..UsageTotals::default()
        };
        if let Some(model_usage) = output.usage {
            usage.prompt_tokens = model_usage.prompt_tokens;
            usage.completion_tokens = model_usage.completion_tokens;
            usage.total_tokens = model_usage.total_tokens;
        }
        node_output = node_output.with_update("usage", json!(usage));
        for delta in updates.message_deltas {
            node_output = node_output.with_update("messages", json!(delta));
        }
        for (channel, value) in updates.channel_updates {
            node_output = node_output.with_update(channel, value);
        }
        Ok(node_output)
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
        for call in calls {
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
            };
            let mut call_mut = call.clone();
            let output = match self.stack.before_tool(&tool_ctx, &mut call_mut).await? {
                ToolGate::ShortCircuit(output) => output,
                ToolGate::Proceed => {
                    let Some(tool) = self.tools.get(&call_mut.name) else {
                        let output = ToolOutput::error(format!("unknown tool `{}`", call_mut.name));
                        ctx.writer().send_tool(ToolStreamEvent::ToolError {
                            tool_call_id: call.id.clone(),
                            message: format!("unknown tool `{}`", call_mut.name),
                        });
                        messages.push(MessageDelta::Append(
                            MessageRecord::new(
                                format!("tool-{}", call.id),
                                Message::tool(call.id.clone(), call.name.clone(), output.content),
                            )
                            .with_source("tool"),
                        ));
                        continue;
                    };
                    match tool.call_node(call_mut.arguments.clone(), &tool_ctx).await {
                        Ok(output) => output,
                        Err(NodeError::Interrupted(interrupt)) => {
                            return Err(NodeError::Interrupted(interrupt));
                        }
                        Err(error) => ToolOutput::error(error.to_string()),
                    }
                }
            };
            let mut output = output;
            self.stack
                .after_tool(&tool_ctx, &call_mut, &mut output)
                .await
                .map_err(|error| NodeError::failed(error.to_string()))?;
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
                .with_source("tool"),
            ));
        }
        node_output = node_output.with_update("messages", json!(messages));
        node_output = node_output.with_update("usage", json!(usage));
        Ok(node_output)
    }
}

fn last_tool_calls(state: &HarnessState) -> Vec<ToolCall> {
    state
        .messages
        .last()
        .map(|record| record.message.tool_calls().to_vec())
        .unwrap_or_default()
}
