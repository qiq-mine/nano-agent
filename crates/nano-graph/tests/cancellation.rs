//! Cancellation propagation across nested compiled graphs.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use nano_engine::{NodeOutput, NodeResult};
use nano_graph::{CompileOptions, GraphState, StateGraph, StateSchema};
use nano_stream::CancellationToken;
use nano_types::constants::{END, START};
use nano_types::{ErrorCode, GraphError, RunnableConfig};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Notify;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct CancelState {
    n: i64,
}

impl GraphState for CancelState {
    fn schema() -> StateSchema {
        StateSchema::new().last_value::<i64>("n")
    }
}

struct DropCounter(Arc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn parent_cancel_propagates_into_subgraph_and_drops_child_node() {
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicUsize::new(0));
    let child_started = Arc::clone(&started);
    let child_dropped = Arc::clone(&dropped);
    let child = StateGraph::<CancelState>::new()
        .add_async_node("slow", move |_ctx, _state| {
            let started = Arc::clone(&child_started);
            let dropped = Arc::clone(&child_dropped);
            async move {
                let _guard = DropCounter(dropped);
                started.notify_one();
                std::future::pending::<NodeResult<NodeOutput>>().await
            }
        })
        .add_edge(START, "slow")
        .add_edge("slow", END)
        .compile(CompileOptions::new())
        .expect("child");
    let parent = StateGraph::<CancelState>::new()
        .add_subgraph("child", child)
        .add_edge(START, "child")
        .add_edge("child", END)
        .compile(CompileOptions::new())
        .expect("parent");
    let token = CancellationToken::new();
    let task = {
        let parent = parent.clone();
        let token = token.clone();
        tokio::spawn(async move {
            parent
                .invoke_with_cancel(json!({ "n": 1 }), &RunnableConfig::new(), &token)
                .await
        })
    };
    started.notified().await;
    token.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("prompt parent cancellation")
        .expect("join")
        .expect_err("cancelled");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    assert!(matches!(
        error,
        GraphError::NodeCancelled { ref node } if node == "child"
    ));
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}
