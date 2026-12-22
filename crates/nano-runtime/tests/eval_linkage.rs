//! Eval rows linked to real session/turn/run ids, trace events, and query API.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use nano_checkpoint_sqlite::SqliteSaver;
use nano_prebuilt::{FnModel, Message};
use nano_runtime::{
    EvidenceApi, ExecutionStore, IntakeVerdict, MemoryExecutionStore, SessionManager,
    SqliteExecutionStore, TraceEventKind, create_deep_agent,
};
use serde_json::Value;

fn manager_with_memory_store() -> (Arc<MemoryExecutionStore>, SessionManager) {
    let store = Arc::new(MemoryExecutionStore::new());
    let model = FnModel::new(|_messages: &[Message]| Ok(Message::assistant("ok")));
    let agent = create_deep_agent(Arc::new(model))
        .atomic_backend(Arc::clone(&store) as Arc<_>, store.checkpoint_reader())
        .compile()
        .expect("compile");
    (store, SessionManager::new(agent, None))
}

fn manager_with_sqlite_store(path: &std::path::Path) -> SessionManager {
    let store = Arc::new(SqliteExecutionStore::open(path).expect("open sqlite"));
    let model = FnModel::new(|_messages: &[Message]| Ok(Message::assistant("ok")));
    let reader = Arc::new(SqliteSaver::open(path).expect("open checkpoint sqlite"));
    let agent = create_deep_agent(Arc::new(model))
        .atomic_backend(store as Arc<_>, reader)
        .compile()
        .expect("compile");
    SessionManager::new(agent, None)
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

#[tokio::test]
async fn session_eval_links_rows_to_real_turn_run_and_trace_events() {
    let (store, manager) = manager_with_memory_store();
    let session = manager.create("eval-session");
    session.send("run a real turn").await.expect("send");
    let submission_id = session
        .binding()
        .await
        .expect("binding")
        .and_then(|binding| binding.submission_id)
        .expect("real submission id");
    let before = session.trace().await.expect("trace before eval");
    let parent_event_id = before.last().expect("model trace event").event_id.clone();
    assert_eq!(before[0].kind, TraceEventKind::Model);

    let run = session
        .run_intake_eval("run-1", true)
        .await
        .expect("run eval");
    assert_eq!(run.session_id, "eval-session");
    assert_eq!(run.run_id, "run-1");
    assert_eq!(run.passed, 20);
    assert_eq!(run.rows.len(), 20);
    assert_eq!(
        run.rows
            .iter()
            .filter(|row| row.expected == IntakeVerdict::Pass)
            .count(),
        7
    );

    let trace = session.trace().await.expect("trace");
    let eval_events: Vec<_> = trace
        .iter()
        .filter(|event| event.kind == TraceEventKind::Eval)
        .collect();
    assert_eq!(eval_events.len(), 20);
    for row in &run.rows {
        assert_eq!(row.session_id, "eval-session");
        assert_eq!(row.turn_id, submission_id);
        assert_eq!(row.run_id, "run-1");
        assert_eq!(row.runtime_event_ids.len(), 1);
        let event = eval_events
            .iter()
            .find(|event| event.event_id == row.runtime_event_ids[0])
            .expect("linked trace event");
        assert_eq!(event.name, row.case_id);
        assert_eq!(event.session_id, "eval-session");
        assert_eq!(event.submission_id.as_deref(), Some(submission_id.as_str()));
        assert_eq!(
            event.parent_event_id.as_deref(),
            Some(parent_event_id.as_str())
        );
        assert_eq!(event.attributes["run_id"], "run-1");
        assert_eq!(event.attributes["case_id"], row.case_id);
        assert_eq!(event.attributes["turn_id"], submission_id);
        assert_eq!(event.attributes["session_id"], "eval-session");
    }

    // Query paths: execution store by session/run/turn, and Session facade.
    let all_rows = store.list_eval_results("eval-session").await.expect("rows");
    assert_eq!(all_rows.len(), 20);
    let run_rows = store
        .list_eval_results_for_run("eval-session", "run-1")
        .await
        .expect("run rows");
    assert_eq!(run_rows, run.rows);
    let turn_rows = store
        .list_eval_results_for_turn("eval-session", &submission_id)
        .await
        .expect("turn rows");
    assert_eq!(turn_rows, run.rows);
    assert_eq!(
        session.eval_results().await.expect("session rows"),
        run.rows
    );
    assert_eq!(
        session
            .eval_results_for_turn(&submission_id)
            .await
            .expect("session turn rows"),
        run.rows
    );
    assert_eq!(session.eval_runs().await.expect("runs"), vec![run.clone()]);
    assert_eq!(
        session
            .eval_runs_for_turn(&submission_id)
            .await
            .expect("turn runs"),
        vec![run.clone()]
    );
    assert_eq!(
        session.eval_run("run-1").await.expect("run"),
        Some(run.clone())
    );
    assert_eq!(session.eval_run("missing").await.expect("missing"), None);

    // Re-running the same run id is rejected before writing duplicate trace rows.
    let duplicate = session
        .run_intake_eval("run-1", true)
        .await
        .expect_err("duplicate run id");
    assert!(duplicate.to_string().contains("already exists"));
    assert_eq!(
        session
            .trace()
            .await
            .expect("trace")
            .iter()
            .filter(|event| event.kind == TraceEventKind::Eval)
            .count(),
        20
    );

    // A second eval run groups independently and links to the same turn.
    let second = session
        .run_intake_eval("run-2", false)
        .await
        .expect("second run");
    assert_eq!(second.run_id, "run-2");
    assert_eq!(second.rows.len(), 20);
    assert_eq!(session.eval_runs().await.expect("runs").len(), 2);

    // Run ids are scoped to a session: another session can reuse the same id.
    let other = manager.create("eval-session-2");
    let other_run = other
        .run_intake_eval("run-1", true)
        .await
        .expect("same run id in another session");
    assert_eq!(other_run.session_id, "eval-session-2");
    assert_eq!(other.eval_runs().await.expect("other runs").len(), 1);
    assert_eq!(session.eval_runs().await.expect("runs").len(), 2);
    assert_eq!(
        store
            .list_eval_results_for_run("eval-session-2", "run-1")
            .await
            .expect("other run rows")
            .len(),
        20
    );
}

#[tokio::test]
async fn fresh_session_eval_binds_a_real_submission_and_persists_in_sqlite() {
    let path = temp_sqlite("eval-linkage");
    let submission_id;
    {
        let manager = manager_with_sqlite_store(&path);
        let session = manager.create("eval-fresh");
        let run = session
            .run_intake_eval("run-fresh", true)
            .await
            .expect("fresh eval");
        assert_eq!(run.passed, 20);
        submission_id = session
            .binding()
            .await
            .expect("binding")
            .and_then(|binding| binding.submission_id)
            .expect("bound eval submission");
        assert!(submission_id.starts_with("sub-"));
        assert!(run.rows.iter().all(|row| row.turn_id == submission_id));
        let trace = session.trace().await.expect("trace");
        assert_eq!(trace.len(), 20);
        assert!(
            trace
                .iter()
                .all(|event| event.submission_id.as_deref() == Some(submission_id.as_str()))
        );
    }
    let reopened = manager_with_sqlite_store(&path);
    let session = reopened.open("eval-fresh");
    let runs = session.eval_runs().await.expect("persisted runs");
    assert_eq!(runs.len(), 1);
    let run = session
        .eval_run("run-fresh")
        .await
        .expect("run")
        .expect("present");
    assert_eq!(run.passed, 20);
    assert_eq!(
        session
            .eval_results_for_turn(&submission_id)
            .await
            .expect("query turn")
            .len(),
        20
    );
    assert_eq!(
        session.trace().await.expect("trace").len(),
        20,
        "eval trace events must persist across reopen"
    );
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn evidence_service_api_exposes_audit_trace_and_eval_queries() {
    let (store, manager) = manager_with_memory_store();
    let session = manager.create("api-session");
    session.send("hello").await.expect("send");
    let submission_id = session
        .binding()
        .await
        .expect("binding")
        .and_then(|binding| binding.submission_id)
        .expect("submission id");
    let run = session
        .run_intake_eval("run-api", true)
        .await
        .expect("eval");
    let event_id = run.rows[0].runtime_event_ids[0].clone();

    let server = EvidenceApi::new(manager)
        .bind("127.0.0.1:0")
        .await
        .expect("bind evidence api");
    let base = server.base_url();
    let client = reqwest::Client::new();

    let health: Value = client
        .get(format!("{base}/health"))
        .send()
        .await
        .expect("health")
        .json()
        .await
        .expect("health json");
    assert_eq!(health["status"], "ok");

    let audit: Value = client
        .get(format!("{base}/sessions/api-session/audit"))
        .send()
        .await
        .expect("audit")
        .json()
        .await
        .expect("audit json");
    assert!(audit.as_array().expect("audit array").is_empty());

    let trace: Value = client
        .get(format!("{base}/sessions/api-session/trace"))
        .send()
        .await
        .expect("trace")
        .json()
        .await
        .expect("trace json");
    assert_eq!(trace["session_id"], "api-session");
    let events = trace["events"].as_array().expect("trace events");
    assert_eq!(events.len(), 21, "one model + twenty eval events");
    assert!(events.iter().any(|event| event["event_id"] == event_id));
    let roots = trace["tree"].as_array().expect("trace tree");
    assert!(
        roots
            .iter()
            .any(|node| node["children"].as_array().is_some_and(|children| {
                children
                    .iter()
                    .any(|child| child["event"]["event_id"] == event_id)
            }))
    );

    let by_run: Value = client
        .get(format!("{base}/sessions/api-session/eval?run_id=run-api"))
        .send()
        .await
        .expect("eval by run")
        .json()
        .await
        .expect("eval json");
    assert_eq!(by_run.as_array().expect("runs").len(), 1);
    assert_eq!(by_run[0]["passed"], 20);
    assert_eq!(by_run[0]["rows"][0]["turn_id"], submission_id);
    assert_eq!(by_run[0]["rows"][0]["runtime_event_ids"][0], event_id);

    let by_turn: Value = client
        .get(format!(
            "{base}/sessions/api-session/eval?turn_id={submission_id}"
        ))
        .send()
        .await
        .expect("eval by turn")
        .json()
        .await
        .expect("eval turn json");
    assert_eq!(by_turn[0]["run_id"], "run-api");

    let triggered: Value = client
        .post(format!("{base}/sessions/api-session/eval"))
        .json(&serde_json::json!({ "run_id": "run-api-2", "enable_rewrite": true }))
        .send()
        .await
        .expect("trigger eval")
        .json()
        .await
        .expect("trigger json");
    assert_eq!(triggered["run_id"], "run-api-2");
    assert_eq!(triggered["passed"], 20);
    assert_eq!(
        store
            .list_eval_results("api-session")
            .await
            .expect("stored rows")
            .len(),
        40
    );
    server.stop();
}

#[tokio::test]
async fn postgres_eval_results_persist_when_configured() {
    let Some(url) = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok() else {
        return;
    };
    let store = nano_runtime::PostgresExecutionStore::connect(&url)
        .await
        .expect("connect postgres");
    let session_id = format!(
        "s-pg-eval-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    );
    let run = nano_runtime::run_eval_suite(&session_id, "run-pg", true);
    for row in &run.rows {
        let stored = store
            .append_eval_result(row.clone())
            .await
            .expect("append eval");
        assert_eq!(stored.case_id, row.case_id);
    }
    let stored = store
        .list_eval_results(&session_id)
        .await
        .expect("list eval");
    assert_eq!(stored.len(), 20);
    assert_eq!(
        store
            .list_eval_results_for_run(&session_id, "run-pg")
            .await
            .expect("by run")
            .len(),
        20
    );
    assert!(
        store.append_eval_result(run.rows[0].clone()).await.is_err(),
        "duplicate (run_id, case_id) must be rejected"
    );
}
