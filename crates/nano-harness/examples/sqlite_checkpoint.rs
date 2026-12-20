//! Persists an entrypoint result in SQLite and resumes it after reopening.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use nano_harness::checkpoint::CheckpointSaver;
use nano_harness::checkpoint_sqlite::SqliteSaver;
use nano_harness::graph::Entrypoint;
use nano_harness::types::RunnableConfig;
use serde_json::json;

#[tokio::main]
async fn main() -> nano_harness::types::Result<()> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "nano-sqlite-example-{}-{nanos}.sqlite",
        std::process::id()
    ));
    let config = RunnableConfig::new().with_thread_id("sqlite-demo");

    let result = {
        let saver: Arc<dyn CheckpointSaver> = Arc::new(SqliteSaver::open(&path)?);
        let entrypoint = Entrypoint::new().with_checkpointer(saver);
        entrypoint
            .invoke(&config, |ctx| async move {
                ctx.task("load", || async move { Ok(json!({ "value": 42 })) })
                    .await
            })
            .await?
    };
    println!("stored result: {result}");
    assert_eq!(result, json!({ "value": 42 }));

    let rerun_entry_calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&rerun_entry_calls);
    let resumed = {
        let saver: Arc<dyn CheckpointSaver> = Arc::new(SqliteSaver::open(&path)?);
        let entrypoint = Entrypoint::new().with_checkpointer(saver);
        entrypoint
            .invoke(&config, move |ctx| {
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    ctx.task("load", || async move { Ok(json!({ "value": 0 })) })
                        .await
                }
            })
            .await?
    };
    assert_eq!(resumed, result);
    assert_eq!(rerun_entry_calls.load(Ordering::SeqCst), 0);
    println!("reopened result: {resumed}");

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    Ok(())
}
