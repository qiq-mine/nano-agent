use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_agent_checkpoint::{CheckpointSaver, MemorySaver};
use nano_agent_engine::NodeOutput;
use nano_agent_graph::{CompileOptions, GraphState, StateGraph, StateSchema};
use nano_agent_types::constants::{END, INTERRUPT, START};
use nano_agent_types::{Command, Resume, RunnableConfig};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct NestedState {
    n: i64,
    log: Vec<String>,
}

impl GraphState for NestedState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<i64>("n")
            .topic::<String>("log", true)
    }
}

fn bump_child() -> nano_agent_graph::CompiledGraph<NestedState> {
    StateGraph::<NestedState>::new()
        .add_node("bump", |_ctx, state| {
            Ok(NodeOutput::new()
                .with_update("n", json!(state.n + 1))
                .with_update("log", json!("bump")))
        })
        .add_edge(START, "bump")
        .add_edge("bump", END)
        .compile(CompileOptions::new())
        .expect("compile child")
}

#[tokio::test]
async fn subgraph_writes_child_updates_back_to_parent() {
    let compiled = StateGraph::<NestedState>::new()
        .add_subgraph("child", bump_child())
        .add_edge(START, "child")
        .add_edge("child", END)
        .compile(CompileOptions::new())
        .expect("compile parent");

    let output = compiled
        .invoke(json!({ "n": 1, "log": [] }), &RunnableConfig::new())
        .await
        .expect("invoke parent");
    assert_eq!(output["n"], json!(2));
    assert_eq!(output["log"], json!(["bump"]));
}

#[tokio::test]
async fn subgraph_interrupt_resumes_from_parent_thread() {
    let saver = Arc::new(MemorySaver::new());
    let ask_runs = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&ask_runs);
    let child = StateGraph::<NestedState>::new()
        .add_node("ask", move |ctx, state| {
            counter.fetch_add(1, Ordering::SeqCst);
            let answer = ctx.interrupt(json!("ok?"))?;
            Ok(NodeOutput::new()
                .with_update("n", json!(state.n + 1))
                .with_update("log", json!(answer)))
        })
        .add_edge(START, "ask")
        .add_edge("ask", END)
        .compile(CompileOptions::new())
        .expect("compile asking child");

    let parent = StateGraph::<NestedState>::new()
        .add_subgraph("child", child)
        .add_edge(START, "child")
        .add_edge("child", END)
        .compile(CompileOptions::new().with_checkpointer(saver))
        .expect("compile parent");

    let config = RunnableConfig::new().with_thread_id("subgraph-ask");
    let paused = parent
        .invoke(json!({ "n": 1, "log": [] }), &config)
        .await
        .expect("pause in child");
    assert_eq!(paused[INTERRUPT][0]["value"], json!("ok?"));
    assert_eq!(ask_runs.load(Ordering::SeqCst), 1);

    let resumed = parent
        .invoke(Command::resume(Resume::single(json!("yes"))), &config)
        .await
        .expect("resume child through parent");
    assert!(resumed.get(INTERRUPT).is_none());
    assert_eq!(resumed["n"], json!(2));
    assert_eq!(resumed["log"], json!(["yes"]));
    assert_eq!(ask_runs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn subgraph_second_interrupt_uses_the_latest_resume_answer() {
    let saver = Arc::new(MemorySaver::new());
    let child = StateGraph::<NestedState>::new()
        .add_node("ask1", |ctx, _state| {
            let answer = ctx.interrupt(json!("first?"))?;
            Ok(NodeOutput::update("log", json!(answer)))
        })
        .add_node("ask2", |ctx, _state| {
            let answer = ctx.interrupt(json!("second?"))?;
            Ok(NodeOutput::new()
                .with_update("n", json!(2))
                .with_update("log", json!(answer)))
        })
        .add_edge(START, "ask1")
        .add_edge("ask1", "ask2")
        .add_edge("ask2", END)
        .compile(CompileOptions::new())
        .expect("compile two-ask child");

    let parent = StateGraph::<NestedState>::new()
        .add_subgraph("child", child)
        .add_edge(START, "child")
        .add_edge("child", END)
        .compile(CompileOptions::new().with_checkpointer(saver))
        .expect("compile parent");

    let config = RunnableConfig::new().with_thread_id("subgraph-two-asks");
    let first = parent
        .invoke(json!({ "n": 1, "log": [] }), &config)
        .await
        .expect("first pause");
    assert_eq!(first[INTERRUPT][0]["value"], json!("first?"));

    let second = parent
        .invoke(Command::resume(Resume::single(json!("a1"))), &config)
        .await
        .expect("second pause");
    assert_eq!(second[INTERRUPT][0]["value"], json!("second?"));

    let done = parent
        .invoke(Command::resume(Resume::single(json!("a2"))), &config)
        .await
        .expect("finish after second answer");
    assert!(done.get(INTERRUPT).is_none());
    assert_eq!(done["n"], json!(2));
    assert_eq!(done["log"], json!(["a1", "a2"]));
}

#[tokio::test]
async fn subgraph_namespaces_do_not_clobber_parent_checkpoint() {
    let saver = Arc::new(MemorySaver::new());
    let parent = StateGraph::<NestedState>::new()
        .add_subgraph("child", bump_child())
        .add_edge(START, "child")
        .add_edge("child", END)
        .compile(CompileOptions::new().with_checkpointer(Arc::clone(&saver) as Arc<_>))
        .expect("compile parent");
    let config = RunnableConfig::new().with_thread_id("subgraph-ns");
    parent
        .invoke(json!({ "n": 1, "log": [] }), &config)
        .await
        .expect("run nested");

    let root = saver
        .get_tuple(&config)
        .await
        .expect("root tuple")
        .expect("root checkpoint");
    assert!(root.config.checkpoint_ns().is_empty());

    let child = saver
        .get_tuple(&config.clone().with_checkpoint_ns("child:0:child:0"))
        .await
        .expect("child tuple");
    assert!(
        child.is_some(),
        "expected a checkpoint in namespace child:0:child:0"
    );
}
