use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_prebuilt::{FnModel, Message};
use nano_runtime::{
    ExecutionStore, MemoryExecutionStore, SessionBinding, SessionManager, TurnIdentity,
    create_deep_agent,
};
use nano_types::ErrorCode;

fn counting_sessions(calls: Arc<AtomicUsize>) -> (SessionManager, Arc<MemoryExecutionStore>) {
    let store = Arc::new(MemoryExecutionStore::new());
    let model = FnModel::new(move |_messages: &[Message]| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(Message::assistant("ok"))
    });
    let agent = create_deep_agent(Arc::new(model))
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .compile()
        .expect("compile");
    (SessionManager::new(agent, None), store)
}

#[tokio::test]
async fn session_send_with_identity_persists_run_and_deduplicates_key() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (sessions, _) = counting_sessions(Arc::clone(&calls));
    let session = sessions.open("identity-session");

    let first = session
        .send_with_identity("hello", TurnIdentity::new().with_idempotency_key("key-1"))
        .await
        .expect("first turn");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(!first.run_id.is_empty());
    assert_eq!(first.run_id, first.submission_id);
    assert!(first.run_id.starts_with("run-"));
    let binding = session.binding().await.expect("binding").expect("bound");
    assert_eq!(binding.run_id.as_deref(), Some(first.run_id.as_str()));
    assert_eq!(
        binding.submission_id.as_deref(),
        Some(first.submission_id.as_str())
    );
    assert_eq!(binding.idempotency_key.as_deref(), Some("key-1"));
    assert!(binding.request_hash.is_some());
    assert_eq!(binding.completed_turns.len(), 1);

    let retry = session
        .send_with_identity("hello", TurnIdentity::new().with_idempotency_key("key-1"))
        .await
        .expect("duplicate turn");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "duplicate must not rerun");
    assert_eq!(retry.run_id, first.run_id);
    assert_eq!(retry.messages.len(), first.messages.len());

    let conflict = session
        .send_with_identity(
            "different",
            TurnIdentity::new().with_idempotency_key("key-1"),
        )
        .await
        .expect_err("same key with different text");
    assert_eq!(conflict.error_code(), ErrorCode::IdempotencyConflict);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let second = session
        .send_with_identity("next", TurnIdentity::new().with_idempotency_key("key-2"))
        .await
        .expect("second distinct key");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_ne!(second.run_id, first.run_id);

    let old_retry = session
        .send_with_identity("hello", TurnIdentity::new().with_idempotency_key("key-1"))
        .await
        .expect_err("older completed turn cannot be reconstructed");
    assert_eq!(
        old_retry.error_code(),
        ErrorCode::IdempotencyReplayUnavailable
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let run_conflict = session
        .send_with_identity(
            "another",
            TurnIdentity::new()
                .with_idempotency_key("key-3")
                .with_run_id(second.run_id.clone()),
        )
        .await
        .expect_err("run id reused by a different key");
    assert_eq!(run_conflict.error_code(), ErrorCode::RunConflict);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn session_default_send_records_run_id_equal_to_submission_id() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (sessions, _) = counting_sessions(calls);
    let session = sessions.open("legacy-session");
    let state = session.send("plain").await.expect("send");
    assert!(!state.submission_id.is_empty());
    assert_eq!(state.run_id, state.submission_id);
    let binding = session.binding().await.expect("binding").expect("bound");
    assert_eq!(
        binding.effective_run_id(),
        Some(state.submission_id.as_str())
    );
}

#[tokio::test]
async fn stream_duplicate_identity_does_not_reexecute() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (sessions, _) = counting_sessions(Arc::clone(&calls));
    let session = sessions.open("stream-identity");
    let identity = TurnIdentity::new().with_idempotency_key("stream-key");
    let mut stream = session
        .stream_with_identity(
            "stream me",
            nano_stream::StreamModes::all(),
            identity.clone(),
        )
        .await
        .expect("stream");
    let first = stream.next().await.expect("event");
    assert!(!first.run_id.as_deref().unwrap_or("").is_empty());
    while stream.next().await.is_some() {}
    let calls_after_first = calls.load(Ordering::SeqCst);
    assert_eq!(calls_after_first, 1);
    let duplicate = match session
        .stream_with_identity("stream me", nano_stream::StreamModes::all(), identity)
        .await
    {
        Ok(_) => panic!("duplicate stream must not be replayed"),
        Err(error) => error,
    };
    assert_eq!(
        duplicate.error_code(),
        ErrorCode::IdempotencyReplayUnavailable
    );
    assert_eq!(calls.load(Ordering::SeqCst), calls_after_first);
}

#[test]
fn legacy_binding_without_run_id_falls_back_without_backfill() {
    let legacy: SessionBinding = serde_json::from_value(serde_json::json!({
        "session_id": "s1",
        "definition_id": "nano-agent",
        "definition_hash": "abc",
        "submission_id": "sub-legacy",
        "last_stream_seq": 3
    }))
    .expect("legacy binding");
    assert!(legacy.run_id.is_none());
    assert_eq!(legacy.effective_run_id(), Some("sub-legacy"));
    assert!(legacy.completed_turns.is_empty());
    let encoded = serde_json::to_value(&legacy).expect("serialize");
    assert!(encoded.get("run_id").is_none());
}

#[tokio::test]
async fn explicit_run_id_is_idempotent_and_validates_empty_identity() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (sessions, _) = counting_sessions(Arc::clone(&calls));
    let session = sessions.open("explicit-run");

    let empty = session
        .send_with_identity("hello", TurnIdentity::new().with_idempotency_key("  "))
        .await
        .expect_err("blank key must be rejected");
    assert_eq!(empty.error_code(), ErrorCode::InvalidGraph);

    let identity = TurnIdentity::new().with_run_id("run-explicit-test");
    let first = session
        .send_with_identity("hello", identity.clone())
        .await
        .expect("first explicit run");
    assert_eq!(first.run_id, "run-explicit-test");
    assert_eq!(first.submission_id, "run-explicit-test");

    let retry = session
        .send_with_identity("hello", identity.clone())
        .await
        .expect("explicit run retry");
    assert_eq!(retry.run_id, first.run_id);
    assert_eq!(retry.messages.len(), first.messages.len());
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let conflict = session
        .send_with_identity("different", identity)
        .await
        .expect_err("explicit run conflict");
    assert_eq!(conflict.error_code(), ErrorCode::RunConflict);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
