//! R05a: tool boundary and HostExec cancellation/commit guard coverage.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use nano_engine::NodeResult;
use nano_graph::{CompileOptions, StateGraph};
use nano_prebuilt::{
    ChatState, Effect, FnModel, Message, Tool, ToolCall, ToolContext, ToolDescriptor, ToolNode,
    ToolOutput, ToolRegistry,
};
use nano_runtime::{
    Backend, ExecutionStore, HostExecBackend, LocalFsBackend, MemoryExecutionStore, Middleware,
    PolicyEngine, PolicyRule, PolicyRuleDecision, SessionManager, StoreToolJournal,
    ToolExecutionState, ToolGate, TurnIdentity, create_deep_agent,
};
use nano_stream::CancellationToken;
use nano_types::constants::{END, START};
use nano_types::{ErrorCode, GraphError, Result, RunnableConfig};
use serde_json::{Value, json};
use tokio::sync::Notify;

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("nano-runtime-{label}-{nanos}"));
    std::fs::create_dir_all(&path).expect("temp dir");
    path
}

async fn wait_until_async<F, Fut>(mut condition: F, message: &str)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !condition().await {
        assert!(tokio::time::Instant::now() < deadline, "{message}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

struct SlowTool {
    calls: Arc<AtomicUsize>,
    started: Arc<Notify>,
    dropped: Arc<AtomicUsize>,
}

impl Drop for SlowToolDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct SlowToolDrop(Arc<AtomicUsize>);

#[async_trait]
impl Tool for SlowTool {
    fn name(&self) -> &str {
        "slow_tool"
    }

    fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor::with_effects("slow_tool", "slow", vec![Effect::Read])
    }

    async fn call(&self, _arguments: Value) -> Result<Value> {
        Err(GraphError::Internal("slow_tool requires context".into()))
    }

    async fn call_with_context(
        &self,
        _arguments: Value,
        ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let _guard = SlowToolDrop(Arc::clone(&self.dropped));
        self.started.notify_one();
        ctx.cancel_token().cancelled().await;
        Err(GraphError::NodeCancelled {
            node: ctx.node.to_string(),
        })
    }
}

struct CancelOnReturnTool {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for CancelOnReturnTool {
    fn name(&self) -> &str {
        "cancel_on_return"
    }

    fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor::with_effects("cancel_on_return", "side effect", vec![Effect::Read])
    }

    async fn call(&self, _arguments: Value) -> Result<Value> {
        Ok(json!("side-effect"))
    }

    async fn call_with_context(
        &self,
        _arguments: Value,
        ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        ctx.cancel_token().cancel();
        Ok(ToolOutput::ok(json!("side-effect")))
    }
}

struct CancelBeforeTool;

#[async_trait]
impl Middleware for CancelBeforeTool {
    fn name(&self) -> &str {
        "cancel-before-tool"
    }

    async fn before_tool(
        &self,
        ctx: &ToolContext<'_>,
        _call: &mut ToolCall,
    ) -> NodeResult<ToolGate> {
        ctx.cancel_token().cancel();
        Ok(ToolGate::Proceed)
    }
}

fn one_tool_model(
    name: &'static str,
) -> FnModel<impl Fn(&[Message]) -> Result<Message> + Send + Sync> {
    FnModel::new(move |messages: &[Message]| {
        let saw_tool = messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }));
        Ok(if saw_tool {
            Message::assistant("done")
        } else {
            Message::assistant_with_tool_calls("", vec![ToolCall::new("c1", name, json!({}))])
        })
    })
}

fn allow_execute() -> PolicyEngine {
    PolicyEngine::new().with_rule(PolicyRule {
        tool: "execute".into(),
        effect: None,
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Allow,
    })
}

#[tokio::test]
async fn cancel_before_tool_start_marks_cancelled_and_skips_side_effect() {
    let calls = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(one_tool_model("cancel_on_return")))
        .tools(ToolRegistry::new().with_tool(CancelOnReturnTool {
            calls: Arc::clone(&calls),
        }))
        .policy(PolicyEngine::new())
        .middleware(CancelBeforeTool)
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent, None).open("tool-cancel-before");
    let error = session
        .send_with_identity("go", TurnIdentity::new().with_run_id("run-before"))
        .await
        .expect_err("cancelled before tool start");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    assert_eq!(calls.load(Ordering::SeqCst), 0, "tool must not start");
    let records = store
        .list_executions("tool-cancel-before")
        .await
        .expect("journal");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].state, ToolExecutionState::Cancelled);
    let binding = session.binding().await.expect("binding");
    assert!(
        binding
            .as_ref()
            .is_none_or(|binding| binding.completed_turns.is_empty())
    );
}

#[tokio::test]
async fn started_tool_cancel_marks_unknown_and_does_not_commit() {
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(one_tool_model("slow_tool")))
        .tools(ToolRegistry::new().with_tool(SlowTool {
            calls: Arc::clone(&calls),
            started: Arc::clone(&started),
            dropped: Arc::clone(&dropped),
        }))
        .policy(PolicyEngine::new())
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent, None).open("tool-cancel-started");
    let handle = session
        .start_send_with_identity("go", TurnIdentity::new().with_run_id("run-started"))
        .await
        .expect("start");
    started.notified().await;
    assert!(session.cancel_run("run-started"));
    let outcome = tokio::time::timeout(Duration::from_secs(2), handle.wait())
        .await
        .expect("cancel returns promptly");
    let error = outcome.into_result().expect_err("cancelled");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(dropped.load(Ordering::SeqCst), 1, "tool future dropped");
    wait_until_async(
        || async {
            store
                .list_executions("tool-cancel-started")
                .await
                .is_ok_and(|records| {
                    records
                        .iter()
                        .any(|record| record.state == ToolExecutionState::Unknown)
                })
        },
        "started tool journal must become unknown",
    )
    .await;
    let records = store
        .list_executions("tool-cancel-started")
        .await
        .expect("journal");
    assert!(
        records
            .iter()
            .all(|record| record.state != ToolExecutionState::Committed)
    );
    let binding = session.binding().await.expect("binding");
    assert!(
        binding
            .as_ref()
            .is_none_or(|binding| binding.completed_turns.is_empty())
    );
}

#[tokio::test]
async fn started_tool_commit_guard_does_not_commit_result_after_cancel() {
    let calls = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(one_tool_model("cancel_on_return")))
        .tools(ToolRegistry::new().with_tool(CancelOnReturnTool {
            calls: Arc::clone(&calls),
        }))
        .policy(PolicyEngine::new())
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent, None).open("tool-commit-guard");
    let error = session
        .send_with_identity("go", TurnIdentity::new().with_run_id("run-guard"))
        .await
        .expect_err("commit guard must cancel");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let records = store
        .list_executions("tool-commit-guard")
        .await
        .expect("journal");
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].state,
        ToolExecutionState::Unknown,
        "started tool must not commit after cancel"
    );
    let state = session.state().await.expect("state");
    assert!(
        state
            .messages
            .iter()
            .all(|record| !matches!(record.message, Message::Tool { .. })),
        "cancelled tool result must not enter state"
    );
}

#[tokio::test]
async fn tool_node_cancel_marks_unknown_and_unknown_is_not_replayed() {
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(MemoryExecutionStore::new());
    let journal = Arc::new(StoreToolJournal::new(
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        Arc::new(nano_runtime::SystemClock),
    ));
    let compiled = StateGraph::<ChatState>::new()
        .add_node_spec(
            ToolNode::new(ToolRegistry::new().with_tool(SlowTool {
                calls: Arc::clone(&calls),
                started: Arc::clone(&started),
                dropped: Arc::clone(&dropped),
            }))
            .with_journal(journal)
            .into_spec("tools"),
        )
        .add_edge(START, "tools")
        .add_edge("tools", END)
        .compile(CompileOptions::new())
        .expect("compile");
    let config = RunnableConfig::new().with_thread_id("toolnode-cancel");
    let input = json!({
        "messages": [Message::assistant_with_tool_calls(
            "",
            vec![ToolCall::new("c1", "slow_tool", json!({}))],
        )]
    });
    let token = CancellationToken::new();
    let task = {
        let compiled = compiled.clone();
        let config = config.clone();
        let input = input.clone();
        let token = token.clone();
        tokio::spawn(async move { compiled.invoke_with_cancel(input, &config, &token).await })
    };
    started.notified().await;
    token.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("cancel returns")
        .expect("join")
        .expect_err("cancelled");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    wait_until_async(
        || async {
            store
                .list_executions("toolnode-cancel")
                .await
                .is_ok_and(|records| {
                    records
                        .iter()
                        .any(|record| record.state == ToolExecutionState::Unknown)
                })
        },
        "ToolNode journal must become unknown",
    )
    .await;

    let replayed = compiled
        .invoke(input, &config)
        .await
        .expect("second invoke");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "unknown ToolNode call must not replay"
    );
    let tool_message = replayed["messages"]
        .as_array()
        .and_then(|messages| messages.last())
        .expect("tool message");
    assert_eq!(
        tool_message["content"]["error_code"],
        json!("UNKNOWN_OUTCOME")
    );
}

#[tokio::test]
async fn host_exec_cancel_kills_and_reaps_child_and_marks_unknown() {
    let root = temp_dir("exec-cancel");
    let pid_file = root.join("child.pid");
    let backend = Arc::new(
        LocalFsBackend::new(&root)
            .expect("backend")
            .with_exec_enabled(true),
    );
    let store = Arc::new(MemoryExecutionStore::new());
    let script = format!("echo $$ > '{}'; exec sleep 30", pid_file.display());
    let model = FnModel::new(move |messages: &[Message]| {
        let saw_tool = messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }));
        Ok(if saw_tool {
            Message::assistant("done")
        } else {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new(
                    "t-exec",
                    "execute",
                    json!({
                        "command": script,
                        "shell": true,
                        "timeout_ms": 30_000
                    }),
                )],
            )
        })
    });
    let agent = create_deep_agent(Arc::new(model))
        .backend(Arc::clone(&backend) as Arc<dyn Backend>)
        .host_exec(backend)
        .policy(allow_execute())
        .with_defaults()
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent, None).open("host-exec-cancel");
    let handle = session
        .start_send_with_identity("go", TurnIdentity::new().with_run_id("run-exec"))
        .await
        .expect("start");
    wait_until_async(
        || async {
            pid_file.exists()
                && std::fs::read_to_string(&pid_file).is_ok_and(|s| !s.trim().is_empty())
        },
        "child process must write its pid",
    )
    .await;
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("pid")
        .trim()
        .parse()
        .expect("numeric pid");
    assert!(session.cancel_run("run-exec"));
    let outcome = tokio::time::timeout(Duration::from_secs(3), handle.wait())
        .await
        .expect("cancel returns promptly");
    let error = outcome.into_result().expect_err("cancelled");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    wait_until_async(
        || async { !std::path::Path::new(&format!("/proc/{pid}")).exists() },
        "cancelled child must be killed and reaped without zombie",
    )
    .await;
    wait_until_async(
        || async {
            store
                .list_executions("host-exec-cancel")
                .await
                .is_ok_and(|records| {
                    records
                        .iter()
                        .any(|record| record.state == ToolExecutionState::Unknown)
                })
        },
        "started HostExec journal must become unknown",
    )
    .await;
    let records = store
        .list_executions("host-exec-cancel")
        .await
        .expect("journal");
    assert!(
        records
            .iter()
            .all(|record| record.state != ToolExecutionState::Committed)
    );
    let binding = session.binding().await.expect("binding");
    assert!(
        binding
            .as_ref()
            .is_none_or(|binding| binding.completed_turns.is_empty())
    );
}

#[tokio::test]
async fn host_exec_backend_cancel_kills_process_before_spawn_and_in_flight() {
    let root = temp_dir("exec-backend-cancel");
    let pid_file = root.join("child.pid");
    let backend = LocalFsBackend::new(&root)
        .expect("backend")
        .with_exec_enabled(true);
    let already = CancellationToken::new();
    already.cancel();
    let error = backend
        .execute_with_cancel(
            nano_runtime::ExecRequest {
                argv: vec![
                    "sh".into(),
                    "-c".into(),
                    format!("echo $$ > '{}'; sleep 30", pid_file.display()),
                ],
                command: None,
                cwd: None,
                env: Default::default(),
                timeout_ms: Some(30_000),
                shell: false,
            },
            &already,
        )
        .await
        .expect_err("pre-cancelled exec");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    assert!(
        !pid_file.exists(),
        "cancelled exec must not spawn a process"
    );

    let token = CancellationToken::new();
    let cancel = token.clone();
    let script = format!("echo $$ > '{}'; exec sleep 30", pid_file.display());
    let call = tokio::spawn(async move {
        backend
            .execute_with_cancel(
                nano_runtime::ExecRequest {
                    argv: Vec::new(),
                    command: Some(script),
                    cwd: None,
                    env: Default::default(),
                    timeout_ms: Some(30_000),
                    shell: true,
                },
                &cancel,
            )
            .await
    });
    wait_until_async(
        || async {
            pid_file.exists()
                && std::fs::read_to_string(&pid_file).is_ok_and(|s| !s.trim().is_empty())
        },
        "child process must write its pid",
    )
    .await;
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("pid")
        .trim()
        .parse()
        .expect("numeric pid");
    token.cancel();
    let error = tokio::time::timeout(Duration::from_secs(3), call)
        .await
        .expect("exec cancel returns promptly")
        .expect("join")
        .expect_err("cancelled exec");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    wait_until_async(
        || async { !std::path::Path::new(&format!("/proc/{pid}")).exists() },
        "cancelled child must be killed and reaped",
    )
    .await;
}
