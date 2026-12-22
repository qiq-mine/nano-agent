//! R05d: child graph/model/tool cancellation, state/inbox/budget consistency.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use nano_prebuilt::{
    ChatModel, Effect, FnModel, Message, ModelContext, ModelOutput, ModelUsage, Tool, ToolCall,
    ToolContext, ToolDescriptor, ToolOutput, ToolRegistry,
};
use nano_runtime::{
    AuditEventKind, DeepAgent, ExecutionStore, MemoryExecutionStore, PolicyEngine, PolicyRule,
    PolicyRuleDecision, Principal, SessionManager, SubAgentBudgets, SubAgentCreationGrant,
    SubAgentInboxStatus, SubAgentManager, SubAgentSessionStatus, SubAgentSpec, ToolExecutionState,
    TurnIdentity, create_deep_agent,
};
use nano_stream::CancellationToken;
use nano_types::{ErrorCode, GraphError, Result};
use serde_json::{Value, json};
use tokio::sync::Notify;

async fn wait_until_async<F, Fut>(mut condition: F, message: &str)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while !condition().await {
        assert!(tokio::time::Instant::now() < deadline, "{message}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn compile_agent(
    model: Arc<dyn ChatModel>,
    store: Arc<MemoryExecutionStore>,
    specs: Vec<SubAgentSpec>,
) -> DeepAgent {
    let mut builder = create_deep_agent(model)
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .policy(allow_tools(&["task", "nested_task"]));
    builder = builder.with_defaults();
    for spec in specs {
        builder = builder.subagent(spec);
    }
    builder.compile().expect("compile agent")
}

fn allow_tools(names: &[&str]) -> PolicyEngine {
    let mut policy = PolicyEngine::new();
    for name in names {
        policy = policy.with_rule(PolicyRule {
            tool: (*name).into(),
            effect: None,
            path_prefix: None,
            host: None,
            argv_prefix: None,
            command_prefix: None,
            decision: PolicyRuleDecision::Allow,
        });
    }
    policy
}

fn worker_spec(
    name: &str,
    model: Arc<dyn ChatModel>,
    tools: ToolRegistry,
    budgets: SubAgentBudgets,
) -> SubAgentSpec {
    SubAgentSpec {
        name: name.into(),
        description: "worker".into(),
        system_prompt: "work".into(),
        tools,
        model: Some(model),
        max_steps: Some(8),
        budgets,
    }
}

fn grant(parent_session_id: &str, subagent_type: &str) -> SubAgentCreationGrant {
    SubAgentCreationGrant::new(
        parent_session_id,
        vec![subagent_type.into()],
        4,
        2,
        SubAgentBudgets::default(),
        Principal::default(),
        u64::MAX,
    )
}

struct WaitCancelTool {
    started: Arc<Notify>,
    started_calls: Arc<AtomicUsize>,
    completed_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for WaitCancelTool {
    fn name(&self) -> &str {
        "wait_cancel_tool"
    }

    fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor::with_effects("wait_cancel_tool", "slow", vec![Effect::Read])
    }

    async fn call(&self, _arguments: Value) -> Result<Value> {
        Err(GraphError::Internal(
            "wait_cancel_tool requires runtime context".into(),
        ))
    }

    async fn call_with_context(
        &self,
        _arguments: Value,
        ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput> {
        self.started_calls.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        ctx.cancel_token().cancelled().await;
        self.completed_calls.fetch_add(1, Ordering::SeqCst);
        Err(GraphError::NodeCancelled {
            node: ctx.node.to_string(),
        })
    }
}

fn child_tool_model() -> Arc<dyn ChatModel> {
    Arc::new(FnModel::new(|messages: &[Message]| {
        let saw_tool = messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }));
        Ok(if saw_tool {
            Message::assistant("child done")
        } else {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new("c1", "wait_cancel_tool", json!({}))],
            )
        })
    }))
}

fn parent_task_model_for(kind: &'static str) -> Arc<dyn ChatModel> {
    Arc::new(FnModel::new(move |messages: &[Message]| {
        let saw_tool = messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }));
        Ok(if saw_tool {
            Message::assistant("parent done")
        } else {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new(
                    "task-1",
                    "task",
                    json!({ "subagent_type": kind, "prompt": "work" }),
                )],
            )
        })
    }))
}

fn parent_task_model() -> Arc<dyn ChatModel> {
    parent_task_model_for("slow")
}

fn tool_registry(tool: WaitCancelTool) -> ToolRegistry {
    ToolRegistry::new().with_tool(tool)
}

#[tokio::test]
async fn parent_cancel_propagates_to_child_tool_and_preserves_state_and_inbox() {
    let store = Arc::new(MemoryExecutionStore::new());
    let started = Arc::new(Notify::new());
    let started_calls = Arc::new(AtomicUsize::new(0));
    let completed_calls = Arc::new(AtomicUsize::new(0));
    let tool = WaitCancelTool {
        started: Arc::clone(&started),
        started_calls: Arc::clone(&started_calls),
        completed_calls: Arc::clone(&completed_calls),
    };
    let spec = worker_spec(
        "slow",
        child_tool_model(),
        tool_registry(tool),
        SubAgentBudgets::default(),
    );
    let agent = compile_agent(parent_task_model(), Arc::clone(&store), vec![spec]);
    let session = SessionManager::new(agent, None).open("parent-task-cancel");
    session
        .grant_subagent_creation(grant("parent-task-cancel", "slow"))
        .await
        .expect("grant");
    let handle = session
        .start_send_with_identity(
            "delegate",
            TurnIdentity::new().with_run_id("run-parent-cancel"),
        )
        .await
        .expect("start");
    tokio::time::timeout(Duration::from_secs(3), started.notified())
        .await
        .expect("child tool should start");
    let child_id = wait_child_id(&session).await;

    assert!(session.cancel_run("run-parent-cancel"));
    let outcome = tokio::time::timeout(Duration::from_secs(3), handle.wait())
        .await
        .expect("parent cancel returns promptly");
    let error = outcome.into_result().expect_err("parent cancelled");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);

    wait_until_async(
        || async {
            session
                .subagent_status(&child_id)
                .await
                .is_ok_and(|record| record.status == SubAgentSessionStatus::Cancelled)
        },
        "child session must become cancelled",
    )
    .await;
    let child = session.subagent_status(&child_id).await.expect("status");
    assert!(child.cancelled_at_ms.is_some());
    assert_ne!(child.status, SubAgentSessionStatus::Active);

    wait_until_async(
        || async {
            store.list_executions(&child_id).await.is_ok_and(|records| {
                records
                    .iter()
                    .any(|record| record.state == ToolExecutionState::Unknown)
            })
        },
        "cancelled child tool journal must become unknown",
    )
    .await;
    let child_journal = store.list_executions(&child_id).await.expect("journal");
    assert!(
        child_journal.iter().all(|record| {
            record.state != ToolExecutionState::Committed
                && record.state != ToolExecutionState::Failed
        }),
        "child tool must not be committed/failed after cancel: {child_journal:?}"
    );
    wait_until_async(
        || async {
            store
                .list_executions("parent-task-cancel")
                .await
                .is_ok_and(|records| {
                    records
                        .iter()
                        .any(|record| record.state == ToolExecutionState::Unknown)
                })
        },
        "parent task journal must become unknown",
    )
    .await;
    let parent_journal = store
        .list_executions("parent-task-cancel")
        .await
        .expect("parent journal");
    assert!(
        parent_journal.iter().all(|record| {
            record.state != ToolExecutionState::Committed
                && record.state != ToolExecutionState::Failed
        }),
        "parent task tool must not be committed/failed after cancel: {parent_journal:?}"
    );

    let inbox = session.subagent_inbox(&child_id).await.expect("inbox");
    assert!(
        inbox.iter().all(|message| message.role != "assistant"),
        "cancelled child must not append a completed assistant turn: {inbox:?}"
    );
    assert!(
        inbox
            .iter()
            .all(|message| message.status != SubAgentInboxStatus::Consumed),
        "cancelled child messages must not be marked consumed: {inbox:?}"
    );
    assert_eq!(started_calls.load(Ordering::SeqCst), 1);
    assert_eq!(completed_calls.load(Ordering::SeqCst), 0);
    assert!(
        matches!(
            session.follow_up_subagent(&child_id, "later").await,
            Err(GraphError::PolicyDenied(_))
        ),
        "cancelled child must reject follow-ups"
    );
    assert!(
        matches!(
            session.run_subagent(&child_id).await,
            Err(GraphError::PolicyDenied(_))
        ),
        "cancelled child must reject new runs"
    );
    let parent_audit = session.audit().await.expect("audit");
    assert!(
        parent_audit
            .iter()
            .any(|event| event.kind == AuditEventKind::SubAgentCancelled),
        "parent cancel must audit SubAgentCancelled"
    );
    let binding = session.binding().await.expect("binding");
    assert!(
        binding
            .as_ref()
            .is_none_or(|binding| binding.completed_turns.is_empty()),
        "cancelled parent turn must not be recorded as completed"
    );
}

async fn wait_child_id(session: &nano_runtime::Session) -> String {
    wait_until_async(
        || async {
            session
                .list_subagents()
                .await
                .is_ok_and(|children| !children.is_empty())
        },
        "child session should exist",
    )
    .await;
    session
        .list_subagents()
        .await
        .expect("children")
        .into_iter()
        .next()
        .expect("child")
        .session_id
}

#[tokio::test]
async fn cancel_subagent_cancels_running_child_future_and_rejects_reuse() {
    let store = Arc::new(MemoryExecutionStore::new());
    let started = Arc::new(Notify::new());
    let started_calls = Arc::new(AtomicUsize::new(0));
    let completed_calls = Arc::new(AtomicUsize::new(0));
    let tool = WaitCancelTool {
        started: Arc::clone(&started),
        started_calls: Arc::clone(&started_calls),
        completed_calls: Arc::clone(&completed_calls),
    };
    let spec = worker_spec(
        "slow",
        child_tool_model(),
        tool_registry(tool),
        SubAgentBudgets::default(),
    );
    let agent = compile_agent(
        Arc::new(FnModel::new(|_messages: &[Message]| {
            Ok(Message::assistant("parent"))
        })),
        Arc::clone(&store),
        vec![spec],
    );
    let session = SessionManager::new(agent, None).open("parent-direct-cancel");
    session
        .grant_subagent_creation(grant("parent-direct-cancel", "slow"))
        .await
        .expect("grant");
    let child = session
        .create_subagent("slow", Some("work"))
        .await
        .expect("child");
    let run_session = session.clone();
    let run_child = child.session_id.clone();
    let handle = tokio::spawn(async move { run_session.run_subagent(&run_child).await });
    tokio::time::timeout(Duration::from_secs(3), started.notified())
        .await
        .expect("child tool should start");
    let cancelled = session
        .cancel_subagent(&child.session_id)
        .await
        .expect("cancel");
    assert_eq!(cancelled.status, SubAgentSessionStatus::Cancelled);
    let error = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("cancel must stop awaited child future promptly")
        .expect("join")
        .expect_err("run stops after cancel");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    wait_until_async(
        || async {
            store
                .list_executions(&child.session_id)
                .await
                .is_ok_and(|records| {
                    records
                        .iter()
                        .any(|record| record.state == ToolExecutionState::Unknown)
                })
        },
        "cancelled child tool journal must become unknown",
    )
    .await;
    red_assert_messages_not_consumed(&session, &child.session_id).await;
    assert_eq!(started_calls.load(Ordering::SeqCst), 1);
    assert_eq!(completed_calls.load(Ordering::SeqCst), 0);
}

async fn red_assert_messages_not_consumed(session: &nano_runtime::Session, child_id: &str) {
    let inbox = session.subagent_inbox(child_id).await.expect("inbox");
    assert!(
        inbox.iter().all(|message| message.role != "assistant"),
        "cancelled child must not append a completed assistant turn: {inbox:?}"
    );
    assert!(
        inbox
            .iter()
            .all(|message| message.status != SubAgentInboxStatus::Consumed),
        "cancelled child messages must not be marked consumed: {inbox:?}"
    );
}

struct WaitCancelModel {
    started: Arc<Notify>,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ChatModel for WaitCancelModel {
    async fn invoke(&self, _messages: &[Message]) -> Result<Message> {
        Ok(Message::assistant("unused"))
    }

    async fn invoke_with_context(
        &self,
        _messages: &[Message],
        ctx: &ModelContext<'_>,
    ) -> Result<Message> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        ctx.cancel_token().cancelled().await;
        Err(GraphError::NodeCancelled {
            node: "model".into(),
        })
    }

    fn definition_model_name(&self) -> &str {
        "wait-cancel-model"
    }
}

#[tokio::test]
async fn run_subagent_with_cancel_cancels_awaited_child_model_promptly() {
    let store = Arc::new(MemoryExecutionStore::new());
    let started = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let model = Arc::new(WaitCancelModel {
        started: Arc::clone(&started),
        calls: Arc::clone(&calls),
    });
    let spec = worker_spec(
        "slow-model",
        model,
        ToolRegistry::new(),
        SubAgentBudgets::default(),
    );
    let agent = compile_agent(
        Arc::new(FnModel::new(|_messages: &[Message]| {
            Ok(Message::assistant("parent"))
        })),
        Arc::clone(&store),
        vec![spec],
    );
    let session = SessionManager::new(agent, None).open("parent-cancel-model");
    session
        .grant_subagent_creation(grant("parent-cancel-model", "slow-model"))
        .await
        .expect("grant");
    let child = session
        .create_subagent("slow-model", Some("work"))
        .await
        .expect("child");
    let token = CancellationToken::new();
    let run_token = token.clone();
    let run_session = session.clone();
    let child_id = child.session_id.clone();
    let handle = tokio::spawn(async move {
        run_session
            .run_subagent_with_cancel(&child_id, run_token)
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), started.notified())
        .await
        .expect("slow child model should start");
    token.cancel();
    let error = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("cancelled child model must settle promptly")
        .expect("join")
        .expect_err("model cancellation");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    wait_until_async(
        || async {
            session
                .subagent_status(&child.session_id)
                .await
                .is_ok_and(|record| record.status == SubAgentSessionStatus::Cancelled)
        },
        "child session must become cancelled",
    )
    .await;
    red_assert_messages_not_consumed(&session, &child.session_id).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        session
            .run_subagent(&child.session_id)
            .await
            .unwrap_err()
            .error_code(),
        ErrorCode::PolicyDenied
    );
}

#[tokio::test]
async fn pre_cancelled_child_run_does_not_start_work_or_deliver_inbox() {
    let store = Arc::new(MemoryExecutionStore::new());
    let started = Arc::new(Notify::new());
    let started_calls = Arc::new(AtomicUsize::new(0));
    let completed_calls = Arc::new(AtomicUsize::new(0));
    let tool = WaitCancelTool {
        started,
        started_calls: Arc::clone(&started_calls),
        completed_calls: Arc::clone(&completed_calls),
    };
    let spec = worker_spec(
        "slow",
        child_tool_model(),
        tool_registry(tool),
        SubAgentBudgets::default(),
    );
    let agent = compile_agent(
        Arc::new(FnModel::new(|_messages: &[Message]| {
            Ok(Message::assistant("parent"))
        })),
        Arc::clone(&store),
        vec![spec],
    );
    let session = SessionManager::new(agent, None).open("parent-pre-cancel");
    session
        .grant_subagent_creation(grant("parent-pre-cancel", "slow"))
        .await
        .expect("grant");
    let child = session
        .create_subagent("slow", Some("work"))
        .await
        .expect("child");
    let token = CancellationToken::new();
    token.cancel();
    let error = session
        .run_subagent_with_cancel(&child.session_id, token)
        .await
        .expect_err("pre-cancelled child run");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    assert_eq!(started_calls.load(Ordering::SeqCst), 0);
    assert_eq!(completed_calls.load(Ordering::SeqCst), 0);
    let record = session
        .subagent_status(&child.session_id)
        .await
        .expect("status");
    assert_eq!(record.status, SubAgentSessionStatus::Cancelled);
    let inbox = session
        .subagent_inbox(&child.session_id)
        .await
        .expect("inbox");
    assert!(
        inbox
            .iter()
            .all(|message| message.status == SubAgentInboxStatus::Queued),
        "pre-cancelled run must not deliver inbox messages: {inbox:?}"
    );
    assert_eq!(
        session
            .follow_up_subagent(&child.session_id, "later")
            .await
            .unwrap_err()
            .error_code(),
        ErrorCode::PolicyDenied
    );
}

struct UsageToolModel {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ChatModel for UsageToolModel {
    async fn invoke(&self, _messages: &[Message]) -> Result<Message> {
        Ok(Message::assistant("unused"))
    }

    async fn invoke_response(
        &self,
        messages: &[Message],
        _ctx: &ModelContext<'_>,
    ) -> Result<ModelOutput> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let saw_tool = messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }));
        let message = if saw_tool {
            Message::assistant("should not finish")
        } else {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new("c1", "wait_cancel_tool", json!({}))],
            )
        };
        Ok(ModelOutput {
            message,
            usage: Some(ModelUsage {
                prompt_tokens: 3,
                completion_tokens: 4,
                total_tokens: 7,
                raw: None,
            }),
            finish_reason: Some("tool_calls".into()),
            model: Some("usage-tool-model".into()),
            id: None,
            provider_diagnostics: None,
        })
    }

    fn definition_model_name(&self) -> &str {
        "usage-tool-model"
    }
}

#[tokio::test]
async fn cancel_keeps_spent_budget_usage_and_creation_grant_accounting() {
    let store = Arc::new(MemoryExecutionStore::new());
    let started = Arc::new(Notify::new());
    let started_calls = Arc::new(AtomicUsize::new(0));
    let completed_calls = Arc::new(AtomicUsize::new(0));
    let tool = WaitCancelTool {
        started: Arc::clone(&started),
        started_calls: Arc::clone(&started_calls),
        completed_calls: Arc::clone(&completed_calls),
    };
    let model_calls = Arc::new(AtomicUsize::new(0));
    let spec = worker_spec(
        "usage",
        Arc::new(UsageToolModel {
            calls: Arc::clone(&model_calls),
        }),
        tool_registry(tool),
        SubAgentBudgets::default(),
    );
    let agent = compile_agent(
        Arc::new(FnModel::new(|_messages: &[Message]| {
            Ok(Message::assistant("parent"))
        })),
        Arc::clone(&store),
        vec![spec],
    );
    let session = SessionManager::new(agent, None).open("parent-budget-cancel");
    session
        .grant_subagent_creation(SubAgentCreationGrant::new(
            "parent-budget-cancel",
            vec!["usage".into()],
            1,
            2,
            SubAgentBudgets::default(),
            Principal::default(),
            u64::MAX,
        ))
        .await
        .expect("grant");
    let child = session
        .create_subagent("usage", Some("work"))
        .await
        .expect("child");
    let run_session = session.clone();
    let run_child = child.session_id.clone();
    let handle = tokio::spawn(async move { run_session.run_subagent(&run_child).await });
    tokio::time::timeout(Duration::from_secs(3), started.notified())
        .await
        .expect("child tool should start");
    assert_eq!(model_calls.load(Ordering::SeqCst), 1);
    let cancelled = session
        .cancel_subagent(&child.session_id)
        .await
        .expect("cancel");
    assert_eq!(cancelled.status, SubAgentSessionStatus::Cancelled);
    let error = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("cancel must stop awaited child future")
        .expect("join")
        .expect_err("cancelled run");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);

    let record = session
        .subagent_status(&child.session_id)
        .await
        .expect("status");
    assert_eq!(record.status, SubAgentSessionStatus::Cancelled);
    assert_eq!(record.usage.model_calls, 1);
    assert_eq!(record.usage.tool_calls, 1);
    assert_eq!(record.usage.prompt_tokens, 3);
    assert_eq!(record.usage.completion_tokens, 4);
    assert_eq!(record.usage.total_tokens, 7);
    assert!(record.usage.usage_reported);
    assert!(!record.usage_unknown);
    assert_eq!(model_calls.load(Ordering::SeqCst), 1);
    assert_eq!(started_calls.load(Ordering::SeqCst), 1);
    assert_eq!(completed_calls.load(Ordering::SeqCst), 0);
    red_assert_messages_not_consumed(&session, &child.session_id).await;

    let children = session.list_subagents().await.expect("children");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].session_id, child.session_id);
    assert_eq!(children[0].usage.model_calls, 1);
    let denied = session
        .create_subagent("usage", Some("second"))
        .await
        .expect_err("cancelled child still consumes grant max_children");
    assert!(matches!(denied, GraphError::SubagentBudgetExceeded(_)));
    assert!(denied.to_string().contains("max_children"), "{denied}");
}

#[tokio::test]
async fn dropping_awaited_child_future_cancels_child_and_is_idempotent() {
    let store = Arc::new(MemoryExecutionStore::new());
    let started = Arc::new(Notify::new());
    let started_calls = Arc::new(AtomicUsize::new(0));
    let completed_calls = Arc::new(AtomicUsize::new(0));
    let tool = WaitCancelTool {
        started: Arc::clone(&started),
        started_calls: Arc::clone(&started_calls),
        completed_calls: Arc::clone(&completed_calls),
    };
    let spec = worker_spec(
        "slow",
        child_tool_model(),
        tool_registry(tool),
        SubAgentBudgets::default(),
    );
    let agent = compile_agent(
        Arc::new(FnModel::new(|_messages: &[Message]| {
            Ok(Message::assistant("parent"))
        })),
        Arc::clone(&store),
        vec![spec],
    );
    let session = SessionManager::new(agent, None).open("parent-drop-cancel");
    session
        .grant_subagent_creation(grant("parent-drop-cancel", "slow"))
        .await
        .expect("grant");
    let child = session
        .create_subagent("slow", Some("work"))
        .await
        .expect("child");
    let run_session = session.clone();
    let run_child = child.session_id.clone();
    let handle = tokio::spawn(async move { run_session.run_subagent(&run_child).await });
    tokio::time::timeout(Duration::from_secs(3), started.notified())
        .await
        .expect("child tool should start");
    handle.abort();
    let _ = handle.await;

    wait_until_async(
        || async {
            session
                .subagent_status(&child.session_id)
                .await
                .is_ok_and(|record| record.status == SubAgentSessionStatus::Cancelled)
        },
        "dropped child future must mark child cancelled",
    )
    .await;
    let record = session
        .subagent_status(&child.session_id)
        .await
        .expect("status");
    assert!(record.cancelled_at_ms.is_some());
    red_assert_messages_not_consumed(&session, &child.session_id).await;
    wait_until_async(
        || async {
            store
                .list_executions(&child.session_id)
                .await
                .is_ok_and(|records| {
                    records
                        .iter()
                        .any(|record| record.state == ToolExecutionState::Unknown)
                })
        },
        "dropped child future must leave started tool unknown",
    )
    .await;
    assert_eq!(started_calls.load(Ordering::SeqCst), 1);
    assert_eq!(completed_calls.load(Ordering::SeqCst), 0);
    let _ = session
        .cancel_subagent(&child.session_id)
        .await
        .expect("cancel after drop is idempotent");
    let cancelled_audits = session
        .audit()
        .await
        .expect("audit")
        .iter()
        .filter(|event| event.kind == AuditEventKind::SubAgentCancelled)
        .count();
    assert_eq!(cancelled_audits, 1);
    assert!(
        matches!(
            session.follow_up_subagent(&child.session_id, "later").await,
            Err(GraphError::PolicyDenied(_))
        ),
        "cancelled child must reject new turns"
    );
}

struct NestedDelegateTool {
    manager: Arc<OnceLock<Arc<SubAgentManager>>>,
    grandchild_id: Arc<Mutex<Option<String>>>,
}

#[async_trait]
impl Tool for NestedDelegateTool {
    fn name(&self) -> &str {
        "nested_task"
    }

    fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor::with_effects("nested_task", "delegate nested", vec![Effect::Read])
    }

    async fn call(&self, _arguments: Value) -> Result<Value> {
        Err(GraphError::Internal(
            "nested_task requires runtime context".into(),
        ))
    }

    async fn call_with_context(
        &self,
        _arguments: Value,
        ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput> {
        ctx.ensure_active()?;
        let manager = self
            .manager
            .get()
            .cloned()
            .ok_or_else(|| GraphError::Internal("nested manager unavailable".into()))?;
        let parent_session_id = ctx.node_ctx.config().thread_id.clone().unwrap_or_default();
        manager
            .put_creation_grant(SubAgentCreationGrant::new(
                parent_session_id.clone(),
                vec!["grand".into()],
                4,
                2,
                SubAgentBudgets::default(),
                Principal::default(),
                u64::MAX,
            ))
            .await?;
        let record = manager
            .create_subagent(&parent_session_id, "grand", Some("nested work"))
            .await?;
        *self.grandchild_id.lock().expect("grandchild id") = Some(record.session_id.clone());
        let result = manager
            .run_subagent_with_cancel(&record.session_id, ctx.cancel_token().clone())
            .await?;
        Ok(ToolOutput::ok(json!(result.response)))
    }
}

fn middle_model() -> Arc<dyn ChatModel> {
    Arc::new(FnModel::new(|messages: &[Message]| {
        let saw_tool = messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }));
        Ok(if saw_tool {
            Message::assistant("middle done")
        } else {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new("nested-1", "nested_task", json!({}))],
            )
        })
    }))
}

#[tokio::test]
async fn parent_cancel_propagates_through_nested_child_and_grandchild() {
    let store = Arc::new(MemoryExecutionStore::new());
    let started = Arc::new(Notify::new());
    let started_calls = Arc::new(AtomicUsize::new(0));
    let completed_calls = Arc::new(AtomicUsize::new(0));
    let grand_tool = WaitCancelTool {
        started: Arc::clone(&started),
        started_calls: Arc::clone(&started_calls),
        completed_calls: Arc::clone(&completed_calls),
    };
    let manager_slot = Arc::new(OnceLock::new());
    let grandchild_id = Arc::new(Mutex::new(None));
    let delegate = NestedDelegateTool {
        manager: Arc::clone(&manager_slot),
        grandchild_id: Arc::clone(&grandchild_id),
    };
    let middle_spec = worker_spec(
        "middle",
        middle_model(),
        ToolRegistry::new().with_tool(delegate),
        SubAgentBudgets::default(),
    );
    let grand_spec = worker_spec(
        "grand",
        child_tool_model(),
        tool_registry(grand_tool),
        SubAgentBudgets::default(),
    );
    let agent = compile_agent(
        parent_task_model_for("middle"),
        Arc::clone(&store),
        vec![middle_spec, grand_spec],
    );
    let manager = agent.subagent_manager().expect("manager").clone();
    assert!(manager_slot.set(Arc::clone(&manager)).is_ok());
    let session = SessionManager::new(agent, None).open("parent-nested-cancel");
    session
        .grant_subagent_creation(grant("parent-nested-cancel", "middle"))
        .await
        .expect("grant");
    let handle = session
        .start_send_with_identity(
            "delegate nested",
            TurnIdentity::new().with_run_id("run-nested-cancel"),
        )
        .await
        .expect("start");
    tokio::time::timeout(Duration::from_secs(3), started.notified())
        .await
        .expect("grandchild tool should start");
    let child_id = wait_child_id(&session).await;
    let grand_id = grandchild_id
        .lock()
        .expect("grandchild id")
        .clone()
        .expect("grandchild created");

    assert!(session.cancel_run("run-nested-cancel"));
    let outcome = tokio::time::timeout(Duration::from_secs(3), handle.wait())
        .await
        .expect("parent cancel returns promptly");
    let error = outcome.into_result().expect_err("parent cancelled");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);

    wait_until_async(
        || async {
            session
                .subagent_status(&child_id)
                .await
                .is_ok_and(|record| record.status == SubAgentSessionStatus::Cancelled)
                && manager
                    .status(&grand_id)
                    .await
                    .is_ok_and(|record| record.status == SubAgentSessionStatus::Cancelled)
        },
        "child and grandchild must become cancelled",
    )
    .await;
    let child = session.subagent_status(&child_id).await.expect("child");
    let grand = manager.status(&grand_id).await.expect("grand");
    assert!(child.cancelled_at_ms.is_some());
    assert!(grand.cancelled_at_ms.is_some());
    red_assert_messages_not_consumed(&session, &child_id).await;
    let grand_inbox = manager.inbox(&grand_id).await.expect("grand inbox");
    assert!(
        grand_inbox
            .iter()
            .all(|message| message.role != "assistant"),
        "cancelled grandchild must not append assistant: {grand_inbox:?}"
    );
    assert!(
        grand_inbox
            .iter()
            .all(|message| message.status != SubAgentInboxStatus::Consumed),
        "cancelled grandchild messages must not be consumed: {grand_inbox:?}"
    );
    wait_until_async(
        || async {
            store.list_executions(&grand_id).await.is_ok_and(|records| {
                records
                    .iter()
                    .any(|record| record.state == ToolExecutionState::Unknown)
            })
        },
        "cancelled grandchild tool journal must become unknown",
    )
    .await;
    let grand_journal = store.list_executions(&grand_id).await.expect("journal");
    assert!(
        grand_journal.iter().all(|record| {
            record.state != ToolExecutionState::Committed
                && record.state != ToolExecutionState::Failed
        }),
        "grandchild tool must not be committed/failed: {grand_journal:?}"
    );
    assert_eq!(started_calls.load(Ordering::SeqCst), 1);
    assert_eq!(completed_calls.load(Ordering::SeqCst), 0);
    assert!(matches!(
        manager.follow_up(&grand_id, "later").await,
        Err(GraphError::PolicyDenied(_))
    ));
    assert!(matches!(
        manager.run_subagent(&grand_id).await,
        Err(GraphError::PolicyDenied(_))
    ));
}
