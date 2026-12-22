//! Runtime RunHandle, active cancel, and stream cancellation semantics.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use nano_prebuilt::{ChatModel, FnModel, Message, ModelContext};
use nano_runtime::{
    ExecutionStore, MemoryExecutionStore, RunHandle, RunOutcome, RunStatus, SessionManager,
    TurnIdentity, create_deep_agent,
};
use nano_stream::StreamModes;
use nano_types::{ErrorCode, GraphError, Result};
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

fn sessions_with_model<M>(model: M) -> (SessionManager, Arc<MemoryExecutionStore>)
where
    M: ChatModel + 'static,
{
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(model))
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .compile()
        .expect("compile");
    (SessionManager::new(agent, None), store)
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
    let (sessions, store) = sessions_with_model(model);
    (sessions, store, started, dropped)
}

async fn wait_until(condition: impl Fn() -> bool, message: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !condition() {
        assert!(tokio::time::Instant::now() < deadline, "{message}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn active_cancel_returns_cancelled_and_preserves_no_completed_turn() {
    let (sessions, _store, started, dropped) = slow_sessions();
    let session = sessions.open("active-cancel");
    let handle: RunHandle = session
        .start_send_with_identity("slow", TurnIdentity::new().with_run_id("run-active-cancel"))
        .await
        .expect("start");
    assert_eq!(handle.run_id(), Some("run-active-cancel"));
    started.notified().await;
    assert!(
        session
            .active_run_ids()
            .contains(&"run-active-cancel".into())
    );
    assert!(session.cancel_run("run-active-cancel"));
    let outcome = tokio::time::timeout(Duration::from_secs(2), handle.wait())
        .await
        .expect("cancel completes promptly");
    assert_eq!(outcome.status(), RunStatus::Cancelled);
    assert!(outcome.is_cancelled());
    let error = outcome.into_result().expect_err("cancelled");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    assert!(matches!(error, GraphError::NodeCancelled { .. }));
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    wait_until(
        || session.active_run_ids().is_empty(),
        "active registry cleared",
    )
    .await;
    let binding = session.binding().await.expect("binding");
    assert!(
        binding
            .as_ref()
            .is_none_or(|binding| binding.completed_turns.is_empty())
    );
    assert_ne!(
        binding.and_then(|binding| binding.effective_run_id().map(str::to_owned)),
        Some("run-active-cancel".into())
    );
}

#[tokio::test]
async fn run_handle_drop_cancels_active_run() {
    let (sessions, _store, started, dropped) = slow_sessions();
    let session = sessions.open("drop-run");
    let handle = session
        .start_send_with_identity("slow", TurnIdentity::new().with_run_id("run-drop"))
        .await
        .expect("start");
    started.notified().await;
    drop(handle);
    wait_until(|| dropped.load(Ordering::SeqCst) == 1, "dropped run future").await;
    wait_until(
        || session.active_run_ids().is_empty(),
        "active registry cleared",
    )
    .await;
}

#[tokio::test]
async fn done_and_failed_outcomes_are_distinct() {
    let ok_model = FnModel::new(|_messages: &[Message]| Ok(Message::assistant("done")));
    let (sessions, _store) = sessions_with_model(ok_model);
    let session = sessions.open("outcomes-ok");
    let handle = session
        .start_send_with_identity("hello", TurnIdentity::new().with_idempotency_key("ok-key"))
        .await
        .expect("start");
    let outcome = handle.wait().await;
    assert_eq!(outcome.status(), RunStatus::Done);
    assert!(outcome.is_done());
    let state = match outcome {
        RunOutcome::Done(state) => state,
        other => panic!("expected done, got {other:?}"),
    };
    assert_eq!(
        state
            .messages
            .last()
            .and_then(|record| record.message.text()),
        Some("done")
    );
    let binding = session.binding().await.expect("binding").expect("bound");
    assert_eq!(binding.completed_turns.len(), 1);

    let failing = FnModel::new(|_messages: &[Message]| -> Result<Message> {
        Err(GraphError::Internal("boom".into()))
    });
    let (sessions, _store) = sessions_with_model(failing);
    let session = sessions.open("outcomes-failed");
    let handle = session
        .start_send_with_identity(
            "hello",
            TurnIdentity::new().with_idempotency_key("fail-key"),
        )
        .await
        .expect("start");
    let outcome = handle.wait().await;
    assert_eq!(outcome.status(), RunStatus::Failed);
    assert!(outcome.is_failed());
    let error = outcome.into_result().expect_err("failed");
    assert_eq!(error.error_code(), ErrorCode::Internal);
    let binding = session.binding().await.expect("binding");
    assert!(
        binding
            .as_ref()
            .is_none_or(|binding| binding.completed_turns.is_empty())
    );
}

#[tokio::test]
async fn stream_cancel_reports_cancelled_and_restores_binding() {
    let (sessions, _store, started, dropped) = slow_sessions();
    let session = sessions.open("stream-cancel-run");
    let identity = TurnIdentity::new().with_idempotency_key("stream-cancel-key");
    let stream = session
        .stream_with_identity("slow", StreamModes::all(), identity)
        .await
        .expect("stream");
    assert!(stream.run_id().is_some());
    started.notified().await;
    assert!(stream.cancel());
    assert!(stream.is_cancelled());
    let error = tokio::time::timeout(Duration::from_secs(2), stream.finish())
        .await
        .expect("cancel completes promptly")
        .expect_err("cancelled stream");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    wait_until(
        || session.active_run_ids().is_empty(),
        "active registry cleared",
    )
    .await;
    let binding = session.binding().await.expect("binding");
    assert!(
        binding
            .as_ref()
            .is_none_or(|binding| binding.completed_turns.is_empty())
    );
    assert!(
        binding
            .as_ref()
            .is_none_or(|binding| binding.idempotency_key.is_none())
    );
}

#[tokio::test]
async fn stream_drop_cancels_and_restores_binding() {
    let (sessions, _store, started, dropped) = slow_sessions();
    let session = sessions.open("stream-drop-run");
    let identity = TurnIdentity::new().with_idempotency_key("stream-drop-key");
    let stream = session
        .stream_with_identity("slow", StreamModes::all(), identity)
        .await
        .expect("stream");
    started.notified().await;
    drop(stream);
    wait_until(
        || dropped.load(Ordering::SeqCst) == 1,
        "dropped model future",
    )
    .await;
    wait_until(
        || session.active_run_ids().is_empty(),
        "active registry cleared",
    )
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let binding = session.binding().await.expect("binding");
        if binding.as_ref().is_none_or(|binding| {
            binding.idempotency_key.is_none() && binding.completed_turns.is_empty()
        }) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "stream drop must restore binding"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn stream_done_and_failed_are_distinct_from_cancelled() {
    let ok_model = FnModel::new(|_messages: &[Message]| Ok(Message::assistant("streamed")));
    let (sessions, _store) = sessions_with_model(ok_model);
    let session = sessions.open("stream-done");
    let stream = session
        .stream_with_identity(
            "hello",
            StreamModes::all(),
            TurnIdentity::new().with_idempotency_key("stream-done-key"),
        )
        .await
        .expect("stream");
    let (events, value) = stream.collect().await.expect("done stream");
    assert!(!events.is_empty());
    assert!(value.get("messages").is_some());
    let binding = session.binding().await.expect("binding").expect("bound");
    assert_eq!(binding.completed_turns.len(), 1);

    let failing = FnModel::new(|_messages: &[Message]| -> Result<Message> {
        Err(GraphError::Internal("stream boom".into()))
    });
    let (sessions, _store) = sessions_with_model(failing);
    let session = sessions.open("stream-failed");
    let stream = session
        .stream_with_identity(
            "hello",
            StreamModes::all(),
            TurnIdentity::new().with_idempotency_key("stream-failed-key"),
        )
        .await
        .expect("stream");
    let error = stream.finish().await.expect_err("failed stream");
    assert_eq!(error.error_code(), ErrorCode::Internal);
    assert_ne!(error.error_code(), ErrorCode::NodeCancelled);
    let binding = session.binding().await.expect("binding");
    assert!(
        binding
            .as_ref()
            .is_none_or(|binding| binding.completed_turns.is_empty())
    );
}
