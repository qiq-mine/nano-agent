//! S01: durable stream event records, uniqueness, replay query and watermark.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use nano_prebuilt::{FnModel, Message};
use nano_runtime::{
    ExecutionStore, MemoryExecutionStore, SessionManager, SqliteExecutionStore, create_deep_agent,
};
use nano_stream::StreamModes;
use nano_types::{GraphError, StreamEnvelope, StreamPart};
use serde_json::json;

fn event(session_id: &str, seq: u64, run_id: &str, event_id: &str) -> StreamEnvelope {
    StreamEnvelope::new(
        event_id,
        seq,
        session_id,
        Some(run_id.to_owned()),
        Some("attempt-1".to_owned()),
        None,
        1_000 + seq,
        StreamPart::Values {
            ns: Vec::new(),
            data: json!({ "seq": seq }),
            interrupts: Vec::new(),
        },
    )
    .with_run_id(Some(run_id.to_owned()))
}

#[tokio::test]
async fn memory_stream_events_enforce_uniqueness_and_contiguous_watermark() {
    let store = MemoryExecutionStore::new();
    let first = event("s-memory", 1, "run-1", "evt-1");
    let second = event("s-memory", 2, "run-1", "evt-2");
    assert_eq!(
        store
            .append_stream_event(first.clone())
            .await
            .expect("append 1"),
        first
    );
    assert_eq!(
        store.stream_watermark("s-memory").await.expect("wm"),
        Some(1)
    );
    store
        .append_stream_event(second.clone())
        .await
        .expect("append 2");
    assert_eq!(
        store.stream_watermark("s-memory").await.expect("wm"),
        Some(2)
    );
    assert_eq!(
        store.list_stream_events("s-memory", 0).await.expect("list"),
        vec![first.clone(), second.clone()]
    );
    assert_eq!(
        store
            .list_stream_events("s-memory", 1)
            .await
            .expect("list after"),
        vec![second.clone()]
    );
    assert!(
        store
            .list_stream_events("s-memory", 2)
            .await
            .expect("empty")
            .is_empty()
    );

    let duplicate_seq = event("s-memory", 2, "run-1", "evt-other");
    let error = store
        .append_stream_event(duplicate_seq)
        .await
        .expect_err("duplicate seq must fail");
    assert!(matches!(error, GraphError::InvalidGraph(_)), "{error}");
    let duplicate_id = event("s-memory", 3, "run-1", "evt-1");
    let error = store
        .append_stream_event(duplicate_id)
        .await
        .expect_err("duplicate event_id must fail");
    assert!(matches!(error, GraphError::InvalidGraph(_)), "{error}");
    assert_eq!(
        store.stream_watermark("s-memory").await.expect("wm"),
        Some(2)
    );
    assert_eq!(
        store
            .list_stream_events("s-memory", 0)
            .await
            .expect("unchanged")
            .len(),
        2
    );

    // Out-of-order events do not advance the contiguous watermark until gaps fill.
    store
        .append_stream_event(event("s-gap", 2, "run-gap", "evt-gap-2"))
        .await
        .expect("append seq 2");
    assert_eq!(store.stream_watermark("s-gap").await.expect("wm"), None);
    store
        .append_stream_event(event("s-gap", 1, "run-gap", "evt-gap-1"))
        .await
        .expect("append seq 1");
    assert_eq!(store.stream_watermark("s-gap").await.expect("wm"), Some(2));
    store
        .append_stream_event(event("s-gap", 4, "run-gap", "evt-gap-4"))
        .await
        .expect("append seq 4");
    assert_eq!(store.stream_watermark("s-gap").await.expect("wm"), Some(2));
    store
        .append_stream_event(event("s-gap", 3, "run-gap", "evt-gap-3"))
        .await
        .expect("append seq 3");
    assert_eq!(store.stream_watermark("s-gap").await.expect("wm"), Some(4));
    let seqs: Vec<u64> = store
        .list_stream_events("s-gap", 0)
        .await
        .expect("list gap")
        .into_iter()
        .map(|event| event.seq)
        .collect();
    assert_eq!(seqs, vec![1, 2, 3, 4]);

    let zero = event("s-invalid", 0, "run", "evt-zero");
    assert!(matches!(
        store.append_stream_event(zero).await,
        Err(GraphError::InvalidGraph(_))
    ));
    let empty_id = event("s-invalid", 1, "run", " ");
    assert!(matches!(
        store.append_stream_event(empty_id).await,
        Err(GraphError::InvalidGraph(_))
    ));
}

#[tokio::test]
async fn sqlite_stream_events_survive_restart_with_run_identity() {
    let path = std::env::temp_dir().join(format!(
        "nano_stream_events_{}_{}.sqlite",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    {
        let store = SqliteExecutionStore::open(&path).expect("open sqlite");
        store
            .append_stream_event(event("s-sqlite", 1, "run-sqlite", "evt-sqlite-1"))
            .await
            .expect("append 1");
        store
            .append_stream_event(event("s-sqlite", 2, "run-sqlite", "evt-sqlite-2"))
            .await
            .expect("append 2");
        let error = store
            .append_stream_event(event("s-sqlite", 2, "run-sqlite", "evt-sqlite-other"))
            .await
            .expect_err("duplicate seq");
        assert!(matches!(error, GraphError::InvalidGraph(_)), "{error}");
    }
    let store = SqliteExecutionStore::open(&path).expect("reopen sqlite");
    let events = store
        .list_stream_events("s-sqlite", 0)
        .await
        .expect("list after restart");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].seq, 1);
    assert_eq!(events[1].seq, 2);
    assert_eq!(events[0].run_id.as_deref(), Some("run-sqlite"));
    assert_eq!(events[0].submission_id.as_deref(), Some("run-sqlite"));
    assert_eq!(
        store.stream_watermark("s-sqlite").await.expect("wm"),
        Some(2)
    );
    assert_eq!(
        store
            .list_stream_events("s-sqlite", 1)
            .await
            .expect("after 1")
            .into_iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>(),
        vec![2]
    );
    let error = store
        .append_stream_event(event("s-sqlite", 1, "run-sqlite", "evt-sqlite-new"))
        .await
        .expect_err("duplicate survives restart");
    assert!(matches!(error, GraphError::InvalidGraph(_)), "{error}");

    let conn = rusqlite::Connection::open(&path).expect("inspect sqlite");
    let run_id: String = conn
        .query_row(
            "SELECT run_id FROM nano_agent_stream_events WHERE session_id = 's-sqlite' AND seq = 1",
            [],
            |row| row.get(0),
        )
        .expect("persisted run_id column");
    assert_eq!(run_id, "run-sqlite");
    drop(conn);
    drop(store);
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn session_stream_persists_events_and_continues_seq_after_restart() {
    let model = FnModel::new(|_messages: &[Message]| Ok(Message::assistant("hello")));
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(model))
        .execution_store(Arc::clone(&store) as Arc<dyn ExecutionStore>)
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent, None).open("s-stream-persist");

    let mut first_stream = session
        .stream("first", StreamModes::all())
        .await
        .expect("stream");
    let mut first_events = Vec::new();
    while let Some(event) = first_stream.next().await {
        first_events.push(event);
    }
    first_stream.finish().await.expect("first finish");
    assert!(!first_events.is_empty());
    let first_last = first_events.last().expect("last").seq;
    let persisted = session
        .stream_events_after(0)
        .await
        .expect("persisted events");
    assert_eq!(persisted, first_events);
    assert_eq!(
        session.stream_watermark().await.expect("watermark"),
        Some(first_last)
    );
    assert_eq!(
        persisted[0].run_id.as_deref(),
        persisted[0].submission_id.as_deref()
    );
    assert!(persisted[0].run_id.is_some());

    let mut second_stream = session
        .stream("second", StreamModes::all())
        .await
        .expect("second stream");
    let mut second_events = Vec::new();
    while let Some(event) = second_stream.next().await {
        second_events.push(event);
    }
    second_stream.finish().await.expect("second finish");
    assert_eq!(second_events[0].seq, first_last + 1);
    let second_last = second_events.last().expect("last").seq;
    assert_eq!(
        session.stream_watermark().await.expect("watermark"),
        Some(second_last)
    );
    let all = session.stream_events_after(0).await.expect("all persisted");
    assert_eq!(all.len(), first_events.len() + second_events.len());
    assert_eq!(all.last().expect("last").seq, second_last);
    assert_ne!(second_events[0].run_id, first_events[0].run_id);
    assert_eq!(
        session
            .stream_events_after(first_last)
            .await
            .expect("after first"),
        second_events
    );
}

#[tokio::test]
async fn postgres_stream_events_persist_when_configured() {
    let Some(url) = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok() else {
        return;
    };
    let store = nano_runtime::PostgresExecutionStore::connect(&url)
        .await
        .expect("connect postgres");
    let session_id = format!(
        "s-pg-stream-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    );
    store
        .append_stream_event(event(
            &session_id,
            1,
            "run-pg",
            &format!("{session_id}-evt-1"),
        ))
        .await
        .expect("append 1");
    store
        .append_stream_event(event(
            &session_id,
            2,
            "run-pg",
            &format!("{session_id}-evt-2"),
        ))
        .await
        .expect("append 2");
    let events = store
        .list_stream_events(&session_id, 0)
        .await
        .expect("list");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].run_id.as_deref(), Some("run-pg"));
    assert_eq!(events[1].seq, 2);
    assert_eq!(
        store.stream_watermark(&session_id).await.expect("wm"),
        Some(2)
    );
    let error = store
        .append_stream_event(event(
            &session_id,
            2,
            "run-pg",
            &format!("{session_id}-evt-dup"),
        ))
        .await
        .expect_err("duplicate seq");
    assert!(matches!(error, GraphError::InvalidGraph(_)), "{error}");
    let error = store
        .append_stream_event(event(
            &session_id,
            3,
            "run-pg",
            &format!("{session_id}-evt-1"),
        ))
        .await
        .expect_err("duplicate event_id");
    assert!(matches!(error, GraphError::InvalidGraph(_)), "{error}");
}
