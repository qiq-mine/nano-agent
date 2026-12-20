//! Worker ChatLoop nested as a subgraph, including interrupt and parent resume.

use std::sync::Arc;

use nano_harness::checkpoint::MemorySaver;
use nano_harness::engine::NodeOutput;
use nano_harness::graph::{CompileOptions, StateGraph};
use nano_harness::prebuilt::{ChatState, Message};
use nano_harness::types::constants::INTERRUPT;
use nano_harness::types::{Command, END, Resume, RunnableConfig, START};
use serde_json::json;

#[tokio::main]
async fn main() -> nano_harness::types::Result<()> {
    let worker = StateGraph::<ChatState>::new()
        .add_node("ask", |ctx, _state| {
            if !ctx.resumed() {
                let _ = ctx.interrupt(json!("run worker?"))?;
            }
            Ok(NodeOutput::new())
        })
        .add_node("work", |_ctx, state| {
            let task = state
                .messages
                .iter()
                .rev()
                .find_map(Message::text)
                .unwrap_or("task");
            Ok(NodeOutput::update(
                "messages",
                json!(Message::assistant(format!("worked on {task}"))),
            ))
        })
        .add_edge(START, "ask")
        .add_edge("ask", "work")
        .add_edge("work", END)
        .compile(Default::default())?;

    let saver = Arc::new(MemorySaver::new());
    let compiled = StateGraph::<ChatState>::new()
        .add_node("planner", |_ctx, _state| {
            Ok(NodeOutput::update(
                "messages",
                json!(Message::user("plan: write a note")),
            ))
        })
        .add_subgraph("worker", worker)
        .add_node("reviewer", |_ctx, state| {
            let work = state
                .messages
                .iter()
                .rev()
                .find_map(Message::text)
                .unwrap_or_default();
            Ok(NodeOutput::update(
                "messages",
                json!(Message::assistant(format!("reviewed {work}"))),
            ))
        })
        .add_sequence(["planner", "worker", "reviewer"])
        .add_edge(START, "planner")
        .add_edge("reviewer", END)
        .compile(CompileOptions::new().with_checkpointer(saver))?;

    let config = RunnableConfig::new().with_thread_id("subgraph-worker");
    let paused = compiled
        .invoke(
            json!({ "messages": [Message::user("write a note")] }),
            &config,
        )
        .await?;
    assert!(paused.get(INTERRUPT).is_some());
    println!("paused {paused}");

    let done = compiled
        .invoke(Command::resume(Resume::single(json!(true))), &config)
        .await?;
    println!("final {done}");
    let state: ChatState = serde_json::from_value(done)?;
    assert!(matches!(
        state.messages.last(),
        Some(Message::Assistant { content, .. }) if content.starts_with("reviewed ")
    ));
    Ok(())
}
