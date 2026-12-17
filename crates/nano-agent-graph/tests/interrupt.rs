use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_agent_checkpoint::MemorySaver;
use nano_agent_engine::NodeOutput;
use nano_agent_graph::{CompileOptions, GraphState, StateGraph, StateSchema};
use nano_agent_types::constants::{END, INTERRUPT, START};
use nano_agent_types::{Command, ErrorCode, NodeId, Resume, RunnableConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct GateState {
    approved: bool,
    value: i64,
    steps: Vec<String>,
}

impl GraphState for GateState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<bool>("approved")
            .last_value::<i64>("value")
            .topic::<String>("steps", true)
    }
}

#[tokio::test]
async fn interrupt_before_pauses_and_resumes_after_update_state() {
    let saver = Arc::new(MemorySaver::new());
    let gated_runs = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&gated_runs);
    let compiled = StateGraph::<GateState>::new()
        .add_node("prepare", |_ctx, state| {
            Ok(NodeOutput::new()
                .with_update("value", json!(state.value + 1))
                .with_update("steps", json!("prepare")))
        })
        .add_node("gated", move |_ctx, state| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(NodeOutput::new()
                .with_update("value", json!(state.value * 2))
                .with_update("steps", json!("gated")))
        })
        .add_edge(START, "prepare")
        .add_edge("prepare", "gated")
        .add_edge("gated", END)
        .compile(
            CompileOptions::new()
                .with_checkpointer(saver)
                .with_interrupt_before([NodeId::new("gated")]),
        )
        .expect("valid interrupt_before graph");
    let config = RunnableConfig::new().with_thread_id("before-thread");

    let paused = compiled
        .invoke(json!({ "value": 1 }), &config)
        .await
        .expect("pauses before gated");
    assert_eq!(paused[INTERRUPT].as_array().map(Vec::len), Some(1));
    assert_eq!(
        paused[INTERRUPT][0]["value"]["type"],
        json!("interrupt_before")
    );
    assert_eq!(paused[INTERRUPT][0]["value"]["node"], json!("gated"));
    assert_eq!(paused["value"], json!(2));
    assert_eq!(paused["steps"], json!(["prepare"]));
    assert_eq!(gated_runs.load(Ordering::SeqCst), 0);

    let snapshot = compiled.get_state(&config).await.expect("paused snapshot");
    assert_eq!(snapshot.next, vec![NodeId::new("gated")]);
    assert_eq!(snapshot.interrupts.len(), 1);
    assert_eq!(snapshot.tasks.len(), 1);
    assert_eq!(snapshot.tasks[0].name, NodeId::new("gated"));
    assert_eq!(snapshot.tasks[0].interrupts.len(), 1);

    let updated = compiled
        .update_state(&config, json!({ "approved": true, "value": 10 }))
        .await
        .expect("update state");
    let updated_snapshot = compiled
        .get_state(&updated)
        .await
        .expect("updated snapshot");
    assert_eq!(updated_snapshot.values["value"], json!(10));
    assert_eq!(updated_snapshot.next, vec![NodeId::new("gated")]);
    assert_eq!(updated_snapshot.interrupts.len(), 1);
    assert_eq!(gated_runs.load(Ordering::SeqCst), 0);

    let done = compiled
        .invoke(Value::Null, &updated)
        .await
        .expect("resume after update");
    assert!(done.get(INTERRUPT).is_none());
    assert_eq!(done["approved"], json!(true));
    assert_eq!(done["value"], json!(20));
    assert_eq!(done["steps"], json!(["prepare", "gated"]));
    assert_eq!(gated_runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn interrupt_after_pauses_and_resumes_without_rerunning() {
    let saver = Arc::new(MemorySaver::new());
    let first_runs = Arc::new(AtomicUsize::new(0));
    let second_runs = Arc::new(AtomicUsize::new(0));
    let first_counter = Arc::clone(&first_runs);
    let second_counter = Arc::clone(&second_runs);
    let compiled = StateGraph::<GateState>::new()
        .add_node("first", move |_ctx, state| {
            first_counter.fetch_add(1, Ordering::SeqCst);
            Ok(NodeOutput::new()
                .with_update("value", json!(state.value + 1))
                .with_update("steps", json!("first")))
        })
        .add_node("second", move |_ctx, state| {
            second_counter.fetch_add(1, Ordering::SeqCst);
            Ok(NodeOutput::new()
                .with_update("value", json!(state.value * 3))
                .with_update("steps", json!("second")))
        })
        .add_edge(START, "first")
        .add_edge("first", "second")
        .add_edge("second", END)
        .compile(
            CompileOptions::new()
                .with_checkpointer(saver)
                .with_interrupt_after(["first"]),
        )
        .expect("valid interrupt_after graph");
    let config = RunnableConfig::new().with_thread_id("after-thread");

    let paused = compiled
        .invoke(json!({ "value": 2 }), &config)
        .await
        .expect("pauses after first");
    assert_eq!(paused[INTERRUPT].as_array().map(Vec::len), Some(1));
    assert_eq!(
        paused[INTERRUPT][0]["value"]["type"],
        json!("interrupt_after")
    );
    assert_eq!(paused[INTERRUPT][0]["value"]["node"], json!("first"));
    assert_eq!(paused["value"], json!(3));
    assert_eq!(paused["steps"], json!(["first"]));
    assert_eq!(first_runs.load(Ordering::SeqCst), 1);
    assert_eq!(second_runs.load(Ordering::SeqCst), 0);

    let snapshot = compiled.get_state(&config).await.expect("paused snapshot");
    assert_eq!(snapshot.next, vec![NodeId::new("second")]);
    assert_eq!(snapshot.interrupts.len(), 1);

    let done = compiled
        .invoke(Value::Null, &config)
        .await
        .expect("continues after interrupt_after");
    assert!(done.get(INTERRUPT).is_none());
    assert_eq!(done["value"], json!(9));
    assert_eq!(done["steps"], json!(["first", "second"]));
    assert_eq!(first_runs.load(Ordering::SeqCst), 1);
    assert_eq!(second_runs.load(Ordering::SeqCst), 1);
}

#[test]
fn compile_rejects_unknown_boundary_nodes() {
    let graph = || {
        StateGraph::<GateState>::new()
            .add_node("only", |_ctx, _state| Ok(NodeOutput::new()))
            .add_edge(START, "only")
            .add_edge("only", END)
    };
    let error = graph()
        .compile(CompileOptions::new().with_interrupt_before(["ghost"]))
        .expect_err("unknown interrupt_before node");
    assert_eq!(error.error_code(), ErrorCode::InvalidGraph);
    assert!(error.to_string().contains("interrupt_before"));
    assert!(error.to_string().contains("ghost"));
    let error = graph()
        .compile(CompileOptions::new().with_interrupt_after(["ghost"]))
        .expect_err("unknown interrupt_after node");
    assert_eq!(error.error_code(), ErrorCode::InvalidGraph);
    assert!(error.to_string().contains("interrupt_after"));
}

#[tokio::test]
async fn boundary_interrupt_without_checkpointer_is_rejected() {
    let compiled = StateGraph::<GateState>::new()
        .add_node("only", |_ctx, _state| Ok(NodeOutput::new()))
        .add_edge(START, "only")
        .add_edge("only", END)
        .compile(CompileOptions::new().with_interrupt_before(["only"]))
        .expect("compiles without checkpointer");
    let error = compiled
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect_err("boundary interrupt requires checkpointer");
    assert_eq!(error.error_code(), ErrorCode::InvalidGraph);
    assert!(error.to_string().contains("checkpointer"));
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct AnswerState {
    answer: String,
    log: Vec<String>,
}

impl GraphState for AnswerState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<String>("answer")
            .topic::<String>("log", true)
    }
}

#[tokio::test]
async fn compiled_graph_resumes_typed_interrupt_with_command() {
    let saver = Arc::new(MemorySaver::new());
    let compiled = StateGraph::<AnswerState>::new()
        .add_node("ask", |ctx, _state| {
            let answer = ctx.interrupt(json!({ "question": "name?" }))?;
            Ok(NodeOutput::new()
                .with_update("answer", answer)
                .with_update("log", json!("asked")))
        })
        .add_edge(START, "ask")
        .add_edge("ask", END)
        .compile(CompileOptions::new().with_checkpointer(saver))
        .expect("valid ask graph");
    let config = RunnableConfig::new().with_thread_id("typed-ask");

    let paused = compiled
        .invoke(json!({}), &config)
        .await
        .expect("pauses inside node");
    assert_eq!(paused[INTERRUPT][0]["value"]["question"], json!("name?"));
    let id = paused[INTERRUPT][0]["id"]
        .as_str()
        .expect("interrupt id")
        .to_owned();

    let mut answers = BTreeMap::new();
    answers.insert(id, json!("Ada"));
    let done = compiled
        .invoke(Command::resume(Resume::by_id(answers)), &config)
        .await
        .expect("resumes command");
    assert!(done.get(INTERRUPT).is_none());
    assert_eq!(done["answer"], json!("Ada"));
    assert_eq!(done["log"], json!(["asked"]));
}
