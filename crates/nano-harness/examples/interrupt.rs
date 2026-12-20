//! Pauses a graph for human input and resumes it with commands and state updates.

use std::sync::Arc;

use nano_harness::checkpoint::MemorySaver;
use nano_harness::engine::NodeOutput;
use nano_harness::graph::{CompileOptions, GraphState, StateGraph, StateSchema};
use nano_harness::types::constants::{END, INTERRUPT, START};
use nano_harness::types::{Command, Resume, RunnableConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct ApprovalState {
    request: String,
    approved: bool,
    audit: Vec<String>,
}

impl GraphState for ApprovalState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<String>("request")
            .last_value::<bool>("approved")
            .topic::<String>("audit", true)
    }
}

#[tokio::main]
async fn main() -> nano_harness::types::Result<()> {
    let saver = Arc::new(MemorySaver::new());
    let compiled = StateGraph::<ApprovalState>::new()
        .add_node("review", |ctx, state| {
            let answer = ctx.interrupt(json!({
                "question": format!("approve `{}`?", state.request)
            }))?;
            Ok(NodeOutput::new()
                .with_update("approved", json!(answer.as_bool().unwrap_or(false)))
                .with_update("audit", json!("reviewed")))
        })
        .add_node("finalize", |_ctx, state| {
            Ok(NodeOutput::update(
                "audit",
                json!(if state.approved {
                    "approved"
                } else {
                    "rejected"
                }),
            ))
        })
        .add_edge(START, "review")
        .add_edge("review", "finalize")
        .add_edge("finalize", END)
        .compile(
            CompileOptions::new()
                .with_checkpointer(saver)
                .with_interrupt_before(["finalize"]),
        )?;

    let config = RunnableConfig::new().with_thread_id("approval-demo");
    let paused = compiled
        .invoke(json!({ "request": "deploy" }), &config)
        .await?;
    assert_eq!(
        paused[INTERRUPT][0]["value"]["question"],
        json!("approve `deploy`?")
    );
    println!("question: {}", paused[INTERRUPT]);

    let after_review = compiled
        .invoke(Command::resume(Resume::single(json!(true))), &config)
        .await?;
    assert!(after_review.get(INTERRUPT).is_none());
    let paused_before_finalize = compiled.get_state(&config).await?;
    assert_eq!(
        paused_before_finalize.next,
        vec![nano_harness::types::NodeId::new("finalize")]
    );
    println!("paused before finalize: {:?}", paused_before_finalize.next);

    let updated = compiled
        .update_state(&config, json!({ "request": "deploy-v2" }))
        .await?;
    let final_state = compiled.invoke(Value::Null, &updated).await?;
    assert!(final_state.get(INTERRUPT).is_none());
    assert_eq!(final_state["request"], json!("deploy-v2"));
    assert_eq!(final_state["approved"], json!(true));
    assert_eq!(final_state["audit"], json!(["reviewed", "approved"]));
    println!("final: {final_state}");
    Ok(())
}
