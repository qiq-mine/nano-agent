//! Worker node invoking a child chat loop with invoke_once.

use nano_harness::engine::NodeOutput;
use nano_harness::graph::{GraphState, StateGraph, StateSchema};
use nano_harness::prebuilt::{
    ChatLoop, ChatState, FnModel, Message, ToolRegistry, invoke_once, nested_node_error,
};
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
}

impl GraphState for TeamState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<String>("task")
            .last_value::<String>("plan")
            .last_value::<String>("work")
            .last_value::<String>("review")
    }
}

#[tokio::main]
async fn main() -> nano_harness::types::Result<()> {
    let worker = ChatLoop::new(
        FnModel::new(|messages: &[Message]| {
            let task = messages
                .iter()
                .rev()
                .find_map(Message::text)
                .unwrap_or("task");
            Ok(Message::assistant(format!("worked on {task}")))
        }),
        ToolRegistry::new(),
    )
    .compile(Default::default())?;

    let compiled = StateGraph::<TeamState>::new()
        .add_node("planner", |_ctx, state| {
            Ok(NodeOutput::update(
                "plan",
                json!(format!("plan for {}", state.task)),
            ))
        })
        .add_async_node("worker", {
            let worker = worker.clone();
            move |ctx, state| {
                let worker = worker.clone();
                let ctx = ctx.clone();
                async move {
                    let output = invoke_once(
                        &worker,
                        json!({ "messages": [Message::user(state.plan.clone())] }),
                        ctx.config(),
                    )
                    .await
                    .map_err(nested_node_error)?;
                    let chat: ChatState = serde_json::from_value(output).map_err(|error| {
                        nano_harness::engine::NodeError::failed(error.to_string())
                    })?;
                    let text = chat
                        .messages
                        .iter()
                        .rev()
                        .find_map(Message::text)
                        .unwrap_or_default()
                        .to_owned();
                    Ok(NodeOutput::update("work", json!(text)))
                }
            }
        })
        .add_node("reviewer", |_ctx, state| {
            Ok(NodeOutput::update(
                "review",
                json!(format!("reviewed {}", state.work)),
            ))
        })
        .add_sequence(["planner", "worker", "reviewer"])
        .add_edge(START, "planner")
        .add_edge("reviewer", END)
        .compile(Default::default())?;

    let output = compiled
        .invoke(json!({ "task": "write a note" }), &RunnableConfig::new())
        .await?;
    println!("{output}");
    assert_eq!(output["work"], json!("worked on plan for write a note"));
    Ok(())
}
