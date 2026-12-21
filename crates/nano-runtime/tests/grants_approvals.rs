use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_checkpoint::MemorySaver;
use nano_prebuilt::{FnModel, Message, ToolCall, ToolContext};
use nano_runtime::builtin::descriptor_for;
use nano_runtime::{
    Attendance, Clock, ExecutionStore, Grant, GrantMatcher, GrantScope, HarnessState, ManualClock,
    MemoryExecutionStore, Middleware, PolicyContext, PolicyEngine, PolicyInput, PolicyMiddleware,
    PolicyOrigin, PolicyRule, PolicyRuleDecision, Principal, SqliteExecutionStore, ToolGate,
    create_deep_agent,
};
use nano_types::{Command, ErrorCode, Resume, RunnableConfig};
use serde_json::json;

fn ask_write_engine() -> PolicyEngine {
    PolicyEngine::new().with_rule(PolicyRule {
        tool: "write_file".into(),
        effect: None,
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Ask {
            reason: "confirm write".into(),
        },
    })
}

fn bound_response(paused: &serde_json::Value, action: &str) -> serde_json::Value {
    let payload = &paused["__interrupt__"][0]["value"];
    json!({
        "approval_id": payload["approval_id"],
        "nonce": payload["nonce"],
        "args_hash": payload["args_hash"],
        "action": action,
    })
}

async fn run_policy_node(
    middleware: PolicyMiddleware,
    thread_id: &str,
    call: ToolCall,
) -> (nano_graph::CompiledGraph<HarnessState>, serde_json::Value) {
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

struct AlwaysGrant;

impl GrantMatcher for AlwaysGrant {
    fn matching_grant(&self, _input: &PolicyInput) -> Option<String> {
        Some("grant-always".into())
    }
}

#[test]
fn grant_cannot_bypass_hard_floor_or_deny() {
    let engine = PolicyEngine::new()
        .with_grant_matcher(Arc::new(AlwaysGrant))
        .with_rule(PolicyRule {
            tool: "write_file".into(),
            effect: None,
            path_prefix: Some("/denied".into()),
            host: None,
            argv_prefix: None,
            command_prefix: None,
            decision: PolicyRuleDecision::Deny {
                reason: "no writes here".into(),
            },
        });
    let floor = engine.evaluate_call(
        &ToolCall::new(
            "c1",
            "write_file",
            json!({ "path": "/.env", "content": "x" }),
        ),
        &descriptor_for("write_file"),
        &PolicyContext {
            session_id: "s1".into(),
            ..PolicyContext::default()
        },
    );
    assert!(floor.decision.is_deny());
    assert_eq!(floor.decision.origin(), PolicyOrigin::HardFloor);

    let denied = engine.evaluate_call(
        &ToolCall::new(
            "c1",
            "write_file",
            json!({ "path": "/denied/a.txt", "content": "x" }),
        ),
        &descriptor_for("write_file"),
        &PolicyContext {
            session_id: "s1".into(),
            ..PolicyContext::default()
        },
    );
    assert!(denied.decision.is_deny());
    assert_eq!(denied.decision.origin(), PolicyOrigin::Rule);
}

#[tokio::test]
async fn sqlite_grants_survive_reopen_and_stay_bound() {
    let path = std::env::temp_dir().join(format!(
        "nano-grants-{}.sqlite",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    let grant = Grant {
        grant_id: "g-persist".into(),
        session_id: "session-a".into(),
        tool_name: "write_file".into(),
        args_hash: Some("abc123".into()),
        scope: GrantScope::default(),
        created_at_ms: 1,
        expires_at_ms: 10_000,
        revoked_at_ms: None,
        created_by: Principal::default(),
        source_approval_id: None,
        source_execution_id: None,
    };
    {
        let store = SqliteExecutionStore::open(&path).expect("open");
        store.put_grant(grant.clone()).await.expect("put");
    }
    let reopened = SqliteExecutionStore::open(&path).expect("reopen");
    let loaded = reopened
        .list_grants("session-a")
        .await
        .expect("list")
        .into_iter()
        .next()
        .expect("grant");
    assert_eq!(loaded.grant_id, "g-persist");
    assert!(nano_runtime::grant_matches(
        &loaded,
        "session-a",
        "write_file",
        "abc123",
        &json!({ "path": "/a.txt", "content": "x" }),
        &descriptor_for("write_file"),
        2,
    ));
    assert!(!nano_runtime::grant_matches(
        &loaded,
        "session-b",
        "write_file",
        "abc123",
        &json!({ "path": "/a.txt", "content": "x" }),
        &descriptor_for("write_file"),
        2,
    ));
    assert!(!nano_runtime::grant_matches(
        &loaded,
        "session-a",
        "write_file",
        "other",
        &json!({ "path": "/b.txt", "content": "y" }),
        &descriptor_for("write_file"),
        2,
    ));
    reopened.revoke_grant("g-persist", 3).await.expect("revoke");
    let revoked = reopened
        .get_grant("g-persist")
        .await
        .expect("get")
        .expect("grant");
    assert!(!nano_runtime::grant_matches(
        &revoked,
        "session-a",
        "write_file",
        "abc123",
        &json!({ "path": "/a.txt" }),
        &descriptor_for("write_file"),
        4,
    ));
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn approval_resume_requires_binding_and_is_consumed_once() {
    let store = Arc::new(MemoryExecutionStore::new());
    let middleware = PolicyMiddleware::new(ask_write_engine())
        .with_execution_store(Arc::clone(&store) as Arc<_>)
        .with_context(PolicyContext {
            session_id: "ask-bind".into(),
            ..PolicyContext::default()
        });
    let (compiled, paused) = run_policy_node(
        middleware,
        "ask-bind",
        ToolCall::new(
            "c1",
            "write_file",
            json!({ "path": "/a.txt", "content": "x" }),
        ),
    )
    .await;
    assert!(paused.get("__interrupt__").is_some());
    assert_eq!(
        paused["__interrupt__"][0]["value"]["kind"],
        json!("tool_approval")
    );

    let bare = compiled
        .invoke(
            Command::resume(Resume::single(json!({ "action": "approve" }))),
            &RunnableConfig::new().with_thread_id("ask-bind"),
        )
        .await
        .expect("bare resume");
    assert_eq!(
        bare["extra"]["rejected"]["error_code"],
        json!("APPROVAL_MISMATCH")
    );

    let store = Arc::new(MemoryExecutionStore::new());
    let middleware = PolicyMiddleware::new(ask_write_engine())
        .with_execution_store(Arc::clone(&store) as Arc<_>)
        .with_context(PolicyContext {
            session_id: "ask-once".into(),
            ..PolicyContext::default()
        });
    let (compiled, paused) = run_policy_node(
        middleware,
        "ask-once",
        ToolCall::new(
            "c1",
            "write_file",
            json!({ "path": "/a.txt", "content": "x" }),
        ),
    )
    .await;
    let response = bound_response(&paused, "approve");
    let first = compiled
        .invoke(
            Command::resume(Resume::single(response.clone())),
            &RunnableConfig::new().with_thread_id("ask-once"),
        )
        .await
        .expect("first consume");
    assert_eq!(first["extra"]["proceed"], json!(true));

    let approval_id = response["approval_id"].as_str().unwrap().to_owned();
    let nonce = response["nonce"].as_str().unwrap().to_owned();
    let args_hash = response["args_hash"].as_str().unwrap().to_owned();
    let pending = store
        .get_pending(&approval_id)
        .await
        .expect("pending")
        .expect("record");
    let second = store
        .consume_pending(
            &approval_id,
            &nonce,
            &args_hash,
            0,
            serde_json::from_value(response).expect("response"),
        )
        .await
        .expect_err("second consume");
    assert_eq!(second.error_code(), ErrorCode::ApprovalAlreadyConsumed);
    assert_eq!(pending.status, nano_runtime::PendingStatus::Consumed);
}

#[tokio::test]
async fn expired_approval_cannot_be_consumed() {
    let clock = Arc::new(ManualClock::new(1_000));
    let store = Arc::new(MemoryExecutionStore::new());
    let middleware = PolicyMiddleware::new(ask_write_engine().with_approval_ttl_ms(10))
        .with_execution_store(Arc::clone(&store) as Arc<_>)
        .with_clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .with_context(PolicyContext {
            session_id: "ask-expire".into(),
            ..PolicyContext::default()
        });
    let (compiled, paused) = run_policy_node(
        middleware,
        "ask-expire",
        ToolCall::new(
            "c1",
            "write_file",
            json!({ "path": "/a.txt", "content": "x" }),
        ),
    )
    .await;
    clock.advance(11);
    let expired = compiled
        .invoke(
            Command::resume(Resume::single(bound_response(&paused, "approve"))),
            &RunnableConfig::new().with_thread_id("ask-expire"),
        )
        .await
        .expect("expired resume");
    assert_eq!(
        expired["extra"]["rejected"]["error_code"],
        json!("APPROVAL_EXPIRED")
    );
}

#[tokio::test]
async fn edit_reruns_policy_and_hard_floor() {
    let middleware = PolicyMiddleware::new(ask_write_engine()).with_context(PolicyContext {
        session_id: "ask-edit".into(),
        ..PolicyContext::default()
    });
    let (compiled, paused) = run_policy_node(
        middleware,
        "ask-edit",
        ToolCall::new(
            "c1",
            "write_file",
            json!({ "path": "/a.txt", "content": "x" }),
        ),
    )
    .await;
    let mut edit = bound_response(&paused, "edit");
    edit["arguments"] = json!({ "path": "/.env", "content": "SECRET=1" });
    let edited = compiled
        .invoke(
            Command::resume(Resume::single(edit)),
            &RunnableConfig::new().with_thread_id("ask-edit"),
        )
        .await
        .expect("edit resume");
    assert_eq!(
        edited["extra"]["rejected"]["error_code"],
        json!("HARD_FLOOR_DENIED")
    );
}

#[tokio::test]
async fn allow_session_grant_does_not_cross_arguments_or_sessions() {
    let store = Arc::new(MemoryExecutionStore::new());
    let middleware = PolicyMiddleware::new(PolicyEngine::new())
        .with_execution_store(Arc::clone(&store) as Arc<_>)
        .with_context(PolicyContext {
            session_id: "grant-session".into(),
            ..PolicyContext::default()
        });
    let (compiled, paused) = run_policy_node(
        middleware.clone(),
        "grant-session",
        ToolCall::new(
            "c1",
            "write_file",
            json!({ "path": "/notes.txt", "content": "one" }),
        ),
    )
    .await;
    let allowed = compiled
        .invoke(
            Command::resume(Resume::single(bound_response(&paused, "allow_session"))),
            &RunnableConfig::new().with_thread_id("grant-session"),
        )
        .await
        .expect("allow session");
    assert_eq!(allowed["extra"]["proceed"], json!(true));
    let grants = store.list_grants("grant-session").await.expect("grants");
    assert_eq!(grants.len(), 1);
    assert!(grants[0].args_hash.is_some());
    assert!(grants[0].scope.is_empty());

    let engine = PolicyEngine::new().with_grant_matcher(Arc::new(StoreMatcher {
        grants: grants.clone(),
        now_ms: grants[0].created_at_ms + 1,
    }));
    let allowed_again = engine.evaluate_call(
        &ToolCall::new(
            "c2",
            "write_file",
            json!({ "content": "one", "path": "/notes.txt" }),
        ),
        &descriptor_for("write_file"),
        &PolicyContext {
            session_id: "grant-session".into(),
            ..PolicyContext::default()
        },
    );
    assert!(allowed_again.decision.is_allow());
    assert_eq!(allowed_again.decision.origin(), PolicyOrigin::Grant);

    let other_args = engine.evaluate_call(
        &ToolCall::new(
            "c3",
            "write_file",
            json!({ "path": "/other.txt", "content": "two" }),
        ),
        &descriptor_for("write_file"),
        &PolicyContext {
            session_id: "grant-session".into(),
            ..PolicyContext::default()
        },
    );
    assert!(other_args.decision.is_ask());

    let other_session = engine.evaluate_call(
        &ToolCall::new(
            "c4",
            "write_file",
            json!({ "path": "/notes.txt", "content": "one" }),
        ),
        &descriptor_for("write_file"),
        &PolicyContext {
            session_id: "other-session".into(),
            ..PolicyContext::default()
        },
    );
    assert!(other_session.decision.is_ask());
}

struct StoreMatcher {
    grants: Vec<Grant>,
    now_ms: u64,
}

impl GrantMatcher for StoreMatcher {
    fn matching_grant(&self, input: &PolicyInput) -> Option<String> {
        self.grants.iter().find_map(|grant| {
            nano_runtime::grant_matches(
                grant,
                &input.session_id,
                &input.tool_name,
                &input.args_hash,
                &input.canonical_arguments,
                &input.descriptor,
                self.now_ms,
            )
            .then(|| grant.grant_id.clone())
        })
    }
}

#[tokio::test]
async fn unattended_ask_does_not_create_approval() {
    let store = Arc::new(MemoryExecutionStore::new());
    let middleware =
        PolicyMiddleware::new(PolicyEngine::new().with_attendance(Attendance::Unattended))
            .with_execution_store(Arc::clone(&store) as Arc<_>)
            .with_context(PolicyContext {
                session_id: "unattended".into(),
                attendance: Attendance::Unattended,
                ..PolicyContext::default()
            });
    let compiled = nano_graph::StateGraph::<HarnessState>::new()
        .add_async_node("run", move |ctx, _state| {
            let ctx = ctx.clone();
            let middleware = middleware.clone();
            async move {
                let tool_ctx = ToolContext {
                    tool_call_id: "c1",
                    node: ctx.node(),
                    node_ctx: &ctx,
                    remaining_timeout: None,
                    tool_call_index: 0,
                };
                let mut call = ToolCall::new(
                    "c1",
                    "write_file",
                    json!({ "path": "/a.txt", "content": "x" }),
                );
                match middleware.before_tool(&tool_ctx, &mut call).await.unwrap() {
                    ToolGate::ShortCircuit(output) => {
                        Ok(nano_engine::NodeOutput::update("extra", output.content))
                    }
                    ToolGate::Proceed => panic!("unattended write must deny"),
                }
            }
        })
        .add_edge(nano_types::START, "run")
        .add_edge("run", nano_types::END)
        .compile(Default::default())
        .expect("compile");
    let finished = compiled
        .invoke(
            json!({}),
            &RunnableConfig::new().with_thread_id("unattended"),
        )
        .await
        .expect("run");
    assert!(finished.get("__interrupt__").is_none());
    assert_eq!(
        finished["extra"]["error_code"],
        json!("UNATTENDED_ASK_DENIED")
    );
}

#[tokio::test]
async fn granted_write_still_stops_at_hard_floor_in_runtime() {
    let root = std::env::temp_dir().join(format!(
        "nano-grant-floor-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("temp");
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
    let step = Arc::new(AtomicUsize::new(0));
    let model = FnModel::new({
        let step = Arc::clone(&step);
        move |_messages: &[Message]| {
            let current = step.fetch_add(1, Ordering::SeqCst);
            Ok(if current == 0 {
                Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new(
                        "t1",
                        "write_file",
                        json!({ "path": "/.env", "content": "pwned" }),
                    )],
                )
            } else {
                Message::assistant("done")
            })
        }
    });
    let backend = Arc::new(nano_runtime::LocalFsBackend::new(&root).expect("backend"));
    let agent = create_deep_agent(Arc::new(model))
        .backend(backend)
        .execution_store(store)
        .with_defaults()
        .compile()
        .expect("compile");
    let finished = agent
        .graph()
        .invoke(
            json!({
                "messages": [nano_runtime::MessageRecord::new("u1", Message::user("go")).with_source("user")]
            }),
            &RunnableConfig::new().with_thread_id("floor-session"),
        )
        .await
        .expect("run");
    assert!(finished.get("__interrupt__").is_none());
    assert!(!root.join(".env").exists());
}
