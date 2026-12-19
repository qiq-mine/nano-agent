//! Approval card over A2UI: a node renders a surface, pauses on an
//! interrupt, and resumes from the renderer's `action`.
//!
//! The transport is simulated in-process: streamed messages are printed
//! as they would be sent to a renderer (e.g. as SSE lines), and the
//! answering action is constructed the way a renderer would resolve the
//! button's `action.event.context` from its local data model.
//!
//! Run with: `cargo run -p nano-agent-a2ui --example approval_card`

use std::sync::Arc;

use nano_agent_a2ui::{
    Action, AgentMessage, SurfaceBuilder, SurfaceRegistry, action_to_command_for_interrupt,
    bind_interrupt, outbound_messages, request_approval_ui,
};
use nano_agent_checkpoint::MemorySaver;
use nano_agent_engine::NodeOutput;
use nano_agent_graph::{CompileOptions, GraphState, StateGraph, StateSchema};
use nano_agent_stream::StreamMode;
use nano_agent_types::constants::INTERRUPT;
use nano_agent_types::{END, Interrupt, RunnableConfig, START};
use serde::{Deserialize, Serialize};
use serde_json::json;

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

fn approval_surface() -> Vec<AgentMessage> {
    let surface = SurfaceBuilder::new("approval:deploy")
        .basic_catalog()
        .column("root", vec!["title".into(), "approve_btn".into()])
        .text("title", "Approve deployment?")
        .text("approve_btn_label", "Approve")
        .button(
            "approve_btn",
            "approve_btn_label",
            "approve",
            json!({ "approved": true })
                .as_object()
                .expect("object")
                .clone(),
        )
        .data("prompt", "deploy main to production");
    vec![surface.create_surface()]
}

#[tokio::main]
async fn main() -> nano_agent_types::Result<()> {
    let compiled = StateGraph::<ApprovalState>::new()
        .add_node("review", |ctx, state| {
            // Renders the card, then pauses. On resume the node replays;
            // request_approval_ui suppresses re-emitting only the answered
            // interrupt call, so a later ask_ui in the same node still emits.
            let approved = request_approval_ui(
                ctx,
                "approval:deploy",
                &approval_surface(),
                format!("approve `{}`?", state.request),
            )?;
            Ok(NodeOutput::new()
                .with_update("approved", json!(approved))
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
        .compile(CompileOptions::new().with_checkpointer(Arc::new(MemorySaver::new())))?;

    let config = RunnableConfig::new().with_thread_id("approval-card-demo");
    let registry = SurfaceRegistry::new();
    let modes = [StreamMode::A2ui, StreamMode::Values];

    // First run: the graph renders the card and pauses on the interrupt.
    let (parts, paused) = compiled
        .stream(json!({ "request": "deploy" }), &config, modes)
        .await?
        .collect()
        .await?;
    for message in parts.iter().flat_map(outbound_messages) {
        println!("a2ui> {}", serde_json::to_string(&message)?);
    }
    let pending: Interrupt =
        serde_json::from_value(paused[INTERRUPT][0].clone()).expect("interrupt payload");
    assert!(bind_interrupt(&registry, &pending));
    println!(
        "paused: surface={} interrupt={}",
        pending.value["surfaceId"], pending.id
    );

    // The renderer resolves the button context and sends back an action.
    let action = Action {
        name: "approve".into(),
        surface_id: "approval:deploy".into(),
        source_component_id: "approve_btn".into(),
        catalog_id: None,
        timestamp: "2026-12-18T00:00:00Z".into(),
        context: json!({ "approved": true })
            .as_object()
            .expect("object")
            .clone(),
        user_message: Some("Approved deployment".into()),
        metadata: None,
    };
    let command = action_to_command_for_interrupt(&action, &pending).expect("resume command");

    // Resume: the replayed node answers from the action context directly.
    let (parts, finished) = compiled
        .stream(command, &config, modes)
        .await?
        .collect()
        .await?;
    for message in parts.iter().flat_map(outbound_messages) {
        println!("a2ui> {}", serde_json::to_string(&message)?);
    }
    assert_eq!(finished["approved"], json!(true));
    assert_eq!(finished["audit"], json!(["reviewed", "approved"]));
    println!("final: {finished}");
    Ok(())
}
