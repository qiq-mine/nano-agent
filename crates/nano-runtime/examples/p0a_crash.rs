//! HostExec crash-recovery helper. Safe to `kill -9` after the write lands.
//!
//! `--action start` runs a deep agent that appends one line through HostExec
//! and then sleeps. `--action continue` reopens the same SQLite database and
//! continues the thread. `--action inspect` prints journal state as JSON.

use std::io::{Write, stdout};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nano_checkpoint::{
    ChannelVersions, Checkpoint, CheckpointMetadata, CheckpointSaver, CheckpointTuple, ListOpts,
    PendingWrite,
};
use nano_checkpoint_sqlite::SqliteSaver;
use nano_prebuilt::{FnModel, Message, ToolCall};
use nano_runtime::{
    ExecutionCheckpointSaver, ExecutionStore, LocalFsBackend, Principal, ReconcileOutcome,
    ReconcileRequest, SessionManager, SqliteExecutionStore, ToolExecutionState, create_deep_agent,
};
use nano_types::{Result, RunnableConfig};
use serde_json::json;

struct Args {
    db: PathBuf,
    workspace: PathBuf,
    effects: PathBuf,
    thread: String,
    action: String,
    delay_secs: u64,
    crash_marker: Option<PathBuf>,
}

fn args() -> Args {
    let mut db = None;
    let mut workspace = None;
    let mut effects = None;
    let mut thread = None;
    let mut action = "start".to_owned();
    let mut delay_secs = 8;
    let mut crash_marker = None;
    let mut rest = std::env::args().skip(1);
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--db" => db = rest.next().map(PathBuf::from),
            "--workspace" => workspace = rest.next().map(PathBuf::from),
            "--effects" => effects = rest.next().map(PathBuf::from),
            "--thread" => thread = rest.next(),
            "--action" => action = rest.next().unwrap_or_else(|| "start".into()),
            "--delay-secs" => {
                delay_secs = rest
                    .next()
                    .and_then(|value| value.parse().ok())
                    .expect("--delay-secs expects a number");
            }
            "--crash-marker" => crash_marker = rest.next().map(PathBuf::from),
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    Args {
        db: db.expect("--db"),
        workspace: workspace.expect("--workspace"),
        effects: effects.expect("--effects"),
        thread: thread.expect("--thread"),
        action,
        delay_secs,
        crash_marker,
    }
}

fn emit(kind: &str, value: &serde_json::Value) {
    let mut out = stdout().lock();
    writeln!(out, "{kind} {value}").expect("write status");
    out.flush().expect("flush status");
}

fn host_exec_model(
    effects: PathBuf,
    delay_secs: u64,
) -> FnModel<impl Fn(&[Message]) -> nano_types::Result<Message>> {
    FnModel::new(move |messages: &[Message]| {
        let saw_tool = messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }));
        Ok(if saw_tool {
            Message::assistant("done")
        } else {
            let script = format!(
                "printf 'write\\n' >> '{}'; sync; sleep {delay_secs}",
                effects.display()
            );
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new(
                    "c-exec",
                    "execute",
                    json!({
                        "argv": ["sh", "-c", script],
                        "shell": false
                    }),
                )],
            )
        })
    })
}

/// Wrapper used by the committed-tool crash scenario: once the journal has a
/// committed execution, signal the parent test and wait to be killed before
/// the next graph checkpoint is written.
struct CrashBeforeCheckpointAfterCommit {
    inner: Arc<dyn CheckpointSaver>,
    store: Arc<SqliteExecutionStore>,
    thread_id: String,
    marker: PathBuf,
}

impl CrashBeforeCheckpointAfterCommit {
    async fn maybe_crash(&self) {
        let committed = self
            .store
            .list_executions(&self.thread_id)
            .await
            .map(|records| {
                records
                    .iter()
                    .any(|record| record.state == ToolExecutionState::Committed)
            })
            .unwrap_or(false);
        if !committed {
            return;
        }
        let mut file = std::fs::File::create(&self.marker).expect("create crash marker");
        file.write_all(b"ready\n").expect("write marker");
        file.sync_all().expect("sync marker");
        tokio::time::sleep(Duration::from_secs(120)).await;
    }
}

#[async_trait]
impl CheckpointSaver for CrashBeforeCheckpointAfterCommit {
    async fn get_tuple(&self, config: &RunnableConfig) -> Result<Option<CheckpointTuple>> {
        self.inner.get_tuple(config).await
    }

    async fn list(&self, config: &RunnableConfig, opts: ListOpts) -> Result<Vec<CheckpointTuple>> {
        self.inner.list(config, opts).await
    }

    async fn put(
        &self,
        config: &RunnableConfig,
        checkpoint: Checkpoint,
        metadata: CheckpointMetadata,
        new_versions: ChannelVersions,
    ) -> Result<RunnableConfig> {
        self.maybe_crash().await;
        self.inner
            .put(config, checkpoint, metadata, new_versions)
            .await
    }

    async fn put_writes(
        &self,
        config: &RunnableConfig,
        writes: &[PendingWrite],
        task_id: &str,
    ) -> Result<()> {
        self.inner.put_writes(config, writes, task_id).await
    }

    fn backend_identity(&self) -> Option<String> {
        self.inner.backend_identity()
    }

    fn atomic_store_identity(&self) -> Option<String> {
        self.inner.atomic_store_identity()
    }
}

#[tokio::main]
async fn main() {
    let args = args();
    std::fs::create_dir_all(&args.workspace).expect("workspace");
    let saver: Arc<dyn CheckpointSaver> =
        Arc::new(SqliteSaver::open(&args.db).expect("checkpoint sqlite"));
    let store = Arc::new(SqliteExecutionStore::open(&args.db).expect("execution sqlite"));
    let execution_saver = Arc::new(ExecutionCheckpointSaver::new(
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        Arc::clone(&saver),
    ));
    let checkpointer: Arc<dyn CheckpointSaver> = match &args.crash_marker {
        Some(marker) => Arc::new(CrashBeforeCheckpointAfterCommit {
            inner: execution_saver,
            store: Arc::clone(&store),
            thread_id: args.thread.clone(),
            marker: marker.clone(),
        }),
        None => execution_saver,
    };
    let backend = Arc::new(
        LocalFsBackend::new(&args.workspace)
            .expect("backend")
            .with_exec_enabled(true),
    );
    let agent = create_deep_agent(Arc::new(host_exec_model(
        args.effects.clone(),
        args.delay_secs,
    )))
    .backend(Arc::clone(&backend) as Arc<_>)
    .host_exec(backend)
    .policy_bypass(true)
    .execution_store(Arc::clone(&store) as Arc<dyn ExecutionStore>)
    .checkpointer(checkpointer)
    .with_defaults()
    .compile()
    .expect("compile");
    let sessions = SessionManager::new(agent.clone(), None);
    let session = sessions.open(args.thread.clone());
    let config = RunnableConfig::new().with_thread_id(args.thread.clone());

    match args.action.as_str() {
        "start" => {
            let output = agent
                .graph()
                .invoke(
                    json!({
                        "messages": [nano_runtime::MessageRecord::new(
                            "u1",
                            Message::user("go"),
                        )
                        .with_source("user")]
                    }),
                    &config,
                )
                .await
                .expect("start");
            emit("DONE", &output);
        }
        "continue" => {
            let output = agent
                .graph()
                .invoke(serde_json::Value::Null, &config)
                .await
                .expect("continue");
            emit("DONE", &output);
        }
        "inspect" => {
            let unknown = session.unknown_executions().await.expect("unknown");
            let records = store
                .list_executions(&args.thread)
                .await
                .expect("executions");
            emit(
                "INSPECT",
                &json!({
                    "unknown": unknown,
                    "executions": records,
                }),
            );
        }
        "reconcile" => {
            let unknown = session.unknown_executions().await.expect("unknown");
            let record = unknown.first().expect("unknown execution");
            let reconciled = session
                .reconcile(ReconcileRequest {
                    execution_id: record.execution_id.clone(),
                    outcome: ReconcileOutcome::Failed,
                    result_summary: Some(json!({ "checked": true })),
                    reason: "operator inspected the HostExec side effect".into(),
                    actor: Principal::default(),
                })
                .await
                .expect("reconcile");
            assert_eq!(reconciled.state, ToolExecutionState::Reconciled);
            emit("RECONCILED", &json!(reconciled));
        }
        other => {
            eprintln!("unknown action {other}");
            std::process::exit(2);
        }
    }
}
