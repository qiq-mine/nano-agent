mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{MOCK_SERVER_BIN, MockHttpServer, mock_stdio_transport};
use nano_mcp::{
    MapCredentialResolver, McpClient, McpHttpConfig, McpServerConfig, McpStdioConfig, McpTransport,
};
use nano_prebuilt::{Effect, FnModel, Message, ToolCall};
use nano_runtime::{
    ExecutionStore, McpMiddleware, MemoryExecutionStore, PolicyEngine, PolicyRule,
    PolicyRuleDecision, SessionManager, ToolExecutionState, TurnIdentity, create_deep_agent,
};
use nano_types::ErrorCode;
use serde_json::json;

fn temp_path(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("nano-mcp-{label}-{nanos}"));
    let _ = std::fs::remove_file(&path);
    path
}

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

fn allow_policy(effect: Effect) -> PolicyEngine {
    PolicyEngine::new().with_rule(PolicyRule {
        tool: "mcp__*".into(),
        effect: Some(effect),
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Allow,
    })
}

fn slow_then_done_model(
    tool_name: &'static str,
) -> FnModel<impl Fn(&[Message]) -> nano_types::Result<Message> + Send + Sync> {
    FnModel::new(move |messages: &[Message]| {
        let saw_tool = messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }));
        Ok(if saw_tool {
            Message::assistant("done")
        } else {
            Message::assistant_with_tool_calls("", vec![ToolCall::new("c1", tool_name, json!({}))])
        })
    })
}

async fn wait_journal_state(
    store: &Arc<MemoryExecutionStore>,
    session_id: &str,
    state: ToolExecutionState,
) {
    wait_until_async(
        || async {
            store
                .list_executions(session_id)
                .await
                .is_ok_and(|records| records.iter().any(|record| record.state == state))
        },
        "journal did not reach expected state",
    )
    .await;
}

#[tokio::test]
async fn stdio_cancel_propagates_and_late_result_is_ignored() {
    let cancel_log = temp_path("stdio-cancel-log");
    let config = McpServerConfig::new(
        "stdio_cancel",
        McpTransport::McpStdio(
            mock_stdio_transport()
                .with_env("NANO_MCP_MOCK_CANCEL_LOG", cancel_log.display().to_string()),
        ),
    )
    .with_allowlist(Some(vec!["slow".into(), "echo".into()]))
    .with_timeout_ms(2_000);
    let toolset = McpClient::new(config, Arc::new(MapCredentialResolver::new()))
        .expect("client")
        .discover()
        .await
        .expect("discover");
    let middleware = McpMiddleware::new(toolset.tools());
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(slow_then_done_model("mcp__stdio_cancel__slow")))
        .middleware(middleware)
        .policy(allow_policy(Effect::Exec))
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent, None).open("mcp-stdio-cancel");
    let handle = session
        .start_send_with_identity("go", TurnIdentity::new().with_run_id("run-mcp-stdio"))
        .await
        .expect("start");
    wait_journal_state(&store, "mcp-stdio-cancel", ToolExecutionState::Started).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(session.cancel_run("run-mcp-stdio"));
    let outcome = tokio::time::timeout(Duration::from_secs(2), handle.wait())
        .await
        .expect("cancel returns promptly");
    let error = outcome.into_result().expect_err("cancelled");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    wait_journal_state(&store, "mcp-stdio-cancel", ToolExecutionState::Unknown).await;
    wait_until_async(
        || async {
            std::fs::read_to_string(&cancel_log)
                .is_ok_and(|contents| contents.contains("cancelled"))
        },
        "stdio transport did not receive notifications/cancelled",
    )
    .await;

    let echo = toolset
        .tools()
        .into_iter()
        .find(|tool| tool.name().ends_with("__echo"))
        .expect("echo tool");
    let echoed = echo
        .call(json!({ "text": "after-late-slow" }))
        .await
        .expect("echo must work after stale slow response is ignored");
    assert_eq!(echoed["structuredContent"]["text"], "after-late-slow");
    toolset.close().await.expect("close");
    let _ = std::fs::remove_file(cancel_log);
}

#[tokio::test]
async fn http_cancel_propagates_and_late_result_is_ignored() {
    let cancel_log = temp_path("http-cancel-log");
    let log_str = cancel_log.display().to_string();
    let server =
        MockHttpServer::start_with_env(None, &[("NANO_MCP_MOCK_CANCEL_LOG", log_str.as_str())])
            .await;
    let config = McpServerConfig::new(
        "http_cancel",
        McpTransport::McpHttp(
            McpHttpConfig::new(server.url.clone()).with_network_allowlist("127.0.0.1"),
        ),
    )
    .with_allowlist(Some(vec!["slow".into(), "echo".into()]))
    .with_timeout_ms(2_000);
    let toolset = McpClient::new(config, Arc::new(MapCredentialResolver::new()))
        .expect("client")
        .discover()
        .await
        .expect("discover");
    let middleware = McpMiddleware::new(toolset.tools());
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(slow_then_done_model("mcp__http_cancel__slow")))
        .middleware(middleware)
        .policy(allow_policy(Effect::Egress))
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent, None).open("mcp-http-cancel");
    let handle = session
        .start_send_with_identity("go", TurnIdentity::new().with_run_id("run-mcp-http"))
        .await
        .expect("start");
    wait_journal_state(&store, "mcp-http-cancel", ToolExecutionState::Started).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(session.cancel_run("run-mcp-http"));
    let outcome = tokio::time::timeout(Duration::from_secs(2), handle.wait())
        .await
        .expect("cancel returns promptly");
    let error = outcome.into_result().expect_err("cancelled");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    wait_journal_state(&store, "mcp-http-cancel", ToolExecutionState::Unknown).await;
    wait_until_async(
        || async {
            std::fs::read_to_string(&cancel_log)
                .is_ok_and(|contents| contents.contains("cancelled"))
        },
        "http transport did not receive notifications/cancelled",
    )
    .await;

    let echo = toolset
        .tools()
        .into_iter()
        .find(|tool| tool.name().ends_with("__echo"))
        .expect("echo tool");
    let echoed = echo
        .call(json!({ "text": "after-http-cancel" }))
        .await
        .expect("echo must work after cancelled http request");
    assert_eq!(echoed["structuredContent"]["text"], "after-http-cancel");
    toolset.close().await.expect("close");
    let _ = std::fs::remove_file(cancel_log);
}

#[tokio::test]
async fn stdio_timeout_sends_cancel_and_ignores_late_result() {
    let cancel_log = temp_path("stdio-timeout-log");
    let config = McpServerConfig::new(
        "stdio_timeout",
        McpTransport::McpStdio(
            mock_stdio_transport()
                .with_env("NANO_MCP_MOCK_CANCEL_LOG", cancel_log.display().to_string()),
        ),
    )
    .with_allowlist(Some(vec!["slow".into(), "echo".into()]))
    .with_timeout_ms(50);
    let toolset = McpClient::new(config, Arc::new(MapCredentialResolver::new()))
        .expect("client")
        .discover()
        .await
        .expect("discover");
    let slow = toolset
        .tools()
        .into_iter()
        .find(|tool| tool.name().ends_with("__slow"))
        .expect("slow tool");
    let error = slow
        .call(json!({}))
        .await
        .expect_err("slow call should time out");
    assert_eq!(error.error_code(), ErrorCode::NodeTimeout);
    wait_until_async(
        || async {
            std::fs::read_to_string(&cancel_log).is_ok_and(|contents| contents.contains("timeout"))
        },
        "stdio timeout did not send cancellation notification",
    )
    .await;
    let echo = toolset
        .tools()
        .into_iter()
        .find(|tool| tool.name().ends_with("__echo"))
        .expect("echo tool");
    let echoed = echo
        .call(json!({ "text": "after-timeout" }))
        .await
        .expect("echo must work after timed-out slow call");
    assert_eq!(echoed["structuredContent"]["text"], "after-timeout");
    toolset.close().await.expect("close");
    let _ = std::fs::remove_file(cancel_log);
}

#[tokio::test]
async fn http_close_aborts_inflight_request_and_fails_closed() {
    let server = MockHttpServer::start(None).await;
    let config = McpServerConfig::new(
        "http_close",
        McpTransport::McpHttp(
            McpHttpConfig::new(server.url.clone()).with_network_allowlist("127.0.0.1"),
        ),
    )
    .with_allowlist(Some(vec!["slow".into(), "echo".into()]))
    .with_timeout_ms(2_000);
    let toolset = McpClient::new(config, Arc::new(MapCredentialResolver::new()))
        .expect("client")
        .discover()
        .await
        .expect("discover");
    let tools = toolset.tools();
    let slow = tools
        .iter()
        .find(|tool| tool.name().ends_with("__slow"))
        .cloned()
        .expect("slow tool");
    let echo = tools
        .iter()
        .find(|tool| tool.name().ends_with("__echo"))
        .cloned()
        .expect("echo tool");
    let call = tokio::spawn(async move { slow.call(json!({})).await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    toolset.close().await.expect("close");
    let error = tokio::time::timeout(Duration::from_secs(1), call)
        .await
        .expect("close aborts in-flight HTTP request")
        .expect("join")
        .expect_err("closed transport request must fail");
    assert!(error.to_string().contains("closed"), "{error}");
    let closed = echo
        .call(json!({ "text": "closed" }))
        .await
        .expect_err("closed HTTP transport must fail closed");
    assert!(closed.to_string().contains("closed"), "{closed}");
}

#[tokio::test]
async fn stdio_close_and_drop_kill_and_reap_child_process() {
    let pid_file = temp_path("stdio-close-pid");
    let script = format!(
        "echo $$ > '{}'; exec '{}'",
        pid_file.display(),
        MOCK_SERVER_BIN
    );
    let config = McpServerConfig::new(
        "stdio_close",
        McpTransport::McpStdio(McpStdioConfig::new("sh").with_arg("-c").with_arg(script)),
    )
    .with_allowlist(Some(vec!["slow".into()]))
    .with_timeout_ms(2_000);
    let toolset = McpClient::new(config, Arc::new(MapCredentialResolver::new()))
        .expect("client")
        .discover()
        .await
        .expect("discover");
    wait_until_async(
        || async {
            std::fs::read_to_string(&pid_file).is_ok_and(|contents| !contents.trim().is_empty())
        },
        "stdio mock server did not write pid",
    )
    .await;
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("pid")
        .trim()
        .parse()
        .expect("numeric pid");
    let slow = toolset
        .tools()
        .into_iter()
        .find(|tool| tool.name().ends_with("__slow"))
        .expect("slow tool");
    let call = tokio::spawn(async move { slow.call(json!({})).await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    toolset.close().await.expect("close");
    let error = tokio::time::timeout(Duration::from_secs(1), call)
        .await
        .expect("close aborts in-flight stdio request")
        .expect("join")
        .expect_err("closed transport request must fail");
    assert!(!error.to_string().is_empty());
    wait_until_async(
        || async { !std::path::Path::new(&format!("/proc/{pid}")).exists() },
        "stdio child must be killed and reaped on close",
    )
    .await;

    let drop_pid_file = temp_path("stdio-drop-pid");
    let script = format!(
        "echo $$ > '{}'; exec '{}'",
        drop_pid_file.display(),
        MOCK_SERVER_BIN
    );
    let config = McpServerConfig::new(
        "stdio_drop",
        McpTransport::McpStdio(McpStdioConfig::new("sh").with_arg("-c").with_arg(script)),
    )
    .with_allowlist(Some(vec!["echo".into()]));
    let toolset = McpClient::new(config, Arc::new(MapCredentialResolver::new()))
        .expect("client")
        .discover()
        .await
        .expect("discover");
    wait_until_async(
        || async {
            std::fs::read_to_string(&drop_pid_file)
                .is_ok_and(|contents| !contents.trim().is_empty())
        },
        "stdio drop mock server did not write pid",
    )
    .await;
    let pid: u32 = std::fs::read_to_string(&drop_pid_file)
        .expect("pid")
        .trim()
        .parse()
        .expect("numeric pid");
    let tools = toolset.tools();
    drop(toolset);
    drop(tools);
    wait_until_async(
        || async { !std::path::Path::new(&format!("/proc/{pid}")).exists() },
        "dropped stdio transport must kill and reap child",
    )
    .await;
    let _ = std::fs::remove_file(pid_file);
    let _ = std::fs::remove_file(drop_pid_file);
}
