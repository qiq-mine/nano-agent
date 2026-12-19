//! End-to-end: a node renders an approval surface, pauses, and resumes
//! from a renderer `action` — without re-emitting `createSurface` on replay.

use std::sync::Arc;

use nano_agent_a2ui::{
    Action, AgentMessage, BridgeError, Catalog, Component, SurfaceBuilder,
    action_to_command_for_interrupt, action_to_command_for_interrupt_with_metadata, ask_ui,
    ask_ui_with_schema, bind_interrupt, emit_parsed_node, outbound_messages, request_approval_ui,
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

    // The pending interrupt names the surface, declares the expected action,
    // and carries the default approval response schema.
    let pending: Interrupt =
        serde_json::from_value(paused[INTERRUPT][0].clone()).expect("interrupt payload");
    assert_eq!(pending.value["surfaceId"], json!("approval:deploy"));
    assert_eq!(
        pending.value["expectedActions"],
        json!([{ "name": "approve", "sourceComponentId": "approve_btn" }])
    );
    assert!(pending.response_schema.is_some());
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
        catalog_id: None,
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct TwoStepState {
    first: Value,
    second: Value,
}

impl GraphState for TwoStepState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<Value>("first")
            .last_value::<Value>("second")
    }
}

fn action_for(surface: &str, context: Value) -> Action {
    Action {
        name: "continue".into(),
        surface_id: surface.into(),
        source_component_id: "btn".into(),
        catalog_id: None,
        timestamp: "2026-12-18T00:00:00Z".into(),
        context: context.as_object().cloned().unwrap_or_default(),
        user_message: None,
        metadata: None,
    }
}

#[tokio::test]
async fn sequential_ask_ui_calls_emit_only_unanswered_surfaces_on_replay() {
    let compiled = StateGraph::<TwoStepState>::new()
        .add_node("two_step", |ctx, _state| {
            let first = ask_ui(
                ctx,
                "step:one",
                &[AgentMessage::update_components(
                    "step:one",
                    vec![Component::new("root", "Text").with("text", "one")],
                )],
                json!({ "step": 1 }),
            )?;
            let second = ask_ui(
                ctx,
                "step:two",
                &[AgentMessage::update_components(
                    "step:two",
                    vec![Component::new("root", "Text").with("text", "two")],
                )],
                json!({ "step": 2 }),
            )?;
            Ok(NodeOutput::new()
                .with_update("first", first)
                .with_update("second", second))
        })
        .add_edge(nano_agent_types::START, "two_step")
        .add_edge("two_step", nano_agent_types::END)
        .compile(CompileOptions::new().with_checkpointer(Arc::new(MemorySaver::new())))
        .expect("compile");

    let config = RunnableConfig::new().with_thread_id("two-step-thread");
    let modes = [StreamMode::Custom, StreamMode::Values];

    let (parts1, paused1) = compiled
        .stream(json!({}), &config, modes)
        .await
        .expect("first stream")
        .collect()
        .await
        .expect("collect first");
    let sent1: Vec<_> = parts1.iter().flat_map(outbound_messages).collect();
    assert_eq!(sent1.len(), 1, "{sent1:?}");
    assert_eq!(sent1[0].surface_id(), Some("step:one"));
    let interrupt1: Interrupt =
        serde_json::from_value(paused1[INTERRUPT][0].clone()).expect("interrupt 1");
    assert!(interrupt1.response_schema.is_none());

    let command1 = action_to_command_for_interrupt(
        &action_for("step:one", json!({ "answer": "one" })),
        &interrupt1,
    )
    .expect("resume first");
    let (parts2, paused2) = compiled
        .stream(command1, &config, modes)
        .await
        .expect("second stream")
        .collect()
        .await
        .expect("collect second");
    let sent2: Vec<_> = parts2.iter().flat_map(outbound_messages).collect();
    assert_eq!(
        sent2.len(),
        1,
        "replay must skip answered call 0 but emit call 1: {sent2:?}"
    );
    assert_eq!(sent2[0].surface_id(), Some("step:two"));
    let interrupt2: Interrupt =
        serde_json::from_value(paused2[INTERRUPT][0].clone()).expect("interrupt 2");
    assert_ne!(interrupt1.id, interrupt2.id);

    let command2 = action_to_command_for_interrupt(
        &action_for("step:two", json!({ "answer": "two" })),
        &interrupt2,
    )
    .expect("resume second");
    let (parts3, finished) = compiled
        .stream(command2, &config, modes)
        .await
        .expect("third stream")
        .collect()
        .await
        .expect("collect third");
    let sent3: Vec<_> = parts3.iter().flat_map(outbound_messages).collect();
    assert!(sent3.is_empty(), "both calls answered: {sent3:?}");
    assert_eq!(finished["first"], json!({ "answer": "one" }));
    assert_eq!(finished["second"], json!({ "answer": "two" }));
}

#[tokio::test]
async fn ask_ui_and_emit_parsed_fail_when_delivery_is_disabled() {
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
        .compile(CompileOptions::new())
        .expect("compile");
    let config = RunnableConfig::new().with_thread_id("disabled-stream");
    let error = compiled
        .stream(
            json!({ "request": "deploy" }),
            &config,
            [StreamMode::Values],
        )
        .await
        .expect("stream handle")
        .collect()
        .await
        .expect_err("missing A2UI transport must fail the node before pausing");
    assert!(error.to_string().contains("not enabled"), "{error}");

    let emit_compiled = StateGraph::<ApprovalState>::new()
        .add_node("emit", |ctx, _state| {
            let text = r#"{"version":"1.0","updateComponents":{"surfaceId":"s","components":[{"id":"root","component":"Text","text":"hi"}]}}"#;
            let count = emit_parsed_node(ctx, text, &Catalog::basic())?;
            Ok(NodeOutput::update("approved", json!(count == 1)))
        })
        .add_edge(nano_agent_types::START, "emit")
        .add_edge("emit", nano_agent_types::END)
        .compile(CompileOptions::new())
        .expect("compile emit");
    let error = emit_compiled
        .stream(json!({}), &config, [StreamMode::Values])
        .await
        .expect("stream handle")
        .collect()
        .await
        .expect_err("emit without transport must fail");
    assert!(error.to_string().contains("not enabled"), "{error}");
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct FormState {
    answer: Value,
}

impl GraphState for FormState {
    fn schema() -> StateSchema {
        StateSchema::new().last_value::<Value>("answer")
    }
}

#[tokio::test]
async fn ask_ui_with_schema_validates_and_metadata_resume_carries_action() {
    let compiled = StateGraph::<FormState>::new()
        .add_node("ask", |ctx, _state| {
            let answer = ask_ui_with_schema(
                ctx,
                "form:one",
                &[AgentMessage::update_components(
                    "form:one",
                    vec![Component::new("root", "Text").with("text", "fill")],
                )],
                json!({ "kind": "form" }),
                json!({
                    "type": "object",
                    "required": ["name"],
                    "properties": { "name": { "type": "string", "minLength": 1 } }
                }),
            )?;
            Ok(NodeOutput::update("answer", answer))
        })
        .add_edge(nano_agent_types::START, "ask")
        .add_edge("ask", nano_agent_types::END)
        .compile(CompileOptions::new().with_checkpointer(Arc::new(MemorySaver::new())))
        .expect("compile");

    let config = RunnableConfig::new().with_thread_id("schema-form-thread");
    let (_parts, paused) = compiled
        .stream(json!({}), &config, [StreamMode::Custom, StreamMode::Values])
        .await
        .expect("stream")
        .collect()
        .await
        .expect("collect");
    let pending: Interrupt =
        serde_json::from_value(paused[INTERRUPT][0].clone()).expect("interrupt");
    assert!(pending.response_schema.is_some());

    let mut action = Action {
        name: "submit".into(),
        surface_id: "form:one".into(),
        source_component_id: "root".into(),
        catalog_id: None,
        timestamp: "2026-12-18T00:00:00Z".into(),
        context: json!({ "name": 7 }).as_object().cloned().expect("object"),
        user_message: None,
        metadata: None,
    };
    assert!(matches!(
        action_to_command_for_interrupt_with_metadata(&action, &pending),
        Err(BridgeError::Schema(_))
    ));

    action.context = json!({ "name": "Ada" })
        .as_object()
        .cloned()
        .expect("object");
    action.user_message = Some("Ada".into());
    let command = action_to_command_for_interrupt_with_metadata(&action, &pending)
        .expect("metadata resume command");
    let (_parts, finished) = compiled
        .stream(command, &config, [StreamMode::Custom, StreamMode::Values])
        .await
        .expect("resume")
        .collect()
        .await
        .expect("collect resume");
    assert_eq!(finished["answer"]["context"], json!({ "name": "Ada" }));
    assert_eq!(finished["answer"]["action"]["name"], json!("submit"));
    assert_eq!(
        finished["answer"]["action"]["sourceComponentId"],
        json!("root")
    );
    assert_eq!(
        finished["answer"]["action"]["timestamp"],
        json!("2026-12-18T00:00:00Z")
    );
    assert_eq!(finished["answer"]["action"]["userMessage"], json!("Ada"));
}
