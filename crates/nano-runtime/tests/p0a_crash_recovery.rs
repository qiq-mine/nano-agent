//! P0a unit, integration, and crash-recovery coverage for issue #47.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use nano_checkpoint::MemorySaver;
use nano_checkpoint_sqlite::SqliteSaver;
use nano_prebuilt::{FnModel, Message, ToolCall, ToolContext};
use nano_runtime::builtin::descriptor_for;
use nano_runtime::{
    Attendance, AuditEvent, AuditEventKind, Backend, CheckpointWrite, Clock, ExecutionBatch,
    ExecutionIdentity, ExecutionStore, Grant, GrantScope, HarnessState, LocalFsBackend,
    ManualClock, MemoryExecutionStore, Middleware, PolicyContext, PolicyEngine, PolicyInput,
    PolicyMiddleware, PolicyOrigin, PolicyRule, PolicyRuleDecision, Principal, ReconcileOutcome,
    ReconcileRequest, Reviewer, ReviewerDecision, ReviewerError, SessionManager,
    SqliteExecutionStore, ToolExecution, ToolExecutionState, ToolGate, create_deep_agent,
};
use nano_types::constants::INTERRUPT;
use nano_types::{Command, ErrorCode, Resume, RunnableConfig};
use serde_json::{Value, json};

static IDS: AtomicU64 = AtomicU64::new(0);

fn unique(label: &str) -> String {
    format!(
        "{label}-{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos(),
        IDS.fetch_add(1, Ordering::Relaxed)
    )
}

fn temp_dir(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(unique(label));
    fs::create_dir_all(&path).expect("temp dir");
    path
}

fn sqlite_path(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!("{}.sqlite", unique(label)))
}

fn bound_response(paused: &Value, action: &str) -> Value {
    let payload = &paused[INTERRUPT][0]["value"];
    json!({
        "approval_id": payload["approval_id"],
        "nonce": payload["nonce"],
        "args_hash": payload["args_hash"],
        "action": action,
    })
}

fn write_model(
    path: &'static str,
    content: &'static str,
) -> FnModel<impl Fn(&[Message]) -> nano_types::Result<Message> + Send + Sync> {
    FnModel::new(move |messages: &[Message]| {
        let saw_tool = messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }));
        Ok(if saw_tool {
            Message::assistant("done")
        } else {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new(
                    "t-write",
                    "write_file",
                    json!({ "path": path, "content": content }),
                )],
            )
        })
    })
}

fn user_input() -> Value {
    json!({
        "messages": [nano_runtime::MessageRecord::new("u1", Message::user("go")).with_source("user")]
    })
}

fn user_input_for(submission_id: &str) -> Value {
    json!({
        "messages": [nano_runtime::MessageRecord::new("u1", Message::user("go")).with_source("user")],
        "submission_id": submission_id,
    })
}

async fn run_policy_node(
    middleware: PolicyMiddleware,
    thread_id: &str,
    call: ToolCall,
) -> (nano_graph::CompiledGraph<HarnessState>, Value) {
    let saver = Arc::new(MemorySaver::new());
    let compiled = nano_graph::StateGraph::<HarnessState>::new()
        .add_async_node("run", move |ctx, _state| {
            let ctx = ctx.clone();
            let middleware = middleware.clone();
            let call = call.clone();
            async move {
                let tool_ctx = ToolContext {
                    tool_call_id: "c1",
                    node: ctx.node(),
                    node_ctx: &ctx,
                    remaining_timeout: None,
                    tool_call_index: 0,
                };
                let mut call = call;
                match middleware.before_tool(&tool_ctx, &mut call).await {
                    Ok(ToolGate::Proceed) => Ok(nano_engine::NodeOutput::update(
                        "extra",
                        json!({ "args": call.arguments, "proceed": true }),
                    )),
                    Ok(ToolGate::ShortCircuit(output)) => Ok(nano_engine::NodeOutput::update(
                        "extra",
                        json!({ "rejected": output.content }),
                    )),
                    Err(error) => Err(error),
                }
            }
        })
        .add_edge(nano_types::START, "run")
        .add_edge("run", nano_types::END)
        .compile(nano_graph::CompileOptions::new().with_checkpointer(saver))
        .expect("compile");
    let paused = compiled
        .invoke(json!({}), &RunnableConfig::new().with_thread_id(thread_id))
        .await
        .expect("pause");
    (compiled, paused)
}

struct AllowReviewer;

#[async_trait]
impl Reviewer for AllowReviewer {
    async fn review(
        &self,
        _input: &PolicyInput,
        proposed: &nano_runtime::PolicyDecision,
    ) -> Result<ReviewerDecision, ReviewerError> {
        assert!(proposed.is_ask());
        Ok(ReviewerDecision::Allow {
            reason: "reviewer allow".into(),
        })
    }
}

#[test]
fn default_effects_and_undeclared_tools_are_deterministic() {
    let engine = PolicyEngine::new();
    assert!(
        engine
            .evaluate(&ToolCall::new(
                "c1",
                "read_file",
                json!({ "path": "/n.txt" })
            ))
            .is_allow()
    );
    assert!(
        engine
            .evaluate(&ToolCall::new(
                "c1",
                "write_file",
                json!({ "path": "/n.txt", "content": "x" })
            ))
            .is_ask()
    );
    assert!(
        engine
            .evaluate(&ToolCall::new("c1", "execute", json!({ "argv": ["echo"] })))
            .is_ask()
    );
    let mut egress = nano_prebuilt::ToolDescriptor::with_effects(
        "fetch",
        "fetch",
        vec![nano_prebuilt::Effect::Egress],
    );
    egress.argument_hosts = vec!["host".into()];
    assert!(
        engine
            .evaluate_call(
                &ToolCall::new("c1", "fetch", json!({ "host": "example.com" })),
                &egress,
                &PolicyContext::default(),
            )
            .decision
            .is_ask()
    );
    assert!(
        engine
            .evaluate(&ToolCall::new(
                "c1",
                "task",
                json!({ "prompt": "go", "subagent_type": "general-purpose" })
            ))
            .is_ask()
    );
    let undeclared = engine.evaluate(&ToolCall::new("c1", "custom_tool", json!({})));
    assert!(undeclared.is_ask());
    let unattended = PolicyEngine::new().with_attendance(Attendance::Unattended);
    assert!(
        unattended
            .evaluate(&ToolCall::new("c1", "custom_tool", json!({})))
            .is_deny()
    );
}

#[tokio::test]
async fn committed_write_is_replayed_from_journal_after_later_interrupt() {
    let root = temp_dir("replay-write");
    let backend = Arc::new(LocalFsBackend::new(&root).expect("backend"));
    let model = FnModel::new(|messages: &[Message]| {
        let tool_results = messages
            .iter()
            .filter(|message| matches!(message, Message::Tool { .. }))
            .count();
        Ok(if tool_results == 0 {
            Message::assistant_with_tool_calls(
                "",
                vec![
                    ToolCall::new(
                        "c-write",
                        "write_file",
                        json!({
                            "path": "/note.txt",
                            "content": "once",
                            "create_only": true
                        }),
                    ),
                    ToolCall::new(
                        "c-write-2",
                        "write_file",
                        json!({ "path": "/later.txt", "content": "later" }),
                    ),
                ],
            )
        } else {
            Message::assistant("done")
        })
    });
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(model))
        .backend(backend)
        .atomic_backend(Arc::clone(&store) as Arc<_>, store.checkpoint_reader())
        .with_defaults()
        .compile()
        .expect("compile");
    let config = RunnableConfig::new().with_thread_id("replay-write");
    let paused = agent
        .graph()
        .invoke(user_input(), &config)
        .await
        .expect("first approval");
    assert!(paused.get(INTERRUPT).is_some());
    let paused_again = agent
        .graph()
        .invoke(
            Command::resume(Resume::single(bound_response(&paused, "approve"))),
            &config,
        )
        .await
        .expect("second approval");
    assert!(paused_again.get(INTERRUPT).is_some());
    assert_eq!(
        fs::read_to_string(root.join("note.txt")).expect("note"),
        "once"
    );
    assert!(!root.join("later.txt").exists());

    let finished = agent
        .graph()
        .invoke(
            Command::resume(Resume::single(bound_response(&paused_again, "approve"))),
            &config,
        )
        .await
        .expect("finish");
    assert!(finished.get(INTERRUPT).is_none());
    assert_eq!(
        fs::read_to_string(root.join("note.txt")).expect("note"),
        "once"
    );
    assert_eq!(
        fs::read_to_string(root.join("later.txt")).expect("later"),
        "later"
    );
    let records = store
        .list_executions("replay-write")
        .await
        .expect("journal");
    assert_eq!(
        records
            .iter()
            .filter(|record| record.state == ToolExecutionState::Committed)
            .count(),
        2
    );
}

#[tokio::test]
async fn expired_approval_does_not_write_on_local_fs() {
    let root = temp_dir("expire-write");
    let backend = Arc::new(LocalFsBackend::new(&root).expect("backend"));
    let clock = Arc::new(ManualClock::new(1_000));
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(write_model("/note.txt", "secret")))
        .backend(backend)
        .atomic_backend(Arc::clone(&store) as Arc<_>, store.checkpoint_reader())
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .with_defaults()
        .compile()
        .expect("compile");
    let config = RunnableConfig::new().with_thread_id("expire-write");
    let paused = agent
        .graph()
        .invoke(user_input(), &config)
        .await
        .expect("pause");
    assert!(paused.get(INTERRUPT).is_some());
    clock.advance(DEFAULT_WAIT_PAST_APPROVAL);
    let expired = agent
        .graph()
        .invoke(
            Command::resume(Resume::single(bound_response(&paused, "approve"))),
            &config,
        )
        .await
        .expect("expired resume");
    let encoded = expired.to_string();
    assert!(
        encoded.contains("APPROVAL_EXPIRED") || !root.join("note.txt").exists(),
        "expired approval must not write: {encoded}"
    );
    assert!(!root.join("note.txt").exists());
}

const DEFAULT_WAIT_PAST_APPROVAL: u64 = nano_runtime::DEFAULT_APPROVAL_TTL_MS + 1;

#[tokio::test]
async fn concurrent_resume_executes_the_approval_once() {
    let store = Arc::new(MemoryExecutionStore::new());
    let middleware = PolicyMiddleware::new(PolicyEngine::new())
        .with_execution_store(Arc::clone(&store) as Arc<_>)
        .with_context(PolicyContext {
            session_id: "concurrent-resume".into(),
            ..PolicyContext::default()
        });
    let (_compiled, paused) = run_policy_node(
        middleware,
        "concurrent-resume",
        ToolCall::new(
            "c1",
            "write_file",
            json!({ "path": "/a.txt", "content": "x" }),
        ),
    )
    .await;
    let response = bound_response(&paused, "approve");
    let approval_id = response["approval_id"].as_str().unwrap().to_owned();
    let nonce = response["nonce"].as_str().unwrap().to_owned();
    let args_hash = response["args_hash"].as_str().unwrap().to_owned();
    let parsed: nano_runtime::ApprovalResponse =
        serde_json::from_value(response).expect("response");
    let first = store.consume_pending(&approval_id, &nonce, &args_hash, 0, parsed.clone());
    let second = store.consume_pending(&approval_id, &nonce, &args_hash, 0, parsed);
    let (left, right) = tokio::join!(first, second);
    let successes = [&left, &right]
        .into_iter()
        .filter(|result| result.is_ok())
        .count();
    let consumed = [&left, &right]
        .into_iter()
        .filter(|result| {
            result
                .as_ref()
                .err()
                .is_some_and(|error| error.error_code() == ErrorCode::ApprovalAlreadyConsumed)
        })
        .count();
    assert_eq!(successes, 1, "exactly one consume must win");
    assert_eq!(consumed, 1, "the loser must see APPROVAL_ALREADY_CONSUMED");
}

#[tokio::test]
async fn edit_to_hard_floor_or_new_path_is_reevaluated() {
    let middleware = PolicyMiddleware::new(PolicyEngine::new()).with_context(PolicyContext {
        session_id: "edit-reeval".into(),
        ..PolicyContext::default()
    });
    let (compiled, paused) = run_policy_node(
        middleware,
        "edit-reeval",
        ToolCall::new(
            "c1",
            "write_file",
            json!({ "path": "/a.txt", "content": "x" }),
        ),
    )
    .await;
    let mut floor = bound_response(&paused, "edit");
    floor["arguments"] = json!({ "path": "/.env", "content": "SECRET=1" });
    let denied = compiled
        .invoke(
            Command::resume(Resume::single(floor)),
            &RunnableConfig::new().with_thread_id("edit-reeval"),
        )
        .await
        .expect("edit floor");
    assert_eq!(
        denied["extra"]["rejected"]["error_code"],
        json!("HARD_FLOOR_DENIED")
    );

    let middleware = PolicyMiddleware::new(PolicyEngine::new()).with_context(PolicyContext {
        session_id: "edit-reask".into(),
        ..PolicyContext::default()
    });
    let (compiled, paused) = run_policy_node(
        middleware,
        "edit-reask",
        ToolCall::new(
            "c1",
            "write_file",
            json!({ "path": "/a.txt", "content": "x" }),
        ),
    )
    .await;
    let mut edit = bound_response(&paused, "edit");
    edit["arguments"] = json!({ "path": "/b.txt", "content": "y" });
    let reasked = compiled
        .invoke(
            Command::resume(Resume::single(edit)),
            &RunnableConfig::new().with_thread_id("edit-reask"),
        )
        .await
        .expect("edit reask");
    assert!(
        reasked.get(INTERRUPT).is_some(),
        "edit that stays ask must issue a new approval: {reasked}"
    );
    assert_ne!(
        reasked[INTERRUPT][0]["value"]["args_hash"],
        paused[INTERRUPT][0]["value"]["args_hash"]
    );
}

#[tokio::test]
async fn grants_survive_sqlite_reopen_and_stay_bound() {
    let path = sqlite_path("grant-restart");
    let args = json!({ "path": "/notes.txt", "content": "one" });
    let canonical = nano_runtime::canonicalize_arguments(&args, &descriptor_for("write_file"))
        .expect("canonical");
    {
        let store = SqliteExecutionStore::open(&path).expect("open");
        store
            .put_grant(Grant {
                grant_id: "g-restart".into(),
                session_id: "grant-session".into(),
                tool_name: "write_file".into(),
                args_hash: Some(canonical.args_hash.clone()),
                scope: GrantScope::default(),
                created_at_ms: 1,
                expires_at_ms: u64::MAX / 2,
                revoked_at_ms: None,
                created_by: Principal::default(),
                source_approval_id: None,
                source_execution_id: None,
            })
            .await
            .expect("put");
    }
    let reopened = Arc::new(SqliteExecutionStore::open(&path).expect("reopen"));
    let loaded = reopened
        .list_grants("grant-session")
        .await
        .expect("list")
        .into_iter()
        .next()
        .expect("grant");
    assert!(nano_runtime::grant_matches(
        &loaded,
        "grant-session",
        "write_file",
        &canonical.args_hash,
        &canonical.arguments,
        &descriptor_for("write_file"),
        2,
    ));
    assert!(!nano_runtime::grant_matches(
        &loaded,
        "other-session",
        "write_file",
        &canonical.args_hash,
        &canonical.arguments,
        &descriptor_for("write_file"),
        2,
    ));
    let other = nano_runtime::canonicalize_arguments(
        &json!({ "path": "/other.txt", "content": "two" }),
        &descriptor_for("write_file"),
    )
    .expect("other");
    assert!(!nano_runtime::grant_matches(
        &loaded,
        "grant-session",
        "write_file",
        &other.args_hash,
        &other.arguments,
        &descriptor_for("write_file"),
        2,
    ));
    assert!(!nano_runtime::grant_matches(
        &loaded,
        "grant-session",
        "write_file",
        &canonical.args_hash,
        &canonical.arguments,
        &descriptor_for("write_file"),
        u64::MAX / 2,
    ));

    let root = temp_dir("grant-agent");
    let backend = Arc::new(LocalFsBackend::new(&root).expect("backend"));
    let reopened_reader = Arc::new(SqliteSaver::open(&path).expect("checkpoint reader"));
    let agent = create_deep_agent(Arc::new(write_model("/notes.txt", "one")))
        .backend(backend)
        .atomic_backend(Arc::clone(&reopened) as Arc<_>, reopened_reader)
        .with_defaults()
        .compile()
        .expect("compile");
    let finished = agent
        .graph()
        .invoke(
            user_input_for("grant-sub-1"),
            &RunnableConfig::new().with_thread_id("grant-session"),
        )
        .await
        .expect("granted write");
    assert!(
        finished.get(INTERRUPT).is_none(),
        "restarted grant must allow the bound write: {finished}"
    );
    assert_eq!(
        fs::read_to_string(root.join("notes.txt")).expect("notes"),
        "one"
    );

    let other_root = temp_dir("grant-other");
    let other_backend = Arc::new(LocalFsBackend::new(&other_root).expect("backend"));
    let other_store = Arc::new(SqliteExecutionStore::open(&path).expect("store"));
    let other_reader = Arc::new(SqliteSaver::open(&path).expect("checkpoint reader"));
    let other_model = FnModel::new(|_messages: &[Message]| {
        Ok(Message::assistant_with_tool_calls(
            "",
            vec![ToolCall::new(
                "t-other",
                "write_file",
                json!({ "path": "/other.txt", "content": "two" }),
            )],
        ))
    });
    let other_agent = create_deep_agent(Arc::new(other_model))
        .backend(other_backend)
        .atomic_backend(Arc::clone(&other_store) as Arc<_>, other_reader)
        .with_defaults()
        .compile()
        .expect("compile");
    let paused = other_agent
        .graph()
        .invoke(
            user_input_for("grant-sub-2"),
            &RunnableConfig::new().with_thread_id("grant-session"),
        )
        .await
        .expect("other args");
    assert!(
        paused.get(INTERRUPT).is_some(),
        "grant must not cover a different argument hash"
    );
    assert!(!other_root.join("other.txt").exists());
    let _ = fs::remove_file(&path);
}

#[tokio::test]
async fn hard_floor_cannot_be_bypassed_by_grant_allowlist_reviewer_or_bypass() {
    let engine = PolicyEngine::new()
        .with_rule(PolicyRule {
            tool: "write_file".into(),
            effect: None,
            path_prefix: None,
            host: None,
            argv_prefix: None,
            command_prefix: None,
            decision: PolicyRuleDecision::Allow,
        })
        .with_bypass(true)
        .with_reviewer(Arc::new(AllowReviewer))
        .enable_reviewer()
        .with_grant_matcher(Arc::new(AlwaysGrant));
    for path in ["/.env", "/journal.sqlite", "/.ssh/id_ed25519"] {
        let denied = engine
            .evaluate_call_async(
                &ToolCall::new("c1", "write_file", json!({ "path": path, "content": "x" })),
                &descriptor_for("write_file"),
                &PolicyContext {
                    session_id: "floor".into(),
                    bypass: true,
                    ..PolicyContext::default()
                },
            )
            .await;
        assert!(denied.decision.is_deny(), "{path}");
        assert_eq!(denied.decision.origin(), PolicyOrigin::HardFloor);
    }

    let root = temp_dir("floor-symlink");
    fs::write(root.join("journal.sqlite"), "ledger").expect("journal");
    std::os::unix::fs::symlink(root.join("journal.sqlite"), root.join("notes.txt"))
        .expect("symlink");
    let backend = LocalFsBackend::new(&root).expect("backend");
    let error = backend
        .write("/notes.txt", "pwned", false)
        .await
        .expect_err("symlink journal");
    assert_eq!(error.error_code(), ErrorCode::HardFloorDenied);
    assert_eq!(
        fs::read_to_string(root.join("journal.sqlite")).expect("journal"),
        "ledger"
    );

    let agent_root = temp_dir("floor-agent");
    fs::write(agent_root.join(".env"), "SECRET=1").expect("env");
    let store = Arc::new(MemoryExecutionStore::new());
    store
        .put_grant(Grant {
            grant_id: "g-floor".into(),
            session_id: "floor-session".into(),
            tool_name: "write_file".into(),
            args_hash: None,
            scope: GrantScope {
                paths: vec!["/".into()],
                ..GrantScope::default()
            },
            created_at_ms: 1,
            expires_at_ms: u64::MAX / 2,
            revoked_at_ms: None,
            created_by: Principal::default(),
            source_approval_id: None,
            source_execution_id: None,
        })
        .await
        .expect("grant");
    let backend = Arc::new(LocalFsBackend::new(&agent_root).expect("backend"));
    let agent = create_deep_agent(Arc::new(write_model("/.env", "pwned")))
        .backend(backend)
        .policy(
            PolicyEngine::new()
                .with_rule(PolicyRule {
                    tool: "write_file".into(),
                    effect: None,
                    path_prefix: None,
                    host: None,
                    argv_prefix: None,
                    command_prefix: None,
                    decision: PolicyRuleDecision::Allow,
                })
                .with_reviewer(Arc::new(AllowReviewer))
                .enable_reviewer(),
        )
        .policy_bypass(true)
        .execution_store(store)
        .with_defaults()
        .compile()
        .expect("compile");
    let finished = agent
        .graph()
        .invoke(
            user_input(),
            &RunnableConfig::new().with_thread_id("floor-session"),
        )
        .await
        .expect("run");
    assert!(finished.get(INTERRUPT).is_none());
    assert_eq!(
        fs::read_to_string(agent_root.join(".env")).expect("env"),
        "SECRET=1"
    );
}

struct AlwaysGrant;

impl nano_runtime::GrantMatcher for AlwaysGrant {
    fn matching_grant(&self, _input: &PolicyInput) -> Option<String> {
        Some("grant-always".into())
    }
}

#[tokio::test]
async fn sqlite_execution_store_shares_checkpoint_schema_and_rolls_back() {
    let path = sqlite_path("same-store");
    {
        let store = Arc::new(SqliteExecutionStore::open(&path).expect("execution store first"));
        let saver = SqliteSaver::open(&path).expect("saver after execution store");
        let agent = create_deep_agent(Arc::new(FnModel::new(|_messages: &[Message]| {
            Ok(Message::assistant("done"))
        })))
        .atomic_backend(Arc::clone(&store) as Arc<_>, Arc::new(saver))
        .compile()
        .expect("compile");
        agent
            .graph()
            .invoke(
                user_input(),
                &RunnableConfig::new().with_thread_id("same-store"),
            )
            .await
            .expect("checkpointed invoke");
    }

    let store = SqliteExecutionStore::open(&path).expect("reopen");
    let record = ToolExecution::proposed(
        &ExecutionIdentity {
            session_id: "s".into(),
            submission_id: "sub".into(),
            attempt_id: "att".into(),
            tool_call_index: 0,
            call_id: "c1".into(),
        },
        "write_file",
        "hash",
        1,
    );
    store
        .insert_execution(record.clone())
        .await
        .expect("insert");
    let mut started = record.clone();
    started.state = ToolExecutionState::Approved;
    let mut ok = ExecutionBatch::new();
    ok.transition_executions
        .push(nano_runtime::execution_batch::ExecutionTransition {
            execution_id: record.execution_id.clone(),
            from: ToolExecutionState::Proposed,
            record: started,
        });
    ok.checkpoint = Some(CheckpointWrite {
        thread_id: "s".into(),
        checkpoint_ns: String::new(),
        checkpoint_id: "ckpt-ok".into(),
        parent_checkpoint_id: None,
        type_tag: "json".into(),
        checkpoint: b"{}".to_vec(),
        metadata_type_tag: "json".into(),
        metadata: b"{}".to_vec(),
        created_at: "2026-12-21T00:00:00Z".into(),
    });
    store.commit_batch(ok).await.expect("successful batch");
    let loaded = store
        .get_execution(&record.execution_id)
        .await
        .expect("get")
        .expect("record");
    assert_eq!(loaded.state, ToolExecutionState::Approved);

    let mut rollback = ExecutionBatch::new();
    let mut committed = loaded.clone();
    committed.state = ToolExecutionState::Started;
    rollback
        .transition_executions
        .push(nano_runtime::execution_batch::ExecutionTransition {
            execution_id: record.execution_id.clone(),
            from: ToolExecutionState::Approved,
            record: committed,
        });
    rollback.checkpoint = Some(CheckpointWrite {
        thread_id: "s".into(),
        checkpoint_ns: String::new(),
        checkpoint_id: "ckpt-fail".into(),
        parent_checkpoint_id: None,
        type_tag: "json".into(),
        checkpoint: b"{}".to_vec(),
        metadata_type_tag: "json".into(),
        metadata: b"{}".to_vec(),
        created_at: "2026-12-21T00:00:01Z".into(),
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
    store.append_audit(event.clone()).await.expect("seed");
    rollback.audit_events.push(event);
    store
        .commit_batch(rollback)
        .await
        .expect_err("duplicate audit must roll back");
    let after = store
        .get_execution(&record.execution_id)
        .await
        .expect("get")
        .expect("record");
    assert_eq!(after.state, ToolExecutionState::Approved);
    let conn = rusqlite::Connection::open(&path).expect("inspect");
    let ok_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM nano_agent_checkpoints WHERE checkpoint_id = 'ckpt-ok'",
            [],
            |row| row.get(0),
        )
        .expect("ok count");
    let fail_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM nano_agent_checkpoints WHERE checkpoint_id = 'ckpt-fail'",
            [],
            |row| row.get(0),
        )
        .expect("fail count");
    assert_eq!(
        ok_count, 1,
        "successful batch must persist the checkpoint row"
    );
    assert_eq!(
        fail_count, 0,
        "failed batch must roll back the checkpoint row"
    );
    let _ = fs::remove_file(&path);
}

struct FailingAuditStore {
    inner: MemoryExecutionStore,
    fail_pre: bool,
    fail_post: bool,
}

#[async_trait]
impl ExecutionStore for FailingAuditStore {
    async fn put_grant(&self, grant: Grant) -> nano_types::Result<()> {
        self.inner.put_grant(grant).await
    }
    async fn list_grants(&self, session_id: &str) -> nano_types::Result<Vec<Grant>> {
        self.inner.list_grants(session_id).await
    }
    async fn get_grant(&self, grant_id: &str) -> nano_types::Result<Option<Grant>> {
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
        if self.fail_pre {
            return Err(nano_types::GraphError::AuditWriteFailed(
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
        if starting && self.fail_pre {
            return Err(nano_types::GraphError::AuditWriteFailed(
                "injected pre-execution audit failure".into(),
            ));
        }
        if finishing && self.fail_post {
            return Err(nano_types::GraphError::Internal(
                "injected post-execution audit failure".into(),
            ));
        }
        self.inner.commit_batch(batch).await
    }
}

#[tokio::test]
async fn audit_pre_failure_blocks_local_fs_write_and_post_failure_is_unknown() {
    let root = temp_dir("audit-pre");
    let backend = Arc::new(LocalFsBackend::new(&root).expect("backend"));
    let store = Arc::new(FailingAuditStore {
        inner: MemoryExecutionStore::new(),
        fail_pre: true,
        fail_post: false,
    });
    let agent = create_deep_agent(Arc::new(write_model("/note.txt", "blocked")))
        .backend(backend)
        .policy_bypass(true)
        .execution_store(store)
        .with_defaults()
        .compile()
        .expect("compile");
    let error = agent
        .graph()
        .invoke(
            user_input(),
            &RunnableConfig::new().with_thread_id("audit-pre"),
        )
        .await
        .expect_err("pre-execution audit failure");
    assert!(
        error.error_code() == ErrorCode::AuditWriteFailed
            || error.to_string().contains("AUDIT_WRITE_FAILED")
            || error.to_string().contains("audit write failed"),
        "{error}"
    );
    assert!(!root.join("note.txt").exists());

    let post_root = temp_dir("audit-post");
    let post_backend = Arc::new(LocalFsBackend::new(&post_root).expect("backend"));
    let post_store = Arc::new(FailingAuditStore {
        inner: MemoryExecutionStore::new(),
        fail_pre: false,
        fail_post: true,
    });
    let post_agent = create_deep_agent(Arc::new(write_model("/note.txt", "wrote")))
        .backend(post_backend)
        .policy_bypass(true)
        .execution_store(Arc::clone(&post_store) as Arc<_>)
        .with_defaults()
        .compile()
        .expect("compile");
    let output = post_agent
        .graph()
        .invoke(
            user_input(),
            &RunnableConfig::new().with_thread_id("audit-post"),
        )
        .await
        .expect("unknown is returned");
    assert_eq!(
        fs::read_to_string(post_root.join("note.txt")).expect("side effect"),
        "wrote"
    );
    let encoded = output.to_string();
    assert!(
        encoded.contains("UNKNOWN_OUTCOME") || encoded.contains("unknown outcome"),
        "{encoded}"
    );
    let records = post_store
        .list_executions("audit-post")
        .await
        .expect("journal");
    assert_eq!(records[0].state, ToolExecutionState::Unknown);
}

#[tokio::test]
async fn started_write_is_not_replayed_and_unknown_can_be_reconciled() {
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(write_model("/note.txt", "x")))
        .execution_store(Arc::clone(&store) as Arc<_>)
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent, None).create("unknown-write");
    let identity_id = nano_runtime::execution_id(
        "unknown-write",
        "unknown-write",
        "pending-attempt",
        0,
        "t-write",
    );
    let mut record = ToolExecution::proposed(
        &ExecutionIdentity {
            session_id: "unknown-write".into(),
            submission_id: "unknown-write".into(),
            attempt_id: "pending-attempt".into(),
            tool_call_index: 0,
            call_id: "t-write".into(),
        },
        "write_file",
        "hash",
        1,
    );
    record.execution_id = identity_id.clone();
    record.state = ToolExecutionState::Started;
    store.insert_execution(record).await.expect("seed");
    let unknown = session.unknown_executions().await.expect("unknown");
    assert_eq!(unknown.len(), 1);
    assert_eq!(unknown[0].state, ToolExecutionState::Unknown);
    let reconciled = session
        .reconcile(ReconcileRequest {
            execution_id: identity_id,
            outcome: ReconcileOutcome::Committed,
            result_summary: Some(json!({ "ok": true })),
            reason: "operator checked the file".into(),
            actor: Principal::default(),
        })
        .await
        .expect("reconcile");
    assert_eq!(reconciled.state, ToolExecutionState::Reconciled);
}

fn example_bin() -> PathBuf {
    let status = ProcessCommand::new(env!("CARGO"))
        .args([
            "build",
            "-p",
            "nano-runtime",
            "--example",
            "p0a_crash",
            "--quiet",
        ])
        .status()
        .expect("build p0a_crash");
    assert!(status.success(), "p0a_crash failed to build");
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/examples/p0a_crash")
}

fn spawn_crash(bin: &Path, args: &[&str]) -> std::process::Child {
    ProcessCommand::new(bin)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn p0a_crash")
}

fn kill9(child: &std::process::Child) {
    let status = ProcessCommand::new("kill")
        .args(["-9", &child.id().to_string()])
        .status()
        .expect("kill -9");
    assert!(status.success(), "kill -9 failed");
}

fn wait_for_line(path: &Path, wanted: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .any(|line| line == wanted)
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn finish(child: &mut std::process::Child) -> (String, String) {
    let stdout = child.stdout.take().expect("stdout");
    let mut line = String::new();
    BufReader::new(stdout)
        .read_line(&mut line)
        .expect("read status");
    let status = child.wait().expect("wait");
    let stderr = child
        .stderr
        .take()
        .map(|mut pipe| {
            let mut buf = String::new();
            let _ = std::io::Read::read_to_string(&mut pipe, &mut buf);
            buf
        })
        .unwrap_or_default();
    assert!(
        status.success(),
        "child failed: {status}; stdout={line}; stderr={stderr}"
    );
    let mut parts = line.splitn(2, ' ');
    (
        parts.next().unwrap_or("").trim().to_owned(),
        parts.next().unwrap_or("").trim().to_owned(),
    )
}

fn count_writes(path: &Path) -> usize {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| *line == "write")
        .count()
}

#[test]
fn host_exec_crash_does_not_replay_write_and_unknown_can_reconcile() {
    let bin = example_bin();
    let dir = temp_dir("host-exec-crash");
    let db = dir.join("runtime.sqlite");
    let workspace = dir.join("workspace");
    let effects = dir.join("effects.log");
    fs::create_dir_all(&workspace).expect("workspace");
    let thread = unique("crash-thread");
    let db_s = db.to_str().unwrap();
    let workspace_s = workspace.to_str().unwrap();
    let effects_s = effects.to_str().unwrap();

    let mut child = spawn_crash(
        &bin,
        &[
            "--db",
            db_s,
            "--workspace",
            workspace_s,
            "--effects",
            effects_s,
            "--thread",
            &thread,
            "--action",
            "start",
        ],
    );
    assert!(
        wait_for_line(&effects, "write"),
        "HostExec write did not land before crash"
    );
    kill9(&child);
    let _ = child.wait();
    assert_eq!(count_writes(&effects), 1);

    let mut child = spawn_crash(
        &bin,
        &[
            "--db",
            db_s,
            "--workspace",
            workspace_s,
            "--effects",
            effects_s,
            "--thread",
            &thread,
            "--action",
            "continue",
        ],
    );
    let (kind, payload) = finish(&mut child);
    assert_eq!(kind, "DONE", "{payload}");
    assert_eq!(
        count_writes(&effects),
        1,
        "crash recovery must not replay the HostExec write"
    );

    let mut child = spawn_crash(
        &bin,
        &[
            "--db",
            db_s,
            "--workspace",
            workspace_s,
            "--effects",
            effects_s,
            "--thread",
            &thread,
            "--action",
            "inspect",
        ],
    );
    let (kind, payload) = finish(&mut child);
    assert_eq!(kind, "INSPECT", "{payload}");
    let inspect: Value = serde_json::from_str(&payload).expect("inspect json");
    let unknown = inspect["unknown"].as_array().expect("unknown");
    assert!(
        !unknown.is_empty(),
        "started HostExec write must become unknown: {inspect}"
    );

    let mut child = spawn_crash(
        &bin,
        &[
            "--db",
            db_s,
            "--workspace",
            workspace_s,
            "--effects",
            effects_s,
            "--thread",
            &thread,
            "--action",
            "reconcile",
        ],
    );
    let (kind, payload) = finish(&mut child);
    assert_eq!(kind, "RECONCILED", "{payload}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn killed_process_does_not_replay_committed_tool_result_after_missing_checkpoint() {
    let bin = example_bin();
    let dir = temp_dir("committed-kill");
    let db = dir.join("runtime.sqlite");
    let workspace = dir.join("workspace");
    let effects = dir.join("effects.log");
    let crash_marker = dir.join("crash.marker");
    fs::create_dir_all(&workspace).expect("workspace");
    let thread = unique("committed-kill-thread");
    let db_s = db.to_str().unwrap();
    let workspace_s = workspace.to_str().unwrap();
    let effects_s = effects.to_str().unwrap();
    let marker_s = crash_marker.to_str().unwrap();

    // The child exits the HostExec tool (so the journal records `committed`),
    // then parks before writing the next graph checkpoint. The parent kills
    // it with SIGKILL in that window.
    let mut child = spawn_crash(
        &bin,
        &[
            "--db",
            db_s,
            "--workspace",
            workspace_s,
            "--effects",
            effects_s,
            "--thread",
            &thread,
            "--action",
            "start",
            "--delay-secs",
            "0",
            "--crash-marker",
            marker_s,
        ],
    );
    assert!(
        wait_for_line(&crash_marker, "ready"),
        "child did not reach the committed-before-checkpoint crash point"
    );
    kill9(&child);
    let _ = child.wait();
    assert_eq!(count_writes(&effects), 1);

    let mut child = spawn_crash(
        &bin,
        &[
            "--db",
            db_s,
            "--workspace",
            workspace_s,
            "--effects",
            effects_s,
            "--thread",
            &thread,
            "--action",
            "continue",
        ],
    );
    let (kind, payload) = finish(&mut child);
    assert_eq!(kind, "DONE", "{payload}");
    assert_eq!(
        count_writes(&effects),
        1,
        "committed tool result must be read back from the journal, not replayed"
    );

    let mut child = spawn_crash(
        &bin,
        &[
            "--db",
            db_s,
            "--workspace",
            workspace_s,
            "--effects",
            effects_s,
            "--thread",
            &thread,
            "--action",
            "inspect",
        ],
    );
    let (kind, payload) = finish(&mut child);
    assert_eq!(kind, "INSPECT", "{payload}");
    let inspect: Value = serde_json::from_str(&payload).expect("inspect json");
    let executions = inspect["executions"].as_array().expect("executions");
    assert_eq!(executions.len(), 1, "{inspect}");
    assert_eq!(executions[0]["state"], "committed", "{inspect}");
    assert!(
        inspect["unknown"].as_array().expect("unknown").is_empty(),
        "{inspect}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn host_exec_is_not_named_sandbox_in_runtime_api() {
    let backend = LocalFsBackend::new(temp_dir("host-exec-name")).expect("backend");
    assert_eq!(
        nano_runtime::HostExecBackend::execution_location(&backend),
        nano_runtime::ExecutionLocation::HostExec
    );
}
