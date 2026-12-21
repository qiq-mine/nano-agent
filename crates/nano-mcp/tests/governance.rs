mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{MockHttpServer, mock_stdio_transport};
use nano_checkpoint::MemorySaver;
use nano_mcp::{
    MapCredentialResolver, McpClient, McpCredentialRef, McpHttpConfig, McpServerConfig,
    McpTransport,
};
use nano_prebuilt::{Effect, ExecutionLocation, FnModel, Message, ToolCall, ToolDescriptor};
use nano_runtime::{
    Attendance, ExecutionStore, McpMiddleware, MemoryExecutionStore, PolicyContext, PolicyDecision,
    PolicyEngine, PolicyOrigin, PolicyRule, PolicyRuleDecision, SessionManager, ToolExecutionState,
    TraceEventKind, TraceStatus, create_deep_agent,
};
use nano_types::ErrorCode;
use serde_json::json;

#[test]
fn default_effects_and_unattended_denial_cover_stdio_and_http() {
    let stdio = McpServerConfig::new("stdio_srv", McpTransport::McpStdio(mock_stdio_transport()));
    let stdio_descriptor = stdio
        .descriptor_for("read_thing", "read", json!({ "type": "object" }))
        .expect("stdio descriptor");
    let http = McpServerConfig::new(
        "http_srv",
        McpTransport::McpHttp(
            McpHttpConfig::new("https://example.com/mcp").with_network_allowlist("example.com"),
        ),
    );
    let http_descriptor = http
        .descriptor_for("read_thing", "read", json!({ "type": "object" }))
        .expect("http descriptor");

    assert_eq!(
        stdio_descriptor.execution_location,
        ExecutionLocation::McpStdio
    );
    assert_eq!(stdio_descriptor.effects, vec![Effect::Exec]);
    assert_eq!(
        http_descriptor.execution_location,
        ExecutionLocation::McpHttp
    );
    assert_eq!(http_descriptor.effects, vec![Effect::Egress]);

    let attended = PolicyEngine::new();
    for descriptor in [&stdio_descriptor, &http_descriptor] {
        let evaluation = attended.evaluate_call(
            &ToolCall::new("c1", descriptor.name.clone(), json!({})),
            descriptor,
            &PolicyContext::default(),
        );
        assert!(evaluation.decision.is_ask());
        assert_eq!(evaluation.decision.origin(), PolicyOrigin::DefaultEffect);
    }

    let unattended = PolicyEngine::new().with_attendance(Attendance::Unattended);
    for descriptor in [&stdio_descriptor, &http_descriptor] {
        let evaluation = unattended.evaluate_call(
            &ToolCall::new("c1", descriptor.name.clone(), json!({})),
            descriptor,
            &PolicyContext {
                attendance: Attendance::Unattended,
                ..PolicyContext::default()
            },
        );
        assert!(evaluation.decision.is_deny());
        assert_eq!(evaluation.error_code, Some(ErrorCode::UnattendedAskDenied));
    }

    let explicitly_allowed = PolicyEngine::new().with_rule(PolicyRule {
        tool: "mcp__*".into(),
        effect: Some(Effect::Exec),
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Allow,
    });
    let evaluation = explicitly_allowed.evaluate_call(
        &ToolCall::new("c1", stdio_descriptor.name.clone(), json!({})),
        &stdio_descriptor,
        &PolicyContext::default(),
    );
    assert!(evaluation.decision.is_allow());

    let hard_floor = explicitly_allowed.evaluate_call(
        &ToolCall::new(
            "c1",
            stdio_descriptor.name.clone(),
            json!({ "command": "cat .env" }),
        ),
        &stdio_descriptor,
        &PolicyContext::default(),
    );
    assert!(hard_floor.decision.is_deny());
    assert_eq!(hard_floor.decision.origin(), PolicyOrigin::HardFloor);
    assert_eq!(hard_floor.error_code, Some(ErrorCode::HardFloorDenied));

    let http_allowed = PolicyEngine::new().with_rule(PolicyRule {
        tool: "mcp__*".into(),
        effect: Some(Effect::Egress),
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Allow,
    });
    let evaluation = http_allowed.evaluate_call(
        &ToolCall::new("c1", http_descriptor.name.clone(), json!({})),
        &http_descriptor,
        &PolicyContext::default(),
    );
    assert!(evaluation.decision.is_allow());
}

#[tokio::test]
async fn mcp_middleware_tools_flow_through_policy_journal_audit_and_trace() {
    let secret = "stored-secret-never-in-audit";
    let config = McpServerConfig::new(
        "stdio_srv",
        McpTransport::McpStdio(
            mock_stdio_transport().with_credential(McpCredentialRef::new("MCP_TEST_TOKEN")),
        ),
    )
    .with_allowlist(Some(vec!["echo".into()]));
    let resolver = Arc::new(MapCredentialResolver::new().with_secret("MCP_TEST_TOKEN", secret));
    let toolset = McpClient::new(config, resolver)
        .expect("client")
        .discover()
        .await
        .expect("discover");
    let tools = toolset.tools();
    let middleware = McpMiddleware::new(tools.clone());
    assert_eq!(nano_runtime::Middleware::name(&middleware), "mcp");
    assert_eq!(nano_runtime::Middleware::tools(&middleware).len(), 1);

    let step = Arc::new(AtomicUsize::new(0));
    let model = FnModel::new({
        let step = Arc::clone(&step);
        move |_messages: &[Message]| {
            let current = step.fetch_add(1, Ordering::SeqCst);
            Ok(if current == 0 {
                Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new(
                        "call-1",
                        "mcp__stdio_srv__echo",
                        json!({ "text": "hello mcp" }),
                    )],
                )
            } else {
                Message::assistant("done")
            })
        }
    });
    let store = Arc::new(MemoryExecutionStore::new());
    let policy = PolicyEngine::new().with_rule(PolicyRule {
        tool: "mcp__stdio_srv__echo".into(),
        effect: Some(Effect::Exec),
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Allow,
    });
    let agent = create_deep_agent(Arc::new(model))
        .middleware(middleware)
        .policy(policy)
        .execution_store(Arc::clone(&store) as Arc<_>)
        .checkpointer(Arc::new(MemorySaver::new()))
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent, None).create("mcp-session");
    let state = session.send("use mcp").await.expect("send");
    assert!(state.messages.iter().any(|record| {
        matches!(
            &record.message,
            Message::Tool { name, content, .. }
                if name == "mcp__stdio_srv__echo"
                    && content["structuredContent"]["text"] == "hello mcp"
        )
    }));

    let executions = store.list_executions("mcp-session").await.expect("journal");
    assert_eq!(executions.len(), 1);
    assert_eq!(executions[0].tool_name, "mcp__stdio_srv__echo");
    assert_eq!(executions[0].state, ToolExecutionState::Committed);

    let trace = store.list_trace("mcp-session").await.expect("trace");
    let tool_event = trace
        .iter()
        .find(|event| event.kind == TraceEventKind::Tool && event.name == "mcp__stdio_srv__echo")
        .expect("mcp tool trace event");
    assert_eq!(tool_event.status, TraceStatus::Succeeded);
    assert_eq!(
        tool_event.attributes["execution_location"],
        json!("mcp_stdio")
    );

    let audit = store.list_audit("mcp-session").await.expect("audit");
    assert!(audit.iter().any(|event| {
        event.tool_name.as_deref() == Some("mcp__stdio_srv__echo")
            && event.kind == nano_runtime::AuditEventKind::ExecutionFinished
            && event.decision == "committed"
    }));
    assert!(audit.iter().any(|event| {
        event.tool_name.as_deref() == Some("mcp__stdio_srv__echo")
            && event.kind == nano_runtime::AuditEventKind::PolicyDecision
    }));

    let serialized = format!(
        "{} {} {}",
        serde_json::to_string(&state).expect("state json"),
        serde_json::to_string(&executions).expect("journal json"),
        serde_json::to_string(&trace).expect("trace json")
    ) + &serde_json::to_string(&audit).expect("audit json");
    let descriptor_json = serde_json::to_string(&tools[0].descriptor()).expect("descriptor json");
    assert!(!serialized.contains(secret));
    assert!(!descriptor_json.contains(secret));
    assert!(!format!("{:?}", tools[0].descriptor()).contains(secret));
}

#[tokio::test]
async fn http_mcp_middleware_flows_through_policy_journal_audit_and_trace() {
    let secret = "http-stored-secret-never-in-audit";
    let server = MockHttpServer::start(Some(&format!("Bearer {secret}"))).await;
    let config = McpServerConfig::new(
        "http_srv",
        McpTransport::McpHttp(
            McpHttpConfig::new(server.url.clone())
                .with_header("Authorization", "Bearer ${HTTP_TOKEN}")
                .with_credential(McpCredentialRef::new("HTTP_TOKEN"))
                .with_network_allowlist("127.0.0.1"),
        ),
    )
    .with_allowlist(Some(vec!["echo".into()]));
    let resolver = Arc::new(MapCredentialResolver::new().with_secret("HTTP_TOKEN", secret));
    let toolset = McpClient::new(config, resolver)
        .expect("client")
        .discover()
        .await
        .expect("discover");
    let tools = toolset.tools();
    let middleware = McpMiddleware::new(toolset.tools());

    let step = Arc::new(AtomicUsize::new(0));
    let model = FnModel::new({
        let step = Arc::clone(&step);
        move |_messages: &[Message]| {
            let current = step.fetch_add(1, Ordering::SeqCst);
            Ok(if current == 0 {
                Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new(
                        "call-http-1",
                        "mcp__http_srv__echo",
                        json!({ "text": "hello over http" }),
                    )],
                )
            } else {
                Message::assistant("done")
            })
        }
    });
    let store = Arc::new(MemoryExecutionStore::new());
    let policy = PolicyEngine::new().with_rule(PolicyRule {
        tool: "mcp__http_srv__echo".into(),
        effect: Some(Effect::Egress),
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Allow,
    });
    let agent = create_deep_agent(Arc::new(model))
        .middleware(middleware)
        .policy(policy)
        .execution_store(Arc::clone(&store) as Arc<_>)
        .checkpointer(Arc::new(MemorySaver::new()))
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent, None).create("mcp-http-session");
    let state = session.send("use http mcp").await.expect("send");
    assert!(state.messages.iter().any(|record| {
        matches!(
            &record.message,
            Message::Tool { name, content, .. }
                if name == "mcp__http_srv__echo"
                    && content["structuredContent"]["text"] == "hello over http"
        )
    }));

    let executions = store
        .list_executions("mcp-http-session")
        .await
        .expect("journal");
    assert_eq!(executions.len(), 1);
    assert_eq!(executions[0].tool_name, "mcp__http_srv__echo");
    assert_eq!(executions[0].state, ToolExecutionState::Committed);

    let trace = store.list_trace("mcp-http-session").await.expect("trace");
    let tool_event = trace
        .iter()
        .find(|event| event.kind == TraceEventKind::Tool && event.name == "mcp__http_srv__echo")
        .expect("mcp http tool trace event");
    assert_eq!(tool_event.status, TraceStatus::Succeeded);
    assert_eq!(
        tool_event.attributes["execution_location"],
        json!("mcp_http")
    );

    let audit = store.list_audit("mcp-http-session").await.expect("audit");
    assert!(audit.iter().any(|event| {
        event.tool_name.as_deref() == Some("mcp__http_srv__echo")
            && event.kind == nano_runtime::AuditEventKind::ExecutionFinished
            && event.decision == "committed"
    }));

    let serialized = format!(
        "{} {} {} {}",
        serde_json::to_string(&state).expect("state json"),
        serde_json::to_string(&executions).expect("journal json"),
        serde_json::to_string(&trace).expect("trace json"),
        serde_json::to_string(&audit).expect("audit json")
    );
    assert!(!serialized.contains(secret));
    let descriptor_json = serde_json::to_string(&tools[0].descriptor()).expect("descriptor json");
    assert!(!descriptor_json.contains(secret));
    toolset.close().await.expect("close");
}

#[test]
fn nano_mcp_is_not_in_engine_or_graph_dependencies() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for relative in [
        "crates/nano-engine/Cargo.toml",
        "crates/nano-graph/Cargo.toml",
    ] {
        let manifest = std::fs::read_to_string(workspace.join(relative)).expect(relative);
        let lowered = manifest.to_ascii_lowercase();
        assert!(
            !lowered.contains("nano-mcp") && !lowered.contains("nano_mcp"),
            "{relative} must not depend on nano-mcp"
        );
    }
    let mcp_manifest = std::fs::read_to_string(workspace.join("crates/nano-mcp/Cargo.toml"))
        .expect("mcp manifest");
    assert!(!mcp_manifest.contains("nano-engine"));
    assert!(!mcp_manifest.contains("nano-graph"));
}

#[test]
fn descriptor_serde_keeps_transport_location_and_effect() {
    let descriptor: ToolDescriptor = serde_json::from_value(json!({
        "name": "mcp__srv__tool",
        "description": "tool",
        "parameters": { "type": "object" },
        "effects": ["exec"],
        "execution_location": "mcp_stdio"
    }))
    .expect("descriptor");
    assert_eq!(descriptor.execution_location, ExecutionLocation::McpStdio);
    let decision: PolicyDecision = PolicyEngine::new()
        .evaluate_call(
            &ToolCall::new("c", descriptor.name.clone(), json!({})),
            &descriptor,
            &PolicyContext::default(),
        )
        .decision;
    assert!(decision.is_ask());
}
