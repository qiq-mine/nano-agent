use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_agent_checkpoint::MemorySaver;
use nano_agent_engine::NodeOutput;
use nano_agent_graph::{CompileOptions, GraphState, StateGraph, StateSchema};
use nano_agent_prebuilt::interrupt::{self, request_approval};
use nano_agent_prebuilt::{
    ChatLoop, ChatModel, ChatState, FnModel, FnTool, Message, ToolCall, ToolRegistry,
};
use nano_agent_types::RunnableConfig;
use nano_agent_types::constants::{END, INTERRUPT, START};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[tokio::test]
async fn chat_loop_runs_model_tool_model_round() {
    let model_calls = Arc::new(AtomicUsize::new(0));
    let tool_calls = Arc::new(AtomicUsize::new(0));
    let model_counter = Arc::clone(&model_calls);
    let tool_counter = Arc::clone(&tool_calls);

    let model = FnModel::new(move |messages: &[Message]| {
        let call = model_counter.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0], Message::user("What is 2 + 3?"));
            return Ok(Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new("call-1", "add", json!({ "a": 2, "b": 3 }))],
            ));
        }
        let last = messages.last().expect("tool result message");
        match last {
            Message::Tool {
                tool_call_id,
                name,
                content,
            } => {
                assert_eq!(tool_call_id, "call-1");
                assert_eq!(name, "add");
                assert_eq!(*content, json!(5));
            }
            other => panic!("expected tool message, got {other:?}"),
        }
        Ok(Message::assistant("5"))
    });

    let tool = FnTool::new("add", "adds two integers", move |arguments: Value| {
        tool_counter.fetch_add(1, Ordering::SeqCst);
        let a = arguments["a"].as_i64().unwrap_or_default();
        let b = arguments["b"].as_i64().unwrap_or_default();
        Ok(json!(a + b))
    });
    let tools = ToolRegistry::new().with_tool(tool);
    assert_eq!(tools.names().collect::<Vec<_>>(), vec!["add"]);
    assert_eq!(tools.definitions().len(), 1);

    let compiled = ChatLoop::new(model, tools)
        .compile(CompileOptions::new())
        .expect("compile chat loop");

    let output = compiled
        .invoke(
            json!({
                "messages": [Message::user("What is 2 + 3?")]
            }),
            &RunnableConfig::new(),
        )
        .await
        .expect("invoke chat loop");
    let state: ChatState = serde_json::from_value(output).expect("decode chat state");
    assert_eq!(
        state.messages,
        vec![
            Message::user("What is 2 + 3?"),
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new("call-1", "add", json!({"a": 2, "b": 3}))]
            ),
            Message::tool("call-1", "add", json!(5)),
            Message::assistant("5"),
        ]
    );
    assert_eq!(model_calls.load(Ordering::SeqCst), 2);
    assert_eq!(tool_calls.load(Ordering::SeqCst), 1);
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct ApprovalState {
    approved: bool,
}

impl GraphState for ApprovalState {
    fn schema() -> StateSchema {
        StateSchema::new().last_value::<bool>("approved")
    }
}

#[tokio::test]
async fn approval_helpers_pause_and_resume() {
    let saver = Arc::new(MemorySaver::new());
    let compiled = StateGraph::<ApprovalState>::new()
        .add_node("review", |ctx, _state| {
            let approved = request_approval(ctx, "ship release?")?;
            Ok(NodeOutput::update("approved", json!(approved)))
        })
        .add_edge(START, "review")
        .add_edge("review", END)
        .compile(CompileOptions::new().with_checkpointer(saver))
        .expect("compile approval graph");
    let config = RunnableConfig::new().with_thread_id("approval-thread");

    let paused = compiled
        .invoke(json!({}), &config)
        .await
        .expect("pause for approval");
    assert_eq!(paused[INTERRUPT][0]["value"]["kind"], json!("approval"));
    assert_eq!(
        paused[INTERRUPT][0]["value"]["prompt"],
        json!("ship release?")
    );

    let done = compiled
        .invoke(interrupt::approval_command(true), &config)
        .await
        .expect("resume approval");
    assert!(done.get(INTERRUPT).is_none());
    assert_eq!(done["approved"], json!(true));
    assert_eq!(interrupt::approval_answer(&json!(true)), Some(true));
    assert_eq!(
        interrupt::approval_answer(&json!({"approved": false})),
        Some(false)
    );
    assert_eq!(interrupt::approval_answer(&json!("yes")), None);
}

#[tokio::test]
async fn tool_node_reports_unknown_tools_as_error_messages() {
    let model: Arc<dyn ChatModel> = Arc::new(FnModel::new(|messages: &[Message]| {
        if matches!(messages.last(), Some(Message::Tool { content, .. }) if content["error"].is_string())
        {
            return Ok(Message::assistant("recovered"));
        }
        Ok(Message::assistant_with_tool_calls(
            "",
            vec![ToolCall::new("call-1", "missing", json!({}))],
        ))
    }));
    let compiled = ChatLoop::from_shared(model, ToolRegistry::new())
        .compile(CompileOptions::new())
        .expect("compile chat loop");
    let output = compiled
        .invoke(
            json!({"messages": [Message::user("hello")]}),
            &RunnableConfig::new(),
        )
        .await
        .expect("invoke chat loop with missing tool");
    let state: ChatState = serde_json::from_value(output).expect("decode chat state");
    assert_eq!(state.messages.len(), 4);
    assert!(matches!(
        &state.messages[2],
        Message::Tool { content, .. } if content["error"].is_string()
    ));
    assert_eq!(state.messages[3], Message::assistant("recovered"));

    let mut tools = ToolRegistry::new();
    tools.register(
        FnTool::new("echo", "echoes", |value: Value| Ok(value)).with_parameters(json!({
            "type": "object",
            "properties": { "text": { "type": "string" } },
            "required": ["text"]
        })),
    );
    assert!(tools.get("echo").is_some());
    let defs = tools.tool_definitions();
    assert_eq!(defs.len(), 1);
    assert_eq!(defs[0].parameters["required"], json!(["text"]));
    assert_eq!(
        tools.definitions()[0]["parameters"]["required"],
        json!(["text"])
    );

    // Backward-compatible reasoning_content serde behavior.
    let plain = Message::assistant("hi");
    let plain_json = serde_json::to_value(&plain).expect("serialize plain");
    assert!(plain_json.get("reasoning_content").is_none());
    let legacy: Message =
        serde_json::from_value(json!({"role": "assistant", "content": "old"})).expect("legacy");
    assert_eq!(legacy.reasoning_content(), None);

    let thinking = Message::assistant("done").with_reasoning_content("step 1");
    assert_eq!(thinking.reasoning_content(), Some("step 1"));
    let roundtrip: Message =
        serde_json::from_value(serde_json::to_value(&thinking).expect("serialize"))
            .expect("deserialize");
    assert_eq!(roundtrip.reasoning_content(), Some("step 1"));
}
