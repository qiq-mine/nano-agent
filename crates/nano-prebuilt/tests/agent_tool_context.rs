use std::sync::Arc;

use nano_checkpoint::MemorySaver;
use nano_engine::NodeOutput;
use nano_graph::{CompileOptions, StateGraph};
use nano_prebuilt::{AgentTool, ChatState, Message, Tool, ToolCall, ToolNode, ToolRegistry};
use nano_store::{MemoryStore, Store};
use nano_stream::{StreamMode, StreamPart};
use nano_types::constants::{END, START};
use nano_types::{GraphError, RunnableConfig};
use serde_json::json;

fn store_worker() -> nano_graph::CompiledGraph<ChatState> {
    StateGraph::<ChatState>::new()
        .add_async_node("work", |ctx, _state| {
            let ctx = ctx.clone();
            async move {
                let store = ctx.store().expect("child store");
                let value = store
                    .get(&["agents".to_owned()], "token")
                    .await
                    .expect("store get")
                    .expect("token");
                ctx.writer().send_custom(json!({ "seen": value }));
                Ok(NodeOutput::update(
                    "messages",
                    json!(Message::assistant("stored")),
                ))
            }
        })
        .add_edge(START, "work")
        .add_edge("work", END)
        .compile(CompileOptions::new())
        .expect("compile worker")
}

fn interrupt_worker() -> nano_graph::CompiledGraph<ChatState> {
    StateGraph::<ChatState>::new()
        .add_node("ask", |ctx, _state| {
            let _answer = ctx.interrupt(json!("need approval"))?;
            Ok(NodeOutput::update(
                "messages",
                json!(Message::assistant("approved")),
            ))
        })
        .add_edge(START, "ask")
        .add_edge("ask", END)
        .compile(CompileOptions::new().with_checkpointer(Arc::new(MemorySaver::new())))
        .expect("compile interrupt worker")
}

#[tokio::test]
async fn agent_tool_propagates_store_and_stream_namespace() {
    let store = Arc::new(MemoryStore::new());
    store
        .put(&["agents".to_owned()], "token", json!("secret"), None)
        .await
        .expect("seed store");

    let tool = AgentTool::new("worker", "runs the worker agent", store_worker());
    let registry = ToolRegistry::new().with_tool(tool);
    let compiled = StateGraph::<ChatState>::new()
        .add_node_spec(ToolNode::new(registry).into_spec("tools"))
        .add_edge(START, "tools")
        .add_edge("tools", END)
        .compile(CompileOptions::new().with_store(store))
        .expect("compile parent");

    let mut handle = compiled
        .stream(
            json!({
                "messages": [Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new("call-1", "worker", json!({ "task": "go" }))],
                )]
            }),
            &RunnableConfig::new(),
            [StreamMode::Custom],
        )
        .await
        .expect("stream");

    let mut saw_namespaced = false;
    while let Some(part) = handle.next().await {
        if let StreamPart::Custom { ns, data } = part {
            assert_eq!(data["seen"], json!("secret"));
            assert!(
                ns.iter().any(|segment| segment == "worker"),
                "expected worker namespace, got {ns:?}"
            );
            saw_namespaced = true;
        }
    }
    let output = handle.finish().await.expect("finish");
    assert!(saw_namespaced, "child custom event should be streamed");
    let state: ChatState = serde_json::from_value(output).expect("state");
    match state.messages.last() {
        Some(Message::Tool { content, .. }) => assert_eq!(*content, json!("stored")),
        other => panic!("expected tool result, got {other:?}"),
    }
}

#[tokio::test]
async fn agent_tool_still_rejects_child_interrupt() {
    let tool = AgentTool::new("worker", "runs the worker agent", interrupt_worker())
        .with_config(RunnableConfig::new().with_thread_id("agent-tool-interrupt"));
    let error = tool
        .call(json!({ "task": "go" }))
        .await
        .expect_err("child interrupt must fail");
    assert_eq!(error, GraphError::Interrupt);
}
