#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use nano_checkpoint::CheckpointSaver;
use nano_prebuilt::{Effect, FnModel, Message, Tool, ToolCall, ToolDescriptor, ToolRegistry};
use nano_runtime::{
    AuditEvent, AuditEventKind, AuditIdentity, CheckpointWrite, CommitOutcome, CommitResolution,
    DeepAgent, ExecutionBatch, ExecutionCheckpointSaver, ExecutionCommitter, ExecutionIdentity,
    ExecutionStore, FaultInjectingCommitter, FaultMode, PolicyEngine, StoreCommitter,
    ToolExecution, ToolExecutionState, create_deep_agent, resolve_commit,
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

/// Lets the first `allowed` commits through, then injects `mode` on every
/// later commit. Used to fail specifically after the tool step executed.
pub struct NthFaultCommit {
    inner: StoreCommitter,
    allowed: AtomicUsize,
    mode: FaultMode,
}

impl NthFaultCommit {
    pub fn new(store: Arc<dyn ExecutionStore>, allowed: usize, mode: FaultMode) -> Self {
        Self {
            inner: StoreCommitter::new(store),
            allowed: AtomicUsize::new(allowed),
            mode,
        }
    }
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

/// Handles opened on one physical database shared by the execution store and
/// the checkpoint reader.
pub struct BackendHandle {
    pub session_id: String,
    pub store: Arc<dyn ExecutionStore>,
    pub reader: Arc<dyn CheckpointSaver>,
}

/// Storage backend under test. Implementations isolate each scenario in its
/// own SQLite file or PostgreSQL schema and reconnect when `reopen` is called.
#[async_trait]
pub trait CommitBackend: Send + Sync {
    type Token: Send + Sync;

    async fn open(&self, label: &str) -> (BackendHandle, Self::Token);

    async fn reopen(&self, token: &Self::Token) -> BackendHandle;

    async fn cleanup(&self, token: &Self::Token);
}

fn checkpoint_for(session_id: &str, checkpoint_id: &str) -> CheckpointWrite {
    CheckpointWrite {
        thread_id: session_id.to_owned(),
        checkpoint_ns: String::new(),
        checkpoint_id: checkpoint_id.to_owned(),
        parent_checkpoint_id: None,
        type_tag: "json".into(),
        checkpoint: b"{}".to_vec(),
        metadata_type_tag: "json".into(),
        metadata: b"{}".to_vec(),
        created_at: "2026-01-01T00:00:00Z".into(),
    }
}

fn identity(session_id: &str, call_id: &str) -> ExecutionIdentity {
    ExecutionIdentity {
        session_id: session_id.to_owned(),
        submission_id: "sub-conformance".into(),
        attempt_id: "att-conformance".into(),
        tool_call_index: 0,
        call_id: call_id.to_owned(),
    }
}

pub async fn real_execution_checkpoint_goes_through_execution_store<B: CommitBackend>(backend: &B) {
    let (handle, token) = backend.open("real").await;
    let session = handle.session_id.clone();
    let saver = Arc::new(ExecutionCheckpointSaver::new(
        Arc::clone(&handle.store),
        Arc::clone(&handle.reader),
    ));
    let calls = Arc::new(AtomicUsize::new(0));
    let agent = build_agent(Arc::clone(&handle.store), saver, Arc::clone(&calls));
    let config = RunnableConfig::new().with_thread_id(session.clone());
    agent
        .graph()
        .invoke(user_input(), &config)
        .await
        .expect("invoke");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let latest = handle
        .reader
        .get_tuple(&config)
        .await
        .expect("get tuple")
        .expect("checkpoint exists");
    let checkpoint_id = latest.checkpoint.id.clone();
    let stored = handle
        .store
        .get_checkpoint(&session, "", &checkpoint_id)
        .await
        .expect("read back")
        .expect("checkpoint row written through execution store");
    assert_eq!(stored.type_tag, "json");
    assert_eq!(stored.checkpoint_id, checkpoint_id);
    let decoded: nano_checkpoint::Checkpoint =
        serde_json::from_slice(&stored.checkpoint).expect("header decodes");
    assert_eq!(decoded.id, checkpoint_id);

    let executions = handle
        .store
        .list_executions(&session)
        .await
        .expect("journal");
    assert_eq!(executions.len(), 1);
    assert_eq!(executions[0].state, ToolExecutionState::Committed);

    let audit = handle.store.list_audit(&session).await.expect("audit");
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
    backend.cleanup(&token).await;
}

pub async fn mixed_batch_commits_and_rolls_back_atomically<B: CommitBackend>(backend: &B) {
    let (handle, token) = backend.open("mixed").await;
    let session = handle.session_id.clone();
    let store = &handle.store;

    let first_identity = identity(&session, "call-mixed");
    let record = ToolExecution::proposed(&first_identity, "write_file", "args-hash", 1_000);
    let audit_event = AuditEvent::new(
        AuditEventKind::ExecutionStarted,
        &AuditIdentity::default(),
        session.clone(),
        1_000,
        "allow",
        "policy",
    );
    let checkpoint = checkpoint_for(&session, "cp-mixed");
    let batch = ExecutionBatch {
        insert_executions: vec![record.clone()],
        audit_events: vec![audit_event],
        checkpoint: Some(checkpoint.clone()),
        ..ExecutionBatch::new()
    };
    assert_eq!(store.commit(batch.clone()).await, CommitOutcome::Committed);
    assert_eq!(
        store
            .get_execution(&record.execution_id)
            .await
            .expect("journal")
            .expect("record written")
            .state,
        ToolExecutionState::Proposed
    );
    let audit = store.list_audit(&session).await.expect("audit");
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].kind, AuditEventKind::ExecutionStarted);
    assert!(
        store
            .get_checkpoint(&session, "", "cp-mixed")
            .await
            .expect("read checkpoint")
            .is_some()
    );
    assert_eq!(
        resolve_commit(&**store, &batch).await.expect("resolve"),
        CommitResolution::Committed
    );

    // Reusing the checkpoint id fails on the last write of the batch: the
    // earlier journal and audit writes must be rolled back with it.
    let second_identity = identity(&session, "call-rollback");
    let record = ToolExecution::proposed(&second_identity, "write_file", "args-hash", 1_100);
    let audit_event = AuditEvent::new(
        AuditEventKind::ExecutionFinished,
        &AuditIdentity::default(),
        session.clone(),
        1_100,
        "allow",
        "policy",
    );
    let rollback_batch = ExecutionBatch {
        insert_executions: vec![record.clone()],
        audit_events: vec![audit_event],
        checkpoint: Some(checkpoint),
        ..ExecutionBatch::new()
    };
    let outcome = store.commit(rollback_batch).await;
    assert!(
        matches!(outcome, CommitOutcome::RolledBack { .. }),
        "duplicate checkpoint must roll back: {outcome:?}"
    );
    assert!(
        store
            .get_execution(&record.execution_id)
            .await
            .expect("journal")
            .is_none()
    );
    assert_eq!(store.list_audit(&session).await.expect("audit").len(), 1);
    backend.cleanup(&token).await;
}

pub async fn fault_before_checkpoint_commit_recovers_without_rerunning_tool<B: CommitBackend>(
    backend: &B,
) {
    let (handle, token) = backend.open("before").await;
    let session = handle.session_id.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let config = RunnableConfig::new().with_thread_id(session.clone());

    {
        // Allow the input and post-model checkpoints; fail the checkpoint
        // that would persist the tool result after the tool already ran.
        let committer = Arc::new(NthFaultCommit::new(
            Arc::clone(&handle.store),
            2,
            FaultMode::BeforeCommit,
        ));
        let saver = Arc::new(ExecutionCheckpointSaver::with_committer(
            Arc::clone(&handle.store),
            committer,
            Arc::clone(&handle.reader),
        ));
        let agent = build_agent(Arc::clone(&handle.store), saver, Arc::clone(&calls));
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
        let executions = handle
            .store
            .list_executions(&session)
            .await
            .expect("journal");
        assert_eq!(executions.len(), 1);
        assert_eq!(executions[0].state, ToolExecutionState::Committed);
    }
    drop(handle);

    // Reconnect to the durable store: recovery must replay from the last
    // durable checkpoint, read back the committed tool result from the
    // journal, and never call the tool a second time.
    let reopened = backend.reopen(&token).await;
    let saver = Arc::new(ExecutionCheckpointSaver::new(
        Arc::clone(&reopened.store),
        Arc::clone(&reopened.reader),
    ));
    let agent = build_agent(Arc::clone(&reopened.store), saver, Arc::clone(&calls));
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
    let latest = reopened
        .reader
        .get_tuple(&config)
        .await
        .expect("get tuple")
        .expect("checkpoint now persisted");
    assert!(
        reopened
            .store
            .get_checkpoint(&session, "", &latest.checkpoint.id)
            .await
            .expect("read back")
            .is_some()
    );
    backend.cleanup(&token).await;
}

pub async fn fault_after_checkpoint_commit_resolves_committed_and_succeeds<B: CommitBackend>(
    backend: &B,
) {
    let (handle, token) = backend.open("after").await;
    let session = handle.session_id.clone();
    let committer = Arc::new(FaultInjectingCommitter::new(
        StoreCommitter::new(Arc::clone(&handle.store)),
        FaultMode::AfterCommit,
    ));
    let saver = Arc::new(ExecutionCheckpointSaver::with_committer(
        Arc::clone(&handle.store),
        committer,
        Arc::clone(&handle.reader),
    ));
    let calls = Arc::new(AtomicUsize::new(0));
    let agent = build_agent(Arc::clone(&handle.store), saver, Arc::clone(&calls));
    let config = RunnableConfig::new().with_thread_id(session.clone());
    agent
        .graph()
        .invoke(user_input(), &config)
        .await
        .expect("ack loss must resolve via read-back");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let latest = handle
        .reader
        .get_tuple(&config)
        .await
        .expect("get tuple")
        .expect("checkpoint durable");
    assert!(
        handle
            .store
            .get_checkpoint(&session, "", &latest.checkpoint.id)
            .await
            .expect("read back")
            .is_some()
    );
    backend.cleanup(&token).await;
}

pub async fn unknown_without_durable_checkpoint_fails_closed<B: CommitBackend>(backend: &B) {
    let (handle, token) = backend.open("partial").await;
    let session = handle.session_id.clone();
    let committer = Arc::new(NthFaultCommit::new(
        Arc::clone(&handle.store),
        2,
        FaultMode::PartialJournalThenUnknown,
    ));
    let saver = Arc::new(ExecutionCheckpointSaver::with_committer(
        Arc::clone(&handle.store),
        committer,
        Arc::clone(&handle.reader),
    ));
    let calls = Arc::new(AtomicUsize::new(0));
    let agent = build_agent(Arc::clone(&handle.store), saver, Arc::clone(&calls));
    let config = RunnableConfig::new().with_thread_id(session);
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
    backend.cleanup(&token).await;
}
