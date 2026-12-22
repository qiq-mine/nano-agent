use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use nano_checkpoint::CheckpointSaver;
use nano_checkpoint_sqlite::SqliteSaver;
use nano_prebuilt::{Effect, FnModel, Message, Tool, ToolCall, ToolDescriptor, ToolRegistry};
use nano_runtime::{
    AuditEventKind, CommitOutcome, DeepAgent, ExecutionBatch, ExecutionCheckpointSaver,
    ExecutionCommitter, ExecutionStore, FaultInjectingCommitter, FaultMode, PolicyEngine,
    SqliteExecutionStore, StoreCommitter, ToolExecutionState, create_deep_agent,
};
use nano_types::RunnableConfig;
use serde_json::{Value, json};

struct CountTool {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for CountTool {
    fn name(&self) -> &str {
        "count_read"
    }

    fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor::with_effects("count_read", "count", vec![Effect::Read])
    }

    async fn call(&self, _arguments: Value) -> nano_types::Result<Value> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(json!({ "n": n }))
    }
}

static IDS: AtomicU64 = AtomicU64::new(0);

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

/// Lets the first `allowed` commits through, then injects `mode` on every
/// later commit. Used to fail specifically after the tool step executed.
struct NthFaultCommit {
    inner: StoreCommitter,
    allowed: AtomicUsize,
    mode: FaultMode,
}

#[async_trait]
impl ExecutionCommitter for NthFaultCommit {
    async fn commit(&self, batch: ExecutionBatch) -> CommitOutcome {
        if self.allowed.load(Ordering::SeqCst) > 0 {
            self.allowed.fetch_sub(1, Ordering::SeqCst);
            return self.inner.commit(batch).await;
        }
        match self.mode {
            FaultMode::BeforeCommit => CommitOutcome::RolledBack {
                reason: "injected fault before commit".into(),
            },
            FaultMode::PartialJournalThenUnknown => CommitOutcome::Unknown {
                reason: "injected partial commit: journal only".into(),
            },
            _ => self.inner.commit(batch).await,
        }
    }
}

fn user_input() -> Value {
    json!({
        "messages": [nano_runtime::MessageRecord::new("u1", Message::user("go")).with_source("user")]
    })
}

fn count_model() -> FnModel<impl Fn(&[Message]) -> nano_types::Result<Message> + Send + Sync> {
    FnModel::new(|messages: &[Message]| {
        let saw_tool = messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }));
        Ok(if saw_tool {
            Message::assistant("done")
        } else {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new("call-1", "count_read", json!({}))],
            )
        })
    })
}

fn build_agent(
    store: Arc<dyn ExecutionStore>,
    saver: Arc<dyn CheckpointSaver>,
    calls: Arc<AtomicUsize>,
) -> DeepAgent {
    create_deep_agent(Arc::new(count_model()))
        .tools(ToolRegistry::new().with_tool(CountTool { calls }))
        .policy(PolicyEngine::new())
        .execution_store(store)
        .checkpointer(saver)
        .compile()
        .expect("compile")
}

#[tokio::test]
async fn real_execution_checkpoint_goes_through_execution_store() {
    let path = sqlite_path("real");
    let store = Arc::new(SqliteExecutionStore::open(&path).expect("store"));
    let reader = Arc::new(SqliteSaver::open(&path).expect("saver"));
    let saver = Arc::new(ExecutionCheckpointSaver::new(
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        Arc::clone(&reader) as Arc<dyn CheckpointSaver>,
    ));
    let calls = Arc::new(AtomicUsize::new(0));
    let agent = build_agent(
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        saver,
        Arc::clone(&calls),
    );
    let config = RunnableConfig::new().with_thread_id("sqlite-session");
    agent
        .graph()
        .invoke(user_input(), &config)
        .await
        .expect("invoke");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let latest = reader
        .get_tuple(&config)
        .await
        .expect("get tuple")
        .expect("checkpoint exists");
    let checkpoint_id = latest.checkpoint.id.clone();
    let stored = store
        .get_checkpoint("sqlite-session", "", &checkpoint_id)
        .await
        .expect("read back")
        .expect("checkpoint row written through execution store");
    assert_eq!(stored.type_tag, "json");
    assert_eq!(stored.checkpoint_id, checkpoint_id);
    let decoded: nano_checkpoint::Checkpoint =
        serde_json::from_slice(&stored.checkpoint).expect("header decodes");
    assert_eq!(decoded.id, checkpoint_id);

    let executions = store
        .list_executions("sqlite-session")
        .await
        .expect("journal");
    assert_eq!(executions.len(), 1);
    assert_eq!(executions[0].state, ToolExecutionState::Committed);

    let audit = store.list_audit("sqlite-session").await.expect("audit");
    let execution_id = &executions[0].execution_id;
    assert!(
        audit
            .iter()
            .any(|event| event.kind == AuditEventKind::ExecutionStarted
                && event.execution_id.as_deref() == Some(execution_id.as_str()))
    );
    assert!(
        audit
            .iter()
            .any(|event| event.kind == AuditEventKind::ExecutionFinished
                && event.execution_id.as_deref() == Some(execution_id.as_str()))
    );
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn fault_before_checkpoint_commit_recovers_without_rerunning_tool() {
    let path = sqlite_path("before");
    let calls = Arc::new(AtomicUsize::new(0));
    let config = RunnableConfig::new().with_thread_id("sqlite-recover");

    {
        let store = Arc::new(SqliteExecutionStore::open(&path).expect("store"));
        let reader = Arc::new(SqliteSaver::open(&path).expect("saver"));
        // Allow the input and post-model checkpoints; fail the checkpoint
        // that would persist the tool result after the tool already ran.
        let committer = Arc::new(NthFaultCommit {
            inner: StoreCommitter::new(Arc::clone(&store) as Arc<dyn ExecutionStore>),
            allowed: AtomicUsize::new(2),
            mode: FaultMode::BeforeCommit,
        });
        let saver = Arc::new(ExecutionCheckpointSaver::with_committer(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            committer,
            Arc::clone(&reader) as Arc<dyn CheckpointSaver>,
        ));
        let agent = build_agent(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            saver,
            Arc::clone(&calls),
        );
        let error = agent
            .graph()
            .invoke(user_input(), &config)
            .await
            .expect_err("checkpoint commit fails");
        assert!(error.to_string().contains("rolled back"), "{error}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // The tool result itself committed to the journal before the
        // checkpoint write failed; the journal must not claim a rerun-safe
        // started/unknown state.
        let executions = store
            .list_executions("sqlite-recover")
            .await
            .expect("journal");
        assert_eq!(executions.len(), 1);
        assert_eq!(executions[0].state, ToolExecutionState::Committed);
    }

    // Reopen from disk: recovery must replay from the last durable
    // checkpoint, read back the committed tool result from the journal, and
    // never call the tool a second time.
    let store = Arc::new(SqliteExecutionStore::open(&path).expect("reopen store"));
    let reader = Arc::new(SqliteSaver::open(&path).expect("reopen saver"));
    let saver = Arc::new(ExecutionCheckpointSaver::new(
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        Arc::clone(&reader) as Arc<dyn CheckpointSaver>,
    ));
    let agent = build_agent(
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        saver,
        Arc::clone(&calls),
    );
    let finished = agent
        .graph()
        .invoke(user_input(), &config)
        .await
        .expect("recovered invoke");
    assert!(finished.get("__interrupt__").is_none());
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "committed tool not replayed"
    );
    let latest = reader
        .get_tuple(&config)
        .await
        .expect("get tuple")
        .expect("checkpoint now persisted");
    assert!(
        store
            .get_checkpoint("sqlite-recover", "", &latest.checkpoint.id)
            .await
            .expect("read back")
            .is_some()
    );
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn fault_after_checkpoint_commit_resolves_committed_and_succeeds() {
    let path = sqlite_path("after");
    let store = Arc::new(SqliteExecutionStore::open(&path).expect("store"));
    let reader = Arc::new(SqliteSaver::open(&path).expect("saver"));
    let committer = Arc::new(FaultInjectingCommitter::new(
        StoreCommitter::new(Arc::clone(&store) as Arc<dyn ExecutionStore>),
        FaultMode::AfterCommit,
    ));
    let saver = Arc::new(ExecutionCheckpointSaver::with_committer(
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        committer,
        Arc::clone(&reader) as Arc<dyn CheckpointSaver>,
    ));
    let calls = Arc::new(AtomicUsize::new(0));
    let agent = build_agent(
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        saver,
        Arc::clone(&calls),
    );
    let config = RunnableConfig::new().with_thread_id("sqlite-after");
    agent
        .graph()
        .invoke(user_input(), &config)
        .await
        .expect("ack loss must resolve via read-back");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let latest = reader
        .get_tuple(&config)
        .await
        .expect("get tuple")
        .expect("checkpoint durable");
    assert!(
        store
            .get_checkpoint("sqlite-after", "", &latest.checkpoint.id)
            .await
            .expect("read back")
            .is_some()
    );
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn unknown_without_durable_checkpoint_fails_closed() {
    let path = sqlite_path("partial");
    let store = Arc::new(SqliteExecutionStore::open(&path).expect("store"));
    let reader = Arc::new(SqliteSaver::open(&path).expect("saver"));
    let committer = Arc::new(NthFaultCommit {
        inner: StoreCommitter::new(Arc::clone(&store) as Arc<dyn ExecutionStore>),
        allowed: AtomicUsize::new(2),
        mode: FaultMode::PartialJournalThenUnknown,
    });
    let saver = Arc::new(ExecutionCheckpointSaver::with_committer(
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        committer,
        Arc::clone(&reader) as Arc<dyn CheckpointSaver>,
    ));
    let calls = Arc::new(AtomicUsize::new(0));
    let agent = build_agent(
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        saver,
        Arc::clone(&calls),
    );
    let config = RunnableConfig::new().with_thread_id("sqlite-partial");
    let error = agent
        .graph()
        .invoke(user_input(), &config)
        .await
        .expect_err("unknown outcome without durable checkpoint must fail");
    assert!(
        error
            .to_string()
            .contains("read-back shows no durable write"),
        "{error}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let _ = std::fs::remove_file(&path);
}
