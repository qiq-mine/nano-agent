//! Runs a prebuilt chat loop round with a fake model and fake tool.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_harness::prebuilt::{
    ChatLoop, ChatState, FnModel, FnTool, Message, ToolCall, ToolRegistry,
};
use nano_harness::types::RunnableConfig;
use serde_json::{Value, json};

#[tokio::main]
async fn main() -> nano_harness::types::Result<()> {
    let model_calls = Arc::new(AtomicUsize::new(0));
    let tool_calls = Arc::new(AtomicUsize::new(0));
    let model_counter = Arc::clone(&model_calls);
    let tool_counter = Arc::clone(&tool_calls);

    let model = FnModel::new(move |messages: &[Message]| {
        if model_counter.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(Message::assistant_with_tool_calls(
                "Let me add those.",
                vec![ToolCall::new("call-1", "add", json!({"a": 19, "b": 23}))],
            ));
        }
        let result = match messages.last() {
            Some(Message::Tool { content, .. }) => content.clone(),
            other => panic!("expected tool result, got {other:?}"),
        };
        Ok(Message::assistant(format!("The answer is {result}.")))
    });

    let tools = ToolRegistry::new().with_tool(FnTool::new(
        "add",
        "adds two integers",
        move |arguments: Value| {
            tool_counter.fetch_add(1, Ordering::SeqCst);
            let a = arguments["a"].as_i64().unwrap_or_default();
            let b = arguments["b"].as_i64().unwrap_or_default();
            Ok(json!(a + b))
        },
    ));

    let compiled = ChatLoop::new(model, tools).compile(Default::default())?;
    let output = compiled
        .invoke(
            json!({ "messages": [Message::user("What is 19 + 23?")] }),
            &RunnableConfig::new(),
        )
        .await?;
    let state: ChatState = serde_json::from_value(output)?;
    for message in &state.messages {
        println!("{message:?}");
    }
    assert_eq!(state.messages.len(), 4);
    assert_eq!(state.messages[2], Message::tool("call-1", "add", json!(42)));
    assert_eq!(model_calls.load(Ordering::SeqCst), 2);
    assert_eq!(tool_calls.load(Ordering::SeqCst), 1);
    Ok(())
}
