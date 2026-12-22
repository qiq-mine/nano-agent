mod support;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use nano_checkpoint_sqlite::SqliteSaver;
use nano_runtime::{ExecutionStore, SqliteExecutionStore};
use support::{BackendHandle, CommitBackend};

static IDS: AtomicU64 = AtomicU64::new(0);

struct SqliteBackend;

struct SqliteToken {
    path: PathBuf,
    session_id: String,
}

fn sqlite_path(label: &str) -> PathBuf {
    let id = IDS.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "nano-sqlite-commit-{label}-{}-{nanos}-{id}.sqlite",
        std::process::id()
    ))
}

fn remove_sqlite_files(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    let wal = path.with_extension("sqlite-wal");
    let shm = path.with_extension("sqlite-shm");
    let _ = std::fs::remove_file(wal);
    let _ = std::fs::remove_file(shm);
}

#[async_trait]
impl CommitBackend for SqliteBackend {
    type Token = SqliteToken;

    async fn open(&self, label: &str) -> (BackendHandle, Self::Token) {
        let path = sqlite_path(label);
        let id = IDS.fetch_add(1, Ordering::Relaxed);
        let session_id = format!("sqlite-{label}-{}-{id}", std::process::id());
        let store = Arc::new(SqliteExecutionStore::open(&path).expect("open execution store"));
        let reader = Arc::new(SqliteSaver::open(&path).expect("open checkpoint saver"));
        (
            BackendHandle {
                session_id: session_id.clone(),
                store: store as Arc<dyn ExecutionStore>,
                reader,
            },
            SqliteToken { path, session_id },
        )
    }

    async fn reopen(&self, token: &Self::Token) -> BackendHandle {
        let store = Arc::new(SqliteExecutionStore::open(&token.path).expect("reopen store"));
        let reader = Arc::new(SqliteSaver::open(&token.path).expect("reopen saver"));
        BackendHandle {
            session_id: token.session_id.clone(),
            store: store as Arc<dyn ExecutionStore>,
            reader,
        }
    }

    async fn cleanup(&self, token: &Self::Token) {
        remove_sqlite_files(&token.path);
    }
}

#[tokio::test]
async fn real_execution_checkpoint_goes_through_execution_store() {
    support::real_execution_checkpoint_goes_through_execution_store(&SqliteBackend).await;
}

#[tokio::test]
async fn mixed_batch_commits_and_rolls_back_atomically() {
    support::mixed_batch_commits_and_rolls_back_atomically(&SqliteBackend).await;
}

#[tokio::test]
async fn fault_before_checkpoint_commit_recovers_without_rerunning_tool() {
    support::fault_before_checkpoint_commit_recovers_without_rerunning_tool(&SqliteBackend).await;
}

#[tokio::test]
async fn fault_after_checkpoint_commit_resolves_committed_and_succeeds() {
    support::fault_after_checkpoint_commit_resolves_committed_and_succeeds(&SqliteBackend).await;
}

#[tokio::test]
async fn unknown_without_durable_checkpoint_fails_closed() {
    support::unknown_without_durable_checkpoint_fails_closed(&SqliteBackend).await;
}
