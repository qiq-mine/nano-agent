//! E04: builder pairing validation rejects unsupported checkpoint/execution
//! store combinations before any model or tool executes.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_checkpoint::MemorySaver;
use nano_checkpoint_sqlite::SqliteSaver;
use nano_prebuilt::{FnModel, Message};
use nano_runtime::{
    ATOMIC_BACKEND_PAIRING_ERROR, ExecutionStore, MemoryExecutionStore, SqliteExecutionStore,
    create_deep_agent,
};
use nano_types::RunnableConfig;
use serde_json::json;

fn counting_model(
    calls: Arc<AtomicUsize>,
) -> FnModel<impl Fn(&[Message]) -> nano_types::Result<Message>> {
    FnModel::new(move |_messages: &[Message]| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(Message::assistant("ok"))
    })
}

fn temp_sqlite(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "nano-pairing-{label}-{}-{nanos}.sqlite",
        std::process::id()
    ))
}

fn cleanup_sqlite(path: &PathBuf) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(path.with_extension("sqlite-wal"));
    let _ = std::fs::remove_file(path.with_extension("sqlite-shm"));
}

#[test]
fn plain_checkpointer_is_rejected_before_execution() {
    let calls = Arc::new(AtomicUsize::new(0));
    let error = create_deep_agent(Arc::new(counting_model(Arc::clone(&calls))))
        .checkpointer(Arc::new(MemorySaver::new()))
        .compile()
        .err()
        .expect("plain MemorySaver must not be accepted");
    let rendered = error.to_string();
    assert!(
        rendered.contains(ATOMIC_BACKEND_PAIRING_ERROR),
        "stable pairing error expected: {rendered}"
    );
    assert!(
        rendered.contains("does not commit through the execution store"),
        "{rendered}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn plain_checkpointer_with_execution_store_is_rejected() {
    let calls = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(MemoryExecutionStore::new());
    let error = create_deep_agent(Arc::new(counting_model(Arc::clone(&calls))))
        .execution_store(Arc::clone(&store) as Arc<dyn ExecutionStore>)
        .checkpointer(Arc::new(MemorySaver::new()))
        .compile()
        .err()
        .expect("separate checkpointer and execution store must be rejected");
    let rendered = error.to_string();
    assert!(
        rendered.contains(ATOMIC_BACKEND_PAIRING_ERROR),
        "stable pairing error expected: {rendered}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn mismatched_memory_backends_are_rejected() {
    let store = Arc::new(MemoryExecutionStore::new());
    let other = Arc::new(MemoryExecutionStore::new());
    let error = create_deep_agent(Arc::new(counting_model(Arc::new(AtomicUsize::new(0)))))
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            other.checkpoint_reader(),
        )
        .compile()
        .err()
        .expect("reader from another memory store must be rejected");
    let rendered = error.to_string();
    assert!(
        rendered.contains(ATOMIC_BACKEND_PAIRING_ERROR),
        "stable pairing error expected: {rendered}"
    );
    assert!(rendered.contains("checkpoint reader is"), "{rendered}");
}

#[test]
fn mismatched_sqlite_reader_is_rejected() {
    let store_path = temp_sqlite("store");
    let reader_path = temp_sqlite("reader");
    let store = Arc::new(SqliteExecutionStore::open(&store_path).expect("open store"));
    let reader = Arc::new(SqliteSaver::open(&reader_path).expect("open reader"));
    let error = create_deep_agent(Arc::new(counting_model(Arc::new(AtomicUsize::new(0)))))
        .atomic_backend(Arc::clone(&store) as Arc<dyn ExecutionStore>, reader)
        .compile()
        .err()
        .expect("reader on another SQLite file must be rejected");
    let rendered = error.to_string();
    assert!(
        rendered.contains(ATOMIC_BACKEND_PAIRING_ERROR),
        "stable pairing error expected: {rendered}"
    );
    assert!(rendered.contains("checkpoint reader is"), "{rendered}");
    cleanup_sqlite(&store_path);
    cleanup_sqlite(&reader_path);
}

#[tokio::test]
async fn matching_memory_backend_compiles_and_commits_through_store() {
    let store = Arc::new(MemoryExecutionStore::new());
    let reader = store.checkpoint_reader();
    let agent = create_deep_agent(Arc::new(FnModel::new(|_messages: &[Message]| {
        Ok(Message::assistant("done"))
    })))
    .atomic_backend(
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        Arc::clone(&reader),
    )
    .compile()
    .expect("matching memory backend compiles");
    let config = RunnableConfig::new().with_thread_id("paired-memory");
    agent
        .graph()
        .invoke(
            json!({
                "messages": [nano_runtime::MessageRecord::new("u1", Message::user("go")).with_source("user")]
            }),
            &config,
        )
        .await
        .expect("invoke");
    let latest = reader
        .get_tuple(&config)
        .await
        .expect("get tuple")
        .expect("checkpoint written");
    let stored = store
        .get_checkpoint("paired-memory", "", &latest.checkpoint.id)
        .await
        .expect("read checkpoint")
        .expect("checkpoint row committed through execution store");
    assert_eq!(stored.checkpoint_id, latest.checkpoint.id);
}

#[tokio::test]
async fn matching_sqlite_backend_compiles() {
    let path = temp_sqlite("matching");
    let store = Arc::new(SqliteExecutionStore::open(&path).expect("open store"));
    let reader = Arc::new(SqliteSaver::open(&path).expect("open reader"));
    create_deep_agent(Arc::new(FnModel::new(|_messages: &[Message]| {
        Ok(Message::assistant("done"))
    })))
    .atomic_backend(Arc::clone(&store) as Arc<dyn ExecutionStore>, reader)
    .compile()
    .expect("matching SQLite pair compiles");
    cleanup_sqlite(&path);
}

#[test]
fn execution_store_without_checkpointer_remains_compatible() {
    let store = Arc::new(MemoryExecutionStore::new());
    create_deep_agent(Arc::new(FnModel::new(|_messages: &[Message]| {
        Ok(Message::assistant("done"))
    })))
    .execution_store(store)
    .compile()
    .expect("journal-only execution store still compiles");
}

#[test]
fn execution_checkpoint_saver_bound_to_other_store_is_rejected() {
    let store = Arc::new(MemoryExecutionStore::new());
    let other = Arc::new(MemoryExecutionStore::new());
    let saver = Arc::new(nano_runtime::ExecutionCheckpointSaver::new(
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        other.checkpoint_reader(),
    ));
    let error = create_deep_agent(Arc::new(counting_model(Arc::new(AtomicUsize::new(0)))))
        .execution_store(Arc::clone(&other) as Arc<dyn ExecutionStore>)
        .checkpointer(saver)
        .compile()
        .err()
        .expect("checkpointer committing through another store must be rejected");
    let rendered = error.to_string();
    assert!(
        rendered.contains(ATOMIC_BACKEND_PAIRING_ERROR),
        "stable pairing error expected: {rendered}"
    );
    assert!(
        rendered.contains("checkpointer commits through"),
        "{rendered}"
    );
}

#[tokio::test]
async fn postgres_pairing_requires_same_database_and_schema() {
    use nano_checkpoint_postgres::PostgresSaver;
    use nano_runtime::PostgresExecutionStore;
    use tokio_postgres::NoTls;

    let explicit = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok();
    let url = explicit
        .clone()
        .unwrap_or_else(|| "postgresql://postgres:postgres@127.0.0.1:5432/postgres".to_owned());
    let Ok((admin, connection)) = tokio_postgres::connect(&url, NoTls).await else {
        if explicit.is_some() {
            panic!("failed to connect to configured postgres url");
        }
        eprintln!("skipping postgres pairing test: postgres unavailable");
        return;
    };
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let schema = format!("nano_pair_{}_{nanos}", std::process::id());
    let other_schema = format!("nano_pair_other_{}_{nanos}", std::process::id());
    admin
        .batch_execute(&format!(
            "CREATE SCHEMA \"{schema}\"; CREATE SCHEMA \"{other_schema}\""
        ))
        .await
        .expect("create schemas");
    let scoped = |schema: &str| {
        let separator = if url.contains('?') { '&' } else { '?' };
        format!("{url}{separator}options=-csearch_path%3D{schema}")
    };
    let url_a = scoped(&schema);
    let url_b = scoped(&other_schema);
    let store = Arc::new(
        PostgresExecutionStore::connect(&url_a)
            .await
            .expect("connect store"),
    );
    let reader = Arc::new(
        PostgresSaver::connect(&url_a)
            .await
            .expect("connect reader"),
    );
    create_deep_agent(Arc::new(counting_model(Arc::new(AtomicUsize::new(0)))))
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            Arc::clone(&reader) as Arc<_>,
        )
        .compile()
        .expect("matching postgres pair compiles");

    let other_reader = Arc::new(
        PostgresSaver::connect(&url_b)
            .await
            .expect("connect other reader"),
    );
    let error = create_deep_agent(Arc::new(counting_model(Arc::new(AtomicUsize::new(0)))))
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            other_reader as Arc<_>,
        )
        .compile()
        .err()
        .expect("reader on another schema must be rejected");
    let rendered = error.to_string();
    assert!(
        rendered.contains(ATOMIC_BACKEND_PAIRING_ERROR),
        "stable pairing error expected: {rendered}"
    );
    assert!(rendered.contains("checkpoint reader is"), "{rendered}");
    admin
        .batch_execute(&format!(
            "DROP SCHEMA IF EXISTS \"{schema}\" CASCADE; DROP SCHEMA IF EXISTS \"{other_schema}\" CASCADE"
        ))
        .await
        .expect("drop schemas");
}
