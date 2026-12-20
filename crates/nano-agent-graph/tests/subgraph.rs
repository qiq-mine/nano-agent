use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_agent_checkpoint::{CheckpointSaver, MemorySaver};
use nano_agent_engine::NodeOutput;
use nano_agent_graph::{CompileOptions, GraphState, Next, StateGraph, StateSchema};
use nano_agent_types::constants::{END, INTERRUPT, START};
use nano_agent_types::{Command, Resume, RunnableConfig, Send};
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct ListState {
    items: Vec<String>,
}

impl GraphState for ListState {
    fn schema() -> StateSchema {
        StateSchema::new().last_value::<Vec<String>>("items")
    }
}

#[tokio::test]
async fn three_level_subgraph_uses_the_outer_checkpointer() {
    let grandchild = StateGraph::<NestedState>::new()
        .add_node("ask", |ctx, state| {
            let answer = ctx.interrupt(json!("deep?"))?;
            Ok(NodeOutput::new()
                .with_update("n", json!(state.n + 1))
                .with_update("log", json!(answer)))
        })
        .add_edge(START, "ask")
        .add_edge("ask", END)
        .compile(CompileOptions::new())
        .expect("compile grandchild");
    let child = StateGraph::<NestedState>::new()
        .add_subgraph("leaf", grandchild)
        .add_edge(START, "leaf")
        .add_edge("leaf", END)
        .compile(CompileOptions::new())
        .expect("compile child");
    let parent = StateGraph::<NestedState>::new()
        .add_subgraph("mid", child)
        .add_edge(START, "mid")
        .add_edge("mid", END)
        .compile(CompileOptions::new())
        .expect("compile parent");
    let saver = Arc::new(MemorySaver::new());
    let grandparent = StateGraph::<NestedState>::new()
        .add_subgraph("outer", parent)
        .add_edge(START, "outer")
        .add_edge("outer", END)
        .compile(CompileOptions::new().with_checkpointer(saver))
        .expect("compile grandparent");

    let config = RunnableConfig::new().with_thread_id("subgraph-three-level");
    let paused = grandparent
        .invoke(json!({ "n": 1, "log": [] }), &config)
        .await
        .expect("deep interrupt should use outer checkpointer");
    assert_eq!(paused[INTERRUPT][0]["value"], json!("deep?"));

    let done = grandparent
        .invoke(Command::resume(Resume::single(json!("ok"))), &config)
        .await
        .expect("resume three-level subgraph");
    assert!(done.get(INTERRUPT).is_none());
    assert_eq!(done["n"], json!(2));
    assert_eq!(done["log"], json!(["ok"]));
}

#[tokio::test]
async fn subgraph_last_value_vec_writeback_replaces_the_full_list() {
    let child = StateGraph::<ListState>::new()
        .add_node("append", |_ctx, state| {
            let mut items = state.items.clone();
            items.push("b".into());
            Ok(NodeOutput::update("items", json!(items)))
        })
        .add_edge(START, "append")
        .add_edge("append", END)
        .compile(CompileOptions::new())
        .expect("compile list child");
    let parent = StateGraph::<ListState>::new()
        .add_subgraph("child", child)
        .add_edge(START, "child")
        .add_edge("child", END)
        .compile(CompileOptions::new())
        .expect("compile list parent");
    let output = parent
        .invoke(json!({ "items": ["a"] }), &RunnableConfig::new())
        .await
        .expect("invoke list parent");
    assert_eq!(output["items"], json!(["a", "b"]));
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

#[tokio::test]
async fn parallel_subgraph_sends_resume_distinct_interrupt_ids() {
    let saver = Arc::new(MemorySaver::new());
    let child = StateGraph::<NestedState>::new()
        .add_node("ask", |ctx, _state| {
            let answer = ctx.interrupt(json!("go?"))?;
            Ok(NodeOutput::update("log", json!(answer)))
        })
        .add_edge(START, "ask")
        .add_edge("ask", END)
        .compile(CompileOptions::new())
        .expect("compile asking child");

    let parent = StateGraph::<NestedState>::new()
        .add_subgraph("child", child)
        .add_conditional_edges(START, |_state| {
            Next::sends([
                Send::new("child", json!({ "n": 1 })),
                Send::new("child", json!({ "n": 2 })),
            ])
        })
        .add_edge("child", END)
        .compile(CompileOptions::new().with_checkpointer(saver))
        .expect("compile parent");

    let config = RunnableConfig::new().with_thread_id("subgraph-parallel-asks");
    let paused = parent
        .invoke(json!({ "n": 0, "log": [] }), &config)
        .await
        .expect("parallel subgraph pause");
    let interrupts = paused[INTERRUPT].as_array().expect("interrupt list");
    assert_eq!(interrupts.len(), 2);
    let first_id = interrupts[0]["id"].as_str().expect("first id").to_owned();
    let second_id = interrupts[1]["id"].as_str().expect("second id").to_owned();
    assert_ne!(first_id, second_id);

    let mut answers = std::collections::BTreeMap::new();
    answers.insert(first_id, json!("left"));
    answers.insert(second_id, json!("right"));
    let done = parent
        .invoke(Command::resume(Resume::by_id(answers)), &config)
        .await
        .expect("resume both subgraph interrupts");
    assert!(done.get(INTERRUPT).is_none());
    let log = done["log"].as_array().expect("log");
    assert_eq!(log.len(), 2);
    assert!(log.contains(&json!("left")));
    assert!(log.contains(&json!("right")));
}
