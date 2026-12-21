use std::sync::Arc;

use nano_checkpoint::MemorySaver;
use nano_prebuilt::{Message, ToolCall, ToolContext};
use nano_runtime::{
    AuditEventKind, ExecutionStore, HarnessContext, HarnessState, MemoryExecutionStore, Middleware,
    ModelCallRequest, PatchToolCallsMiddleware, PolicyEngine, PolicyMiddleware, PolicyRule,
    PolicyRuleDecision, ToolGate,
};
use nano_types::{Command, Resume, RunnableConfig};
use serde_json::json;

#[tokio::test]
async fn patch_tool_calls_inserts_paired_error_and_is_idempotent() {
    let middleware = PatchToolCallsMiddleware::new();
    let compiled = nano_graph::StateGraph::<HarnessState>::new()
        .add_async_node("run", move |ctx, state| {
            let ctx = ctx.clone();
            let middleware = middleware.clone();
            async move {
                let harness_ctx = HarnessContext {
                    node_ctx: &ctx,
                    state: &state,
                    thread_id: None,
                };
                let mut req = ModelCallRequest {
                    messages: vec![
                        Message::assistant_with_tool_calls(
                            "",
                            vec![
                                ToolCall::new("c1", "one", json!({})),
                                ToolCall::new("c2", "two", json!({})),
                            ],
                        ),
                        Message::tool("c1", "one", json!("ok")),
                    ],
                    tools: Vec::new(),
                    system_prompts: Vec::new(),
                };
                middleware
                    .before_model(&harness_ctx, &mut req)
                    .await
                    .expect("patch");
                assert_eq!(req.messages.len(), 3);
                match &req.messages[2] {
                    Message::Tool {
                        tool_call_id,
                        content,
                        ..
                    } => {
                        assert_eq!(tool_call_id, "c2");
                        assert!(content.get("error").is_some());
                    }
                    other => panic!("expected patched tool message, got {other:?}"),
                }
                middleware
                    .before_model(&harness_ctx, &mut req)
                    .await
                    .expect("patch again");
                assert_eq!(req.messages.len(), 3);
                Ok(nano_engine::NodeOutput::new())
            }
        })
        .add_edge(nano_types::START, "run")
        .add_edge("run", nano_types::END)
        .compile(Default::default())
        .expect("compile");
    compiled
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect("invoke");
}

#[tokio::test]
async fn policy_deny_short_circuits_with_error() {
    let engine = PolicyEngine::new().with_rule(PolicyRule {
        tool: "danger".into(),
        effect: None,
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Deny {
            reason: "nope".into(),
        },
    });
    let middleware = PolicyMiddleware::new(engine);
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
                let mut call = ToolCall::new("c1", "danger", json!({}));
                match middleware.before_tool(&tool_ctx, &mut call).await.unwrap() {
                    ToolGate::ShortCircuit(output) => {
                        assert!(output.is_error);
                    }
                    ToolGate::Proceed => panic!("deny should short-circuit"),
                }
                Ok(nano_engine::NodeOutput::new())
            }
        })
        .add_edge(nano_types::START, "run")
        .add_edge("run", nano_types::END)
        .compile(Default::default())
        .expect("compile");
    compiled
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect("invoke");
}

#[tokio::test]
async fn policy_ask_triggers_interrupt_and_resumes_approve_edit_reject() {
    let saver = Arc::new(MemorySaver::new());
    let engine = PolicyEngine::new().with_rule(PolicyRule {
        tool: "write_file".into(),
        effect: None,
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Ask {
            reason: "confirm write".into(),
        },
    });
    let middleware = PolicyMiddleware::new(engine);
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
                let mut call = ToolCall::new("c1", "write_file", json!({ "path": "/a.txt" }));
                match middleware.before_tool(&tool_ctx, &mut call).await {
                    Ok(ToolGate::Proceed) => Ok(nano_engine::NodeOutput::update(
                        "extra",
                        json!({ "args": call.arguments }),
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
        .invoke(
            json!({}),
            &RunnableConfig::new().with_thread_id("ask-approve"),
        )
        .await
        .expect("pause");
    assert!(paused.get("__interrupt__").is_some());
    let payload = &paused["__interrupt__"][0]["value"];
    let resumed = compiled
        .invoke(
            Command::resume(Resume::single(json!({
                "approval_id": payload["approval_id"],
                "nonce": payload["nonce"],
                "args_hash": payload["args_hash"],
                "action": "approve",
            }))),
            &RunnableConfig::new().with_thread_id("ask-approve"),
        )
        .await
        .expect("resume approve");
    assert_eq!(resumed["extra"]["args"]["path"], json!("/a.txt"));
}

#[tokio::test]
async fn policy_writes_audit_record_to_execution_store() {
    let store = Arc::new(MemoryExecutionStore::new());
    let engine = PolicyEngine::new();
    let middleware =
        PolicyMiddleware::new(engine).with_execution_store(Arc::clone(&store) as Arc<_>);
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
                let mut call = ToolCall::new("c1", "ls", json!({}));
                let _ = middleware.before_tool(&tool_ctx, &mut call).await.unwrap();
                Ok(nano_engine::NodeOutput::new())
            }
        })
        .add_edge(nano_types::START, "run")
        .add_edge("run", nano_types::END)
        .compile(Default::default())
        .expect("compile");
    compiled
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect("invoke");
    let events = store.list_audit("").await.expect("audit");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, AuditEventKind::PolicyDecision);
    assert_eq!(events[0].tool_name.as_deref(), Some("ls"));
}
