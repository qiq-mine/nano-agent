//! Persistent sub-agent sessions: grants, inbox, budgets, lifecycle, and trace.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use nano_checkpoint::CheckpointSaver;
use nano_checkpoint_sqlite::SqliteSaver;
use nano_prebuilt::{
    ChatModel, Effect, FnModel, FnTool, Message, Tool, ToolCall, ToolDescriptor, ToolRegistry,
};
use nano_runtime::{
    AuditEventKind, Clock, DeepAgent, ExecutionIdentity, ExecutionStore, Grant, GrantScope,
    ManualClock, MemoryExecutionStore, PolicyEngine, PolicyRule, PolicyRuleDecision, Principal,
    ReconcileOutcome, ReconcileRequest, SessionManager, SqliteExecutionStore, SubAgentBudgets,
    SubAgentCreationGrant, SubAgentSessionStatus, SubAgentSpec, ToolExecutionState, TraceEventKind,
    canonicalize_arguments, create_deep_agent,
};
use nano_types::{ErrorCode, GraphError, Result};
use serde_json::{Value, json};
use tokio::sync::Barrier;

fn temp_db(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "nano-subagent-{name}-{}.sqlite",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ))
}

fn parent_model() -> Arc<dyn ChatModel> {
    Arc::new(FnModel::new(|_messages: &[Message]| {
        Ok(Message::assistant("parent done"))
    }))
}

fn compile_agent(
    model: Arc<dyn ChatModel>,
    store: Arc<dyn ExecutionStore>,
    reader: Arc<dyn CheckpointSaver>,
    clock: Arc<dyn Clock>,
    policy: PolicyEngine,
    unattended: bool,
    specs: Vec<SubAgentSpec>,
) -> DeepAgent {
    let mut builder = create_deep_agent(model)
        .atomic_backend(store, reader)
        .clock(clock)
        .policy(policy);
    if unattended {
        builder = builder.unattended();
    }
    builder = builder.with_defaults();
    for spec in specs {
        builder = builder.subagent(spec);
    }
    builder.compile().expect("compile agent")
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

fn grant(
    parent_session_id: &str,
    subagent_type: &str,
    max_children: u32,
    max_depth: u32,
    budgets_cap: SubAgentBudgets,
) -> SubAgentCreationGrant {
    SubAgentCreationGrant::new(
        parent_session_id,
        vec![subagent_type.into()],
        max_children,
        max_depth,
        budgets_cap,
        Principal::default(),
        u64::MAX,
    )
}

fn allow_tool(tool: &str) -> PolicyEngine {
    PolicyEngine::new().with_rule(PolicyRule {
        tool: tool.into(),
        effect: None,
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Allow,
    })
}

fn read_tool(counter: Arc<AtomicUsize>) -> FnTool<impl Fn(Value) -> Result<Value> + Send + Sync> {
    FnTool::new("read_tool", "read", move |_args: Value| -> Result<Value> {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(json!("read ok"))
    })
    .with_descriptor(ToolDescriptor::with_effects(
        "read_tool",
        "read",
        vec![Effect::Read],
    ))
}

#[tokio::test]
async fn persistent_sessions_and_inbox_survive_sqlite_restart() {
    let path = temp_db("restart");
    let mkbuilder = |model: Arc<dyn ChatModel>| {
        let model_for_reply = Arc::clone(&model);
        let child_model = FnModel::new(move |messages: &[Message]| {
            let joined = messages
                .iter()
                .filter_map(|message| match message {
                    Message::User { content } => Some(content.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("|");
            Ok(Message::assistant(format!("reply:{joined}")))
        });
        let _ = model_for_reply;
        worker_spec(
            "worker",
            Arc::new(child_model),
            ToolRegistry::new(),
            SubAgentBudgets::default(),
        )
    };
    let store = Arc::new(SqliteExecutionStore::open(&path).expect("open sqlite"));
    let agent = compile_agent(
        parent_model(),
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        Arc::new(SqliteSaver::open(&path).expect("checkpoint reader")),
        Arc::new(ManualClock::new(1_000)),
        PolicyEngine::new(),
        false,
        vec![mkbuilder(parent_model())],
    );
    let session = SessionManager::new(agent, None).open("parent-restart");
    session
        .grant_subagent_creation(grant(
            "parent-restart",
            "worker",
            2,
            2,
            SubAgentBudgets::default(),
        ))
        .await
        .expect("grant");
    let child = session
        .create_subagent("worker", Some("first prompt"))
        .await
        .expect("create child");
    assert_eq!(child.parent_session_id, "parent-restart");
    assert_eq!(child.depth, 1);
    assert!(!child.definition_hash.is_empty());
    assert_eq!(child.spec.tool_names, Vec::<String>::new());
    let second = session
        .follow_up_subagent(&child.session_id, "second prompt")
        .await
        .expect("follow up");
    assert_eq!(second.seq, 2);
    assert_eq!(second.status, nano_runtime::SubAgentInboxStatus::Queued);
    let inbox = session
        .subagent_inbox(&child.session_id)
        .await
        .expect("inbox");
    assert_eq!(inbox.len(), 2);
    assert_eq!(inbox[0].content, "first prompt");
    assert_eq!(inbox[1].content, "second prompt");
    assert_eq!(inbox[0].status, nano_runtime::SubAgentInboxStatus::Queued);
    drop(session);
    drop(store);

    let reopened = Arc::new(SqliteExecutionStore::open(&path).expect("reopen"));
    let agent = compile_agent(
        parent_model(),
        Arc::clone(&reopened) as Arc<dyn ExecutionStore>,
        Arc::new(SqliteSaver::open(&path).expect("checkpoint reader")),
        Arc::new(ManualClock::new(2_000)),
        PolicyEngine::new(),
        false,
        vec![mkbuilder(parent_model())],
    );
    let session = SessionManager::new(agent, None).open("parent-restart");
    let children = session.list_subagents().await.expect("list");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].session_id, child.session_id);
    assert_eq!(children[0].usage.model_calls, 0);
    let restored_inbox = session
        .subagent_inbox(&child.session_id)
        .await
        .expect("restored inbox");
    assert_eq!(restored_inbox.len(), 2);
    assert_eq!(
        restored_inbox[0].status,
        nano_runtime::SubAgentInboxStatus::Queued
    );
    let result = session
        .run_subagent(&child.session_id)
        .await
        .expect("run after restart");
    assert_eq!(result.response, "reply:first prompt|second prompt");
    assert_eq!(result.status, SubAgentSessionStatus::Active);
    assert_eq!(result.record.usage.model_calls, 1);
    assert_eq!(result.record.usage.tool_calls, 0);
    assert!(result.record.usage_unknown);
    let inbox = session
        .subagent_inbox(&child.session_id)
        .await
        .expect("consumed inbox");
    assert_eq!(inbox.len(), 3);
    assert!(
        inbox
            .iter()
            .all(|message| message.status == nano_runtime::SubAgentInboxStatus::Consumed)
    );
    assert_eq!(inbox[2].role, "assistant");
    assert_eq!(inbox[2].content, "reply:first prompt|second prompt");
    drop(session);
    drop(reopened);

    let inspect = SqliteExecutionStore::open(&path).expect("inspect db");
    let persisted = inspect
        .get_subagent_session(&child.session_id)
        .await
        .expect("get")
        .expect("persisted child");
    assert_eq!(persisted.usage.model_calls, 1);
    let persisted_inbox = inspect
        .list_subagent_inbox(&child.session_id)
        .await
        .expect("persisted inbox");
    assert_eq!(persisted_inbox.len(), 3);
    let conn = rusqlite::Connection::open(&path).expect("raw sqlite");
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .expect("prepare")
        .query_map([], |row| row.get(0))
        .expect("query")
        .map(|row| row.expect("table"))
        .collect();
    assert!(
        tables
            .iter()
            .any(|name| name == "nano_agent_subagent_sessions")
    );
    assert!(
        tables
            .iter()
            .any(|name| name == "nano_agent_subagent_inbox")
    );
}

#[tokio::test]
async fn creation_grant_is_required_and_grant_caps_are_enforced() {
    let store = Arc::new(MemoryExecutionStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    let model = Arc::new(FnModel::new(|_messages: &[Message]| {
        Ok(Message::assistant("ok"))
    }));
    let agent = compile_agent(
        parent_model(),
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        store.checkpoint_reader(),
        clock.clone(),
        PolicyEngine::new(),
        false,
        vec![worker_spec(
            "worker",
            model,
            ToolRegistry::new(),
            SubAgentBudgets::default(),
        )],
    );
    let session = SessionManager::new(agent, None).open("parent-grants");
    let denied = session
        .create_subagent("worker", Some("hi"))
        .await
        .expect_err("creation requires grant");
    assert!(matches!(denied, GraphError::PolicyDenied(_)));
    assert!(denied.to_string().contains("creation grant"));
    assert!(session.list_subagents().await.expect("list").is_empty());

    let mut expired = grant("parent-grants", "worker", 1, 1, SubAgentBudgets::default());
    expired.expires_at_ms = 999;
    session
        .grant_subagent_creation(expired)
        .await
        .expect("store expired grant");
    let denied = session
        .create_subagent("worker", Some("hi"))
        .await
        .expect_err("expired grant");
    assert!(matches!(denied, GraphError::PolicyDenied(_)));

    session
        .grant_subagent_creation(grant(
            "parent-grants",
            "worker",
            1,
            1,
            SubAgentBudgets::default(),
        ))
        .await
        .expect("grant");
    let first = session
        .create_subagent("worker", Some("first"))
        .await
        .expect("first child");
    let second = session
        .create_subagent("worker", Some("second"))
        .await
        .expect_err("max_children exceeded");
    assert!(matches!(second, GraphError::SubagentBudgetExceeded(_)));
    assert!(second.to_string().contains("max_children"));

    session
        .grant_subagent_creation(grant(
            &first.session_id,
            "worker",
            2,
            2,
            SubAgentBudgets::default(),
        ))
        .await
        .expect_err("child session id is not owned by parent session");
    let manager = session.subagent_manager().expect("manager");
    manager
        .put_creation_grant(grant(
            &first.session_id,
            "worker",
            2,
            2,
            SubAgentBudgets::default(),
        ))
        .await
        .expect("nested grant");
    let nested = manager
        .create_subagent(&first.session_id, "worker", Some("nested"))
        .await
        .expect_err("root max_depth 1 blocks nested creation");
    assert!(matches!(nested, GraphError::SubagentBudgetExceeded(_)));
    assert!(nested.to_string().contains("max_depth"));
}

#[tokio::test]
async fn restricted_catalog_and_parent_grant_isolation_apply_to_children() {
    let store = Arc::new(MemoryExecutionStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    let parent_tool_calls = Arc::new(AtomicUsize::new(0));
    let parent_tool = FnTool::new("parent_only", "parent tool", {
        let calls = Arc::clone(&parent_tool_calls);
        move |_args: Value| -> Result<Value> {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(json!("parent ran"))
        }
    })
    .with_descriptor(ToolDescriptor::with_effects(
        "parent_only",
        "parent tool",
        vec![Effect::Read],
    ));
    let child_model = Arc::new(FnModel::new(|messages: &[Message]| {
        let tool_results = messages
            .iter()
            .filter(|message| matches!(message, Message::Tool { .. }))
            .count();
        Ok(if tool_results == 0 {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new("c1", "parent_only", json!({ "x": 1 }))],
            )
        } else {
            Message::assistant("child done")
        })
    }));
    let agent = create_deep_agent(parent_model())
        .tools(ToolRegistry::new().with_tool(parent_tool))
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .clock(clock.clone())
        .policy(allow_tool("parent_only"))
        .with_defaults()
        .subagent(worker_spec(
            "worker",
            child_model,
            ToolRegistry::new(),
            SubAgentBudgets::default(),
        ))
        .compile()
        .expect("compile restricted parent");
    let session = SessionManager::new(agent, None).open("parent-restricted");
    session
        .grant_subagent_creation(grant(
            "parent-restricted",
            "worker",
            2,
            2,
            SubAgentBudgets::default(),
        ))
        .await
        .expect("grant");
    let child = session
        .create_subagent("worker", Some("try parent tool"))
        .await
        .expect("child");
    let result = session
        .run_subagent(&child.session_id)
        .await
        .expect("child run");
    assert_eq!(result.response, "child done");
    assert_eq!(parent_tool_calls.load(Ordering::SeqCst), 0);
    // The attempted call is counted by the budget middleware, but the parent
    // tool itself is absent from the child catalog and never executes.
    assert_eq!(result.record.usage.tool_calls, 1);
    assert!(
        store
            .list_grants(&child.session_id)
            .await
            .expect("grants")
            .is_empty()
    );

    // A regular grant bound to the parent session is not inherited by children.
    let allowed_model = Arc::new(FnModel::new(|messages: &[Message]| {
        let tool_results = messages
            .iter()
            .filter(|message| matches!(message, Message::Tool { .. }))
            .count();
        Ok(if tool_results == 0 {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new("c2", "allowed_tool", json!({ "x": 1 }))],
            )
        } else {
            Message::assistant("after denial")
        })
    }));
    let allowed_calls = Arc::new(AtomicUsize::new(0));
    let allowed_tool = FnTool::new("allowed_tool", "exec tool", {
        let calls = Arc::clone(&allowed_calls);
        move |_args: Value| -> Result<Value> {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(json!("should not run"))
        }
    })
    .with_descriptor(ToolDescriptor::with_effects(
        "allowed_tool",
        "exec tool",
        vec![Effect::Exec],
    ));
    let descriptor = allowed_tool.descriptor();
    let canonical = canonicalize_arguments(&json!({ "x": 1 }), &descriptor).expect("canonical");
    let parent_grant = Grant {
        grant_id: "parent-tool-grant".into(),
        session_id: "parent-isolation".into(),
        tool_name: "allowed_tool".into(),
        args_hash: Some(canonical.args_hash),
        scope: GrantScope::default(),
        created_at_ms: 1_000,
        expires_at_ms: 100_000,
        revoked_at_ms: None,
        created_by: Principal::default(),
        source_approval_id: None,
        source_execution_id: None,
    };
    store.put_grant(parent_grant).await.expect("parent grant");
    let policy = allow_tool("task");
    let agent = compile_agent(
        parent_model(),
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        store.checkpoint_reader(),
        clock,
        policy,
        true,
        vec![worker_spec(
            "exec-worker",
            allowed_model,
            ToolRegistry::new().with_tool(allowed_tool),
            SubAgentBudgets::default(),
        )],
    );
    let session = SessionManager::new(agent, None).open("parent-isolation");
    session
        .grant_subagent_creation(grant(
            "parent-isolation",
            "exec-worker",
            2,
            2,
            SubAgentBudgets::default(),
        ))
        .await
        .expect("grant");
    let child = session
        .create_subagent("exec-worker", Some("try inherited grant"))
        .await
        .expect("child");
    let result = session.run_subagent(&child.session_id).await.expect("run");
    assert_eq!(result.response, "after denial");
    assert_eq!(allowed_calls.load(Ordering::SeqCst), 0);
    assert!(
        !store
            .list_grants("parent-isolation")
            .await
            .expect("parent grants")
            .is_empty()
    );
    assert!(
        store
            .list_grants(&child.session_id)
            .await
            .expect("child grants")
            .is_empty()
    );
    let child_audit = store.list_audit(&child.session_id).await.expect("audit");
    assert!(child_audit.iter().any(|event| {
        event.tool_name.as_deref() == Some("allowed_tool")
            && event.decision == "deny"
            && event.error_code.as_deref() == Some("UNATTENDED_ASK_DENIED")
    }));
}

#[tokio::test]
async fn budgets_cover_concurrency_total_and_plan_ceilings() {
    let store = Arc::new(MemoryExecutionStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    let model = Arc::new(FnModel::new(|_messages: &[Message]| {
        Ok(Message::assistant("ok"))
    }));
    let budgets = SubAgentBudgets {
        max_concurrent: 1,
        max_total: 2,
        max_depth: 2,
        max_model_calls: 4,
        max_tool_calls: 4,
        max_tokens: None,
        max_time_ms: None,
    };
    let agent = compile_agent(
        parent_model(),
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        store.checkpoint_reader(),
        clock,
        PolicyEngine::new(),
        false,
        vec![worker_spec(
            "worker",
            model,
            ToolRegistry::new(),
            budgets.clone(),
        )],
    );
    let session = SessionManager::new(agent, None).open("parent-budgets");
    session
        .grant_subagent_creation(grant("parent-budgets", "worker", 5, 2, budgets))
        .await
        .expect("grant");
    let first = session
        .create_subagent("worker", Some("first"))
        .await
        .expect("first");
    let concurrent = session
        .create_subagent("worker", Some("second"))
        .await
        .expect_err("max_concurrent 1");
    assert!(matches!(concurrent, GraphError::SubagentBudgetExceeded(_)));
    assert!(concurrent.to_string().contains("max_concurrent"));
    session
        .cancel_subagent(&first.session_id)
        .await
        .expect("cancel frees slot");
    let second = session
        .create_subagent("worker", Some("second"))
        .await
        .expect("second");
    let total = session
        .create_subagent("worker", Some("third"))
        .await
        .expect_err("max_total 2");
    assert!(matches!(total, GraphError::SubagentBudgetExceeded(_)));
    assert!(total.to_string().contains("max_total"));
    session
        .close_subagent(&second.session_id)
        .await
        .expect("close");
    assert_eq!(
        session
            .subagent_status(&second.session_id)
            .await
            .expect("status")
            .status,
        SubAgentSessionStatus::Closed
    );
}

#[tokio::test]
async fn model_call_budget_is_audited_and_traced() {
    let store = Arc::new(MemoryExecutionStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    let read_calls = Arc::new(AtomicUsize::new(0));
    let model_calls = Arc::new(AtomicUsize::new(0));
    let model = Arc::new(FnModel::new({
        let model_calls = Arc::clone(&model_calls);
        move |messages: &[Message]| {
            model_calls.fetch_add(1, Ordering::SeqCst);
            let tool_results = messages
                .iter()
                .filter(|message| matches!(message, Message::Tool { .. }))
                .count();
            Ok(if tool_results == 0 {
                Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new("c1", "read_tool", json!({}))],
                )
            } else {
                Message::assistant("should not reach")
            })
        }
    }));
    let budgets = SubAgentBudgets {
        max_model_calls: 1,
        max_tool_calls: 4,
        max_tokens: None,
        max_time_ms: None,
        ..SubAgentBudgets::default()
    };
    let agent = compile_agent(
        parent_model(),
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        store.checkpoint_reader(),
        clock,
        PolicyEngine::new(),
        false,
        vec![worker_spec(
            "worker",
            model,
            ToolRegistry::new().with_tool(read_tool(Arc::clone(&read_calls))),
            budgets.clone(),
        )],
    );
    let session = SessionManager::new(agent, None).open("parent-model-budget");
    session
        .grant_subagent_creation(grant("parent-model-budget", "worker", 2, 2, budgets))
        .await
        .expect("grant");
    let child = session
        .create_subagent("worker", Some("go"))
        .await
        .expect("child");
    let error = session
        .run_subagent(&child.session_id)
        .await
        .expect_err("model budget");
    assert!(error.to_string().contains("max_model_calls"));
    assert_eq!(read_calls.load(Ordering::SeqCst), 1);
    assert_eq!(model_calls.load(Ordering::SeqCst), 1);
    let record = session
        .subagent_status(&child.session_id)
        .await
        .expect("status");
    assert_eq!(record.usage.model_calls, 1);
    assert_eq!(record.usage.tool_calls, 1);
    let audit = store.list_audit(&child.session_id).await.expect("audit");
    assert!(
        audit
            .iter()
            .any(|event| event.kind == AuditEventKind::SubAgentBudgetExceeded)
    );
    let trace = session
        .subagent_trace(&child.session_id)
        .await
        .expect("trace");
    assert!(trace.iter().any(|event| event.name == "budget_exceeded"
        && event.attributes["error_code"] == "SUBAGENT_BUDGET_EXCEEDED"));
    let executions = store
        .list_executions(&child.session_id)
        .await
        .expect("child journal");
    assert_eq!(executions.len(), 1);
    assert_eq!(executions[0].tool_name, "read_tool");
}

#[tokio::test]
async fn usage_unknown_and_wall_time_budgets_fail_closed() {
    let store = Arc::new(MemoryExecutionStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    let model_calls = Arc::new(AtomicUsize::new(0));
    let model = Arc::new(FnModel::new({
        let model_calls = Arc::clone(&model_calls);
        move |_messages: &[Message]| {
            model_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Message::assistant("no usage"))
        }
    }));
    let token_budgets = SubAgentBudgets {
        max_tokens: Some(100),
        max_time_ms: None,
        max_model_calls: 4,
        ..SubAgentBudgets::default()
    };
    let agent = compile_agent(
        parent_model(),
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        store.checkpoint_reader(),
        clock.clone(),
        PolicyEngine::new(),
        false,
        vec![worker_spec(
            "token-worker",
            model,
            ToolRegistry::new(),
            token_budgets.clone(),
        )],
    );
    let session = SessionManager::new(agent, None).open("parent-token");
    session
        .grant_subagent_creation(grant("parent-token", "token-worker", 2, 2, token_budgets))
        .await
        .expect("grant");
    let child = session
        .create_subagent("token-worker", Some("go"))
        .await
        .expect("child");
    let error = session
        .run_subagent(&child.session_id)
        .await
        .expect_err("usage unknown");
    assert!(error.to_string().contains("usage_unknown"), "{error}");
    assert_eq!(model_calls.load(Ordering::SeqCst), 1);
    let record = session
        .subagent_status(&child.session_id)
        .await
        .expect("status");
    assert!(record.usage_unknown);
    assert_eq!(record.usage.model_calls, 1);
    let audit = store.list_audit(&child.session_id).await.expect("audit");
    assert!(
        audit
            .iter()
            .any(|event| event.kind == AuditEventKind::SubAgentBudgetExceeded)
    );
    assert!(session.run_subagent(&child.session_id).await.is_err());
    assert_eq!(model_calls.load(Ordering::SeqCst), 1);

    let wall_store = Arc::new(MemoryExecutionStore::new());
    let wall_clock = Arc::new(ManualClock::new(1_000));
    let wall_model_calls = Arc::new(AtomicUsize::new(0));
    let wall_model = Arc::new(FnModel::new({
        let calls = Arc::clone(&wall_model_calls);
        move |_messages: &[Message]| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(Message::assistant("too late"))
        }
    }));
    let wall_budgets = SubAgentBudgets {
        max_time_ms: Some(50),
        max_tokens: None,
        ..SubAgentBudgets::default()
    };
    let agent = compile_agent(
        parent_model(),
        Arc::clone(&wall_store) as Arc<dyn ExecutionStore>,
        wall_store.checkpoint_reader(),
        wall_clock.clone(),
        PolicyEngine::new(),
        false,
        vec![worker_spec(
            "wall-worker",
            wall_model,
            ToolRegistry::new(),
            wall_budgets.clone(),
        )],
    );
    let session = SessionManager::new(agent, None).open("parent-wall");
    session
        .grant_subagent_creation(grant("parent-wall", "wall-worker", 2, 2, wall_budgets))
        .await
        .expect("grant");
    let child = session
        .create_subagent("wall-worker", Some("go"))
        .await
        .expect("child");
    wall_clock.advance(50);
    let error = session
        .run_subagent(&child.session_id)
        .await
        .expect_err("wall time");
    assert!(error.to_string().contains("wall time"), "{error}");
    assert_eq!(wall_model_calls.load(Ordering::SeqCst), 0);
    assert!(
        wall_store
            .list_audit(&child.session_id)
            .await
            .expect("audit")
            .iter()
            .any(|event| event.kind == AuditEventKind::SubAgentBudgetExceeded)
    );
}

struct SlowTool {
    calls: Arc<AtomicUsize>,
    started: Arc<Barrier>,
    release: Arc<Barrier>,
}

#[async_trait]
impl Tool for SlowTool {
    fn name(&self) -> &str {
        "slow_tool"
    }

    fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor::with_effects("slow_tool", "slow", vec![Effect::Read])
    }

    async fn call(&self, _arguments: Value) -> Result<Value> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.wait().await;
        self.release.wait().await;
        Ok(json!("slow done"))
    }
}

#[tokio::test]
async fn cancel_blocks_new_calls_and_started_tools_are_not_replayed() {
    let store = Arc::new(MemoryExecutionStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let slow_tool = SlowTool {
        calls: Arc::clone(&calls),
        started: Arc::clone(&started),
        release: Arc::clone(&release),
    };
    let model = Arc::new(FnModel::new(|messages: &[Message]| {
        let tool_results = messages
            .iter()
            .filter(|message| matches!(message, Message::Tool { .. }))
            .count();
        Ok(if tool_results == 0 {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new("c1", "slow_tool", json!({}))],
            )
        } else {
            Message::assistant("should not reach")
        })
    }));
    let agent = compile_agent(
        parent_model(),
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        store.checkpoint_reader(),
        clock,
        PolicyEngine::new(),
        false,
        vec![worker_spec(
            "slow",
            model,
            ToolRegistry::new().with_tool(slow_tool),
            SubAgentBudgets::default(),
        )],
    );
    let session = SessionManager::new(agent, None).open("parent-cancel");
    session
        .grant_subagent_creation(grant(
            "parent-cancel",
            "slow",
            4,
            2,
            SubAgentBudgets::default(),
        ))
        .await
        .expect("grant");
    let child = session
        .create_subagent("slow", Some("run slow"))
        .await
        .expect("child");
    let run_session = session.clone();
    let run_child = child.session_id.clone();
    let handle = tokio::spawn(async move { run_session.run_subagent(&run_child).await });
    started.wait().await;
    let cancelled = session
        .cancel_subagent(&child.session_id)
        .await
        .expect("cancel");
    assert_eq!(cancelled.status, SubAgentSessionStatus::Cancelled);
    assert!(cancelled.cancelled_at_ms.is_some());
    let error = tokio::time::timeout(std::time::Duration::from_secs(2), handle)
        .await
        .expect("cancel must stop awaited child future promptly")
        .expect("join")
        .expect_err("run stops after cancel");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled, "{error}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let follow = session
        .follow_up_subagent(&child.session_id, "later")
        .await
        .expect_err("cancelled cannot accept messages");
    assert!(matches!(follow, GraphError::PolicyDenied(_)));
    let rerun = session
        .run_subagent(&child.session_id)
        .await
        .expect_err("cancelled cannot run");
    assert!(matches!(rerun, GraphError::PolicyDenied(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let journal = store
        .list_executions(&child.session_id)
        .await
        .expect("journal");
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0].tool_name, "slow_tool");
    let child_audit = store.list_audit(&child.session_id).await.expect("audit");
    assert!(child_audit.iter().any(|event| {
        event.kind == AuditEventKind::ExecutionStarted
            && event.tool_name.as_deref() == Some("slow_tool")
    }));
    let parent_audit = session.audit().await.expect("parent audit");
    assert!(
        parent_audit
            .iter()
            .any(|event| event.kind == AuditEventKind::SubAgentCancelled)
    );
    let closed = session
        .close_subagent(&child.session_id)
        .await
        .expect("close cancelled session");
    assert_eq!(closed.status, SubAgentSessionStatus::Closed);
    assert!(closed.closed_at_ms.is_some());
    assert!(
        session
            .audit()
            .await
            .expect("audit")
            .iter()
            .any(|event| { event.kind == AuditEventKind::SubAgentClosed })
    );
}

#[tokio::test]
async fn started_child_tool_blocks_replay_until_reconciled() {
    let store = Arc::new(MemoryExecutionStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    let read_calls = Arc::new(AtomicUsize::new(0));
    let model = Arc::new(FnModel::new(|messages: &[Message]| {
        let tool_results = messages
            .iter()
            .filter(|message| matches!(message, Message::Tool { .. }))
            .count();
        Ok(if tool_results == 0 {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new("c1", "read_tool", json!({}))],
            )
        } else {
            Message::assistant("after recover")
        })
    }));
    let agent = compile_agent(
        parent_model(),
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        store.checkpoint_reader(),
        clock,
        PolicyEngine::new(),
        false,
        vec![worker_spec(
            "worker",
            model,
            ToolRegistry::new().with_tool(read_tool(Arc::clone(&read_calls))),
            SubAgentBudgets::default(),
        )],
    );
    let session = SessionManager::new(agent, None).open("parent-unknown");
    session
        .grant_subagent_creation(grant(
            "parent-unknown",
            "worker",
            2,
            2,
            SubAgentBudgets::default(),
        ))
        .await
        .expect("grant");
    let child = session
        .create_subagent("worker", Some("go"))
        .await
        .expect("child");
    let identity = ExecutionIdentity {
        session_id: child.session_id.clone(),
        submission_id: "old-sub".into(),
        attempt_id: "attempt-1".into(),
        tool_call_index: 0,
        call_id: "old-call".into(),
    };
    let mut started = nano_runtime::ToolExecution::proposed(&identity, "read_tool", "hash", 1_000);
    started.state = ToolExecutionState::Started;
    started.started_at_ms = Some(1_000);
    store
        .insert_execution(started)
        .await
        .expect("insert started");
    let blocked = session
        .run_subagent(&child.session_id)
        .await
        .expect_err("started child tool blocks replay");
    assert_eq!(blocked.error_code(), ErrorCode::UnknownOutcome);
    assert_eq!(read_calls.load(Ordering::SeqCst), 0);
    let unknown = session
        .reconcile(ReconcileRequest {
            execution_id: identity.execution_id(),
            outcome: ReconcileOutcome::Failed,
            result_summary: None,
            reason: "never completed".into(),
            actor: Principal::default(),
        })
        .await
        .expect("reconcile child execution");
    assert_eq!(unknown.state, ToolExecutionState::Reconciled);
    let result = session
        .run_subagent(&child.session_id)
        .await
        .expect("run after reconcile");
    assert_eq!(result.response, "after recover");
    assert_eq!(read_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn tool_call_budget_is_audited_and_traced() {
    let store = Arc::new(MemoryExecutionStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    let read_calls = Arc::new(AtomicUsize::new(0));
    let model = Arc::new(FnModel::new(|_messages: &[Message]| {
        Ok(Message::assistant_with_tool_calls(
            "",
            vec![
                ToolCall::new("c1", "read_tool", json!({})),
                ToolCall::new("c2", "read_tool", json!({})),
            ],
        ))
    }));
    let budgets = SubAgentBudgets {
        max_model_calls: 4,
        max_tool_calls: 1,
        max_tokens: None,
        max_time_ms: None,
        ..SubAgentBudgets::default()
    };
    let agent = compile_agent(
        parent_model(),
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        store.checkpoint_reader(),
        clock,
        PolicyEngine::new(),
        false,
        vec![worker_spec(
            "worker",
            model,
            ToolRegistry::new().with_tool(read_tool(Arc::clone(&read_calls))),
            budgets.clone(),
        )],
    );
    let session = SessionManager::new(agent, None).open("parent-tool-budget");
    session
        .grant_subagent_creation(grant("parent-tool-budget", "worker", 2, 2, budgets))
        .await
        .expect("grant");
    let child = session
        .create_subagent("worker", Some("go"))
        .await
        .expect("child");
    let error = session
        .run_subagent(&child.session_id)
        .await
        .expect_err("tool budget");
    assert!(error.to_string().contains("max_tool_calls"));
    assert_eq!(read_calls.load(Ordering::SeqCst), 1);
    let record = session
        .subagent_status(&child.session_id)
        .await
        .expect("status");
    assert_eq!(record.usage.tool_calls, 1);
    assert!(
        store
            .list_audit(&child.session_id)
            .await
            .expect("audit")
            .iter()
            .any(|event| event.kind == AuditEventKind::SubAgentBudgetExceeded)
    );
}

#[tokio::test]
async fn parent_child_trace_includes_child_model_and_tool_events() {
    let store = Arc::new(MemoryExecutionStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    let parent_steps = Arc::new(AtomicUsize::new(0));
    let parent_model = Arc::new(FnModel::new({
        let steps = Arc::clone(&parent_steps);
        move |_messages: &[Message]| {
            let step = steps.fetch_add(1, Ordering::SeqCst);
            Ok(if step == 0 {
                Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new(
                        "task-1",
                        "task",
                        json!({ "subagent_type": "worker", "prompt": "go" }),
                    )],
                )
            } else {
                Message::assistant("parent finished")
            })
        }
    }));
    let child_steps = Arc::new(AtomicUsize::new(0));
    let read_calls = Arc::new(AtomicUsize::new(0));
    let child_model = Arc::new(FnModel::new({
        let steps = Arc::clone(&child_steps);
        move |messages: &[Message]| {
            let step = steps.fetch_add(1, Ordering::SeqCst);
            let tool_results = messages
                .iter()
                .filter(|message| matches!(message, Message::Tool { .. }))
                .count();
            Ok(if step == 0 || tool_results == 0 {
                Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new("child-c1", "read_tool", json!({}))],
                )
            } else {
                Message::assistant("child finished")
            })
        }
    }));
    let policy = allow_tool("task");
    let agent = compile_agent(
        parent_model,
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        store.checkpoint_reader(),
        clock,
        policy,
        false,
        vec![worker_spec(
            "worker",
            child_model,
            ToolRegistry::new().with_tool(read_tool(Arc::clone(&read_calls))),
            SubAgentBudgets::default(),
        )],
    );
    let session = SessionManager::new(agent, None).open("trace-parent");
    session
        .grant_subagent_creation(grant(
            "trace-parent",
            "worker",
            2,
            2,
            SubAgentBudgets::default(),
        ))
        .await
        .expect("grant");
    let state = session.send("delegate").await.expect("send");
    assert!(state.messages.iter().any(|record| {
        matches!(
            &record.message,
            Message::Tool { name, content, .. }
                if name == "task" && content == "child finished"
        )
    }));
    assert_eq!(read_calls.load(Ordering::SeqCst), 1);
    let trace = session.trace().await.expect("parent trace");
    let subagent = trace
        .iter()
        .find(|event| event.kind == TraceEventKind::Subagent)
        .expect("subagent event");
    let tool_event = trace
        .iter()
        .find(|event| event.kind == TraceEventKind::Tool && event.name == "task")
        .expect("task tool event");
    assert_eq!(
        subagent.parent_event_id.as_deref(),
        Some(tool_event.event_id.as_str())
    );
    let tree = session.trace_tree().await.expect("trace tree");
    let task_node = tree
        .iter()
        .find(|node| node.event.event_id == tool_event.event_id)
        .expect("task root");
    let subagent_node = task_node
        .children
        .iter()
        .find(|node| node.event.event_id == subagent.event_id)
        .expect("subagent child");
    assert!(
        subagent_node
            .children
            .iter()
            .any(|node| node.event.kind == TraceEventKind::Model)
    );
    let child_tool = subagent_node
        .children
        .iter()
        .find(|node| node.event.kind == TraceEventKind::Tool && node.event.name == "read_tool")
        .expect("child tool event");
    assert_ne!(child_tool.event.session_id, "trace-parent");
    assert_eq!(
        child_tool.event.parent_event_id.as_deref(),
        Some(subagent.event_id.as_str())
    );
    let children = session.list_subagents().await.expect("children");
    assert_eq!(children.len(), 1);
    let child_events = session
        .subagent_trace(&children[0].session_id)
        .await
        .expect("child trace");
    assert!(
        child_events
            .iter()
            .any(|event| event.kind == TraceEventKind::Tool && event.name == "read_tool")
    );
    let child_audit = store
        .list_audit(&children[0].session_id)
        .await
        .expect("audit");
    assert!(child_audit.iter().any(|event| {
        event.kind == AuditEventKind::ExecutionFinished
            && event.tool_name.as_deref() == Some("read_tool")
            && event.decision == "committed"
    }));
}
