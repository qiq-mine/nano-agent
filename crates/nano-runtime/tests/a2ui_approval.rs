//! Policy interrupts expose A2UI approval fields; A2UI cannot authorize alone.

use std::sync::Arc;

use nano_checkpoint::MemorySaver;
use nano_prebuilt::{ToolCall, ToolContext};
use nano_runtime::{
    ApprovalResponse, HarnessState, MemoryExecutionStore, Middleware, PolicyEngine,
    PolicyMiddleware, PolicyRule, PolicyRuleDecision, ToolGate,
};
use nano_types::{Command, Resume, RunnableConfig};
use serde_json::json;

fn ask_write() -> PolicyMiddleware {
    PolicyMiddleware::new(PolicyEngine::new().with_rule(PolicyRule {
        tool: "write_file".into(),
        effect: None,
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Ask {
            reason: "confirm write".into(),
        },
    }))
    .with_execution_store(Arc::new(MemoryExecutionStore::new()))
}

#[tokio::test]
async fn approval_interrupt_carries_arguments_diff_risk_and_grant_scope() {
    let middleware = ask_write();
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
                    json!({ "path": "/tmp/a.txt", "content": "hello" }),
                );
                match middleware.before_tool(&tool_ctx, &mut call).await {
                    Ok(ToolGate::Proceed) => Ok(nano_engine::NodeOutput::update(
                        "extra",
                        json!({ "proceed": true }),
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
        .compile(nano_graph::CompileOptions::new().with_checkpointer(Arc::new(MemorySaver::new())))
        .expect("compile");

    let paused = compiled
        .invoke(
            json!({}),
            &RunnableConfig::new().with_thread_id("a2ui-approval"),
        )
        .await
        .expect("pause");
    let interrupt = &paused["__interrupt__"][0];
    let payload = &interrupt["value"];
    assert_eq!(payload["kind"], json!("tool_approval"));
    assert!(
        payload["approval_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert!(
        payload["args_hash"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert!(payload["nonce"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(payload["expires_at_ms"].as_u64().is_some());
    assert_eq!(payload["arguments"]["path"], json!("/tmp/a.txt"));
    assert_eq!(payload["arguments"]["content"], json!("hello"));
    assert!(
        payload["risk"]
            .as_str()
            .is_some_and(|risk| !risk.is_empty())
    );
    assert!(
        payload["diff"]
            .as_array()
            .is_some_and(|lines| !lines.is_empty())
    );
    assert!(payload.get("grant_scope").is_some());
    assert_eq!(
        payload["surfaceId"],
        json!(format!(
            "approval:{}",
            payload["approval_id"].as_str().unwrap()
        ))
    );
    assert!(interrupt.get("response_schema").is_some());

    let unbound = compiled
        .invoke(
            Command::resume(Resume::single(json!({ "action": "approve" }))),
            &RunnableConfig::new().with_thread_id("a2ui-approval"),
        )
        .await
        .expect("unbound resume");
    assert_eq!(
        unbound["extra"]["rejected"]["error_code"],
        json!("APPROVAL_MISMATCH")
    );
}

#[tokio::test]
async fn bound_a2ui_context_can_resume_after_runtime_authorization() {
    let middleware = ask_write();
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
                    json!({ "path": "/tmp/a.txt", "content": "hello" }),
                );
                match middleware.before_tool(&tool_ctx, &mut call).await {
                    Ok(ToolGate::Proceed) => Ok(nano_engine::NodeOutput::update(
                        "extra",
                        json!({ "proceed": true }),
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
        .compile(nano_graph::CompileOptions::new().with_checkpointer(Arc::new(MemorySaver::new())))
        .expect("compile");

    let paused = compiled
        .invoke(
            json!({}),
            &RunnableConfig::new().with_thread_id("a2ui-bound"),
        )
        .await
        .expect("pause");
    let payload = &paused["__interrupt__"][0]["value"];
    let finished = compiled
        .invoke(
            Command::resume(Resume::single(json!({
                "context": {
                    "approval_id": payload["approval_id"],
                    "nonce": payload["nonce"],
                    "args_hash": payload["args_hash"],
                    "action": "approve"
                }
            }))),
            &RunnableConfig::new().with_thread_id("a2ui-bound"),
        )
        .await
        .expect("resume");
    assert_eq!(finished["extra"]["proceed"], json!(true));
}

#[test]
fn approval_response_parse_accepts_a2ui_envelope() {
    let parsed = ApprovalResponse::parse(&json!({
        "context": {
            "approval_id": "a1",
            "nonce": "n1",
            "args_hash": "h1",
            "action": "approve"
        }
    }))
    .expect("parse");
    assert_eq!(parsed.approval_id, "a1");
}
