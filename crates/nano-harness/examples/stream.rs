//! Streams updates, values, and custom events from a small state graph.

use nano_harness::engine::NodeOutput;
use nano_harness::graph::{CompileOptions, GraphState, StateGraph, StateSchema};
use nano_harness::stream::{StreamMode, StreamPart};
use nano_harness::types::RunnableConfig;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct CounterState {
    value: i64,
}

impl GraphState for CounterState {
    fn schema() -> StateSchema {
        StateSchema::new().last_value::<i64>("value")
    }
}

#[tokio::main]
async fn main() -> nano_harness::types::Result<()> {
    let compiled = StateGraph::<CounterState>::new()
        .add_node("double", |_ctx, state| {
            Ok(NodeOutput::update("value", json!(state.value * 2)))
        })
        .add_node("add_one", |ctx, state| {
            ctx.writer().send(json!({ "stage": "add_one" }));
            Ok(NodeOutput::update("value", json!(state.value + 1)))
        })
        .add_sequence(["double", "add_one"])
        .set_entry_point("double")
        .set_finish_point("add_one")
        .compile(CompileOptions::new())?;

    let config = RunnableConfig::new();
    let input = json!({ "value": 3 });
    let (parts, final_state) = compiled
        .stream(
            input.clone(),
            &config,
            [StreamMode::Updates, StreamMode::Values, StreamMode::Custom],
        )
        .await?
        .collect()
        .await?;

    for part in &parts {
        match part {
            StreamPart::Values { data, .. } => println!("values: {data}"),
            StreamPart::Updates { data, .. } => println!("updates: {data:?}"),
            StreamPart::Custom { data, .. } => println!("custom: {data}"),
            other => println!("{}: {other:?}", other.mode()),
        }
    }

    let invoked = compiled.invoke(input, &config).await?;
    assert_eq!(final_state, invoked);
    println!("final: {final_state}");
    Ok(())
}
