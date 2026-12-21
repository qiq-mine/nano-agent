//! Independent execution trace: usage unknown/zero, tree nesting, persistence.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use nano_checkpoint::MemorySaver;
use nano_prebuilt::{
    ChatModel, FnModel, Message, ModelContext, ModelOutput, ModelUsage, ProviderDiagnostics,
    ProviderUsageState, ToolCall, ToolRegistry,
};
use nano_runtime::{
    ExecutionStore, MemoryExecutionStore, PolicyEngine, PolicyRule, PolicyRuleDecision, Principal,
    SessionManager, SqliteExecutionStore, SubAgentBudgets, SubAgentCreationGrant, SubAgentSpec,
    TraceEvent, TraceEventKind, TraceStatus, TraceTreeNode, TraceUsage, UsageTotals,
    build_trace_tree, create_deep_agent,
};
use nano_types::Result;

struct TraceModel {
    calls: AtomicUsize,
}

impl TraceModel {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl ChatModel for TraceModel {
    async fn invoke(&self, _messages: &[Message]) -> Result<Message> {
        Ok(Message::assistant("subagent fallback"))
    }

    async fn invoke_response(
        &self,
        _messages: &[Message],
        _ctx: &ModelContext<'_>,
    ) -> Result<ModelOutput> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        if index == 0 {
            let mut output = ModelOutput::new(Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new(
                    "call-task",
                    "task",
                    serde_json::json!({ "subagent_type": "worker", "prompt": "do it" }),
                )],
            ));
            output.usage = Some(ModelUsage {
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                raw: None,
            });
            output.finish_reason = Some("tool_calls".into());
            output.model = Some("test-model-response".into());
            output.id = Some("req-1".into());
            output.provider_diagnostics = Some(ProviderDiagnostics {
                provider: "test-provider".into(),
                model: "test-model-response".into(),
                request_id: Some("req-1".into()),
                attempt: 2,
                status_code: Some(200),
                retryable: false,
                latency_ms: 7,
                finish_reason: Some("tool_calls".into()),
                usage_state: ProviderUsageState::Known,
                error_code: None,
                error_message: None,
            });
            Ok(output)
        } else {
            let mut output = ModelOutput::new(Message::assistant("done"));
            output.finish_reason = Some("stop".into());
            output.provider_diagnostics = Some(ProviderDiagnostics {
                provider: "test-provider".into(),
                model: "test-model".into(),
                request_id: Some(format!("req-{index}")),
                attempt: 1,
                status_code: Some(200),
                retryable: false,
                latency_ms: 3,
                finish_reason: Some("stop".into()),
                usage_state: ProviderUsageState::Unknown,
                error_code: None,
                error_message: None,
            });
            Ok(output)
        }
    }

    fn definition_provider(&self) -> &str {
        "test-provider"
    }

    fn definition_model_name(&self) -> &str {
        "test-model"
    }
}

fn allow_task() -> PolicyEngine {
    PolicyEngine::new().with_rule(PolicyRule {
        tool: "task".into(),
        effect: None,
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Allow,
    })
}

fn worker_spec() -> SubAgentSpec {
    SubAgentSpec {
        name: "worker".into(),
        description: "worker".into(),
        system_prompt: "work".into(),
        tools: ToolRegistry::new(),
        model: Some(Arc::new(FnModel::new(|_messages: &[Message]| {
            Ok(Message::assistant("worker result"))
        }))),
        max_steps: Some(2),
        budgets: SubAgentBudgets::default(),
    }
}

#[tokio::test]
async fn session_trace_records_model_tool_and_subagent_with_tree_and_filters() {
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(TraceModel::new()))
        .checkpointer(Arc::new(MemorySaver::new()))
        .execution_store(Arc::clone(&store) as Arc<_>)
        .policy(allow_task())
        .with_defaults()
        .subagent(worker_spec())
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent, None).create("trace-session");
    session
        .grant_subagent_creation(SubAgentCreationGrant::new(
            "trace-session",
            vec!["worker".into()],
            4,
            2,
            SubAgentBudgets::default(),
            Principal::default(),
            u64::MAX,
        ))
        .await
        .expect("creation grant");
    session.send("start").await.expect("send");
    let first_submission = session
        .binding()
        .await
        .expect("binding")
        .and_then(|binding| binding.submission_id)
        .expect("submission id");

    let trace = session.trace().await.expect("trace");
    assert_eq!(trace.len(), 4, "expected 2 models, task tool, subagent");
    assert!(
        trace
            .iter()
            .all(|event| event.session_id == "trace-session")
    );
    assert!(
        trace
            .iter()
            .all(|event| event.submission_id.as_deref() == Some(first_submission.as_str()))
    );

    let models: Vec<&TraceEvent> = trace
        .iter()
        .filter(|event| event.kind == TraceEventKind::Model)
        .collect();
    assert_eq!(models.len(), 2);
    let zero_model = models[0];
    assert_eq!(
        zero_model.usage,
        TraceUsage::Known {
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
        }
    );
    assert_ne!(zero_model.usage, TraceUsage::Unknown);
    assert_eq!(zero_model.retry_count, 1);
    assert_eq!(zero_model.status, TraceStatus::Succeeded);
    assert!(zero_model.attempt_id.is_some());
    assert_eq!(zero_model.name, "test-model-response");
    let diagnostics = zero_model.diagnostics.as_ref().expect("diagnostics");
    assert_eq!(diagnostics.provider, "test-provider");
    assert_eq!(diagnostics.model, "test-model-response");
    assert_eq!(diagnostics.attempt, 2);
    assert_eq!(diagnostics.finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(diagnostics.usage_state, ProviderUsageState::Known);
    assert_eq!(zero_model.attributes["provider"], "test-provider");
    assert_eq!(zero_model.attributes["model"], "test-model-response");
    assert_eq!(zero_model.attributes["finish_reason"], "tool_calls");
    assert_eq!(zero_model.attributes["usage_state"], "known");

    let unknown_model = models[1];
    assert_eq!(unknown_model.usage, TraceUsage::Unknown);
    assert_eq!(unknown_model.retry_count, 0);
    let diagnostics = unknown_model.diagnostics.as_ref().expect("diagnostics");
    assert_eq!(diagnostics.usage_state, ProviderUsageState::Unknown);
    assert_eq!(unknown_model.attributes["usage_state"], "unknown");

    let tool = trace
        .iter()
        .find(|event| event.kind == TraceEventKind::Tool && event.name == "task")
        .expect("task tool event");
    assert_eq!(tool.status, TraceStatus::Succeeded);
    assert_eq!(
        tool.attributes["execution_location"],
        "application_callback"
    );
    assert!(tool.attempt_id.is_some());
    assert!(tool.execution_id.is_some());
    assert!(
        tool.attributes
            .get("args_hash")
            .and_then(|value| value.as_str())
            .is_some_and(|hash| !hash.is_empty())
    );

    let subagent = trace
        .iter()
        .find(|event| event.kind == TraceEventKind::Subagent)
        .expect("subagent event");
    assert_eq!(subagent.name, "worker");
    assert_eq!(subagent.status, TraceStatus::Succeeded);
    assert_eq!(
        subagent.parent_event_id.as_deref(),
        Some(tool.event_id.as_str())
    );
    assert_eq!(subagent.attributes["parent_session_id"], "trace-session");
    assert_eq!(subagent.attributes["parent_tool_event_id"], tool.event_id);
    assert_eq!(subagent.attributes["subagent_type"], "worker");
    assert!(subagent.execution_id.is_some());

    let tree = session.trace_tree().await.expect("tree");
    let tool_root = tree
        .iter()
        .find(|node| node.event.event_id == tool.event_id)
        .expect("tool root");
    assert_eq!(tool_root.children.len(), 1);
    assert_eq!(
        tool_root.children[0].event.event_id, subagent.event_id,
        "subagent event must nest under its parent"
    );
    let child_model = tool_root.children[0]
        .children
        .iter()
        .find(|node| node.event.kind == TraceEventKind::Model)
        .expect("child model trace event nests under subagent");
    assert_eq!(
        child_model.event.parent_event_id.as_deref(),
        Some(subagent.event_id.as_str())
    );
    assert_ne!(child_model.event.session_id, "trace-session");

    let filtered = session
        .trace_for_submission(&first_submission)
        .await
        .expect("filtered");
    assert_eq!(filtered.len(), 4);
    let filtered_tree = session
        .trace_tree_for_submission(&first_submission)
        .await
        .expect("filtered tree");
    assert_eq!(filtered_tree.len(), 3);
    assert!(
        session
            .trace_for_submission("missing-submission")
            .await
            .expect("empty")
            .is_empty()
    );

    let usage = session.usage().await.expect("usage");
    assert!(usage.usage_reported);
    assert_eq!(usage.total_tokens, 0);
    assert_eq!(usage.model_calls, 2);

    session.send("again").await.expect("second send");
    let second_submission = session
        .binding()
        .await
        .expect("binding")
        .and_then(|binding| binding.submission_id)
        .expect("submission id");
    assert_ne!(first_submission, second_submission);
    assert_eq!(
        session
            .trace_for_submission(&first_submission)
            .await
            .expect("first")
            .len(),
        4
    );
    let second = session
        .trace_for_submission(&second_submission)
        .await
        .expect("second");
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].kind, TraceEventKind::Model);
    assert_eq!(second[0].usage, TraceUsage::Unknown);
    assert_eq!(session.trace().await.expect("all").len(), 5);
    assert!(!session.audit().await.expect("audit").is_empty());
}

#[test]
fn trace_usage_unknown_is_distinct_from_known_zero_and_legacy_usage_defaults_unknown() {
    let unknown = TraceUsage::from_model_usage(None);
    let zero_usage = ModelUsage {
        prompt_tokens: 0,
        completion_tokens: 0,
        total_tokens: 0,
        raw: None,
    };
    let known_zero = TraceUsage::from_model_usage(Some(&zero_usage));
    assert_eq!(unknown, TraceUsage::Unknown);
    assert_ne!(unknown, known_zero);
    assert_eq!(
        serde_json::to_value(unknown).expect("unknown json"),
        serde_json::json!({ "state": "unknown" })
    );
    assert_eq!(
        serde_json::to_value(known_zero).expect("known json"),
        serde_json::json!({
            "state": "known",
            "prompt_tokens": 0,
            "completion_tokens": 0,
            "total_tokens": 0,
        })
    );
    assert_eq!(
        serde_json::from_value::<TraceUsage>(serde_json::json!({ "state": "unknown" }))
            .expect("roundtrip"),
        TraceUsage::Unknown
    );
    assert_eq!(
        serde_json::from_value::<TraceUsage>(serde_json::json!({
            "state": "known",
            "prompt_tokens": 1,
            "completion_tokens": 2,
            "total_tokens": 3,
        }))
        .expect("roundtrip known"),
        TraceUsage::Known {
            prompt_tokens: 1,
            completion_tokens: 2,
            total_tokens: 3,
        }
    );

    let legacy: UsageTotals = serde_json::from_value(serde_json::json!({
        "prompt_tokens": 0,
        "completion_tokens": 0,
        "total_tokens": 0,
        "model_calls": 1,
        "tool_calls": 0,
    }))
    .expect("legacy totals");
    assert!(!legacy.usage_reported, "legacy snapshots must be unknown");

    let mut totals = UsageTotals::default();
    totals.accumulate(&UsageTotals {
        model_calls: 1,
        ..UsageTotals::default()
    });
    assert!(!totals.usage_reported);
    totals.accumulate(&UsageTotals {
        model_calls: 1,
        usage_reported: true,
        ..UsageTotals::default()
    });
    assert!(totals.usage_reported);
}

#[test]
fn trace_tree_nests_children_and_handles_orphans_and_cycles() {
    let mut root = TraceEvent::started(TraceEventKind::Tool, "task", "s", 10);
    root.status = TraceStatus::Succeeded;
    let mut child = TraceEvent::started(TraceEventKind::Subagent, "worker", "s", 11);
    child.parent_event_id = Some(root.event_id.clone());
    let mut orphan = TraceEvent::started(TraceEventKind::Model, "m", "s", 12);
    orphan.parent_event_id = Some("missing-parent".into());
    let mut cycle_a = TraceEvent::started(TraceEventKind::Model, "a", "s", 13);
    let mut cycle_b = TraceEvent::started(TraceEventKind::Model, "b", "s", 14);
    cycle_a.parent_event_id = Some(cycle_b.event_id.clone());
    cycle_b.parent_event_id = Some(cycle_a.event_id.clone());

    let tree = build_trace_tree(vec![
        child.clone(),
        orphan.clone(),
        cycle_a.clone(),
        cycle_b.clone(),
        root.clone(),
    ]);
    let roots = tree.len();
    assert!(
        roots >= 3,
        "root, orphan, and cycle nodes must remain visible"
    );
    fn count(nodes: &[TraceTreeNode]) -> usize {
        nodes
            .iter()
            .map(|node| 1 + count(&node.children))
            .sum::<usize>()
    }
    assert_eq!(count(&tree), 5, "cycles must not hide or duplicate events");
    let root_node = tree
        .iter()
        .find(|node| node.event.event_id == root.event_id)
        .expect("root node");
    assert_eq!(root_node.children.len(), 1);
    assert_eq!(root_node.children[0].event.event_id, child.event_id);
    assert!(
        tree.iter()
            .any(|node| node.event.event_id == orphan.event_id)
    );
}

fn temp_sqlite(label: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "nano-{label}-{}-{nanos}.sqlite",
        std::process::id()
    ))
}

fn sample_trace_event(session_id: &str) -> TraceEvent {
    let mut event = TraceEvent::started(TraceEventKind::Tool, "read_file", session_id, 100)
        .with_submission("sub-1")
        .with_attempt("attempt-1")
        .with_execution("exec-1");
    event.status = TraceStatus::Succeeded;
    event.duration_ms = Some(5);
    event.attributes = serde_json::json!({
        "execution_location": "application_callback",
        "args_hash": "abc123",
    });
    event
}

#[tokio::test]
async fn sqlite_trace_persists_separately_from_audit_and_is_append_only() {
    let path = temp_sqlite("trace");
    let event = sample_trace_event("s-sqlite");
    {
        let store = SqliteExecutionStore::open(&path).expect("open");
        store.append_trace(event.clone()).await.expect("append");
        assert!(
            store.append_trace(event.clone()).await.is_err(),
            "duplicate event id must be rejected"
        );
        assert!(
            store
                .list_audit("s-sqlite")
                .await
                .expect("audit")
                .is_empty(),
            "trace rows must not leak into the audit ledger"
        );
    }
    let reopened = SqliteExecutionStore::open(&path).expect("reopen");
    let loaded = reopened.list_trace("s-sqlite").await.expect("list");
    assert_eq!(loaded, vec![event]);
    assert!(
        reopened
            .list_audit("s-sqlite")
            .await
            .expect("audit")
            .is_empty()
    );
    let conn = rusqlite::Connection::open(&path).expect("inspect");
    assert!(
        conn.execute(
            "UPDATE nano_agent_trace_events SET payload = '{}' WHERE session_id = 's-sqlite'",
            [],
        )
        .is_err(),
        "trace updates must be rejected"
    );
    assert!(
        conn.execute(
            "DELETE FROM nano_agent_trace_events WHERE session_id = 's-sqlite'",
            [],
        )
        .is_err(),
        "trace deletes must be rejected"
    );
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn postgres_trace_persists_when_configured() {
    let Some(url) = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok() else {
        return;
    };
    let store = nano_runtime::PostgresExecutionStore::connect(&url)
        .await
        .expect("connect postgres");
    let session_id = format!(
        "s-pg-trace-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    );
    let event = sample_trace_event(&session_id);
    store.append_trace(event.clone()).await.expect("append");
    let loaded = store.list_trace(&session_id).await.expect("list");
    assert_eq!(loaded, vec![event]);
    assert!(
        store
            .list_audit(&session_id)
            .await
            .expect("audit")
            .is_empty()
    );
}
