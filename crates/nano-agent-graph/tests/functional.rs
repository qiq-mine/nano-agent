use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_agent_checkpoint::{CheckpointSaver, ListOpts, MemorySaver};
use nano_agent_graph::Entrypoint;
use nano_agent_types::{ErrorCode, GraphError, RunnableConfig};
use serde_json::json;

#[tokio::test]
async fn entrypoint_awaits_tasks_and_checkpoints_each_boundary() {
    let saver: Arc<dyn CheckpointSaver> = Arc::new(MemorySaver::new());
    let entrypoint = Entrypoint::new().with_checkpointer(Arc::clone(&saver));
    let config = RunnableConfig::new().with_thread_id("entrypoint-ok");

    let result = entrypoint
        .invoke(&config, |ctx| async move {
            let first = ctx
                .task("load", || async { Ok(json!({ "seed": 4 })) })
                .await?;
            let second = ctx
                .task("transform", move || async move {
                    let seed = first["seed"].as_i64().unwrap_or_default();
                    Ok(json!({ "answer": seed * 3 }))
                })
                .await?;
            Ok(second)
        })
        .await
        .expect("entrypoint completes");
    assert_eq!(result, json!({ "answer": 12 }));

    let history = saver
        .list(&config, ListOpts::new())
        .await
        .expect("checkpoint history");
    assert_eq!(history.len(), 3, "two task boundaries plus final result");
    assert_eq!(history[0].metadata.step, Some(2));
    assert_eq!(history[1].metadata.step, Some(2));
    assert_eq!(history[2].metadata.step, Some(1));
}

#[tokio::test]
async fn entrypoint_resumes_from_task_boundary_checkpoint() {
    let saver: Arc<dyn CheckpointSaver> = Arc::new(MemorySaver::new());
    let entrypoint = Entrypoint::new().with_checkpointer(Arc::clone(&saver));
    let config = RunnableConfig::new().with_thread_id("entrypoint-resume");
    let first_runs = Arc::new(AtomicUsize::new(0));
    let second_runs = Arc::new(AtomicUsize::new(0));

    let first_counter = Arc::clone(&first_runs);
    let second_counter = Arc::clone(&second_runs);
    let error = entrypoint
        .invoke(&config, move |ctx| async move {
            let first = ctx
                .task("load", move || async move {
                    first_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({ "value": 5 }))
                })
                .await?;
            let _ = ctx
                .task("compute", move || async move {
                    let count = second_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    if count == 1 {
                        return Err(GraphError::Internal("simulated task failure".into()));
                    }
                    let value = first["value"].as_i64().unwrap_or_default();
                    Ok(json!({ "value": value * 4 }))
                })
                .await?;
            Ok(json!(null))
        })
        .await
        .expect_err("second task fails on the first attempt");
    assert_eq!(error.error_code(), ErrorCode::Internal);
    assert_eq!(first_runs.load(Ordering::SeqCst), 1);
    assert_eq!(second_runs.load(Ordering::SeqCst), 1);
    let history = saver
        .list(&config, ListOpts::new())
        .await
        .expect("history after failure");
    assert_eq!(history.len(), 1, "checkpoint after the first task");

    let first_counter = Arc::clone(&first_runs);
    let second_counter = Arc::clone(&second_runs);
    let result = entrypoint
        .invoke(&config, move |ctx| async move {
            let first = ctx
                .task("load", move || async move {
                    first_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({ "value": -1 }))
                })
                .await?;
            let second = ctx
                .task("compute", move || async move {
                    second_counter.fetch_add(1, Ordering::SeqCst);
                    let value = first["value"].as_i64().unwrap_or_default();
                    Ok(json!({ "value": value * 4 }))
                })
                .await?;
            Ok(second)
        })
        .await
        .expect("second attempt completes");
    assert_eq!(result, json!({ "value": 20 }));
    assert_eq!(
        first_runs.load(Ordering::SeqCst),
        1,
        "first task must be restored from its boundary checkpoint"
    );
    assert_eq!(second_runs.load(Ordering::SeqCst), 2);

    let entry_runs = Arc::new(AtomicUsize::new(0));
    let entry_counter = Arc::clone(&entry_runs);
    let cached = entrypoint
        .invoke(&config, move |_ctx| {
            let entry_counter = Arc::clone(&entry_counter);
            async move {
                entry_counter.fetch_add(1, Ordering::SeqCst);
                Ok(json!("unexpected rerun"))
            }
        })
        .await
        .expect("completed thread returns stored result");
    assert_eq!(cached, json!({ "value": 20 }));
    assert_eq!(entry_runs.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn entrypoint_without_checkpointer_runs_inline() {
    let entrypoint = Entrypoint::new();
    let config = RunnableConfig::new();
    let runs = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&runs);
    let result = entrypoint
        .invoke(&config, move |ctx| async move {
            let first = ctx
                .task("first", move || async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Ok(json!(2))
                })
                .await?;
            let second = ctx
                .task("second", move || async move {
                    Ok(json!(first.as_i64().unwrap_or_default() + 3))
                })
                .await?;
            Ok(second)
        })
        .await
        .expect("entrypoint runs without checkpointer");
    assert_eq!(result, json!(5));
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn entrypoint_requires_thread_id_when_checkpointer_is_attached() {
    let saver: Arc<dyn CheckpointSaver> = Arc::new(MemorySaver::new());
    let entrypoint = Entrypoint::new().with_checkpointer(saver);
    let error = entrypoint
        .invoke(&RunnableConfig::new(), |_ctx| async { Ok(json!(null)) })
        .await
        .expect_err("missing thread id rejected");
    assert_eq!(error.error_code(), ErrorCode::InvalidUpdate);
    assert!(error.to_string().contains("thread_id"));
}
