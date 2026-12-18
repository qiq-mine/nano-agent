use std::sync::Arc;

use nano_agent_checkpoint::MemorySaver;
use nano_agent_engine::NodeOutput;
use nano_agent_graph::{CompileOptions, GraphState, StateGraph, StateSchema};
use nano_agent_types::constants::{END, INTERRUPT, START};
use nano_agent_types::{Command, Resume, RunnableConfig};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct RunState {
    log: Vec<String>,
    answer: String,
}

impl GraphState for RunState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<String>("answer")
            .topic::<String>("log", true)
    }
}

#[tokio::test]
async fn async_and_sync_nodes_run_in_one_chain() {
    let compiled = StateGraph::<RunState>::new()
        .add_node("sync_step", |_ctx, _state| {
            Ok(NodeOutput::update("log", json!("sync")))
        })
        .add_async_node("async_step", |_ctx, _state| async {
            tokio::task::yield_now().await;
            Ok(NodeOutput::update("log", json!("async")))
        })
        .add_edge(START, "sync_step")
        .add_edge("sync_step", "async_step")
        .add_edge("async_step", END)
        .compile(CompileOptions::new())
        .expect("mixed graph compiles");

    let done = compiled
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect("mixed run");
    assert_eq!(done["log"], json!(["sync", "async"]));
}

#[tokio::test]
async fn async_nodes_run_in_parallel() {
    let compiled = StateGraph::<RunState>::new()
        .add_async_node("left", |_ctx, _state| async {
            tokio::task::yield_now().await;
            Ok(NodeOutput::update("log", json!("left")))
        })
        .add_async_node("right", |_ctx, _state| async {
            tokio::task::yield_now().await;
            Ok(NodeOutput::update("log", json!("right")))
        })
        .add_edge(START, "left")
        .add_edge(START, "right")
        .add_edge("left", END)
        .add_edge("right", END)
        .compile(CompileOptions::new())
        .expect("parallel async graph compiles");

    let done = compiled
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect("parallel run");
    let log = done["log"].as_array().expect("log");
    assert!(log.contains(&json!("left")));
    assert!(log.contains(&json!("right")));
    assert_eq!(log.len(), 2);
}

#[tokio::test]
async fn async_node_interrupt_resumes() {
    let saver = Arc::new(MemorySaver::new());
    let compiled = StateGraph::<RunState>::new()
        .add_async_node("ask", |ctx, _state| {
            let ctx = ctx.clone();
            async move {
                tokio::task::yield_now().await;
                let answer = ctx.interrupt(json!("approve?"))?;
                Ok(NodeOutput::new()
                    .with_update("answer", answer)
                    .with_update("log", json!("asked")))
            }
        })
        .add_node("sync_after", |_ctx, _state| {
            Ok(NodeOutput::update("log", json!("after")))
        })
        .add_edge(START, "ask")
        .add_edge("ask", "sync_after")
        .add_edge("sync_after", END)
        .compile(CompileOptions::new().with_checkpointer(saver))
        .expect("async interrupt graph compiles");
    let config = RunnableConfig::new().with_thread_id("async-ask");

    let paused = compiled
        .invoke(json!({}), &config)
        .await
        .expect("async node pauses");
    assert_eq!(paused[INTERRUPT][0]["value"], json!("approve?"));
    assert!(
        paused.get("log").is_none() || paused["log"].as_array().is_none_or(|log| log.is_empty()),
        "sync sibling must not run before resume"
    );

    let done = compiled
        .invoke(Command::resume(Resume::single(json!("yes"))), &config)
        .await
        .expect("resume async node");
    assert!(done.get(INTERRUPT).is_none());
    assert_eq!(done["answer"], json!("yes"));
    assert_eq!(done["log"], json!(["asked", "after"]));
}
