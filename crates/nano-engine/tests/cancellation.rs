//! Cooperative cancellation for graph tasks, retries, streams, and checkpoints.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use nano_channels::{ErasedChannel, LastValue, Topic};
use nano_checkpoint::{ListOpts, MemorySaver};
use nano_engine::{Engine, NodeError, NodeOutput, NodeResult, NodeSpec};
use nano_stream::{CancellationToken, StreamMode};
use nano_types::constants::{END, START};
use nano_types::{ErrorCode, GraphError, NodeId, RetryPolicy, RunnableConfig};
use serde_json::json;
use tokio::sync::Notify;

struct DropCounter(Arc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn cancel_in_flight_task_keeps_committed_checkpoint_and_skips_later_nodes() {
    let saver = Arc::new(MemorySaver::new());
    let slow_started = Arc::new(Notify::new());
    let slow_dropped = Arc::new(AtomicUsize::new(0));
    let after_calls = Arc::new(AtomicUsize::new(0));

    let started = Arc::clone(&slow_started);
    let dropped = Arc::clone(&slow_dropped);
    let after = Arc::clone(&after_calls);
    let engine = Engine::builder()
        .add_channel("value", || ErasedChannel::new(LastValue::<i64>::new()))
        .add_channel("steps", || {
            ErasedChannel::new(Topic::<String>::with_accumulate(true))
        })
        .add_node(NodeSpec::from_fn("first", |_ctx, _input| {
            Ok(NodeOutput::new()
                .with_update("value", json!(1))
                .with_update("steps", json!("first")))
        }))
        .add_node(NodeSpec::from_async_fn("slow", move |_ctx, _input| {
            let started = Arc::clone(&started);
            let dropped = Arc::clone(&dropped);
            async move {
                let _guard = DropCounter(dropped);
                started.notify_one();
                std::future::pending::<NodeResult<NodeOutput>>().await
            }
        }))
        .add_node(NodeSpec::from_fn("after", move |_ctx, _input| {
            after.fetch_add(1, Ordering::SeqCst);
            Ok(NodeOutput::new().with_update("value", json!(999)))
        }))
        .add_edge(START, "first")
        .add_edge("first", "slow")
        .add_edge("slow", "after")
        .add_edge("after", END)
        .with_checkpointer(saver)
        .build()
        .expect("graph");

    let config = RunnableConfig::new().with_thread_id("cancel-checkpoint");
    let token = CancellationToken::new();
    let task = {
        let engine = engine.clone();
        let config = config.clone();
        let token = token.clone();
        tokio::spawn(async move {
            engine
                .invoke_with_cancel(json!({ "value": 0 }), &config, &token)
                .await
        })
    };

    slow_started.notified().await;
    assert_eq!(after_calls.load(Ordering::SeqCst), 0);
    token.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("cancel completes promptly")
        .expect("join")
        .expect_err("cancelled run");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    assert!(matches!(
        &error,
        GraphError::NodeCancelled { node } if node == "slow"
    ));
    assert_eq!(slow_dropped.load(Ordering::SeqCst), 1);
    assert_eq!(after_calls.load(Ordering::SeqCst), 0);

    let snapshot = engine.get_state(&config).await.expect("state");
    assert_eq!(snapshot.values["value"], json!(1));
    assert_eq!(snapshot.values["steps"], json!(["first"]));
    assert_eq!(snapshot.next, vec![NodeId::new("slow")]);
    let history = engine
        .get_state_history(&config, ListOpts::default())
        .await
        .expect("history");
    assert_eq!(history.len(), 2, "input and first-step checkpoints remain");
}

#[tokio::test]
async fn node_cancelled_error_is_propagated_as_node_cancelled() {
    let engine = Engine::builder()
        .add_node(NodeSpec::from_async_fn("worker", |_ctx, _input| async {
            Err(NodeError::Cancelled)
        }))
        .add_edge(START, "worker")
        .add_edge("worker", END)
        .build()
        .expect("graph");
    let error = engine
        .invoke_with_cancel(json!({}), &RunnableConfig::new(), &CancellationToken::new())
        .await
        .expect_err("cancelled node");
    assert!(matches!(
        error,
        GraphError::NodeCancelled { ref node } if node == "worker"
    ));
}

#[tokio::test]
async fn cancellation_during_retry_delay_stops_retries_promptly() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let first_attempt = Arc::new(Notify::new());
    let counter = Arc::clone(&attempts);
    let notify = Arc::clone(&first_attempt);
    let policy = RetryPolicy {
        initial_interval: 30.0,
        backoff_factor: 1.0,
        max_interval: 30.0,
        max_attempts: 3,
        jitter: false,
    };
    let engine = Engine::builder()
        .add_node(
            NodeSpec::from_async_fn("flaky", move |_ctx, _input| {
                let counter = Arc::clone(&counter);
                let notify = Arc::clone(&notify);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    notify.notify_one();
                    Err(NodeError::failed("transient"))
                }
            })
            .with_retry(policy),
        )
        .add_edge(START, "flaky")
        .build()
        .expect("graph");
    let token = CancellationToken::new();
    let task = {
        let engine = engine.clone();
        let token = token.clone();
        tokio::spawn(async move {
            engine
                .invoke_with_cancel(json!({}), &RunnableConfig::new(), &token)
                .await
        })
    };
    first_attempt.notified().await;
    // Let the node finish and enter the long retry sleep.
    tokio::time::sleep(Duration::from_millis(20)).await;
    token.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("cancel interrupts retry delay")
        .expect("join")
        .expect_err("cancelled");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn stream_cancel_and_drop_both_stop_background_graph() {
    let saver = Arc::new(MemorySaver::new());
    let dropped = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let drop_counter = Arc::clone(&dropped);
    let start_notify = Arc::clone(&started);
    let engine = Engine::builder()
        .add_channel("value", || ErasedChannel::new(LastValue::<i64>::new()))
        .add_node(NodeSpec::from_async_fn("slow", move |_ctx, _input| {
            let drop_counter = Arc::clone(&drop_counter);
            let start_notify = Arc::clone(&start_notify);
            async move {
                let _guard = DropCounter(drop_counter);
                start_notify.notify_one();
                std::future::pending::<NodeResult<NodeOutput>>().await
            }
        }))
        .add_edge(START, "slow")
        .with_checkpointer(saver)
        .build()
        .expect("graph");
    let config = RunnableConfig::new().with_thread_id("stream-cancel");
    let handle = engine
        .stream(json!({ "value": 7 }), &config, [StreamMode::Values])
        .await
        .expect("stream");
    started.notified().await;
    assert!(handle.cancel());
    let error = handle.finish().await.expect_err("cancelled");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    let snapshot = engine.get_state(&config).await.expect("state");
    assert_eq!(snapshot.values["value"], json!(7), "input checkpoint kept");

    let second_config = RunnableConfig::new().with_thread_id("stream-cancel-drop");
    let second = engine
        .stream(json!({ "value": 8 }), &second_config, [StreamMode::Values])
        .await
        .expect("second stream");
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .expect("second slow node started");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    drop(second);
    while dropped.load(Ordering::SeqCst) < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "dropping stream must cancel background task"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
