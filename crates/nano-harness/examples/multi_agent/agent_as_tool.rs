//! Parent chat loop calling a worker chat loop through AgentTool.

use nano_harness::prebuilt::{
    AgentTool, ChatLoop, ChatState, FnModel, Message, ToolCall, ToolRegistry,
};
use nano_harness::types::RunnableConfig;
use serde_json::json;

#[tokio::main]
async fn main() -> nano_harness::types::Result<()> {
    let worker = ChatLoop::new(
        FnModel::new(|messages: &[Message]| {
            let task = messages
                .iter()
                .rev()
                .find_map(Message::text)
                .unwrap_or("task");
            Ok(Message::assistant(format!("worker finished: {task}")))
        }),
        ToolRegistry::new(),
    )
    .compile(Default::default())?;

    let parent_model = FnModel::new(|messages: &[Message]| {
        if messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }))
        {
            let result = match messages.last() {
                Some(Message::Tool { content, .. }) => content.clone(),
                other => panic!("expected tool result, got {other:?}"),
            };
            return Ok(Message::assistant(format!("planner saw {result}")));
        }
        Ok(Message::assistant_with_tool_calls(
            "delegating",
            vec![ToolCall::new(
                "call-worker",
                "worker",
                json!({ "task": "draft the note" }),
            )],
        ))
    });

    let tools =
        ToolRegistry::new().with_tool(AgentTool::new("worker", "runs the worker agent", worker));
    let compiled = ChatLoop::new(parent_model, tools).compile(Default::default())?;
    let output = compiled
        .invoke(
            json!({ "messages": [Message::user("write a note")] }),
            &RunnableConfig::new(),
        )
        .await?;
    let state: ChatState = serde_json::from_value(output)?;
    for message in &state.messages {
        println!("{message:?}");
    }
    assert!(matches!(
        state.messages.last(),
        Some(Message::Assistant { content, .. }) if content.contains("worker finished")
    ));
    Ok(())
}
