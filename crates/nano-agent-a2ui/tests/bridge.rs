//! End-to-end: a node renders an approval surface, pauses, and resumes
//! from a renderer `action` — without re-emitting `createSurface` on replay.

use std::sync::Arc;

use nano_agent_a2ui::{
    Action, SurfaceBuilder, action_to_command_for_interrupt, bind_interrupt, outbound_messages,
    request_approval_ui,
};
use nano_agent_checkpoint::MemorySaver;
use nano_agent_engine::NodeOutput;
use nano_agent_graph::{CompileOptions, GraphState, StateGraph, StateSchema};
use nano_agent_stream::StreamMode;
use nano_agent_types::constants::INTERRUPT;
use nano_agent_types::{Interrupt, RunnableConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct ApprovalState {
    request: String,
    approved: bool,
}

impl GraphState for ApprovalState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<String>("request")
            .last_value::<bool>("approved")
    }
}

fn approval_messages() -> Vec<nano_agent_a2ui::AgentMessage> {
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
        );
    vec![surface.create_surface()]
}

#[tokio::test]
async fn approval_surface_pauses_and_resumes_from_action() {
    let compiled = StateGraph::<ApprovalState>::new()
        .add_node("review", |ctx, state| {
            let approved = request_approval_ui(
                ctx,
                "approval:deploy",
                &approval_messages(),
                format!("approve `{}`?", state.request),
            )?;
            Ok(NodeOutput::update("approved", json!(approved)))
        })
        .add_edge(nano_agent_types::START, "review")
        .add_edge("review", nano_agent_types::END)
        .compile(CompileOptions::new().with_checkpointer(Arc::new(MemorySaver::new())))
        .expect("compile");

    let config = RunnableConfig::new().with_thread_id("approval-thread");
    let (parts, paused) = compiled
        .stream(
            json!({ "request": "deploy" }),
            &config,
            [StreamMode::Custom, StreamMode::Values],
        )
        .await
        .expect("stream")
        .collect()
        .await
        .expect("collect");

    // The renderer receives exactly one createSurface for the approval card.
    let sent: Vec<_> = parts.iter().flat_map(outbound_messages).collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(matches!(
        sent[0],
        nano_agent_a2ui::AgentMessage::CreateSurface(_)
    ));

    // The pending interrupt names the surface; bind and answer it.
    let pending: Interrupt =
        serde_json::from_value(paused[INTERRUPT][0].clone()).expect("interrupt payload");
    assert_eq!(pending.value["surfaceId"], json!("approval:deploy"));
    let registry = nano_agent_a2ui::SurfaceRegistry::new();
    assert!(bind_interrupt(&registry, &pending));
    assert_eq!(
        registry.interrupt_for_surface("approval:deploy").as_deref(),
        Some(pending.id.as_str())
    );

    let action = Action {
        name: "approve".into(),
        surface_id: "approval:deploy".into(),
        source_component_id: "approve_btn".into(),
        timestamp: "2026-12-18T00:00:00Z".into(),
        context: json!({ "approved": true })
            .as_object()
            .expect("object")
            .clone(),
        user_message: Some("Approved".into()),
        metadata: None,
    };
    let command = action_to_command_for_interrupt(&action, &pending).expect("resume command");

    let (parts, finished) = compiled
        .stream(command, &config, [StreamMode::Custom, StreamMode::Values])
        .await
        .expect("resume stream")
        .collect()
        .await
        .expect("collect resume");
    assert_eq!(finished["approved"], json!(true));
    assert!(finished.get(INTERRUPT).is_none());

    // Replay after resume must not re-emit createSurface for the same surface.
    let resent: Vec<_> = parts.iter().flat_map(outbound_messages).collect();
    assert!(
        resent.is_empty(),
        "replayed node re-emitted A2UI messages: {resent:?}"
    );
    let _: Value = finished;
}
