//! Resumes an async entrypoint from a checkpointed task boundary.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_harness::checkpoint::MemorySaver;
use nano_harness::graph::Entrypoint;
use nano_harness::types::{GraphError, RunnableConfig};
use serde_json::json;

#[tokio::main]
async fn main() -> nano_harness::types::Result<()> {
    let entrypoint = Entrypoint::new().with_checkpointer(Arc::new(MemorySaver::new()));
    let config = RunnableConfig::new().with_thread_id("entrypoint-demo");
    let load_runs = Arc::new(AtomicUsize::new(0));
    let transform_attempts = Arc::new(AtomicUsize::new(0));

    let first_counter = Arc::clone(&load_runs);
    let attempt_counter = Arc::clone(&transform_attempts);
    let error = entrypoint
        .invoke(&config, move |ctx| async move {
            let loaded = ctx
                .task("load", move || async move {
                    first_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({ "value": 5 }))
                })
                .await?;
            ctx.task("transform", move || async move {
                if attempt_counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(GraphError::Internal("simulated failure".into()));
                }
                let value = loaded["value"].as_i64().unwrap_or_default();
                Ok(json!({ "value": value * 2 }))
            })
            .await
        })
        .await
        .expect_err("first attempt fails after load checkpoint");
    println!("first attempt stopped: {error}");

    let second_counter = Arc::clone(&load_runs);
    let result = entrypoint
        .invoke(&config, move |ctx| async move {
            let loaded = ctx
                .task("load", move || async move {
                    second_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({ "value": 0 }))
                })
                .await?;
            ctx.task("transform", move || async move {
                let value = loaded["value"].as_i64().unwrap_or_default();
                Ok(json!({ "value": value * 2 }))
            })
            .await
        })
        .await?;
    assert_eq!(result, json!({ "value": 10 }));
    assert_eq!(load_runs.load(Ordering::SeqCst), 1);
    println!("resumed from task checkpoint: {result}");
    Ok(())
}
