use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use nano_checkpoint::MemorySaver;
use nano_prebuilt::{
    Effect, FnModel, Message, Tool, ToolCall, ToolDescriptor, ToolNode, ToolRegistry,
};
use nano_runtime::{
    ExecutionStore, MemoryExecutionStore, PolicyEngine, Principal, ReconcileOutcome,
    ReconcileRequest, SessionManager, SqliteExecutionStore, StoreToolJournal, ToolExecution,
    ToolExecutionState, create_deep_agent, execution_id,
};
use nano_types::constants::INTERRUPT;
use nano_types::{Command, Resume, RunnableConfig};
use serde_json::{Value, json};

struct CountTool {
    name: &'static str,
    calls: Arc<AtomicUsize>,
    effect: Effect,
}

#[async_trait]
impl Tool for CountTool {
    fn name(&self) -> &str {
        self.name
    }

    fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor::with_effects(self.name, "count", vec![self.effect])
    }

    async fn call(&self, _arguments: Value) -> nano_types::Result<Value> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(json!({ "n": n }))
    }
}

fn bound_approve(paused: &Value) -> Value {
    let payload = &paused[INTERRUPT][0]["value"];
    json!({
        "approval_id": payload["approval_id"],
        "nonce": payload["nonce"],
        "args_hash": payload["args_hash"],
        "action": "approve",
    })
}

#[test]
fn execution_id_is_not_the_model_call_id() {
    let id = execution_id("session", "sub", "attempt", 0, "call-1");
    assert_ne!(id, "call-1");
    assert_eq!(id, execution_id("session", "sub", "attempt", 0, "call-1"));
    assert_ne!(id, execution_id("session", "sub", "attempt", 1, "call-1"));
}

#[tokio::test]
async fn committed_readback_does_not_rerun_prior_tool_after_interrupt() {
    let reads = Arc::new(AtomicUsize::new(0));
    let writes = Arc::new(AtomicUsize::new(0));
    let step = Arc::new(AtomicUsize::new(0));
    let model = FnModel::new({
        let step = Arc::clone(&step);
        move |_messages: &[Message]| {
            let current = step.fetch_add(1, Ordering::SeqCst);
            Ok(if current == 0 {
                Message::assistant_with_tool_calls(
                    "",
                    vec![
                        ToolCall::new("c-read", "count_read", json!({})),
                        ToolCall::new("c-write", "count_write", json!({})),
                    ],
                )
            } else {
                Message::assistant("done")
            })
        }
    });
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(model))
        .tools(
            ToolRegistry::new()
                .with_tool(CountTool {
                    name: "count_read",
                    calls: Arc::clone(&reads),
                    effect: Effect::Read,
                })
                .with_tool(CountTool {
                    name: "count_write",
                    calls: Arc::clone(&writes),
                    effect: Effect::WriteLocal,
                }),
        )
        .policy(PolicyEngine::new())
        .atomic_backend(Arc::clone(&store) as Arc<_>, store.checkpoint_reader())
        .compile()
        .expect("compile");
    let config = RunnableConfig::new().with_thread_id("journal-replay");
    let paused = agent
        .graph()
        .invoke(
            json!({
                "messages": [nano_runtime::MessageRecord::new("u1", Message::user("go")).with_source("user")]
            }),
            &config,
        )
        .await
        .expect("pause");
    assert!(paused.get(INTERRUPT).is_some());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(writes.load(Ordering::SeqCst), 0);

    let finished = agent
        .graph()
        .invoke(
            Command::resume(Resume::single(bound_approve(&paused))),
            &config,
        )
        .await
        .expect("resume");
    assert!(finished.get(INTERRUPT).is_none());
    assert_eq!(
        reads.load(Ordering::SeqCst),
        1,
        "committed read must be replayed from journal"
    );
    assert_eq!(writes.load(Ordering::SeqCst), 1);

    let records = store
        .list_executions("journal-replay")
        .await
        .expect("journal");
    assert!(
        records.iter().any(|record| record.tool_name == "count_read"
            && record.state == ToolExecutionState::Committed)
    );
    assert!(
        records
            .iter()
            .all(|record| record.execution_id != record.call_id)
    );
}

#[tokio::test]
async fn started_record_is_not_replayed_and_can_be_reconciled() {
    let calls = Arc::new(AtomicUsize::new(0));
    let step = Arc::new(AtomicUsize::new(0));
    let model = FnModel::new({
        let step = Arc::clone(&step);
        move |_messages: &[Message]| {
            let current = step.fetch_add(1, Ordering::SeqCst);
            Ok(if current == 0 {
                Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new("c-read", "count_read", json!({}))],
                )
            } else {
                Message::assistant("done")
            })
        }
    });
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(model))
        .tools(ToolRegistry::new().with_tool(CountTool {
            name: "count_read",
            calls: Arc::clone(&calls),
            effect: Effect::Read,
        }))
        .execution_store(Arc::clone(&store) as Arc<_>)
        .compile()
        .expect("compile");
    let manager = SessionManager::new(agent, None);
    let session = manager.create("unknown-session");

    let identity_id = execution_id(
        "unknown-session",
        "unknown-session",
        "pending-attempt",
        0,
        "c-read",
    );
    let mut record = ToolExecution::proposed(
        &nano_runtime::ExecutionIdentity {
            session_id: "unknown-session".into(),
            submission_id: "unknown-session".into(),
            attempt_id: "pending-attempt".into(),
            tool_call_index: 0,
            call_id: "c-read".into(),
        },
        "count_read",
        "hash",
        1,
    );
    record.execution_id = identity_id.clone();
    record.state = ToolExecutionState::Started;
    store.insert_execution(record).await.expect("seed started");

    let unknown = session.unknown_executions().await.expect("unknown");
    assert_eq!(unknown.len(), 1);
    assert_eq!(unknown[0].state, ToolExecutionState::Unknown);

    let rejected = session
        .reconcile(ReconcileRequest {
            execution_id: identity_id.clone(),
            outcome: ReconcileOutcome::Committed,
            result_summary: Some(json!({ "n": 0 })),
            reason: "checked".into(),
            actor: Principal {
                id: "model".into(),
                kind: nano_runtime::PrincipalKind::Application,
                display_name: None,
            },
        })
        .await
        .expect_err("model cannot reconcile");
    assert_eq!(
        rejected.error_code(),
        nano_types::ErrorCode::ReconcileRejected
    );

    let reconciled = session
        .reconcile(ReconcileRequest {
            execution_id: identity_id,
            outcome: ReconcileOutcome::Failed,
            result_summary: Some(json!({ "n": 0 })),
            reason: "operator checked the target".into(),
            actor: Principal::default(),
        })
        .await
        .expect("reconcile");
    assert_eq!(reconciled.state, ToolExecutionState::Reconciled);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn sqlite_journal_shares_checkpoint_database_and_survives_reopen() {
    let path = std::env::temp_dir().join(format!(
        "nano-journal-{}.sqlite",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    {
        let conn = rusqlite::Connection::open(&path).expect("checkpoint db");
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS nano_agent_checkpoints (
                thread_id TEXT NOT NULL,
                checkpoint_ns TEXT NOT NULL,
                checkpoint_id TEXT NOT NULL,
                PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id)
            );",
        )
        .expect("checkpoint table");
    }
    let record = ToolExecution::proposed(
        &nano_runtime::ExecutionIdentity {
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
    {
        let store = SqliteExecutionStore::open(&path).expect("open");
        store
            .insert_execution(record.clone())
            .await
            .expect("insert");
        store
            .put_session_binding(nano_runtime::SessionBinding {
                session_id: "s".into(),
                definition_id: "nano-agent".into(),
                definition_hash: "abc".into(),
                submission_id: Some("sub".into()),
                run_id: None,
                idempotency_key: None,
                request_hash: None,
                completed_turns: Vec::new(),
                last_stream_seq: 0,
            })
            .await
            .expect("binding");
    }
    let reopened = SqliteExecutionStore::open(&path).expect("reopen");
    let loaded = reopened
        .get_execution(&record.execution_id)
        .await
        .expect("get")
        .expect("record");
    assert_eq!(loaded.tool_name, "count_read");
    let binding = reopened
        .get_session_binding("s")
        .await
        .expect("binding")
        .expect("present");
    assert_eq!(binding.definition_hash, "abc");

    let conn = rusqlite::Connection::open(&path).expect("inspect");
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .expect("tables");
    let tables: Vec<String> = stmt
        .query_map([], |row| row.get(0))
        .expect("query")
        .map(|row| row.expect("name"))
        .collect();
    assert!(tables.iter().any(|name| name == "nano_agent_checkpoints"));
    assert!(
        tables
            .iter()
            .any(|name| name == "nano_agent_tool_executions")
    );
    assert!(
        tables
            .iter()
            .any(|name| name == "nano_agent_session_bindings")
    );
    assert!(tables.iter().all(|name| !name.starts_with("nano_harness_")));
}

struct FailStartStore {
    inner: MemoryExecutionStore,
}

#[async_trait]
impl ExecutionStore for FailStartStore {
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
        if record.state == ToolExecutionState::Started {
            return Err(nano_types::GraphError::Internal(
                "injected intent write failure".into(),
            ));
        }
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
    async fn append_audit(
        &self,
        event: nano_runtime::AuditEvent,
    ) -> nano_types::Result<nano_runtime::AuditEvent> {
        self.inner.append_audit(event).await
    }
    async fn list_audit(
        &self,
        session_id: &str,
    ) -> nano_types::Result<Vec<nano_runtime::AuditEvent>> {
        self.inner.list_audit(session_id).await
    }
    async fn hmac_key(&self) -> nano_types::Result<Vec<u8>> {
        self.inner.hmac_key().await
    }
    async fn commit_batch(&self, batch: nano_runtime::ExecutionBatch) -> nano_types::Result<()> {
        if batch
            .transition_executions
            .iter()
            .any(|transition| transition.record.state == ToolExecutionState::Started)
        {
            return Err(nano_types::GraphError::Internal(
                "injected intent write failure".into(),
            ));
        }
        self.inner.commit_batch(batch).await
    }
}

#[tokio::test]
async fn intent_write_failure_does_not_start_the_tool() {
    let calls = Arc::new(AtomicUsize::new(0));
    let step = Arc::new(AtomicUsize::new(0));
    let model = FnModel::new({
        let step = Arc::clone(&step);
        move |_messages: &[Message]| {
            let current = step.fetch_add(1, Ordering::SeqCst);
            Ok(if current == 0 {
                Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new("c-read", "count_read", json!({}))],
                )
            } else {
                Message::assistant("done")
            })
        }
    });
    let store = Arc::new(FailStartStore {
        inner: MemoryExecutionStore::new(),
    });
    let agent = create_deep_agent(Arc::new(model))
        .tools(ToolRegistry::new().with_tool(CountTool {
            name: "count_read",
            calls: Arc::clone(&calls),
            effect: Effect::Read,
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
            &RunnableConfig::new().with_thread_id("intent-fail"),
        )
        .await
        .expect_err("intent write must fail closed");
    assert!(error.to_string().contains("injected intent write failure"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

struct InterruptNamed {
    name: &'static str,
}

#[async_trait]
impl Tool for InterruptNamed {
    fn name(&self) -> &str {
        self.name
    }

    async fn call(&self, _arguments: Value) -> nano_types::Result<Value> {
        Ok(json!("unused"))
    }

    async fn call_node(
        &self,
        _arguments: Value,
        ctx: &nano_prebuilt::ToolContext<'_>,
    ) -> nano_engine::NodeResult<nano_prebuilt::ToolOutput> {
        let _answer = ctx.node_ctx.interrupt(json!({ "tool": self.name }))?;
        Ok(nano_prebuilt::ToolOutput::ok(json!(self.name)))
    }
}

#[tokio::test]
async fn tool_node_keeps_all_concurrent_interrupts() {
    let saver = Arc::new(MemorySaver::new());
    let registry = ToolRegistry::new()
        .with_tool(InterruptNamed { name: "approve_a" })
        .with_tool(InterruptNamed { name: "approve_b" });
    let compiled = nano_graph::StateGraph::<nano_prebuilt::ChatState>::new()
        .add_node_spec(
            ToolNode::new(registry)
                .with_concurrency(2)
                .into_spec("tools"),
        )
        .add_edge(nano_types::START, "tools")
        .add_edge("tools", nano_types::END)
        .compile(nano_graph::CompileOptions::new().with_checkpointer(saver))
        .expect("compile");
    let paused = compiled
        .invoke(
            json!({
                "messages": [Message::assistant_with_tool_calls(
                    "",
                    vec![
                        ToolCall::new("c1", "approve_a", json!({})),
                        ToolCall::new("c2", "approve_b", json!({})),
                    ],
                )]
            }),
            &RunnableConfig::new().with_thread_id("toolnode-interrupts"),
        )
        .await
        .expect("pause");
    let interrupts = paused[INTERRUPT].as_array().expect("interrupts");
    assert_eq!(interrupts.len(), 2, "both pending interrupts must be kept");
}

#[tokio::test]
async fn tool_node_journal_reads_back_committed_results() {
    let calls = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(MemoryExecutionStore::new());
    let journal = Arc::new(StoreToolJournal::new(
        Arc::clone(&store) as Arc<_>,
        Arc::new(nano_runtime::SystemClock),
    ));
    let registry = ToolRegistry::new().with_tool(CountTool {
        name: "count_read",
        calls: Arc::clone(&calls),
        effect: Effect::Read,
    });
    let compiled = nano_graph::StateGraph::<nano_prebuilt::ChatState>::new()
        .add_node_spec(
            ToolNode::new(registry)
                .with_journal(journal)
                .into_spec("tools"),
        )
        .add_edge(nano_types::START, "tools")
        .add_edge("tools", nano_types::END)
        .compile(nano_graph::CompileOptions::new())
        .expect("compile");
    let input = json!({
        "messages": [Message::assistant_with_tool_calls(
            "",
            vec![ToolCall::new("c1", "count_read", json!({}))],
        )]
    });
    compiled
        .invoke(input.clone(), &RunnableConfig::new().with_thread_id("tn"))
        .await
        .expect("first");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    compiled
        .invoke(input, &RunnableConfig::new().with_thread_id("tn"))
        .await
        .expect("second");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "committed ToolNode calls must be read back"
    );
}
