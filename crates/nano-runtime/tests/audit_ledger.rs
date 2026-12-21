use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use nano_prebuilt::{Effect, FnModel, Message, Tool, ToolCall, ToolDescriptor, ToolRegistry};
use nano_runtime::{
    AuditEvent, AuditEventKind, CheckpointWrite, ExecutionBatch, ExecutionIdentity, ExecutionStore,
    MemoryExecutionStore, PolicyEngine, Principal, ReconcileRequest, SessionManager,
    SqliteExecutionStore, ToolExecution, ToolExecutionState, audit_args_summary, create_deep_agent,
    hmac_sha256_hex,
};
use nano_types::{ErrorCode, GraphError, RunnableConfig};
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

    async fn call(&self, arguments: Value) -> nano_types::Result<Value> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(json!({ "n": n, "echo": arguments }))
    }
}

struct SecretTool {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for SecretTool {
    fn name(&self) -> &str {
        "count_read"
    }

    fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor::with_effects("count_read", "count", vec![Effect::Read])
    }

    async fn call(&self, _arguments: Value) -> nano_types::Result<Value> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "ok": true }))
    }
}

fn read_model() -> FnModel<impl Fn(&[Message]) -> nano_types::Result<Message> + Send + Sync> {
    let step = Arc::new(AtomicUsize::new(0));
    FnModel::new(move |_messages: &[Message]| {
        let current = step.fetch_add(1, Ordering::SeqCst);
        Ok(if current == 0 {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new(
                    "c-read",
                    "count_read",
                    json!({ "path": "/tmp/a.txt", "password": "1234" }),
                )],
            )
        } else {
            Message::assistant("done")
        })
    })
}

struct FailingAuditStore {
    inner: MemoryExecutionStore,
    fail_pre: AtomicBool,
    fail_post: AtomicBool,
    fail_trace: AtomicBool,
}

#[async_trait]
impl ExecutionStore for FailingAuditStore {
    async fn put_grant(&self, grant: nano_runtime::Grant) -> nano_types::Result<()> {
        self.inner.put_grant(grant).await
    }
    async fn list_grants(&self, session_id: &str) -> nano_types::Result<Vec<nano_runtime::Grant>> {
        self.inner.list_grants(session_id).await
    }
    async fn get_grant(&self, grant_id: &str) -> nano_types::Result<Option<nano_runtime::Grant>> {
        self.inner.get_grant(grant_id).await
    }
    async fn revoke_grant(&self, grant_id: &str, now_ms: u64) -> nano_types::Result<()> {
        self.inner.revoke_grant(grant_id, now_ms).await
    }
    async fn put_pending(&self, pending: nano_runtime::PendingApproval) -> nano_types::Result<()> {
        self.inner.put_pending(pending).await
    }
    async fn get_pending(
        &self,
        approval_id: &str,
    ) -> nano_types::Result<Option<nano_runtime::PendingApproval>> {
        self.inner.get_pending(approval_id).await
    }
    async fn pending_for_execution(
        &self,
        session_id: &str,
        execution_id: &str,
    ) -> nano_types::Result<Option<nano_runtime::PendingApproval>> {
        self.inner
            .pending_for_execution(session_id, execution_id)
            .await
    }
    async fn pending_for_args(
        &self,
        session_id: &str,
        execution_id: &str,
        args_hash: &str,
    ) -> nano_types::Result<Option<nano_runtime::PendingApproval>> {
        self.inner
            .pending_for_args(session_id, execution_id, args_hash)
            .await
    }
    async fn consume_pending(
        &self,
        approval_id: &str,
        nonce: &str,
        args_hash: &str,
        now_ms: u64,
        response: nano_runtime::ApprovalResponse,
    ) -> nano_types::Result<nano_runtime::PendingApproval> {
        self.inner
            .consume_pending(approval_id, nonce, args_hash, now_ms, response)
            .await
    }
    async fn expire_pending(&self, approval_id: &str) -> nano_types::Result<()> {
        self.inner.expire_pending(approval_id).await
    }
    async fn cancel_pending(&self, approval_id: &str) -> nano_types::Result<()> {
        self.inner.cancel_pending(approval_id).await
    }
    async fn list_pending(
        &self,
        session_id: &str,
    ) -> nano_types::Result<Vec<nano_runtime::PendingApproval>> {
        self.inner.list_pending(session_id).await
    }
    async fn put_question(
        &self,
        question: nano_runtime::PendingQuestion,
    ) -> nano_types::Result<()> {
        self.inner.put_question(question).await
    }
    async fn get_question(
        &self,
        question_id: &str,
    ) -> nano_types::Result<Option<nano_runtime::PendingQuestion>> {
        self.inner.get_question(question_id).await
    }
    async fn list_questions(
        &self,
        session_id: &str,
    ) -> nano_types::Result<Vec<nano_runtime::PendingQuestion>> {
        self.inner.list_questions(session_id).await
    }
    async fn consume_question(
        &self,
        question_id: &str,
        response: nano_runtime::QuestionResponse,
        actor: &nano_runtime::Principal,
        now_ms: u64,
    ) -> nano_types::Result<nano_runtime::PendingQuestion> {
        self.inner
            .consume_question(question_id, response, actor, now_ms)
            .await
    }
    async fn cancel_question(&self, question_id: &str) -> nano_types::Result<()> {
        self.inner.cancel_question(question_id).await
    }
    async fn append_trace(
        &self,
        event: nano_runtime::TraceEvent,
    ) -> nano_types::Result<nano_runtime::TraceEvent> {
        if self.fail_trace.load(Ordering::SeqCst) {
            return Err(GraphError::Internal("injected trace failure".into()));
        }
        self.inner.append_trace(event).await
    }
    async fn list_trace(
        &self,
        session_id: &str,
    ) -> nano_types::Result<Vec<nano_runtime::TraceEvent>> {
        self.inner.list_trace(session_id).await
    }
    async fn append_eval_result(
        &self,
        result: nano_runtime::EvalCaseResult,
    ) -> nano_types::Result<nano_runtime::EvalCaseResult> {
        self.inner.append_eval_result(result).await
    }
    async fn list_eval_results(
        &self,
        session_id: &str,
    ) -> nano_types::Result<Vec<nano_runtime::EvalCaseResult>> {
        self.inner.list_eval_results(session_id).await
    }
    async fn insert_execution(&self, record: ToolExecution) -> nano_types::Result<()> {
        self.inner.insert_execution(record).await
    }
    async fn get_execution(&self, execution_id: &str) -> nano_types::Result<Option<ToolExecution>> {
        self.inner.get_execution(execution_id).await
    }
    async fn list_executions(&self, session_id: &str) -> nano_types::Result<Vec<ToolExecution>> {
        self.inner.list_executions(session_id).await
    }
    async fn transition_execution(
        &self,
        execution_id: &str,
        from: ToolExecutionState,
        record: ToolExecution,
    ) -> nano_types::Result<ToolExecution> {
        self.inner
            .transition_execution(execution_id, from, record)
            .await
    }
    async fn recover_started(
        &self,
        session_id: &str,
        now_ms: u64,
    ) -> nano_types::Result<Vec<ToolExecution>> {
        self.inner.recover_started(session_id, now_ms).await
    }
    async fn reconcile_execution(
        &self,
        request: ReconcileRequest,
        now_ms: u64,
    ) -> nano_types::Result<ToolExecution> {
        self.inner.reconcile_execution(request, now_ms).await
    }
    async fn put_session_binding(
        &self,
        binding: nano_runtime::SessionBinding,
    ) -> nano_types::Result<()> {
        self.inner.put_session_binding(binding).await
    }
    async fn get_session_binding(
        &self,
        session_id: &str,
    ) -> nano_types::Result<Option<nano_runtime::SessionBinding>> {
        self.inner.get_session_binding(session_id).await
    }
    async fn append_audit(&self, event: AuditEvent) -> nano_types::Result<AuditEvent> {
        if self.fail_pre.load(Ordering::SeqCst) {
            return Err(GraphError::AuditWriteFailed(
                "injected pre-execution audit failure".into(),
            ));
        }
        self.inner.append_audit(event).await
    }
    async fn list_audit(&self, session_id: &str) -> nano_types::Result<Vec<AuditEvent>> {
        self.inner.list_audit(session_id).await
    }
    async fn hmac_key(&self) -> nano_types::Result<Vec<u8>> {
        self.inner.hmac_key().await
    }
    async fn commit_batch(&self, batch: ExecutionBatch) -> nano_types::Result<()> {
        let starting = batch
            .transition_executions
            .iter()
            .any(|transition| transition.record.state == ToolExecutionState::Started);
        let finishing = batch.transition_executions.iter().any(|transition| {
            matches!(
                transition.record.state,
                ToolExecutionState::Committed | ToolExecutionState::Failed
            )
        });
        if starting && self.fail_pre.load(Ordering::SeqCst) {
            return Err(GraphError::AuditWriteFailed(
                "injected pre-execution audit failure".into(),
            ));
        }
        if finishing && self.fail_post.load(Ordering::SeqCst) {
            return Err(GraphError::Internal(
                "injected post-execution audit failure".into(),
            ));
        }
        self.inner.commit_batch(batch).await
    }
}

#[tokio::test]
async fn ledger_answers_who_session_policy_and_result_without_raw_secrets() {
    let calls = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(read_model()))
        .tools(ToolRegistry::new().with_tool(SecretTool {
            calls: Arc::clone(&calls),
        }))
        .policy(PolicyEngine::new())
        .principal(Principal {
            id: "user-1".into(),
            kind: nano_runtime::PrincipalKind::User,
            display_name: Some("Ada".into()),
        })
        .execution_store(Arc::clone(&store) as Arc<_>)
        .compile()
        .expect("compile");
    agent
        .graph()
        .invoke(
            json!({
                "messages": [nano_runtime::MessageRecord::new("u1", Message::user("go")).with_source("user")]
            }),
            &RunnableConfig::new().with_thread_id("audit-session"),
        )
        .await
        .expect("invoke");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let events = store.list_audit("audit-session").await.expect("audit");
    assert!(
        events
            .iter()
            .any(|event| event.kind == AuditEventKind::PolicyDecision)
    );
    assert!(
        events
            .iter()
            .any(|event| event.kind == AuditEventKind::ExecutionStarted)
    );
    assert!(
        events
            .iter()
            .any(|event| event.kind == AuditEventKind::ExecutionFinished)
    );
    let finished = events
        .iter()
        .find(|event| event.kind == AuditEventKind::ExecutionFinished)
        .expect("finished");
    assert_eq!(finished.actor.id, "user-1");
    assert_eq!(finished.session_id, "audit-session");
    assert!(!finished.definition_hash.is_empty());
    assert!(finished.policy_version.starts_with("policy-v2"));
    assert_eq!(
        finished.execution_state,
        Some(ToolExecutionState::Committed)
    );
    let policy = events
        .iter()
        .find(|event| event.kind == AuditEventKind::PolicyDecision)
        .expect("policy");
    let summary = policy.args_summary.clone().expect("summary");
    let encoded = summary.to_string();
    assert!(!encoded.contains("1234"), "raw secret leaked: {encoded}");
    let key = store.hmac_key().await.expect("hmac");
    assert_eq!(
        summary["password"]["hmac"],
        json!(hmac_sha256_hex(&key, b"1234"))
    );
}

#[tokio::test]
async fn pre_execution_audit_failure_blocks_the_side_effect() {
    let calls = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(FailingAuditStore {
        inner: MemoryExecutionStore::new(),
        fail_pre: AtomicBool::new(true),
        fail_post: AtomicBool::new(false),
        fail_trace: AtomicBool::new(false),
    });
    let agent = create_deep_agent(Arc::new(read_model()))
        .tools(ToolRegistry::new().with_tool(CountTool {
            calls: Arc::clone(&calls),
        }))
        .execution_store(store)
        .compile()
        .expect("compile");
    let error = agent
        .graph()
        .invoke(
            json!({
                "messages": [nano_runtime::MessageRecord::new("u1", Message::user("go")).with_source("user")]
            }),
            &RunnableConfig::new().with_thread_id("audit-pre-fail"),
        )
        .await
        .expect_err("pre-execution audit failure must fail closed");
    assert!(
        error.to_string().contains("audit write failed")
            || error.to_string().contains("AUDIT_WRITE_FAILED")
            || error.error_code() == ErrorCode::AuditWriteFailed,
        "unexpected error: {error}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn post_execution_audit_failure_becomes_unknown() {
    let calls = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(FailingAuditStore {
        inner: MemoryExecutionStore::new(),
        fail_pre: AtomicBool::new(false),
        fail_post: AtomicBool::new(true),
        fail_trace: AtomicBool::new(false),
    });
    let agent = create_deep_agent(Arc::new(read_model()))
        .tools(ToolRegistry::new().with_tool(CountTool {
            calls: Arc::clone(&calls),
        }))
        .execution_store(Arc::clone(&store) as Arc<_>)
        .compile()
        .expect("compile");
    let output = agent
        .graph()
        .invoke(
            json!({
                "messages": [nano_runtime::MessageRecord::new("u1", Message::user("go")).with_source("user")]
            }),
            &RunnableConfig::new().with_thread_id("audit-post-fail"),
        )
        .await
        .expect("unknown outcome is returned to the model");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let messages = output["messages"].as_array().expect("messages");
    let tool = messages
        .iter()
        .find(|record| record["message"]["role"] == json!("tool"))
        .expect("tool message");
    let encoded = tool.to_string();
    assert!(
        encoded.contains("UNKNOWN_OUTCOME") || encoded.contains("unknown outcome"),
        "post-execution failure must surface unknown, got {encoded}"
    );
    assert!(
        !encoded.contains("\"n\":1") && !encoded.contains("\"n\": 1"),
        "must not report the tool result as committed success"
    );
    let records = store
        .list_executions("audit-post-fail")
        .await
        .expect("journal");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].state, ToolExecutionState::Unknown);
    assert_ne!(records[0].state, ToolExecutionState::Failed);
    assert_ne!(records[0].state, ToolExecutionState::Committed);
}

#[tokio::test]
async fn sqlite_batch_rolls_back_journal_pending_audit_and_checkpoint() {
    let path = std::env::temp_dir().join(format!(
        "nano-audit-{}.sqlite",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    let store = SqliteExecutionStore::open(&path).expect("open");
    let record = ToolExecution::proposed(
        &ExecutionIdentity {
            session_id: "s".into(),
            submission_id: "sub".into(),
            attempt_id: "att".into(),
            tool_call_index: 0,
            call_id: "c1".into(),
        },
        "count_read",
        "hash",
        1,
    );
    store
        .insert_execution(record.clone())
        .await
        .expect("insert");
    let mut started = record.clone();
    started.state = ToolExecutionState::Approved;
    let mut batch = ExecutionBatch::new();
    batch
        .transition_executions
        .push(nano_runtime::execution_batch::ExecutionTransition {
            execution_id: record.execution_id.clone(),
            from: ToolExecutionState::Proposed,
            record: started,
        });
    batch.checkpoint = Some(CheckpointWrite {
        thread_id: "s".into(),
        checkpoint_ns: String::new(),
        checkpoint_id: "ckpt-1".into(),
        parent_checkpoint_id: None,
        type_tag: "json".into(),
        checkpoint: b"{}".to_vec(),
        metadata_type_tag: "json".into(),
        metadata: b"{}".to_vec(),
        created_at: "2026-12-21T00:00:00Z".into(),
    });
    let mut event = AuditEvent::new(
        AuditEventKind::ExecutionStarted,
        &nano_runtime::AuditIdentity::default(),
        "s",
        2,
        "allow",
        "policy",
    );
    event.event_id = "dup-event".into();
    store.append_audit(event.clone()).await.expect("seed audit");
    batch.audit_events.push(event);
    let error = store
        .commit_batch(batch)
        .await
        .expect_err("duplicate audit id must roll back the batch");
    assert!(
        error.to_string().contains("sqlite") || error.to_string().contains("UNIQUE"),
        "{error}"
    );
    let loaded = store
        .get_execution(&record.execution_id)
        .await
        .expect("get")
        .expect("record");
    assert_eq!(loaded.state, ToolExecutionState::Proposed);
    let conn = rusqlite::Connection::open(&path).expect("inspect");
    let checkpoint_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM nano_agent_checkpoints WHERE checkpoint_id = 'ckpt-1'",
            [],
            |row| row.get(0),
        )
        .expect("count");
    assert_eq!(checkpoint_count, 0);
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .expect("tables")
        .query_map([], |row| row.get(0))
        .expect("query")
        .map(|row| row.expect("name"))
        .collect();
    assert!(tables.iter().any(|name| name == "nano_agent_audit_events"));
    assert!(
        tables
            .iter()
            .any(|name| name == "nano_agent_pending_interactions")
    );
    assert!(tables.iter().all(|name| !name.starts_with("nano_harness_")));
}

#[tokio::test]
async fn sqlite_audit_survives_reopen_and_stays_append_only() {
    let path = std::env::temp_dir().join(format!(
        "nano-audit-reopen-{}.sqlite",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    {
        let store = SqliteExecutionStore::open(&path).expect("open");
        let event = AuditEvent::new(
            AuditEventKind::PolicyDecision,
            &nano_runtime::AuditIdentity::default(),
            "s",
            1,
            "allow",
            "default_effect",
        );
        store.append_audit(event).await.expect("append");
    }
    let reopened = SqliteExecutionStore::open(&path).expect("reopen");
    let events = reopened.list_audit("s").await.expect("list");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].seq, 1);
    let conn = rusqlite::Connection::open(&path).expect("inspect");
    let update = conn.execute(
        "UPDATE nano_agent_audit_events SET payload = '{}' WHERE seq = 1",
        [],
    );
    assert!(update.is_err(), "ledger updates must be rejected");
}

#[test]
fn default_summary_uses_keyed_hmac_for_low_entropy_secrets() {
    let summary = audit_args_summary(
        &json!({ "pin": "0000", "path": "/workspace/a.txt" }),
        b"store-key",
        false,
    );
    assert_eq!(summary["path"], json!("/workspace/a.txt"));
    assert_eq!(
        summary["pin"]["hmac"],
        json!(hmac_sha256_hex(b"store-key", b"0000"))
    );
    assert_ne!(summary["pin"], json!("0000"));
}

#[tokio::test]
async fn session_can_read_pending_and_audit_from_the_same_store() {
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(FnModel::new(|_messages: &[Message]| {
        Ok(Message::assistant("done"))
    })))
    .execution_store(Arc::clone(&store) as Arc<_>)
    .compile()
    .expect("compile");
    let sessions = SessionManager::new(agent, None);
    let session = sessions.create("pending-audit");
    session.send("hello").await.expect("send");
    assert!(session.pending().await.expect("pending").is_empty());
    let _ = session.audit().await.expect("audit");
}

#[tokio::test]
async fn trace_write_failure_is_degraded_without_blocking_the_tool_result() {
    let calls = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(FailingAuditStore {
        inner: MemoryExecutionStore::new(),
        fail_pre: AtomicBool::new(false),
        fail_post: AtomicBool::new(false),
        fail_trace: AtomicBool::new(true),
    });
    let agent = create_deep_agent(Arc::new(read_model()))
        .tools(ToolRegistry::new().with_tool(CountTool {
            calls: Arc::clone(&calls),
        }))
        .execution_store(Arc::clone(&store) as Arc<_>)
        .compile()
        .expect("compile");
    let output = agent
        .graph()
        .invoke(
            json!({
                "messages": [nano_runtime::MessageRecord::new("u1", Message::user("go")).with_source("user")]
            }),
            &RunnableConfig::new().with_thread_id("trace-degraded"),
        )
        .await
        .expect("trace failure must not block the tool result");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let messages = output["messages"].as_array().expect("messages");
    let tool = messages
        .iter()
        .find(|record| record["message"]["role"] == json!("tool"))
        .expect("tool message");
    assert!(
        tool.to_string().contains("\"n\":1") || tool.to_string().contains("\"n\": 1"),
        "tool result should still be delivered: {tool}"
    );
    assert!(
        store
            .list_trace("trace-degraded")
            .await
            .expect("trace")
            .is_empty()
    );
    let audit = store.list_audit("trace-degraded").await.expect("audit");
    assert!(
        audit
            .iter()
            .any(|event| event.kind == AuditEventKind::TraceDegraded),
        "trace failure must leave a trace_degraded diagnostic"
    );
    let records = store
        .list_executions("trace-degraded")
        .await
        .expect("journal");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].state, ToolExecutionState::Committed);
}
