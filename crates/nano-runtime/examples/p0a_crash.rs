//! HostExec crash-recovery helper. Safe to `kill -9` after the write lands.
//!
//! `--action start` runs a deep agent that appends one line through HostExec
//! and then sleeps. `--action continue` reopens the same SQLite database and
//! continues the thread. `--action inspect` prints journal state as JSON.

use std::io::{Write, stdout};
use std::path::PathBuf;
use std::sync::Arc;

use nano_checkpoint_sqlite::SqliteSaver;
use nano_prebuilt::{FnModel, Message, ToolCall};
use nano_runtime::{
    ExecutionStore, LocalFsBackend, Principal, ReconcileOutcome, ReconcileRequest, SessionManager,
    SqliteExecutionStore, ToolExecutionState, create_deep_agent,
};
use nano_types::RunnableConfig;
use serde_json::json;

struct Args {
    db: PathBuf,
    workspace: PathBuf,
    effects: PathBuf,
    thread: String,
    action: String,
}

fn args() -> Args {
    let mut db = None;
    let mut workspace = None;
    let mut effects = None;
    let mut thread = None;
    let mut action = "start".to_owned();
    let mut rest = std::env::args().skip(1);
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--db" => db = rest.next().map(PathBuf::from),
            "--workspace" => workspace = rest.next().map(PathBuf::from),
            "--effects" => effects = rest.next().map(PathBuf::from),
            "--thread" => thread = rest.next(),
            "--action" => action = rest.next().unwrap_or_else(|| "start".into()),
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
    }
}

fn emit(kind: &str, value: &serde_json::Value) {
    let mut out = stdout().lock();
    writeln!(out, "{kind} {value}").expect("write status");
    out.flush().expect("flush status");
}

fn host_exec_model(
    effects: PathBuf,
) -> FnModel<impl Fn(&[Message]) -> nano_types::Result<Message>> {
    FnModel::new(move |messages: &[Message]| {
        let saw_tool = messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }));
        Ok(if saw_tool {
            Message::assistant("done")
        } else {
            let script = format!(
                "printf 'write\\n' >> '{}'; sync; sleep 8",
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

#[tokio::main]
async fn main() {
    let args = args();
    std::fs::create_dir_all(&args.workspace).expect("workspace");
    let saver = Arc::new(SqliteSaver::open(&args.db).expect("checkpoint sqlite"));
    let store = Arc::new(SqliteExecutionStore::open(&args.db).expect("execution sqlite"));
    let backend = Arc::new(
        LocalFsBackend::new(&args.workspace)
            .expect("backend")
            .with_exec_enabled(true),
    );
    let agent = create_deep_agent(Arc::new(host_exec_model(args.effects.clone())))
        .backend(Arc::clone(&backend) as Arc<_>)
        .host_exec(backend)
        .policy_bypass(true)
        .execution_store(Arc::clone(&store) as Arc<_>)
        .checkpointer(saver)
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
