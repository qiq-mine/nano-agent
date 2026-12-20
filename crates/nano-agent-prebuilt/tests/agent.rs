use std::sync::Arc;

use nano_agent_checkpoint::MemorySaver;
use nano_agent_graph::CompileOptions;
use nano_agent_prebuilt::{
    AgentTool, ChatLoop, ChatState, FnModel, Message, Tool, ToolRegistry, invoke_once,
};
use nano_agent_types::constants::INTERRUPT;
use nano_agent_types::{GraphError, RunnableConfig};
use serde_json::json;

fn echo_worker() -> nano_agent_graph::CompiledGraph<ChatState> {
    ChatLoop::new(
        FnModel::new(|messages: &[Message]| {
            let task = messages
                .iter()
                .rev()
                .find_map(Message::text)
                .unwrap_or_default();
            Ok(Message::assistant(format!("done: {task}")))
        }),
        ToolRegistry::new(),
    )
    .compile(CompileOptions::new())
    .expect("compile worker")
}

#[tokio::test]
async fn agent_tool_returns_last_assistant_text() {
    let tool = AgentTool::new("worker", "runs the worker agent", echo_worker());
    let output = tool
        .call(json!({ "task": "sum 2 and 3" }))
        .await
        .expect("worker tool");
    assert_eq!(output, json!("done: sum 2 and 3"));
}

#[tokio::test]
async fn agent_tool_accepts_messages_input() {
    let tool = AgentTool::new("worker", "runs the worker agent", echo_worker());
    let output = tool
        .call(json!({ "messages": [Message::user("review this")] }))
        .await
        .expect("worker tool with messages");
    assert_eq!(output, json!("done: review this"));
}

#[tokio::test]
async fn invoke_once_rejects_interrupt_payload() {
    let saver = Arc::new(MemorySaver::new());
    let compiled = nano_agent_graph::StateGraph::<ChatState>::new()
        .add_node("ask", |ctx, _state| {
            let _answer = ctx.interrupt(json!("need approval"))?;
            Ok(nano_agent_engine::NodeOutput::update(
                "messages",
                json!(Message::assistant("approved")),
            ))
        })
        .add_edge(nano_agent_types::START, "ask")
        .add_edge("ask", nano_agent_types::END)
        .compile(CompileOptions::new().with_checkpointer(saver))
        .expect("compile interrupt graph");

    let error = invoke_once(
        &compiled,
        json!({ "messages": [Message::user("go")] }),
        &RunnableConfig::new().with_thread_id("agent-interrupt"),
    )
    .await
    .expect_err("paused child must fail");
    assert_eq!(error, GraphError::Interrupt);

    let paused = compiled
        .invoke(
            json!({ "messages": [Message::user("go")] }),
            &RunnableConfig::new().with_thread_id("agent-interrupt-raw"),
        )
        .await
        .expect("raw invoke still returns interrupt payload");
    assert!(paused.get(INTERRUPT).is_some());
}
