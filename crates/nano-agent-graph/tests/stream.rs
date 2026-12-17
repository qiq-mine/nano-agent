use nano_agent_engine::NodeOutput;
use nano_agent_graph::{CompileOptions, GraphState, StateGraph, StateSchema};
use nano_agent_stream::{StreamMode, StreamPart};
use nano_agent_types::RunnableConfig;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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

#[tokio::test]
async fn compiled_graph_streams_updates_and_values_matching_invoke() {
    let compiled = StateGraph::<CounterState>::new()
        .add_node("double", |_ctx, state| {
            Ok(NodeOutput::update("value", json!(state.value * 2)))
        })
        .add_node("add_one", |_ctx, state| {
            Ok(NodeOutput::update("value", json!(state.value + 1)))
        })
        .add_sequence(["double", "add_one"])
        .set_entry_point("double")
        .set_finish_point("add_one")
        .compile(CompileOptions::new())
        .expect("valid compiled graph");

    let config = RunnableConfig::new();
    let input = json!({ "value": 3 });
    let invoked = compiled
        .invoke(input.clone(), &config)
        .await
        .expect("invoke");
    let handle = compiled
        .stream(input, &config, [StreamMode::Updates, StreamMode::Values])
        .await
        .expect("stream");
    let (parts, final_state) = handle.collect().await.expect("collect");
    assert_eq!(final_state, invoked);

    let modes: Vec<StreamMode> = parts.iter().map(StreamPart::mode).collect();
    assert_eq!(
        modes,
        vec![
            StreamMode::Values,
            StreamMode::Updates,
            StreamMode::Values,
            StreamMode::Updates,
            StreamMode::Values,
        ]
    );
    let values: Vec<&Value> = parts
        .iter()
        .filter_map(|part| match part {
            StreamPart::Values { data, .. } => Some(data),
            _ => None,
        })
        .collect();
    assert_eq!(
        values,
        vec![
            &json!({ "value": 3 }),
            &json!({ "value": 6 }),
            &json!({ "value": 7 }),
        ]
    );
    assert_eq!(values.last().copied(), Some(&invoked));
}
