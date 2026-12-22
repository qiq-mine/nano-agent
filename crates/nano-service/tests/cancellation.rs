//! Service-layer active cancellation, client disconnect, and CancelRun jobs.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use nano_prebuilt::{
    ChatModel, Effect, FnModel, Message, ModelContext, Tool, ToolContext, ToolDescriptor,
    ToolOutput, ToolRegistry,
};
use nano_runtime::{
    ExecutionStore, ManualClock, MemoryExecutionStore, PolicyEngine, Principal, PrincipalKind,
    SessionManager, ToolExecutionState, create_deep_agent,
};
use nano_service::{
    HttpApi, JobKind, JobRequest, JobStatus, MemoryServiceStore, ServiceApi, ServiceStore,
    ServiceWorker,
};
use nano_types::{ErrorCode, GraphError, Result};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::Notify;

struct DropCounter(Arc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct SlowModel {
    started: Arc<Notify>,
    dropped: Arc<AtomicUsize>,
}

#[async_trait]
impl ChatModel for SlowModel {
    async fn invoke(&self, _messages: &[Message]) -> Result<Message> {
        Err(GraphError::Internal("slow model requires context".into()))
    }

    async fn invoke_with_context(
        &self,
        _messages: &[Message],
        ctx: &ModelContext<'_>,
    ) -> Result<Message> {
        let started = Arc::clone(&self.started);
        let dropped = Arc::clone(&self.dropped);
        let token = ctx.cancel_token().clone();
        let node = ctx.node.to_string();
        started.notify_one();
        let _guard = DropCounter(dropped);
        token.cancelled().await;
        Err(GraphError::NodeCancelled { node })
    }
}

fn alice() -> Principal {
    Principal {
        id: "alice".into(),
        kind: PrincipalKind::User,
        display_name: Some("Alice".into()),
    }
}

fn slow_sessions() -> (
    SessionManager,
    Arc<MemoryExecutionStore>,
    Arc<Notify>,
    Arc<AtomicUsize>,
) {
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicUsize::new(0));
    let model = SlowModel {
        started: Arc::clone(&started),
        dropped: Arc::clone(&dropped),
    };
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(model))
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .clock(Arc::new(ManualClock::new(1_000)))
        .compile()
        .expect("compile");
    (SessionManager::new(agent, None), store, started, dropped)
}

async fn wait_until(condition: impl Fn() -> bool, message: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !condition() {
        assert!(tokio::time::Instant::now() < deadline, "{message}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn with_principal(request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    request
        .header("x-nano-principal-id", "alice")
        .header("x-nano-principal-kind", "user")
        .header("x-nano-principal-display-name", "Alice")
}

#[tokio::test]
async fn http_cancel_endpoint_cancels_active_messages_run() {
    let (sessions, _store, started, dropped) = slow_sessions();
    let clock = Arc::new(ManualClock::new(1_000));
    let service_store: Arc<dyn ServiceStore> = Arc::new(MemoryServiceStore::new());
    let api = ServiceApi::new(Arc::clone(&service_store), clock.clone());
    api.assign_session_owner("s-http-cancel", alice())
        .await
        .expect("owner");
    let http = HttpApi::new(api, sessions.clone());
    let server = http.bind("127.0.0.1:0").await.expect("bind");
    let base = server.base_url();
    let client = reqwest::Client::new();

    let request = {
        let client = client.clone();
        let url = format!("{base}/sessions/s-http-cancel/messages");
        tokio::spawn(async move {
            with_principal(client.post(url))
                .json(&json!({ "text": "slow", "run_id": "run-http-cancel" }))
                .send()
                .await
                .expect("messages request")
        })
    };
    started.notified().await;

    let cancel: Value =
        with_principal(client.post(format!("{base}/sessions/s-http-cancel/cancel")))
            .json(&json!({ "run_id": "run-http-cancel" }))
            .send()
            .await
            .expect("cancel request")
            .error_for_status()
            .expect("cancel status")
            .json()
            .await
            .expect("cancel json");
    assert_eq!(cancel["cancelled"], json!(true));
    assert_eq!(cancel["active_runs_cancelled"], json!(1));
    assert_eq!(cancel["run_id"], json!("run-http-cancel"));

    let response = tokio::time::timeout(Duration::from_secs(3), request)
        .await
        .expect("messages request finishes promptly")
        .expect("join");
    assert_eq!(response.status(), 409);
    let body: Value = response.json().await.expect("error json");
    assert_eq!(body["code"], json!(ErrorCode::NodeCancelled.as_str()));
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    wait_until(
        || sessions.open("s-http-cancel").active_run_ids().is_empty(),
        "active run registry cleared",
    )
    .await;
    server.stop();
}

#[tokio::test]
async fn http_sse_client_disconnect_cancels_background_run() {
    let (sessions, _store, started, dropped) = slow_sessions();
    let clock = Arc::new(ManualClock::new(1_000));
    let service_store: Arc<dyn ServiceStore> = Arc::new(MemoryServiceStore::new());
    let api = ServiceApi::new(service_store, clock);
    api.assign_session_owner("s-sse-drop", alice())
        .await
        .expect("owner");
    let http = HttpApi::new(api, sessions.clone());
    let server = http.bind("127.0.0.1:0").await.expect("bind");
    let base = server.base_url();
    let client = reqwest::Client::new();

    let response = with_principal(client.post(format!("{base}/sessions/s-sse-drop/stream")))
        .json(&json!({
            "text": "slow",
            "run_id": "run-sse-drop",
            "modes": ["values"]
        }))
        .send()
        .await
        .expect("stream response");
    assert_eq!(response.status(), 200);
    started.notified().await;
    drop(response);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while dropped.load(Ordering::SeqCst) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "SSE client disconnect must cancel model work"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    wait_until(
        || sessions.open("s-sse-drop").active_run_ids().is_empty(),
        "active run registry cleared",
    )
    .await;
    let binding = sessions
        .open("s-sse-drop")
        .binding()
        .await
        .expect("binding");
    assert!(
        binding
            .as_ref()
            .is_none_or(|binding| binding.completed_turns.is_empty())
    );
    server.stop();
}

#[tokio::test]
async fn worker_cancel_run_job_stops_in_flight_turn_job() {
    let (sessions, _store, started, dropped) = slow_sessions();
    let clock = Arc::new(ManualClock::new(1_000));
    let service_store: Arc<dyn ServiceStore> = Arc::new(MemoryServiceStore::new());
    let api = ServiceApi::new(Arc::clone(&service_store), clock.clone());
    api.assign_session_owner("s-worker-cancel", alice())
        .await
        .expect("owner");
    let turn_job = api
        .submit_turn_with_identity(
            &alice(),
            "s-worker-cancel",
            "slow",
            None,
            Some("run-worker-cancel"),
        )
        .await
        .expect("turn job");
    let cancel_job = api
        .submit_cancel_run(&alice(), "s-worker-cancel", Some("run-worker-cancel"))
        .await
        .expect("cancel job");
    assert_eq!(cancel_job.kind, JobKind::CancelRun);
    let encoded = serde_json::to_value(&cancel_job.request).expect("encode cancel run");
    assert_eq!(encoded["type"], json!("cancel_run"));
    let decoded: JobRequest = serde_json::from_value(encoded).expect("decode cancel run");
    assert_eq!(decoded, cancel_job.request);

    let worker = ServiceWorker::new(
        "worker-cancel",
        Arc::clone(&service_store),
        clock,
        sessions.clone(),
    );
    let turn_worker = {
        let worker = worker.clone();
        tokio::spawn(async move { worker.process_next_job().await })
    };
    started.notified().await;

    let cancelled = worker
        .process_next_job()
        .await
        .expect("process cancel job")
        .expect("cancel job completed");
    assert_eq!(cancelled.job_id, cancel_job.job_id);
    assert_eq!(cancelled.status, JobStatus::Completed);
    assert_eq!(
        cancelled.result.expect("result")["cancelled_runs"],
        json!(1)
    );

    let turn = tokio::time::timeout(Duration::from_secs(3), turn_worker)
        .await
        .expect("turn job finishes promptly")
        .expect("join")
        .expect("worker result")
        .expect("turn job");
    assert_eq!(turn.job_id, turn_job.job_id);
    assert_eq!(turn.status, JobStatus::Failed);
    assert!(turn.error.unwrap_or_default().contains("cancelled"));
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    wait_until(
        || sessions.open("s-worker-cancel").active_run_ids().is_empty(),
        "active run registry cleared",
    )
    .await;
    let binding = sessions
        .open("s-worker-cancel")
        .binding()
        .await
        .expect("binding");
    assert!(
        binding
            .as_ref()
            .is_none_or(|binding| binding.completed_turns.is_empty())
    );
}

#[tokio::test]
async fn http_messages_client_disconnect_cancels_active_run() {
    let (sessions, _store, started, dropped) = slow_sessions();
    let clock = Arc::new(ManualClock::new(1_000));
    let service_store: Arc<dyn ServiceStore> = Arc::new(MemoryServiceStore::new());
    let api = ServiceApi::new(service_store, clock);
    api.assign_session_owner("s-msg-drop", alice())
        .await
        .expect("owner");
    let http = HttpApi::new(api, sessions.clone());
    let server = http.bind("127.0.0.1:0").await.expect("bind");
    let addr = server.addr();
    let body = r#"{"text":"slow","run_id":"run-msg-drop"}"#;
    let request = format!(
        "POST /sessions/s-msg-drop/messages HTTP/1.1\r\nHost: {addr}\r\nx-nano-principal-id: alice\r\nx-nano-principal-kind: user\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut socket = TcpStream::connect(addr).await.expect("connect");
    socket.write_all(request.as_bytes()).await.expect("write");
    started.notified().await;
    drop(socket);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while dropped.load(Ordering::SeqCst) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "messages client disconnect must cancel model work"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    server.stop();
}

struct SlowTool {
    calls: Arc<AtomicUsize>,
    started: Arc<Notify>,
    dropped: Arc<AtomicUsize>,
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
        Err(GraphError::Internal("slow_tool requires context".into()))
    }

    async fn call_with_context(
        &self,
        _arguments: Value,
        ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let _guard = DropCounter(Arc::clone(&self.dropped));
        self.started.notify_one();
        ctx.cancel_token().cancelled().await;
        Err(GraphError::NodeCancelled {
            node: ctx.node.to_string(),
        })
    }
}

fn slow_tool_sessions() -> (
    SessionManager,
    Arc<MemoryExecutionStore>,
    Arc<Notify>,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let tool = SlowTool {
        calls: Arc::clone(&calls),
        started: Arc::clone(&started),
        dropped: Arc::clone(&dropped),
    };
    let model = FnModel::new(|messages: &[Message]| {
        let saw_tool = messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }));
        Ok(if saw_tool {
            Message::assistant("done")
        } else {
            Message::assistant_with_tool_calls(
                "",
                vec![nano_prebuilt::ToolCall::new("c1", "slow_tool", json!({}))],
            )
        })
    });
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(model))
        .tools(ToolRegistry::new().with_tool(tool))
        .policy(PolicyEngine::new())
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .clock(Arc::new(ManualClock::new(1_000)))
        .compile()
        .expect("compile");
    (
        SessionManager::new(agent, None),
        store,
        started,
        dropped,
        calls,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_worker_cancels_running_tool_and_marks_journal_unknown() {
    let (sessions, store, started, dropped, calls) = slow_tool_sessions();
    let clock = Arc::new(ManualClock::new(1_000));
    let service_store: Arc<dyn ServiceStore> = Arc::new(MemoryServiceStore::new());
    let api = ServiceApi::new(Arc::clone(&service_store), clock.clone());
    api.assign_session_owner("stale-tool-session", alice())
        .await
        .expect("owner");
    let job = api
        .submit_turn(&alice(), "stale-tool-session", "slow")
        .await
        .expect("turn job");
    let worker = ServiceWorker::new(
        "stale-tool-worker",
        Arc::clone(&service_store),
        clock.clone(),
        sessions.clone(),
    )
    .with_lease_ms(100)
    .with_heartbeat_interval_ms(40);
    let mut lost_rx = worker.subscribe_lease_lost();
    let worker_task = tokio::spawn(async move { worker.process_next_job().await });
    started.notified().await;

    let thief = service_store
        .claim_job("thief-tool-worker", 100, 1_101)
        .await
        .expect("reclaim")
        .expect("expired lease is reclaimable");
    assert_eq!(thief.job_id, job.job_id);
    clock.set(1_101);

    let lost = tokio::time::timeout(Duration::from_secs(3), lost_rx.recv())
        .await
        .expect("lease lost")
        .expect("lease-lost event");
    assert_eq!(lost.job_id, job.job_id);

    let error = tokio::time::timeout(Duration::from_secs(3), worker_task)
        .await
        .expect("stale worker finishes promptly")
        .expect("join")
        .expect_err("stale worker cannot complete");
    assert!(matches!(
        error,
        nano_service::ServiceError::StaleLease { .. }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let records = store
            .list_executions("stale-tool-session")
            .await
            .expect("journal");
        if records
            .iter()
            .any(|record| record.state == ToolExecutionState::Unknown)
        {
            assert!(
                records
                    .iter()
                    .all(|record| record.state != ToolExecutionState::Committed)
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "started tool must become unknown after stale cancellation"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        dropped.load(Ordering::SeqCst) >= 1,
        "tool future must be dropped/cancelled"
    );
    let binding = sessions
        .open("stale-tool-session")
        .binding()
        .await
        .expect("binding");
    assert!(
        binding
            .as_ref()
            .is_none_or(|binding| binding.completed_turns.is_empty())
    );
    let stored = service_store
        .get_job(&job.job_id)
        .await
        .expect("job")
        .expect("job");
    assert_eq!(stored.status, JobStatus::Leased);
    assert_eq!(stored.fencing_token, 2);
    assert!(stored.result.is_none());
}
