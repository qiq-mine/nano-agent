//! HTTP/SSE integration tests for the service API and TypeScript-ready schema.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use nano_prebuilt::{FnModel, FnTool, Message, ToolCall, ToolRegistry};
use nano_runtime::{
    Environment, EnvironmentProvisioner, ExecutionIdentity, ExecutionStore, IsolationBoundary,
    ManualClock, MemoryExecutionStore, PolicyEngine, PolicyRule, PolicyRuleDecision, Principal,
    PrincipalKind, QuestionRequest, QuestionStatus, SessionManager, ToolExecution,
    ToolExecutionState, create_deep_agent,
};
use nano_service::{
    EnvironmentManager, HttpApi, HttpServer, MemoryServiceStore, ServiceApi, ServiceStore,
};
use nano_types::StreamEnvelope;
use reqwest::RequestBuilder;
use serde_json::{Value, json};

fn alice() -> Principal {
    Principal {
        id: "alice".into(),
        kind: PrincipalKind::User,
        display_name: Some("Alice".into()),
    }
}

fn bob() -> Principal {
    Principal {
        id: "bob".into(),
        kind: PrincipalKind::User,
        display_name: Some("Bob".into()),
    }
}

fn with_principal(request: RequestBuilder, principal: &Principal) -> RequestBuilder {
    request
        .header("x-nano-principal-id", &principal.id)
        .header("x-nano-principal-kind", "user")
        .header(
            "x-nano-principal-display-name",
            principal.display_name.as_deref().unwrap_or(""),
        )
}

fn parse_sse_data(body: &str) -> Vec<StreamEnvelope> {
    let mut events = Vec::new();
    let mut data = Vec::new();
    for line in body.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if !data.is_empty() {
                let payload = data.join("\n");
                events
                    .push(serde_json::from_str(&payload).expect("SSE data must be StreamEnvelope"));
                data.clear();
            }
        } else if let Some(rest) = line.strip_prefix("data:") {
            data.push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
        }
    }
    if !data.is_empty() {
        events.push(
            serde_json::from_str(&data.join("\n")).expect("final SSE data must be StreamEnvelope"),
        );
    }
    events
}

struct FakeSandboxProvisioner;

#[async_trait]
impl EnvironmentProvisioner for FakeSandboxProvisioner {
    fn name(&self) -> &str {
        "fake-sandbox"
    }

    fn isolation_boundary(&self) -> IsolationBoundary {
        IsolationBoundary::Sandbox
    }

    async fn provision(&self, environment: &mut Environment) -> nano_types::Result<()> {
        environment.begin_provision(self.name())?;
        environment.mark_ready(self.isolation_boundary())
    }

    async fn stop(&self, environment: &mut Environment) -> nano_types::Result<()> {
        environment.begin_stop()?;
        environment.mark_stopped()
    }
}

struct Fixture {
    server: HttpServer,
    client: reqwest::Client,
    base: String,
    sessions: SessionManager,
    execution_store: Arc<MemoryExecutionStore>,
    tool_calls: Arc<AtomicUsize>,
}

async fn start_fixture(with_environments: bool) -> Fixture {
    let clock = Arc::new(ManualClock::new(1_000));
    let execution_store = Arc::new(MemoryExecutionStore::new());
    let tool_calls = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&tool_calls);
    let tool = FnTool::new("write_file", "write", move |_args| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!("written"))
    })
    .with_descriptor(nano_runtime::builtin::descriptor_for("write_file"));
    let model = FnModel::new(|messages: &[Message]| {
        Ok(match messages.last() {
            Some(Message::Tool { .. }) => Message::assistant("done"),
            Some(Message::User { content, .. }) if content.contains("approval") => {
                Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new(
                        "write-call",
                        "write_file",
                        json!({ "path": "/workspace/out.txt", "content": "hi" }),
                    )],
                )
            }
            Some(Message::User { content, .. }) => Message::assistant(format!("reply:{content}")),
            _ => Message::assistant("ok"),
        })
    });
    let policy = PolicyEngine::new().with_rule(PolicyRule {
        tool: "write_file".into(),
        effect: None,
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Ask {
            reason: "confirm write".into(),
        },
    });
    let agent = create_deep_agent(Arc::new(model))
        .tools(ToolRegistry::new().with_tool(tool))
        .policy(policy)
        .atomic_backend(
            Arc::clone(&execution_store) as Arc<dyn ExecutionStore>,
            execution_store.checkpoint_reader(),
        )
        .clock(clock.clone())
        .compile()
        .expect("compile");
    let sessions = SessionManager::new(agent, None);
    let service_store: Arc<dyn ServiceStore> = Arc::new(MemoryServiceStore::new());
    let api = ServiceApi::new(Arc::clone(&service_store), clock.clone());
    let mut http = HttpApi::new(api, sessions.clone());
    if with_environments {
        http = http.with_environments(Arc::new(EnvironmentManager::with_provisioner(
            service_store,
            clock,
            Arc::new(FakeSandboxProvisioner),
        )));
    }
    let server = http.bind("127.0.0.1:0").await.expect("bind http api");
    let base = server.base_url();
    Fixture {
        server,
        client: reqwest::Client::new(),
        base,
        sessions,
        execution_store,
        tool_calls,
    }
}

async fn create_session(fixture: &Fixture, session_id: &str, principal: &Principal) -> Value {
    let response = with_principal(
        fixture
            .client
            .post(format!("{}/sessions", fixture.base))
            .json(&json!({
                "session_id": session_id,
                "principal": principal,
            })),
        principal,
    )
    .send()
    .await
    .expect("create session");
    assert_eq!(response.status(), 200);
    response.json().await.expect("create session json")
}

#[tokio::test]
async fn http_api_covers_health_sessions_messages_stream_evidence_and_redaction() {
    let fixture = start_fixture(true).await;
    let client = &fixture.client;
    let base = &fixture.base;

    let health: Value = client
        .get(format!("{base}/health"))
        .send()
        .await
        .expect("health")
        .json()
        .await
        .expect("health json");
    assert_eq!(health["status"], "ok");

    let created = create_session(&fixture, "s-http", &alice()).await;
    assert_eq!(created["session_id"], "s-http");
    assert_eq!(created["owner"]["id"], "alice");
    assert!(created["state"]["messages"].is_array());

    // Missing or mismatched principals fail closed and never echo credentials.
    let unauthorized = client
        .get(format!("{base}/sessions/s-http"))
        .header("authorization", "Bearer super-secret-token")
        .header("x-api-key", "sk-secret-key")
        .send()
        .await
        .expect("unauthorized");
    assert_eq!(unauthorized.status(), 401);
    let unauthorized_text = unauthorized.text().await.expect("error body");
    assert!(unauthorized_text.contains("POLICY_DENIED"));
    assert!(!unauthorized_text.contains("super-secret-token"));
    assert!(!unauthorized_text.contains("sk-secret-key"));

    let denied = with_principal(client.get(format!("{base}/sessions/s-http")), &bob())
        .send()
        .await
        .expect("bob get");
    assert_eq!(denied.status(), 403);
    assert_eq!(
        denied.json::<Value>().await.expect("deny")["code"],
        "POLICY_DENIED"
    );

    let conflict = with_principal(
        client.post(format!("{base}/sessions")).json(&json!({
            "session_id": "s-http",
            "principal": bob(),
        })),
        &bob(),
    )
    .send()
    .await
    .expect("owner conflict");
    assert_eq!(conflict.status(), 403);
    assert_eq!(
        conflict.json::<Value>().await.expect("conflict")["code"],
        "POLICY_DENIED"
    );

    let mismatched_owner = with_principal(
        client.post(format!("{base}/sessions")).json(&json!({
            "session_id": "s-owned-by-bob",
            "principal": alice(),
            "owner": bob(),
        })),
        &alice(),
    )
    .send()
    .await
    .expect("mismatched owner");
    assert_eq!(mismatched_owner.status(), 403);

    let body_principal_only = client
        .post(format!("{base}/sessions"))
        .json(&json!({
            "session_id": "s-body-principal",
            "principal": alice(),
            "owner": alice(),
        }))
        .send()
        .await
        .expect("body principal");
    assert_eq!(body_principal_only.status(), 200);

    let bob_send = with_principal(
        client
            .post(format!("{base}/sessions/s-http/messages"))
            .json(&json!({ "text": "hijack" })),
        &bob(),
    )
    .send()
    .await
    .expect("bob send");
    assert_eq!(bob_send.status(), 403);

    let message: Value = with_principal(
        client
            .post(format!("{base}/sessions/s-http/messages"))
            .json(&json!({ "text": "hello" })),
        &alice(),
    )
    .send()
    .await
    .expect("send")
    .json()
    .await
    .expect("send json");
    assert_eq!(message["session_id"], "s-http");
    assert_eq!(
        message["state"]["messages"]
            .as_array()
            .expect("messages")
            .last()
            .expect("last")["message"]["content"],
        "reply:hello"
    );
    assert!(message["usage"]["model_calls"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(
        message["run_id"], message["state"]["run_id"],
        "legacy messages default run_id to the turn submission id"
    );
    assert_eq!(
        message["state"]["run_id"],
        message["state"]["submission_id"]
    );

    let summary: Value = with_principal(client.get(format!("{base}/sessions/s-http")), &alice())
        .send()
        .await
        .expect("summary")
        .json()
        .await
        .expect("summary json");
    assert_eq!(summary["owner"]["id"], "alice");
    assert_eq!(
        summary["binding"]["session_id"], "s-http",
        "binding summary persists after a turn"
    );
    assert_eq!(
        summary["state"]["messages"]
            .as_array()
            .expect("messages")
            .last()
            .expect("last")["message"]["content"],
        "reply:hello"
    );

    let stream_response = with_principal(
        client
            .post(format!("{base}/sessions/s-http/stream"))
            .json(&json!({
                "text": "stream me",
                "modes": ["messages", "values"],
            })),
        &alice(),
    )
    .send()
    .await
    .expect("stream");
    assert_eq!(stream_response.status(), 200);
    assert!(
        stream_response.headers()["content-type"]
            .to_str()
            .expect("content type")
            .starts_with("text/event-stream")
    );
    let stream_text = stream_response.text().await.expect("stream body");
    assert!(stream_text.contains("event: StreamEnvelope"));
    let envelopes = parse_sse_data(&stream_text);
    assert!(!envelopes.is_empty(), "SSE must emit StreamEnvelope events");
    assert!(
        envelopes
            .iter()
            .all(|event| event.session_id == "s-http" && event.provisional != event.committed)
    );
    assert!(
        envelopes
            .iter()
            .all(|event| event.run_id.as_deref()
                == Some(event.submission_id.as_deref().unwrap_or(""))),
        "legacy stream envelopes carry run_id equal to submission_id"
    );
    assert!(
        envelopes
            .windows(2)
            .all(|pair| pair[1].seq == pair[0].seq + 1)
    );
    assert!(
        envelopes
            .iter()
            .any(|event| matches!(&event.part, nano_types::StreamPart::Values { .. }))
    );
    assert!(stream_text.contains("id: "));
    let last_seq = envelopes.last().expect("last envelope").seq;
    assert_eq!(last_seq, envelopes.len() as u64);

    let after_stream: Value =
        with_principal(client.get(format!("{base}/sessions/s-http")), &alice())
            .send()
            .await
            .expect("after stream")
            .json()
            .await
            .expect("after stream json");
    assert_eq!(after_stream["binding"]["last_stream_seq"], last_seq);
    assert_eq!(
        after_stream["state"]["messages"]
            .as_array()
            .expect("messages")
            .last()
            .expect("last")["message"]["content"],
        "reply:stream me"
    );

    let bad_modes = with_principal(
        client
            .post(format!("{base}/sessions/s-http/stream"))
            .json(&json!({ "text": "x", "modes": ["not-a-mode"] })),
        &alice(),
    )
    .send()
    .await
    .expect("bad modes");
    assert_eq!(bad_modes.status(), 400);
    assert_eq!(
        bad_modes.json::<Value>().await.expect("bad modes")["code"],
        "INVALID_GRAPH"
    );

    let triggered: Value = with_principal(
        client
            .post(format!("{base}/sessions/s-http/eval"))
            .json(&json!({ "run_id": "run-http", "enable_rewrite": true })),
        &alice(),
    )
    .send()
    .await
    .expect("trigger eval")
    .json()
    .await
    .expect("eval json");
    assert_eq!(triggered["session_id"], "s-http");
    assert_eq!(triggered["run_id"], "run-http");
    assert_eq!(triggered["rows"].as_array().expect("rows").len(), 20);
    assert_eq!(triggered["passed"], 20);
    let turn_id = triggered["rows"][0]["turn_id"]
        .as_str()
        .expect("turn id")
        .to_owned();
    let eval_event_id = triggered["rows"][0]["runtime_event_ids"][0]
        .as_str()
        .expect("runtime event id")
        .to_owned();

    let by_run: Value = with_principal(
        client.get(format!("{base}/sessions/s-http/eval?run_id=run-http")),
        &alice(),
    )
    .send()
    .await
    .expect("eval by run")
    .json()
    .await
    .expect("eval by run json");
    assert_eq!(by_run.as_array().expect("runs").len(), 1);
    assert_eq!(by_run[0]["rows"][0]["runtime_event_ids"][0], eval_event_id);

    let by_turn: Value = with_principal(
        client.get(format!("{base}/sessions/s-http/eval?turn_id={turn_id}")),
        &alice(),
    )
    .send()
    .await
    .expect("eval by turn")
    .json()
    .await
    .expect("eval by turn json");
    assert_eq!(by_turn.as_array().expect("runs").len(), 1);
    assert_eq!(by_turn[0]["run_id"], "run-http");

    let trace: Value = with_principal(
        client.get(format!("{base}/sessions/s-http/trace")),
        &alice(),
    )
    .send()
    .await
    .expect("trace")
    .json()
    .await
    .expect("trace json");
    assert_eq!(trace["session_id"], "s-http");
    assert!(
        trace["events"]
            .as_array()
            .expect("events")
            .iter()
            .any(|event| event["event_id"] == eval_event_id)
    );
    assert!(trace["tree"].is_array());

    let audit: Value = with_principal(
        client.get(format!("{base}/sessions/s-http/audit")),
        &alice(),
    )
    .send()
    .await
    .expect("audit")
    .json()
    .await
    .expect("audit json");
    assert!(audit.is_array());

    let duplicate = with_principal(
        client
            .post(format!("{base}/sessions/s-http/eval"))
            .json(&json!({ "run_id": "run-http" })),
        &alice(),
    )
    .send()
    .await
    .expect("duplicate eval");
    assert_eq!(duplicate.status(), 500);
    let duplicate_body: Value = duplicate.json().await.expect("duplicate json");
    assert_eq!(duplicate_body["code"], "INTERNAL");

    let unknown = client
        .get(format!("{base}/does-not-exist"))
        .send()
        .await
        .expect("unknown");
    assert_eq!(unknown.status(), 404);
    assert_eq!(
        unknown.json::<Value>().await.expect("404")["code"],
        "TASK_NOT_FOUND"
    );

    fixture.server.stop();
}

#[tokio::test]
async fn http_messages_idempotency_replays_stably_and_rejects_conflicts() {
    let fixture = start_fixture(false).await;
    let client = &fixture.client;
    let base = &fixture.base;
    create_session(&fixture, "s-idem-http", &alice()).await;
    let messages_url = format!("{base}/sessions/s-idem-http/messages");

    let options = client
        .request(reqwest::Method::OPTIONS, &messages_url)
        .header("origin", "http://example.test")
        .header("access-control-request-method", "POST")
        .header("access-control-request-headers", "idempotency-key")
        .send()
        .await
        .expect("preflight");
    assert_eq!(options.status(), 204);
    assert!(
        options.headers()["access-control-allow-headers"]
            .to_str()
            .expect("allow headers")
            .contains("idempotency-key")
    );

    let first_response = with_principal(
        client
            .post(&messages_url)
            .header("Idempotency-Key", "msg-key-1")
            .json(&json!({ "text": "hello idempotent" })),
        &alice(),
    )
    .send()
    .await
    .expect("first idempotent message");
    assert_eq!(first_response.status(), 200);
    let header_run_id = first_response.headers()["x-nano-run-id"]
        .to_str()
        .expect("run id header")
        .to_owned();
    let first: Value = first_response.json().await.expect("first body");
    let run_id = first["run_id"].as_str().expect("run id").to_owned();
    assert!(run_id.starts_with("run-"));
    assert_eq!(header_run_id, run_id);
    assert_eq!(first["state"]["run_id"], run_id);
    assert_eq!(first["state"]["submission_id"], run_id);
    let messages_after_first = first["state"]["messages"].clone();
    let usage_after_first = first["usage"].clone();
    assert_eq!(usage_after_first["model_calls"], 1);

    let repeat_response = with_principal(
        client
            .post(&messages_url)
            .header("Idempotency-Key", "msg-key-1")
            .json(&json!({ "text": "hello idempotent" })),
        &alice(),
    )
    .send()
    .await
    .expect("duplicate message");
    assert_eq!(repeat_response.status(), 200);
    assert_eq!(
        repeat_response.headers()["x-nano-run-id"]
            .to_str()
            .expect("replay run id header"),
        run_id
    );
    let repeat: Value = repeat_response.json().await.expect("repeat body");
    assert_eq!(repeat["run_id"], run_id);
    assert_eq!(repeat["state"]["messages"], messages_after_first);
    assert_eq!(repeat["usage"], usage_after_first);

    let body_key_repeat: Value = with_principal(
        client.post(&messages_url).json(&json!({
            "text": "hello idempotent",
            "idempotency_key": "msg-key-1"
        })),
        &alice(),
    )
    .send()
    .await
    .expect("body key duplicate")
    .json()
    .await
    .expect("body key repeat json");
    assert_eq!(body_key_repeat["run_id"], run_id);
    assert_eq!(body_key_repeat["state"]["messages"], messages_after_first);

    let mismatched = with_principal(
        client
            .post(&messages_url)
            .header("Idempotency-Key", "msg-key-1")
            .json(&json!({
                "text": "hello idempotent",
                "idempotency_key": "other-key"
            })),
        &alice(),
    )
    .send()
    .await
    .expect("header/body key mismatch");
    assert_eq!(mismatched.status(), 400);
    assert_eq!(
        mismatched.json::<Value>().await.expect("mismatch json")["code"],
        "INVALID_GRAPH"
    );

    let conflict = with_principal(
        client
            .post(&messages_url)
            .header("Idempotency-Key", "msg-key-1")
            .json(&json!({ "text": "different payload" })),
        &alice(),
    )
    .send()
    .await
    .expect("idempotency conflict");
    assert_eq!(conflict.status(), 409);
    let conflict_body: Value = conflict.json().await.expect("conflict json");
    assert_eq!(conflict_body["code"], "IDEMPOTENCY_CONFLICT");
    assert!(conflict_body["message"].is_string());

    let different_key: Value = with_principal(
        client
            .post(&messages_url)
            .header("Idempotency-Key", "msg-key-2")
            .json(&json!({ "text": "hello idempotent" })),
        &alice(),
    )
    .send()
    .await
    .expect("different key")
    .json()
    .await
    .expect("different key json");
    let second_run = different_key["run_id"].as_str().expect("second run");
    assert_ne!(second_run, run_id);
    assert_eq!(different_key["usage"]["model_calls"], 2);

    let explicit_run = "run-http-explicit";
    let explicit_first: Value = with_principal(
        client.post(&messages_url).json(&json!({
            "text": "explicit run",
            "run_id": explicit_run
        })),
        &alice(),
    )
    .send()
    .await
    .expect("explicit run")
    .json()
    .await
    .expect("explicit run json");
    assert_eq!(explicit_first["run_id"], explicit_run);
    assert_eq!(explicit_first["state"]["submission_id"], explicit_run);
    let explicit_repeat: Value = with_principal(
        client.post(&messages_url).json(&json!({
            "text": "explicit run",
            "run_id": explicit_run
        })),
        &alice(),
    )
    .send()
    .await
    .expect("explicit repeat")
    .json()
    .await
    .expect("explicit repeat json");
    assert_eq!(explicit_repeat["run_id"], explicit_run);
    assert_eq!(
        explicit_repeat["state"]["messages"],
        explicit_first["state"]["messages"]
    );
    let explicit_conflict = with_principal(
        client.post(&messages_url).json(&json!({
            "text": "different explicit run",
            "run_id": explicit_run
        })),
        &alice(),
    )
    .send()
    .await
    .expect("explicit conflict");
    assert_eq!(explicit_conflict.status(), 409);
    assert_eq!(
        explicit_conflict
            .json::<Value>()
            .await
            .expect("run conflict json")["code"],
        "RUN_CONFLICT"
    );

    let summary: Value =
        with_principal(client.get(format!("{base}/sessions/s-idem-http")), &alice())
            .send()
            .await
            .expect("summary")
            .json()
            .await
            .expect("summary json");
    assert_eq!(summary["state"]["run_id"], explicit_run);
    assert_eq!(
        summary["state"]["messages"]
            .as_array()
            .expect("messages")
            .len(),
        messages_after_first.as_array().expect("messages").len() + 2 + 2
    );

    fixture.server.stop();
}

#[tokio::test]
async fn http_stream_idempotency_marks_run_and_rejects_duplicate_replay() {
    let fixture = start_fixture(false).await;
    let client = &fixture.client;
    let base = &fixture.base;
    create_session(&fixture, "s-stream-idem", &alice()).await;
    let stream_url = format!("{base}/sessions/s-stream-idem/stream");

    let first_response = with_principal(
        client
            .post(&stream_url)
            .header("Idempotency-Key", "stream-key-1")
            .json(&json!({
                "text": "stream idem",
                "modes": ["messages", "values"]
            })),
        &alice(),
    )
    .send()
    .await
    .expect("first stream");
    assert_eq!(first_response.status(), 200);
    let run_id = first_response.headers()["x-nano-run-id"]
        .to_str()
        .expect("run id header")
        .to_owned();
    assert!(run_id.starts_with("run-"));
    let stream_text = first_response.text().await.expect("stream text");
    let envelopes = parse_sse_data(&stream_text);
    assert!(!envelopes.is_empty());
    assert!(envelopes.iter().all(|event| {
        event.run_id.as_deref() == Some(run_id.as_str())
            && event.submission_id.as_deref() == Some(run_id.as_str())
    }));

    let summary_after_first: Value = with_principal(
        client.get(format!("{base}/sessions/s-stream-idem")),
        &alice(),
    )
    .send()
    .await
    .expect("summary first")
    .json()
    .await
    .expect("summary first json");
    let messages_after_first = summary_after_first["state"]["messages"].clone();
    let usage_after_first = summary_after_first["state"]["usage"].clone();

    let duplicate = with_principal(
        client
            .post(&stream_url)
            .header("Idempotency-Key", "stream-key-1")
            .json(&json!({
                "text": "stream idem",
                "modes": ["messages", "values"]
            })),
        &alice(),
    )
    .send()
    .await
    .expect("duplicate stream");
    assert_eq!(duplicate.status(), 409);
    let duplicate_body: Value = duplicate.json().await.expect("duplicate json");
    assert_eq!(duplicate_body["code"], "IDEMPOTENCY_REPLAY_UNAVAILABLE");

    let summary_after_duplicate: Value = with_principal(
        client.get(format!("{base}/sessions/s-stream-idem")),
        &alice(),
    )
    .send()
    .await
    .expect("summary duplicate")
    .json()
    .await
    .expect("summary duplicate json");
    assert_eq!(
        summary_after_duplicate["state"]["messages"],
        messages_after_first
    );
    assert_eq!(summary_after_duplicate["state"]["usage"], usage_after_first);

    let conflict = with_principal(
        client
            .post(&stream_url)
            .header("Idempotency-Key", "stream-key-1")
            .json(&json!({
                "text": "changed stream",
                "modes": ["messages", "values"]
            })),
        &alice(),
    )
    .send()
    .await
    .expect("stream key conflict");
    assert_eq!(conflict.status(), 409);
    assert_eq!(
        conflict
            .json::<Value>()
            .await
            .expect("stream conflict json")["code"],
        "IDEMPOTENCY_CONFLICT"
    );

    let different_key_response = with_principal(
        client
            .post(&stream_url)
            .header("Idempotency-Key", "stream-key-2")
            .json(&json!({
                "text": "stream idem",
                "modes": ["messages", "values"]
            })),
        &alice(),
    )
    .send()
    .await
    .expect("different stream key");
    assert_eq!(different_key_response.status(), 200);
    let second_run = different_key_response.headers()["x-nano-run-id"]
        .to_str()
        .expect("second run header")
        .to_owned();
    assert_ne!(second_run, run_id);
    let second_text = different_key_response
        .text()
        .await
        .expect("second stream text");
    let second_envelopes = parse_sse_data(&second_text);
    assert!(
        second_envelopes
            .iter()
            .all(|event| event.run_id.as_deref() == Some(second_run.as_str()))
    );

    fixture.server.stop();
}

#[tokio::test]
async fn http_api_handles_pending_respond_cancel_and_reconcile_jobs() {
    let fixture = start_fixture(false).await;
    let client = &fixture.client;
    let base = &fixture.base;
    create_session(&fixture, "s-actions", &alice()).await;

    let paused = with_principal(
        client
            .post(format!("{base}/sessions/s-actions/messages"))
            .json(&json!({ "text": "please approval" })),
        &alice(),
    )
    .send()
    .await
    .expect("pause turn");
    assert_eq!(paused.status(), 200);

    let pending: Value = with_principal(
        client.get(format!("{base}/sessions/s-actions/pending")),
        &alice(),
    )
    .send()
    .await
    .expect("pending")
    .json()
    .await
    .expect("pending json");
    let pending = pending.as_array().expect("pending array");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["kind"], "tool_approval");
    let approval_id = pending[0]["interaction_id"].as_str().expect("approval id");
    let nonce = pending[0]["nonce"].as_str().expect("nonce");
    let args_hash = pending[0]["args_hash"].as_str().expect("args hash");
    assert_eq!(pending[0]["display"]["kind"], "tool_approval");
    assert_eq!(pending[0]["display"]["tool_name"], "write_file");
    assert_eq!(
        pending[0]["display"]["arguments"]["path"],
        "/workspace/out.txt"
    );
    assert!(pending[0]["display"]["risk"].is_string());
    assert!(
        pending[0]["display"]["diff"]
            .as_array()
            .is_some_and(|lines| !lines.is_empty())
    );
    assert_eq!(pending[0]["display"]["source"]["session_id"], "s-actions");
    assert_eq!(pending[0]["display"]["source"]["approval_id"], approval_id);
    assert_eq!(pending[0]["a2ui"][0]["version"], "1.0");
    assert_eq!(
        pending[0]["a2ui"][0]["createSurface"]["surfaceId"],
        format!("approval:{approval_id}")
    );
    let components = pending[0]["a2ui"][0]["createSurface"]["components"]
        .as_array()
        .expect("a2ui components");
    assert!(
        components
            .iter()
            .any(|component| component["component"] == "Diff")
    );

    let bob_pending = with_principal(
        client.get(format!("{base}/sessions/s-actions/pending")),
        &bob(),
    )
    .send()
    .await
    .expect("bob pending");
    assert_eq!(bob_pending.status(), 403);

    let bob_respond = with_principal(
        client
            .post(format!("{base}/sessions/s-actions/respond"))
            .json(&json!({
                "interaction_id": approval_id,
                "nonce": nonce,
                "args_hash": args_hash,
                "action": "approve",
            })),
        &bob(),
    )
    .send()
    .await
    .expect("bob respond");
    assert_eq!(bob_respond.status(), 403);

    let approved: Value = with_principal(
        client
            .post(format!("{base}/sessions/s-actions/respond"))
            .json(&json!({
                "interaction_id": approval_id,
                "nonce": nonce,
                "args_hash": args_hash,
                "action": "approve",
            })),
        &alice(),
    )
    .send()
    .await
    .expect("approve")
    .json()
    .await
    .expect("approve json");
    assert_eq!(approved["kind"], "tool_approval");
    assert_eq!(
        approved["state"]["messages"]
            .as_array()
            .expect("messages")
            .last()
            .expect("last")["message"]["content"],
        "done"
    );
    assert_eq!(fixture.tool_calls.load(Ordering::SeqCst), 1);

    let pending_after: Value = with_principal(
        client.get(format!("{base}/sessions/s-actions/pending")),
        &alice(),
    )
    .send()
    .await
    .expect("pending after")
    .json()
    .await
    .expect("pending after json");
    assert!(pending_after.as_array().expect("pending").is_empty());

    let session = fixture.sessions.open("s-actions");
    let question = session
        .ask_question(
            QuestionRequest::new("Which environment?")
                .with_options(vec!["dev".into(), "prod".into()])
                .allow_free_text(false),
        )
        .await
        .expect("ask question");
    let pending_question: Value = with_principal(
        client.get(format!("{base}/sessions/s-actions/pending")),
        &alice(),
    )
    .send()
    .await
    .expect("pending question")
    .json()
    .await
    .expect("pending question json");
    assert_eq!(pending_question[0]["kind"], "question");
    assert_eq!(pending_question[0]["display"]["kind"], "question");
    assert_eq!(
        pending_question[0]["display"]["source"]["question_id"],
        question.interaction_id
    );
    assert_eq!(
        pending_question[0]["a2ui"][0]["createSurface"]["surfaceId"],
        format!("question:{}", question.interaction_id)
    );

    let invalid_answer = with_principal(
        client
            .post(format!("{base}/sessions/s-actions/respond"))
            .json(&json!({
                "interaction_id": question.interaction_id,
                "answer": "staging",
            })),
        &alice(),
    )
    .send()
    .await
    .expect("invalid answer");
    assert_eq!(invalid_answer.status(), 409);
    assert_eq!(
        invalid_answer.json::<Value>().await.expect("invalid")["code"],
        "QUESTION_INVALID"
    );

    let bob_answer = with_principal(
        client
            .post(format!("{base}/sessions/s-actions/respond"))
            .json(&json!({
                "interaction_id": question.interaction_id,
                "answer": "prod",
            })),
        &bob(),
    )
    .send()
    .await
    .expect("bob answer");
    assert_eq!(bob_answer.status(), 403);

    let answered: Value = with_principal(
        client
            .post(format!("{base}/sessions/s-actions/respond"))
            .json(&json!({
                "interaction_id": question.interaction_id,
                "answer": "prod",
            })),
        &alice(),
    )
    .send()
    .await
    .expect("answer")
    .json()
    .await
    .expect("answer json");
    assert_eq!(answered["kind"], "question");
    assert_eq!(answered["question"]["status"], "answered");
    assert_eq!(answered["question"]["answer"], "prod");
    assert_eq!(answered["question"]["answered_by"]["id"], "alice");

    let duplicate_answer = with_principal(
        client
            .post(format!("{base}/sessions/s-actions/respond"))
            .json(&json!({
                "interaction_id": question.interaction_id,
                "answer": "dev",
            })),
        &alice(),
    )
    .send()
    .await
    .expect("duplicate answer");
    assert_eq!(duplicate_answer.status(), 409);

    let second = session
        .ask_question(QuestionRequest::new("Cancel me?"))
        .await
        .expect("second question");
    let bob_cancel = with_principal(
        client
            .post(format!("{base}/sessions/s-actions/cancel"))
            .json(&json!({ "interaction_id": second.interaction_id })),
        &bob(),
    )
    .send()
    .await
    .expect("bob cancel");
    assert_eq!(bob_cancel.status(), 403);

    let cancelled: Value = with_principal(
        client
            .post(format!("{base}/sessions/s-actions/cancel"))
            .json(&json!({ "interaction_id": second.interaction_id })),
        &alice(),
    )
    .send()
    .await
    .expect("cancel")
    .json()
    .await
    .expect("cancel json");
    assert_eq!(cancelled["cancelled"], true);
    let cancelled_question = fixture
        .execution_store
        .get_question(&second.interaction_id)
        .await
        .expect("question")
        .expect("stored question");
    assert_eq!(cancelled_question.status, QuestionStatus::Cancelled);

    let identity = ExecutionIdentity {
        session_id: "s-actions".into(),
        submission_id: "sub-unknown".into(),
        attempt_id: "attempt-unknown".into(),
        tool_call_index: 0,
        call_id: "old-call".into(),
    };
    let mut unknown = ToolExecution::proposed(&identity, "write_file", "args-hash", 1_000);
    unknown.state = ToolExecutionState::Started;
    unknown.started_at_ms = Some(1_000);
    unknown.updated_at_ms = 1_000;
    fixture
        .execution_store
        .insert_execution(unknown.clone())
        .await
        .expect("insert unknown");

    let bob_reconcile = with_principal(
        client
            .post(format!("{base}/sessions/s-actions/reconcile"))
            .json(&json!({
                "execution_id": unknown.execution_id,
                "outcome": "committed",
                "result_summary": { "content": "reconciled" },
                "reason": "manual check",
            })),
        &bob(),
    )
    .send()
    .await
    .expect("bob reconcile");
    assert_eq!(bob_reconcile.status(), 403);

    let model_actor = with_principal(
        client
            .post(format!("{base}/sessions/s-actions/reconcile"))
            .json(&json!({
                "execution_id": unknown.execution_id,
                "outcome": "committed",
                "reason": "manual check",
                "actor": { "id": "model", "kind": "system" },
            })),
        &alice(),
    )
    .send()
    .await
    .expect("model actor");
    assert_eq!(model_actor.status(), 409);
    assert_eq!(
        model_actor.json::<Value>().await.expect("model actor")["code"],
        "RECONCILE_REJECTED"
    );

    let reconciled: Value = with_principal(
        client
            .post(format!("{base}/sessions/s-actions/reconcile"))
            .json(&json!({
                "execution_id": unknown.execution_id,
                "outcome": "committed",
                "result_summary": { "content": "reconciled" },
                "reason": "manual check",
                "actor": { "id": "spoofed", "kind": "user" },
            })),
        &alice(),
    )
    .send()
    .await
    .expect("reconcile")
    .json()
    .await
    .expect("reconcile json");
    assert_eq!(reconciled["state"], "reconciled");
    assert_eq!(reconciled["decision_origin"], "alice");
    assert_eq!(
        reconciled["result_summary"]["result"]["content"],
        "reconciled"
    );

    let audit: Value = with_principal(
        client.get(format!("{base}/sessions/s-actions/audit")),
        &alice(),
    )
    .send()
    .await
    .expect("audit")
    .json()
    .await
    .expect("audit json");
    assert!(audit.as_array().expect("audit array").iter().any(|event| {
        event["kind"] == "reconcile"
            && event["actor"]["id"] == "alice"
            && event["decision"] == "reconcile"
    }));

    let second_reconcile = with_principal(
        client
            .post(format!("{base}/sessions/s-actions/reconcile"))
            .json(&json!({
                "execution_id": unknown.execution_id,
                "outcome": "failed",
                "reason": "already done",
            })),
        &alice(),
    )
    .send()
    .await
    .expect("second reconcile");
    assert_eq!(second_reconcile.status(), 409);
    assert_eq!(
        second_reconcile.json::<Value>().await.expect("second")["code"],
        "RECONCILE_REJECTED"
    );

    fixture.server.stop();
}

#[tokio::test]
async fn http_api_manages_owned_environments_with_lifecycle_and_sandbox_readiness() {
    let fixture = start_fixture(true).await;
    let client = &fixture.client;
    let base = &fixture.base;

    let created: Value = with_principal(
        client
            .post(format!("{base}/environments"))
            .json(&json!({ "profile": { "image": "alpine:3.20" } })),
        &alice(),
    )
    .send()
    .await
    .expect("create environment")
    .json()
    .await
    .expect("environment json");
    let environment_id = created["environment"]["environment_id"]
        .as_str()
        .expect("environment id")
        .to_owned();
    assert_eq!(created["environment"]["state"], "unprovisioned");
    assert_eq!(created["environment"]["isolation"], "none");
    assert_eq!(created["environment"]["profile"]["image"], "alpine:3.20");
    assert_eq!(
        created["environment"]["profile_hash"]
            .as_str()
            .expect("hash")
            .len(),
        64
    );
    assert_eq!(created["owner"]["id"], "alice");

    let alice_list: Value = with_principal(client.get(format!("{base}/environments")), &alice())
        .send()
        .await
        .expect("alice list")
        .json()
        .await
        .expect("list json");
    assert_eq!(alice_list.as_array().expect("envs").len(), 1);
    let bob_list: Value = with_principal(client.get(format!("{base}/environments")), &bob())
        .send()
        .await
        .expect("bob list")
        .json()
        .await
        .expect("list json");
    assert!(bob_list.as_array().expect("envs").is_empty());

    let bob_get = with_principal(
        client.get(format!("{base}/environments/{environment_id}")),
        &bob(),
    )
    .send()
    .await
    .expect("bob get");
    assert_eq!(bob_get.status(), 403);

    let bob_provision = with_principal(
        client.post(format!("{base}/environments/{environment_id}/provision")),
        &bob(),
    )
    .send()
    .await
    .expect("bob provision");
    assert_eq!(bob_provision.status(), 403);

    let provisioned: Value = with_principal(
        client.post(format!("{base}/environments/{environment_id}/provision")),
        &alice(),
    )
    .send()
    .await
    .expect("provision")
    .json()
    .await
    .expect("provision json");
    assert_eq!(provisioned["environment"]["state"], "ready");
    assert_eq!(provisioned["environment"]["isolation"], "sandbox");
    assert_eq!(provisioned["lease_owner"], "http-api");

    let fetched: Value = with_principal(
        client.get(format!("{base}/environments/{environment_id}")),
        &alice(),
    )
    .send()
    .await
    .expect("get environment")
    .json()
    .await
    .expect("get env json");
    assert_eq!(fetched["environment"]["state"], "ready");

    let bob_stop = with_principal(
        client.post(format!("{base}/environments/{environment_id}/stop")),
        &bob(),
    )
    .send()
    .await
    .expect("bob stop");
    assert_eq!(bob_stop.status(), 403);

    let stopped: Value = with_principal(
        client.post(format!("{base}/environments/{environment_id}/stop")),
        &alice(),
    )
    .send()
    .await
    .expect("stop")
    .json()
    .await
    .expect("stop json");
    assert_eq!(stopped["environment"]["state"], "stopped");
    assert_eq!(stopped["environment"]["isolation"], "none");

    let unknown = with_principal(
        client.get(format!("{base}/environments/env-missing")),
        &alice(),
    )
    .send()
    .await
    .expect("unknown env");
    assert_eq!(unknown.status(), 404);
    assert_eq!(
        unknown.json::<Value>().await.expect("unknown")["code"],
        "TASK_NOT_FOUND"
    );

    fixture.server.stop();
}

#[tokio::test]
async fn http_api_rejects_bad_environment_profile_and_missing_manager() {
    let fixture = start_fixture(false).await;
    let base = &fixture.base;
    let response = with_principal(
        fixture
            .client
            .post(format!("{base}/environments"))
            .json(&json!({ "profile": { "image": "alpine:3.20" } })),
        &alice(),
    )
    .send()
    .await
    .expect("missing manager");
    assert_eq!(response.status(), 400);
    assert_eq!(
        response.json::<Value>().await.expect("missing manager")["code"],
        "INVALID_GRAPH"
    );
    fixture.server.stop();

    let fixture = start_fixture(true).await;
    let invalid = with_principal(
        fixture
            .client
            .post(format!("{}/environments", fixture.base))
            .json(&json!({
                "profile": {
                    "image": "alpine:3.20",
                    "writable_paths": ["/workspace"],
                    "readonly_paths": ["/workspace"],
                }
            })),
        &alice(),
    )
    .send()
    .await
    .expect("invalid profile");
    assert_eq!(invalid.status(), 400);
    assert_eq!(
        invalid.json::<Value>().await.expect("invalid profile")["code"],
        "INVALID_GRAPH"
    );
    fixture.server.stop();
}
