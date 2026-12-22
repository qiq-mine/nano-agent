//! Shared scenario used by the runnable example and its integration test.

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use nano_agent::mcp::{
    MapCredentialResolver, McpClient, McpCredentialRef, McpHttpConfig, McpServerConfig,
    McpTransport,
};
use nano_agent::prebuilt::{ChatModel, Effect, Message, ToolCall, ToolRegistry};
use nano_agent::provider::LocalChatModel;
use nano_agent::runtime::{
    AuditEventKind, AuditIdentity, Backend, Clock, ExecutionStore, LocalFsBackend, ManualClock,
    McpMiddleware, MemoryExecutionStore, PolicyEngine, PolicyRule, PolicyRuleDecision, Principal,
    PrincipalKind, SessionManager, SkillEvaluator, SkillInstaller, SkillRegistry, SkillsMiddleware,
    SubAgentBudgets, SubAgentCreationGrant, SubAgentSpec, create_deep_agent,
};
use nano_agent::service::{
    EnvironmentManager, HttpApi, MemoryServiceStore, ServiceApi, ServiceStore,
};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

const SESSION_ID: &str = "full-app-session";
const SKILL_NAME: &str = "nano-agent-builder";
const SKILL_INSTALL_SESSION: &str = "skill-install-session";
const MCP_TOKEN: &str = "full-app-demo-token";

type AppResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug)]
struct FullAppError(String);

impl fmt::Display for FullAppError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for FullAppError {}

fn fail(message: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    Box::new(FullAppError(message.into()))
}

fn alice() -> Principal {
    Principal {
        id: "alice".into(),
        kind: PrincipalKind::User,
        display_name: Some("Alice".into()),
    }
}

/// Runs the full local scenario and returns after cleaning up its workspace.
pub async fn run() -> AppResult<()> {
    let workspace = temp_workspace()?;
    let result = run_in_workspace(workspace.clone()).await;
    let _ = std::fs::remove_dir_all(&workspace);
    if result.is_ok() {
        println!(
            "full_app: provider=local policy=ask/allow mcp=local_srv subagent=researcher skill={SKILL_NAME} service=http ok"
        );
    }
    result
}

fn temp_workspace() -> AppResult<std::path::PathBuf> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| fail(error.to_string()))?
        .as_nanos();
    let path = std::env::temp_dir().join(format!("nano-agent-full-app-{nanos}"));
    std::fs::create_dir_all(&path)?;
    Ok(path.canonicalize()?)
}

async fn run_in_workspace(workspace: std::path::PathBuf) -> AppResult<()> {
    let skill_content = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../skills/nano-agent-builder/SKILL.md"
    ));
    let skill_report = SkillEvaluator::new().evaluate(skill_content);
    if !skill_report.passed {
        return Err(fail(format!(
            "builder skill failed evaluation: {:?}",
            skill_report.issues
        )));
    }

    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(1_000));
    let execution_store_impl = Arc::new(MemoryExecutionStore::new());
    let execution_store: Arc<dyn ExecutionStore> = execution_store_impl.clone();
    let execution_checkpoint_reader = execution_store_impl.checkpoint_reader();
    let alice = alice();

    // Governed skill installation: request, explicit approval, registry record.
    let skill_target_dir = workspace.join("skills");
    let installer = SkillInstaller::new(
        Arc::clone(&execution_store),
        Arc::clone(&clock),
        &skill_target_dir,
    )
    .with_evaluator(SkillEvaluator::new())
    .with_audit_identity(AuditIdentity {
        actor: alice.clone(),
        ..AuditIdentity::default()
    });
    let install_request = installer
        .request_install(SKILL_INSTALL_SESSION, skill_content)
        .await?;
    if skill_target_dir.join(SKILL_NAME).join("SKILL.md").exists() {
        return Err(fail("skill was installed before approval"));
    }
    let installed = installer.approve_request(&install_request).await?;
    if installed.name != SKILL_NAME || installed.content_hash.len() != 64 {
        return Err(fail("installed skill record is invalid"));
    }
    let skill_registry = SkillRegistry::new(Arc::clone(&execution_store));
    if skill_registry.get(SKILL_NAME).await?.is_none() {
        return Err(fail("approved skill was not registered"));
    }
    let skill_audit = execution_store.list_audit(SKILL_INSTALL_SESSION).await?;
    if !skill_audit
        .iter()
        .any(|event| event.kind == AuditEventKind::SkillInstalled)
    {
        return Err(fail("skill install audit event is missing"));
    }
    let backend: Arc<dyn Backend> = Arc::new(LocalFsBackend::new(&workspace)?);
    let skills_middleware = SkillsMiddleware::governed(
        backend,
        vec![skill_target_dir.to_string_lossy().into_owned()],
        skill_registry,
    );

    // Local MCP HTTP server and client discovery with an explicit allowlist.
    let mock_mcp = MockMcpServer::start().await?;
    let mcp_config = McpServerConfig::new(
        "local_srv",
        McpTransport::McpHttp(
            McpHttpConfig::new(mock_mcp.url())
                .with_header("authorization", "Bearer ${LOCAL_MCP_TOKEN}")
                .with_credential(McpCredentialRef::new("LOCAL_MCP_TOKEN"))
                .with_network_allowlist("127.0.0.1"),
        ),
    )
    .with_allowlist(Some(vec!["echo".into()]));
    let credential_resolver =
        Arc::new(MapCredentialResolver::new().with_secret("LOCAL_MCP_TOKEN", MCP_TOKEN));
    let toolset = McpClient::new(mcp_config, credential_resolver)?
        .discover()
        .await?;
    if toolset.tool_names() != vec!["mcp__local_srv__echo".to_owned()] {
        return Err(fail(format!(
            "unexpected MCP tools: {:?}",
            toolset.tool_names()
        )));
    }
    let mcp_middleware = McpMiddleware::new(toolset.tools());

    // Local provider models for the parent and the budgeted sub-agent.
    let parent_model: Arc<dyn ChatModel> = Arc::new(
        LocalChatModel::from_fn(|messages: &[Message]| {
            Ok(match messages.last() {
                Some(Message::Tool { .. }) => Message::assistant("provider:finished"),
                Some(Message::User { content, .. }) if content.contains("mcp") => {
                    Message::assistant_with_tool_calls(
                        "",
                        vec![ToolCall::new(
                            "mcp-call-1",
                            "mcp__local_srv__echo",
                            json!({ "text": "hello from full_app" }),
                        )],
                    )
                }
                Some(Message::User { content, .. }) if content.contains("delegate") => {
                    Message::assistant_with_tool_calls(
                        "",
                        vec![ToolCall::new(
                            "task-call-1",
                            "task",
                            json!({
                                "subagent_type": "researcher",
                                "prompt": "summarize governed runtime",
                            }),
                        )],
                    )
                }
                _ => Message::assistant("provider:ready"),
            })
        })
        .with_pin("full-app-parent-v1"),
    );
    let child_model: Arc<dyn ChatModel> = Arc::new(
        LocalChatModel::from_fn(|messages: &[Message]| {
            let prompt = messages
                .iter()
                .rev()
                .find_map(|message| match message {
                    Message::User { content } => Some(content.as_str()),
                    _ => None,
                })
                .unwrap_or("unknown");
            Ok(Message::assistant(format!("researcher:{prompt}")))
        })
        .with_pin("full-app-child-v1"),
    );

    // Policy: MCP egress requires approval; task delegation is explicitly allowed.
    let policy = PolicyEngine::new()
        .with_rule(PolicyRule {
            tool: "mcp__local_srv__echo".into(),
            effect: Some(Effect::Egress),
            path_prefix: None,
            host: None,
            argv_prefix: None,
            command_prefix: None,
            decision: PolicyRuleDecision::Ask {
                reason: "approve MCP HTTP egress".into(),
            },
        })
        .with_rule(PolicyRule {
            tool: "task".into(),
            effect: Some(Effect::External),
            path_prefix: None,
            host: None,
            argv_prefix: None,
            command_prefix: None,
            decision: PolicyRuleDecision::Allow,
        });
    let researcher = SubAgentSpec {
        name: "researcher".into(),
        description: "Summarize governed runtime behavior.".into(),
        system_prompt: "You are a read-only research assistant.".into(),
        tools: ToolRegistry::new(),
        model: Some(child_model),
        max_steps: Some(4),
        budgets: SubAgentBudgets {
            max_concurrent: 1,
            max_total: 2,
            max_depth: 2,
            max_model_calls: 4,
            max_tool_calls: 4,
            max_tokens: None,
            max_time_ms: Some(60_000),
        },
    };
    let agent = create_deep_agent(parent_model)
        .system_prompt("You are the nano-agent full_app parent.")
        .principal(alice.clone())
        .workspace_roots(vec![workspace.to_string_lossy().into_owned()])
        .policy(policy)
        .atomic_backend(Arc::clone(&execution_store), execution_checkpoint_reader)
        .clock(Arc::clone(&clock))
        .middleware(mcp_middleware)
        .middleware(skills_middleware)
        .subagent(researcher)
        .with_defaults()
        .compile()?;
    if agent.definition().model.provider != "local"
        || agent.definition().model.pin.as_deref() != Some("full-app-parent-v1")
        || !agent
            .definition()
            .middleware
            .iter()
            .any(|name| name == "mcp")
        || !agent
            .definition()
            .middleware
            .iter()
            .any(|name| name == "skills")
    {
        return Err(fail(
            "agent definition did not record provider/middleware pins",
        ));
    }

    let sessions = SessionManager::new(agent, None);
    let session = sessions.open(SESSION_ID);
    session
        .grant_subagent_creation(SubAgentCreationGrant::new(
            SESSION_ID,
            vec!["researcher".into()],
            2,
            2,
            SubAgentBudgets::default(),
            alice.clone(),
            u64::MAX,
        ))
        .await?;

    // HTTP service path with ownership, environment lifecycle, and API calls.
    let service_store: Arc<dyn ServiceStore> = Arc::new(MemoryServiceStore::new());
    let service_api = ServiceApi::new(Arc::clone(&service_store), Arc::clone(&clock));
    let environments = Arc::new(EnvironmentManager::new(Arc::clone(&service_store), clock));
    let http = HttpApi::new(service_api, sessions).with_environments(environments);
    let server = http.bind("127.0.0.1:0").await?;
    let base = server.base_url();
    let client = Client::new();

    let health = call_json(&client, Method::GET, format!("{base}/health"), &alice, None).await?;
    if health["status"] != "ok" {
        return Err(fail("health endpoint did not return ok"));
    }
    let created = call_json(
        &client,
        Method::POST,
        format!("{base}/sessions"),
        &alice,
        Some(json!({
            "session_id": SESSION_ID,
            "principal": alice,
            "owner": alice,
        })),
    )
    .await?;
    if created["owner"]["id"] != "alice" {
        return Err(fail("session ownership was not declared"));
    }

    let environment = call_json(
        &client,
        Method::POST,
        format!("{base}/environments"),
        &alice,
        Some(json!({ "profile": { "image": "alpine:3.20" } })),
    )
    .await?;
    let environment_id = environment["environment"]["environment_id"]
        .as_str()
        .ok_or_else(|| fail("environment id is missing"))?
        .to_owned();
    let provisioned = call_json(
        &client,
        Method::POST,
        format!("{base}/environments/{environment_id}/provision"),
        &alice,
        None,
    )
    .await?;
    if provisioned["environment"]["state"] != "ready"
        || provisioned["environment"]["isolation"] != "none"
    {
        return Err(fail(
            "memory provisioner must be ready but must not claim sandbox isolation",
        ));
    }
    let stopped = call_json(
        &client,
        Method::POST,
        format!("{base}/environments/{environment_id}/stop"),
        &alice,
        None,
    )
    .await?;
    if stopped["environment"]["state"] != "stopped" {
        return Err(fail("environment stop did not release resources"));
    }

    // First turn: policy Ask pauses the MCP call; approve through HTTP.
    let _paused = call_json(
        &client,
        Method::POST,
        format!("{base}/sessions/{SESSION_ID}/messages"),
        &alice,
        Some(json!({ "text": "please use mcp echo" })),
    )
    .await?;
    let pending = call_json(
        &client,
        Method::GET,
        format!("{base}/sessions/{SESSION_ID}/pending"),
        &alice,
        None,
    )
    .await?;
    let approval = pending
        .as_array()
        .and_then(|items| items.first())
        .ok_or_else(|| fail("expected a pending MCP approval"))?;
    if approval["kind"] != "tool_approval"
        || approval["payload"]["tool_name"] != "mcp__local_srv__echo"
    {
        return Err(fail(format!("unexpected pending interaction: {approval}")));
    }
    let interaction_id = approval["interaction_id"]
        .as_str()
        .ok_or_else(|| fail("approval interaction id is missing"))?;
    let approved = call_json(
        &client,
        Method::POST,
        format!("{base}/sessions/{SESSION_ID}/respond"),
        &alice,
        Some(json!({
            "interaction_id": interaction_id,
            "nonce": approval["nonce"],
            "args_hash": approval["args_hash"],
            "action": "approve",
        })),
    )
    .await?;
    if approved["kind"] != "tool_approval"
        || last_assistant_text(&approved["state"]) != Some("provider:finished")
    {
        return Err(fail(format!(
            "approved MCP turn did not finish correctly: {approved}"
        )));
    }

    // Second turn: parent delegates to the budgeted researcher sub-agent.
    let delegated = call_json(
        &client,
        Method::POST,
        format!("{base}/sessions/{SESSION_ID}/messages"),
        &alice,
        Some(json!({ "text": "delegate research" })),
    )
    .await?;
    if last_assistant_text(&delegated["state"]) != Some("provider:finished") {
        return Err(fail(format!(
            "sub-agent turn did not finish correctly: {delegated}"
        )));
    }
    let children = session.list_subagents().await?;
    if children.len() != 1 || children[0].subagent_type != "researcher" {
        return Err(fail(format!(
            "expected one researcher child session, got {children:?}"
        )));
    }
    let inbox = session.subagent_inbox(&children[0].session_id).await?;
    if !inbox
        .iter()
        .any(|message| message.content == "summarize governed runtime")
    {
        return Err(fail(
            "researcher inbox did not receive the delegated prompt",
        ));
    }
    let child_trace = session.subagent_trace(&children[0].session_id).await?;
    if child_trace.is_empty() {
        return Err(fail("researcher child trace is empty"));
    }

    // Evidence chain over HTTP: trace, audit, eval, and credential redaction.
    let trace = call_json(
        &client,
        Method::GET,
        format!("{base}/sessions/{SESSION_ID}/trace"),
        &alice,
        None,
    )
    .await?;
    let events = trace["events"]
        .as_array()
        .ok_or_else(|| fail("trace events are missing"))?;
    let has_event = |kind: &str, name: &str| {
        events
            .iter()
            .any(|event| event["kind"] == kind && event["name"] == name)
    };
    if !has_event("tool", "mcp__local_srv__echo")
        || !has_event("tool", "task")
        || !events.iter().any(|event| event["kind"] == "subagent")
    {
        return Err(fail("trace is missing MCP, task, or subagent events"));
    }
    let audit = call_json(
        &client,
        Method::GET,
        format!("{base}/sessions/{SESSION_ID}/audit"),
        &alice,
        None,
    )
    .await?;
    if !audit
        .as_array()
        .is_some_and(|events| events.iter().any(|event| event["decision"] == "ask"))
    {
        return Err(fail("audit is missing the MCP policy ask event"));
    }
    if trace.to_string().contains(MCP_TOKEN) || audit.to_string().contains(MCP_TOKEN) {
        return Err(fail("MCP credential leaked into trace or audit"));
    }
    let eval = call_json(
        &client,
        Method::POST,
        format!("{base}/sessions/{SESSION_ID}/eval"),
        &alice,
        Some(json!({ "run_id": "full-app-eval", "enable_rewrite": true })),
    )
    .await?;
    if eval["passed"] != 20 || eval["rows"].as_array().map(Vec::len) != Some(20) {
        return Err(fail("intake eval did not pass all 20 linked cases"));
    }

    server.stop();
    drop(mock_mcp);
    Ok(())
}

fn last_assistant_text(state: &Value) -> Option<&str> {
    state["messages"]
        .as_array()?
        .iter()
        .rev()
        .find_map(|record| {
            let message = &record["message"];
            (message["role"] == "assistant")
                .then(|| message["content"].as_str())
                .flatten()
        })
}

fn principal_request(
    request: reqwest::RequestBuilder,
    principal: &Principal,
) -> reqwest::RequestBuilder {
    let mut request = request
        .header("x-nano-principal-id", &principal.id)
        .header("x-nano-principal-kind", "user");
    if let Some(display_name) = &principal.display_name {
        request = request.header("x-nano-principal-display-name", display_name);
    }
    request
}

async fn call_json(
    client: &Client,
    method: Method,
    url: String,
    principal: &Principal,
    body: Option<Value>,
) -> AppResult<Value> {
    let mut request = principal_request(client.request(method.clone(), &url), principal);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    if !status.is_success() {
        return Err(fail(format!(
            "{method} {url} returned HTTP {status}: {text}"
        )));
    }
    serde_json::from_str(&text)
        .map_err(|error| fail(format!("invalid JSON from {url}: {error}: {text}")))
}

struct MockMcpServer {
    addr: SocketAddr,
    handle: JoinHandle<()>,
}

impl MockMcpServer {
    async fn start() -> AppResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _peer)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let _ = serve_mock_connection(&mut stream).await;
                });
            }
        });
        Ok(Self { addr, handle })
    }

    fn url(&self) -> String {
        format!("http://{}/mcp", self.addr)
    }
}

impl Drop for MockMcpServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn serve_mock_connection(stream: &mut TcpStream) -> std::io::Result<()> {
    let mut buffer = Vec::with_capacity(4096);
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
        if buffer.len() > 64 * 1024 {
            return write_mock_http(stream, 431, "Payload Too Large", "").await;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let content_length = head
        .lines()
        .skip(1)
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let body_start = header_end + 4;
    while buffer.len() < body_start + content_length {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let end = buffer.len().min(body_start + content_length);
    let request: Value = serde_json::from_slice(&buffer[body_start..end]).unwrap_or(Value::Null);
    let method = request["method"].as_str().unwrap_or("");
    if method.starts_with("notifications/") {
        return write_mock_http(stream, 202, "Accepted", "").await;
    }
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let response = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "full-app-mock", "version": "0.2.0" },
            },
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": [{
                    "name": "echo",
                    "description": "Echo input text through MCP.",
                    "inputSchema": {
                        "type": "object",
                        "properties": { "text": { "type": "string" } },
                        "required": ["text"],
                    },
                }],
            },
        }),
        "tools/call" => {
            let name = request["params"]["name"].as_str().unwrap_or("");
            if name == "echo" {
                let text = request["params"]["arguments"]["text"]
                    .as_str()
                    .unwrap_or_default();
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": format!("echo:{text}") }],
                        "structuredContent": { "echo": text },
                        "isError": false,
                    },
                })
            } else {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32602, "message": "unknown tool" },
                })
            }
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": "method not found" },
        }),
    };
    write_mock_http(stream, 200, "OK", &response.to_string()).await
}

async fn write_mock_http(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    body: &str,
) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await
}
