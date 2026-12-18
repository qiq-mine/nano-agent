//! Resume must keep routing that belongs to tasks other than the one resumed.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_agent_channels::{ErasedChannel, LastValue, Topic};
use nano_agent_checkpoint::{CheckpointSaver, MemorySaver};
use nano_agent_engine::{Engine, NodeOutput, NodeSpec};
use nano_agent_types::constants::{END, INTERRUPT, START};
use nano_agent_types::{Command, Resume, RunnableConfig};
use serde_json::{Value, json};

fn saver() -> Arc<dyn CheckpointSaver> {
    Arc::new(MemorySaver::new())
}

fn config(thread: &str) -> RunnableConfig {
    RunnableConfig::new().with_thread_id(thread)
}

#[tokio::test]
async fn parallel_interrupt_runs_downstream_once_after_resume() {
    let downstream_runs = Arc::new(AtomicUsize::new(0));
    let side_runs = Arc::new(AtomicUsize::new(0));
    let downstream_counter = Arc::clone(&downstream_runs);
    let side_counter = Arc::clone(&side_runs);
    let engine = Engine::builder()
        .add_channel("log", || {
            ErasedChannel::new(Topic::<String>::with_accumulate(true))
        })
        .add_node(NodeSpec::from_fn("ask", |ctx, _input| {
            let _answer = ctx.interrupt(json!("approve?"))?;
            Ok(NodeOutput::update("log", json!("ask")))
        }))
        .add_node(NodeSpec::from_fn("side", move |_ctx, _input| {
            side_counter.fetch_add(1, Ordering::SeqCst);
            Ok(NodeOutput::update("log", json!("side")))
        }))
        .add_node(NodeSpec::from_fn("downstream", move |_ctx, _input| {
            downstream_counter.fetch_add(1, Ordering::SeqCst);
            Ok(NodeOutput::update("log", json!("downstream")))
        }))
        .add_edge(START, "ask")
        .add_edge(START, "side")
        .add_edge("ask", END)
        .add_edge("side", "downstream")
        .add_edge("downstream", END)
        .with_checkpointer(saver())
        .build()
        .expect("valid parallel interrupt graph");
    let config = config("parallel-downstream");

    let paused = engine.invoke(json!({}), &config).await.expect("ask pauses");
    assert_eq!(paused[INTERRUPT].as_array().map(Vec::len), Some(1));
    assert_eq!(side_runs.load(Ordering::SeqCst), 1);
    assert_eq!(downstream_runs.load(Ordering::SeqCst), 0);

    let done = engine
        .invoke(Command::resume(Resume::single(json!(true))), &config)
        .await
        .expect("resume");
    assert!(done.get(INTERRUPT).is_none());
    assert_eq!(downstream_runs.load(Ordering::SeqCst), 1);
    assert_eq!(side_runs.load(Ordering::SeqCst), 1);
    assert_eq!(done["log"], json!(["side", "ask", "downstream"]));
}

#[tokio::test]
async fn interrupt_before_resume_runs_parallel_sibling() {
    let sibling_runs = Arc::new(AtomicUsize::new(0));
    let gated_runs = Arc::new(AtomicUsize::new(0));
    let sibling_counter = Arc::clone(&sibling_runs);
    let gated_counter = Arc::clone(&gated_runs);
    let engine = Engine::builder()
        .add_channel("log", || {
            ErasedChannel::new(Topic::<String>::with_accumulate(true))
        })
        .add_node(NodeSpec::from_fn("gated", move |_ctx, _input| {
            gated_counter.fetch_add(1, Ordering::SeqCst);
            Ok(NodeOutput::update("log", json!("gated")))
        }))
        .add_node(NodeSpec::from_fn("sibling", move |_ctx, _input| {
            sibling_counter.fetch_add(1, Ordering::SeqCst);
            Ok(NodeOutput::update("log", json!("sibling")))
        }))
        .add_edge(START, "gated")
        .add_edge(START, "sibling")
        .add_edge("gated", END)
        .add_edge("sibling", END)
        .with_interrupt_before(["gated"])
        .with_checkpointer(saver())
        .build()
        .expect("valid interrupt_before graph");
    let config = config("before-sibling");

    let paused = engine
        .invoke(json!({}), &config)
        .await
        .expect("pauses before gated");
    assert_eq!(
        paused[INTERRUPT][0]["value"]["type"],
        json!("interrupt_before")
    );
    assert_eq!(gated_runs.load(Ordering::SeqCst), 0);
    assert_eq!(sibling_runs.load(Ordering::SeqCst), 0);

    let done = engine
        .invoke(Value::Null, &config)
        .await
        .expect("resume runs gated and sibling");
    assert!(done.get(INTERRUPT).is_none());
    assert_eq!(gated_runs.load(Ordering::SeqCst), 1);
    assert_eq!(sibling_runs.load(Ordering::SeqCst), 1);
    let log = done["log"].as_array().expect("log array");
    assert_eq!(log.len(), 2);
    assert!(log.contains(&json!("gated")));
    assert!(log.contains(&json!("sibling")));
}

#[tokio::test]
async fn resume_command_goto_target_runs() {
    let extra_runs = Arc::new(AtomicUsize::new(0));
    let extra_counter = Arc::clone(&extra_runs);
    let engine = Engine::builder()
        .add_channel("stage", || ErasedChannel::new(LastValue::<String>::new()))
        .add_channel("extra", || ErasedChannel::new(LastValue::<bool>::new()))
        .add_node(NodeSpec::from_fn("ask", |ctx, _input| {
            let _answer = ctx.interrupt(json!("go?"))?;
            Ok(NodeOutput::update("stage", json!("asked")))
        }))
        .add_node(NodeSpec::from_fn("extra", move |_ctx, _input| {
            extra_counter.fetch_add(1, Ordering::SeqCst);
            Ok(NodeOutput::update("extra", json!(true)))
        }))
        .add_edge(START, "ask")
        .add_edge("ask", END)
        .add_edge("extra", END)
        .with_checkpointer(saver())
        .build()
        .expect("valid goto resume graph");
    let config = config("resume-goto");

    let paused = engine.invoke(json!({}), &config).await.expect("ask pauses");
    assert_eq!(paused[INTERRUPT].as_array().map(Vec::len), Some(1));
    assert_eq!(extra_runs.load(Ordering::SeqCst), 0);

    let done = engine
        .invoke(
            Command::resume(Resume::single(json!(true))).goto("extra"),
            &config,
        )
        .await
        .expect("resume with goto");
    assert!(done.get(INTERRUPT).is_none());
    assert_eq!(done["stage"], json!("asked"));
    assert_eq!(done["extra"], json!(true));
    assert_eq!(extra_runs.load(Ordering::SeqCst), 1);
}
