use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use nano_checkpoint::MemorySaver;
use nano_engine::NodeResult;
use nano_graph::{CompileOptions, GraphState, StateGraph, StateSchema};
use nano_prebuilt::{
    ChatState, Message, Tool, ToolCall, ToolContext, ToolNode, ToolOutput, ToolRegistry,
};
use nano_stream::{StreamMode, StreamPart, ToolStreamEvent};
use nano_types::RunnableConfig;
use nano_types::constants::{END, INTERRUPT, START};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

struct OkTool;

#[async_trait]
impl Tool for OkTool {
    fn name(&self) -> &str {
        "ok_tool"
    }

    async fn call(&self, _arguments: Value) -> nano_types::Result<Value> {
        Ok(json!("ok"))
    }
}

struct FailTool;

#[async_trait]
impl Tool for FailTool {
    fn name(&self) -> &str {
        "fail_tool"
    }

    async fn call(&self, _arguments: Value) -> nano_types::Result<Value> {
        Err(nano_types::GraphError::InvalidGraph("boom".into()))
    }
}

struct SleepTool {
    name: &'static str,
    delay_ms: u64,
    value: &'static str,
}

#[async_trait]
impl Tool for SleepTool {
    fn name(&self) -> &str {
        self.name
    }

    async fn call(&self, _arguments: Value) -> nano_types::Result<Value> {
        tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        Ok(json!(self.value))
    }
}

struct InterruptTool;

#[async_trait]
impl Tool for InterruptTool {
    fn name(&self) -> &str {
        "approve"
    }

    async fn call(&self, _arguments: Value) -> nano_types::Result<Value> {
        Ok(json!("unused"))
    }

    async fn call_node(&self, _arguments: Value, ctx: &ToolContext<'_>) -> NodeResult<ToolOutput> {
        let _answer = ctx.node_ctx.interrupt(json!({ "approve": true }))?;
        Ok(ToolOutput::ok(json!("approved")))
    }
}

struct TodosTool;

#[async_trait]
impl Tool for TodosTool {
    fn name(&self) -> &str {
        "write_todos"
    }

    async fn call(&self, _arguments: Value) -> nano_types::Result<Value> {
        Ok(json!("wrote"))
    }

    async fn call_with_context(
        &self,
        _arguments: Value,
        _ctx: &ToolContext<'_>,
    ) -> nano_types::Result<ToolOutput> {
        Ok(ToolOutput::ok(json!("wrote")).with_state_update("todos", json!(["step1"])))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct TodoState {
    messages: Vec<Message>,
    todos: Vec<String>,
}

impl GraphState for TodoState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .topic::<Message>("messages", true)
            .last_value::<Vec<String>>("todos")
    }
}

fn assistant_calls(calls: Vec<ToolCall>) -> Message {
    Message::assistant_with_tool_calls("", calls)
}

#[tokio::test]
async fn tool_node_emits_started_finished_and_error_events() {
    let registry = ToolRegistry::new().with_tool(OkTool).with_tool(FailTool);
    let compiled = StateGraph::<ChatState>::new()
        .add_node_spec(ToolNode::new(registry).into_spec("tools"))
        .add_edge(START, "tools")
        .add_edge("tools", END)
        .compile(CompileOptions::new())
        .expect("compile");

    let mut handle = compiled
        .stream(
            json!({
                "messages": [assistant_calls(vec![
                    ToolCall::new("c1", "ok_tool", json!({})),
                    ToolCall::new("c2", "fail_tool", json!({})),
                ])]
            }),
            &RunnableConfig::new(),
            [StreamMode::Tools],
        )
        .await
        .expect("stream");

    let mut events = Vec::new();
    while let Some(part) = handle.next().await {
        if let StreamPart::Tools { data, .. } = part {
            events.push(data);
        }
    }
    handle.finish().await.expect("finish");

    assert!(matches!(
        events.as_slice(),
        [
            ToolStreamEvent::ToolStarted { tool_call_id: a, .. },
            ToolStreamEvent::ToolFinished { tool_call_id: b, .. },
            ToolStreamEvent::ToolStarted { tool_call_id: c, .. },
            ToolStreamEvent::ToolError { tool_call_id: d, .. },
        ] if a == "c1" && b == "c1" && c == "c2" && d == "c2"
    ));
}

#[tokio::test]
async fn tool_node_runs_concurrently_and_preserves_order() {
    let registry = ToolRegistry::new()
        .with_tool(SleepTool {
            name: "slow",
            delay_ms: 60,
            value: "a",
        })
        .with_tool(SleepTool {
            name: "mid",
            delay_ms: 20,
            value: "b",
        })
        .with_tool(SleepTool {
            name: "fast",
            delay_ms: 10,
            value: "c",
        });
    let compiled = StateGraph::<ChatState>::new()
        .add_node_spec(
            ToolNode::new(registry)
                .with_concurrency(3)
                .into_spec("tools"),
        )
        .add_edge(START, "tools")
        .add_edge("tools", END)
        .compile(CompileOptions::new())
        .expect("compile");

    let started = Instant::now();
    let output = compiled
        .invoke(
            json!({
                "messages": [assistant_calls(vec![
                    ToolCall::new("c1", "slow", json!({})),
                    ToolCall::new("c2", "mid", json!({})),
                    ToolCall::new("c3", "fast", json!({})),
                ])]
            }),
            &RunnableConfig::new(),
        )
        .await
        .expect("invoke");
    let elapsed = started.elapsed();
    let state: ChatState = serde_json::from_value(output).expect("state");
    let contents: Vec<Value> = state
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::Tool { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(contents, vec![json!("a"), json!("b"), json!("c")]);
    assert!(
        elapsed < Duration::from_millis(120),
        "expected concurrent execution, elapsed {elapsed:?}"
    );
}

#[tokio::test]
async fn tool_node_timeout_isolates_slow_call() {
    let registry = ToolRegistry::new()
        .with_tool(SleepTool {
            name: "slow",
            delay_ms: 80,
            value: "late",
        })
        .with_tool(SleepTool {
            name: "fast",
            delay_ms: 5,
            value: "ok",
        });
    let compiled = StateGraph::<ChatState>::new()
        .add_node_spec(
            ToolNode::new(registry)
                .with_concurrency(2)
                .with_tool_timeout(Duration::from_millis(30))
                .into_spec("tools"),
        )
        .add_edge(START, "tools")
        .add_edge("tools", END)
        .compile(CompileOptions::new())
        .expect("compile");

    let output = compiled
        .invoke(
            json!({
                "messages": [assistant_calls(vec![
                    ToolCall::new("c1", "slow", json!({})),
                    ToolCall::new("c2", "fast", json!({})),
                ])]
            }),
            &RunnableConfig::new(),
        )
        .await
        .expect("invoke");
    let state: ChatState = serde_json::from_value(output).expect("state");
    match &state.messages[1] {
        Message::Tool { content, .. } => {
            assert!(content.get("error").is_some(), "slow tool should time out");
        }
        other => panic!("expected tool message, got {other:?}"),
    }
    match &state.messages[2] {
        Message::Tool { content, .. } => assert_eq!(*content, json!("ok")),
        other => panic!("expected tool message, got {other:?}"),
    }
}

#[tokio::test]
async fn tool_node_propagates_interrupt_without_swallowing() {
    let saver = Arc::new(MemorySaver::new());
    let registry = ToolRegistry::new()
        .with_tool(OkTool)
        .with_tool(InterruptTool);
    let compiled = StateGraph::<ChatState>::new()
        .add_node_spec(ToolNode::new(registry).into_spec("tools"))
        .add_edge(START, "tools")
        .add_edge("tools", END)
        .compile(CompileOptions::new().with_checkpointer(saver))
        .expect("compile");

    let output = compiled
        .invoke(
            json!({
                "messages": [assistant_calls(vec![
                    ToolCall::new("c1", "ok_tool", json!({})),
                    ToolCall::new("c2", "approve", json!({})),
                ])]
            }),
            &RunnableConfig::new().with_thread_id("tool-interrupt"),
        )
        .await
        .expect("invoke");

    assert!(output.get(INTERRUPT).is_some(), "interrupt must surface");
    let state: ChatState = serde_json::from_value({
        let mut value = output.clone();
        if let Some(object) = value.as_object_mut() {
            object.remove(INTERRUPT);
        }
        value
    })
    .expect("state");
    assert!(
        state.messages.iter().all(|message| !matches!(
            message,
            Message::Tool { content, .. } if content.get("error").is_some()
        )),
        "interrupt must not be swallowed as a tool error: {:?}",
        state.messages
    );
}

#[tokio::test]
async fn tool_node_merges_state_updates() {
    let registry = ToolRegistry::new().with_tool(TodosTool);
    let compiled = StateGraph::<TodoState>::new()
        .add_node_spec(ToolNode::new(registry).into_spec("tools"))
        .add_edge(START, "tools")
        .add_edge("tools", END)
        .compile(CompileOptions::new())
        .expect("compile");

    let output = compiled
        .invoke(
            json!({
                "messages": [assistant_calls(vec![
                    ToolCall::new("c1", "write_todos", json!({})),
                ])],
                "todos": []
            }),
            &RunnableConfig::new(),
        )
        .await
        .expect("invoke");
    assert_eq!(output["todos"], json!(["step1"]));
}
