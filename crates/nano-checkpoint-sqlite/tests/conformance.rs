use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use nano_checkpoint::{Checkpoint, CheckpointMetadata, CheckpointSaver, ListOpts, conformance};
use nano_checkpoint_sqlite::{SCHEMA_VERSION, SqliteSaver};
use nano_types::RunnableConfig;
use serde_json::json;

fn unique_prefix(label: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "sqlite-{label}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

fn temp_db_path(label: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "nano-{label}-{}-{}-{nanos}.sqlite",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

fn cleanup_db(path: &PathBuf) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(format!("{}-shm", path.display()));
}

#[tokio::test]
async fn sqlite_saver_passes_conformance_suite() {
    let saver = SqliteSaver::open_in_memory().expect("open in-memory sqlite saver");
    assert_eq!(
        saver.schema_version().expect("schema version"),
        SCHEMA_VERSION
    );
    conformance::run_all(&saver, &unique_prefix("suite")).await;
}

#[tokio::test]
async fn sqlite_saver_persists_across_reopen_and_exposes_schema() {
    let path = temp_db_path("persist");
    let config = RunnableConfig::new().with_thread_id("persist-thread");

    {
        let saver = SqliteSaver::open(&path).expect("open sqlite saver");
        assert_eq!(
            saver.schema_version().expect("schema version"),
            SCHEMA_VERSION
        );
        assert_eq!(
            SqliteSaver::<nano_checkpoint::JsonSerializer>::latest_schema_version(),
            SCHEMA_VERSION
        );
        let mut versions = BTreeMap::new();
        versions.insert("value".to_owned(), 1);
        let mut values = BTreeMap::new();
        values.insert("value".to_owned(), json!({"answer": 42}));
        let checkpoint = Checkpoint::new(values, versions.clone()).with_id("persist-1");
        saver
            .put(
                &config,
                checkpoint,
                CheckpointMetadata::new().with_step(0),
                versions,
            )
            .await
            .expect("put checkpoint");
    }

    {
        let conn = rusqlite::Connection::open(&path).expect("open raw sqlite connection");
        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master
                 WHERE type = 'table' AND name LIKE 'nano_agent_checkpoint%'
                 ORDER BY name",
            )
            .expect("prepare table query");
        let tables = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .expect("query tables")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("collect tables");
        assert_eq!(
            tables,
            vec![
                "nano_agent_checkpoint_blobs".to_owned(),
                "nano_agent_checkpoint_migrations".to_owned(),
                "nano_agent_checkpoint_writes".to_owned(),
                "nano_agent_checkpoints".to_owned(),
            ]
        );
        let leftover: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name LIKE 'nano_harness_%'",
                [],
                |row| row.get(0),
            )
            .expect("count leftover nano_harness tables");
        assert_eq!(leftover, 0);
        let migrations: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM nano_agent_checkpoint_migrations",
                [],
                |row| row.get(0),
            )
            .expect("count migrations");
        assert_eq!(migrations, 1);
    }

    {
        let reopened = SqliteSaver::open(&path).expect("reopen sqlite saver");
        assert_eq!(
            reopened.schema_version().expect("schema version"),
            SCHEMA_VERSION
        );
        let tuple = reopened
            .get_tuple(&config)
            .await
            .expect("get checkpoint")
            .expect("checkpoint exists");
        assert_eq!(tuple.checkpoint.id, "persist-1");
        assert_eq!(
            tuple.checkpoint.channel_values.get("value"),
            Some(&json!({"answer": 42}))
        );
    }

    cleanup_db(&path);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_saver_handles_concurrent_connections() {
    let path = temp_db_path("concurrent");
    let first = Arc::new(SqliteSaver::open(&path).expect("open first sqlite saver"));
    let second = Arc::new(SqliteSaver::open(&path).expect("open second sqlite saver"));
    let base = RunnableConfig::new().with_thread_id("concurrent-thread");

    let mut handles = Vec::new();
    for index in 0..8_u64 {
        let saver = if index % 2 == 0 {
            Arc::clone(&first)
        } else {
            Arc::clone(&second)
        };
        let config = base.clone();
        handles.push(tokio::spawn(async move {
            let id = format!("m-{index:02}");
            let mut versions = BTreeMap::new();
            versions.insert("status".to_owned(), index + 1);
            let mut values = BTreeMap::new();
            values.insert("status".to_owned(), json!(id));
            let checkpoint = Checkpoint::new(values, versions.clone()).with_id(id);
            saver
                .put(
                    &config,
                    checkpoint,
                    CheckpointMetadata::new().with_step(i64::try_from(index).expect("step")),
                    versions,
                )
                .await
                .expect("concurrent sqlite put");
        }));
    }
    for handle in handles {
        handle.await.expect("join concurrent sqlite put");
    }

    let listed = first
        .list(&base, ListOpts::new())
        .await
        .expect("list concurrent checkpoints");
    let ids = listed
        .iter()
        .map(|tuple| tuple.checkpoint.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [
            "m-07", "m-06", "m-05", "m-04", "m-03", "m-02", "m-01", "m-00"
        ]
    );
    drop(first);
    drop(second);
    cleanup_db(&path);
}
