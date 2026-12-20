//! Planner, worker, and reviewer as nodes on one state graph.

use nano_harness::engine::NodeOutput;
use nano_harness::graph::{GraphState, StateGraph, StateSchema};
use nano_harness::types::{END, RunnableConfig, START};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct TeamState {
    task: String,
    plan: String,
    work: String,
    review: String,
    log: Vec<String>,
}

impl GraphState for TeamState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<String>("task")
            .last_value::<String>("plan")
            .last_value::<String>("work")
            .last_value::<String>("review")
            .topic::<String>("log", true)
    }
}

#[tokio::main]
async fn main() -> nano_harness::types::Result<()> {
    let compiled = StateGraph::<TeamState>::new()
        .add_node("planner", |_ctx, state| {
            Ok(
                NodeOutput::update("plan", json!(format!("split `{}`", state.task)))
                    .with_update("log", json!("planner")),
            )
        })
        .add_node("worker", |_ctx, state| {
            Ok(
                NodeOutput::update("work", json!(format!("did {}", state.plan)))
                    .with_update("log", json!("worker")),
            )
        })
        .add_node("reviewer", |_ctx, state| {
            Ok(
                NodeOutput::update("review", json!(format!("ok: {}", state.work)))
                    .with_update("log", json!("reviewer")),
            )
        })
        .add_sequence(["planner", "worker", "reviewer"])
        .add_edge(START, "planner")
        .add_edge("reviewer", END)
        .compile(Default::default())?;

    let output = compiled
        .invoke(json!({ "task": "write a note" }), &RunnableConfig::new())
        .await?;
    println!("{output}");
    assert_eq!(output["log"], json!(["planner", "worker", "reviewer"]));
    Ok(())
}
