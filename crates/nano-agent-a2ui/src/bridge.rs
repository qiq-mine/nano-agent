//! Bridge between nano-agent streaming/interrupts and A2UI messages.
//!
//! Outbound, agent messages ride the existing `custom` stream (or the
//! native `a2ui` stream when enabled): a node calls [`send`] / [`ask_ui`],
//! and a transport drains [`outbound_messages`] / [`translate`] from the
//! stream handle and forwards each envelope to the renderer (e.g. as SSE
//! lines). Inbound, a transport turns a renderer `action` into a resume
//! [`Command`] with [`action_to_command_for_interrupt`].
//!
//! The bounded stream channel rejects events when full. Critical paths
//! (`ask_ui`, `request_approval_ui`, `render`, and `emit_parsed`) use the
//! fallible [`try_send`] family and fail the node instead of silently
//! pausing a renderer that never received the surface; transports should
//! still drain promptly.

use nano_agent_engine::{NodeContext, NodeError, NodeResult};
use nano_agent_prebuilt::interrupt::approval_answer;
use nano_agent_stream::StreamSendError;
use nano_agent_types::{Command, Interrupt, Resume, StreamMode, StreamPart};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::catalog::{ValidationError, validate_against_schema};
use crate::messages::{Action, AgentMessage};
use crate::registry::SurfaceRegistry;

/// Error returned when a renderer action cannot resume an interrupt.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum BridgeError {
    /// The action's surface does not match the interrupt's surface.
    #[error("action surface {actual} does not match interrupt surface {expected}")]
    SurfaceMismatch {
        /// Surface id named by the interrupt payload.
        expected: String,
        /// Surface id carried by the action.
        actual: String,
    },
    /// The action context violated the interrupt's response schema.
    #[error(transparent)]
    Schema(#[from] ValidationError),
    /// An empty interrupt id was supplied.
    #[error("interrupt id is empty")]
    EmptyInterruptId,
    /// A required action field was empty.
    #[error("action field `{field}` is empty")]
    EmptyActionField {
        /// Name of the empty field.
        field: &'static str,
    },
    /// The action was not declared on the interrupt's surface.
    #[error(
        "action `{name}` from component `{source_component_id}` was not declared on the waiting surface"
    )]
    UnexpectedAction {
        /// Action name carried by the event.
        name: String,
        /// Source component id carried by the event.
        source_component_id: String,
    },
    /// Interrupt metadata describing expected actions was malformed.
    #[error("malformed interrupt action metadata: {0}")]
    MalformedInterruptMetadata(String),
    /// An A2UI stream event could not be delivered.
    #[error(transparent)]
    Stream(#[from] StreamSendError),
    /// An A2UI message could not be serialized.
    #[error("failed to serialize A2UI message: {0}")]
    Serialization(String),
}

impl From<BridgeError> for NodeError {
    fn from(error: BridgeError) -> Self {
        NodeError::failed(format!("A2UI bridge error: {error}"))
    }
}

/// Sends one agent message through the node's stream writer, reporting why
/// delivery failed.
///
/// Uses the native `a2ui` stream mode when the run configured it, and falls
/// back to `custom` otherwise (the P0 transport). Unlike the boolean
/// [`send`] helper, critical paths can distinguish a disabled mode, a full
/// buffer, and a disconnected receiver.
pub fn try_send(ctx: &NodeContext, message: &AgentMessage) -> Result<(), BridgeError> {
    let value = serde_json::to_value(message)
        .map_err(|error| BridgeError::Serialization(error.to_string()))?;
    let writer = ctx.writer();
    if writer.modes().contains(StreamMode::A2ui) {
        writer.try_send_a2ui(value)?;
    } else {
        writer.try_send_custom(value)?;
    }
    Ok(())
}

/// Sends one agent message through the node's stream writer.
///
/// Returns `false` when neither mode is enabled, the receiver is gone, or
/// the bounded buffer is full. Critical A2UI pauses use [`try_send`] or
/// [`try_send_all`] so a lost message fails the node instead of silently
/// pausing a renderer that never received the surface.
pub fn send(ctx: &NodeContext, message: &AgentMessage) -> bool {
    try_send(ctx, message).is_ok()
}

/// Sends every message, reporting the first delivery failure.
pub fn try_send_all(ctx: &NodeContext, messages: &[AgentMessage]) -> Result<usize, BridgeError> {
    for message in messages {
        try_send(ctx, message)?;
    }
    Ok(messages.len())
}

/// Sends every message, returning how many the writer accepted.
///
/// Stops counting at the first message the writer rejected; callers that
/// cannot tolerate loss should use [`try_send_all`].
pub fn send_all(ctx: &NodeContext, messages: &[AgentMessage]) -> usize {
    let mut sent = 0;
    for message in messages {
        if send(ctx, message) {
            sent += 1;
        } else {
            break;
        }
    }
    sent
}

/// Emits `messages` without pausing, failing when any message is lost.
pub fn render(ctx: &NodeContext, messages: &[AgentMessage]) -> NodeResult<usize> {
    Ok(try_send_all(ctx, messages)?)
}

/// Derives the agent-event actions declared by `messages` for `surface_id`.
fn expected_actions(messages: &[AgentMessage], surface_id: &str) -> Vec<(String, String)> {
    let mut actions = Vec::new();
    let mut collect = |components: &[crate::messages::Component]| {
        for component in components {
            let Some(source_id) = component.id() else {
                continue;
            };
            let Some(event) = component
                .get("action")
                .and_then(Value::as_object)
                .and_then(|action| action.get("event"))
                .and_then(Value::as_object)
            else {
                continue;
            };
            let Some(name) = event.get("name").and_then(Value::as_str) else {
                continue;
            };
            if name.trim().is_empty() || source_id.is_empty() {
                continue;
            }
            let pair = (name.to_owned(), source_id.to_owned());
            if !actions.contains(&pair) {
                actions.push(pair);
            }
        }
    };
    for message in messages {
        match message {
            AgentMessage::CreateSurface(payload) if payload.surface_id == surface_id => {
                collect(&payload.components);
            }
            AgentMessage::UpdateComponents(payload) if payload.surface_id == surface_id => {
                collect(&payload.components);
            }
            _ => {}
        }
    }
    actions
}

fn approval_response_schema() -> Value {
    json!({
        "oneOf": [
            { "type": "boolean" },
            {
                "type": "object",
                "required": ["approved"],
                "properties": { "approved": { "type": "boolean" } }
            }
        ]
    })
}

fn ask_ui_inner(
    ctx: &NodeContext,
    surface_id: &str,
    messages: &[AgentMessage],
    payload: impl Into<Value>,
    response_schema: Option<Value>,
) -> NodeResult<Value> {
    let call_index = ctx.interrupt_call_index();
    let already_answered = ctx.resume_values().get(call_index).is_some();
    if !already_answered {
        try_send_all(ctx, messages)?;
    }
    let mut payload = payload.into();
    match &mut payload {
        Value::Object(map) => {
            map.insert("surfaceId".to_owned(), json!(surface_id));
        }
        other => {
            let inner = std::mem::replace(other, Value::Null);
            *other = json!({ "surfaceId": surface_id, "value": inner });
        }
    }
    if !already_answered {
        let actions = expected_actions(messages, surface_id);
        if !actions.is_empty()
            && let Value::Object(map) = &mut payload
        {
            map.insert(
                "expectedActions".to_owned(),
                Value::Array(
                    actions
                        .into_iter()
                        .map(|(name, source_component_id)| {
                            json!({
                                "name": name,
                                "sourceComponentId": source_component_id
                            })
                        })
                        .collect(),
                ),
            );
        }
    }
    if let Some(schema) = response_schema {
        ctx.interrupt_with_response_schema(payload, schema)
    } else {
        ctx.interrupt(payload)
    }
}

/// Emits `messages` unless this interrupt call was already answered on
/// replay, then raises an interrupt carrying `surfaceId` and the declared
/// surface actions, pausing the graph until an
/// [`action_to_command_for_interrupt`] command resumes it.
///
/// Replay detection is per interrupt call (via [`NodeContext::interrupt_call_index`]),
/// so a node that pauses on a second UI request still emits that request's
/// messages after resuming from the first. Delivery failure of any message
/// fails the node before the interrupt is raised. Returns the resume value —
/// by contract [`Action::context_value`] of the action that answered the
/// surface.
pub fn ask_ui(
    ctx: &NodeContext,
    surface_id: &str,
    messages: &[AgentMessage],
    payload: impl Into<Value>,
) -> NodeResult<Value> {
    ask_ui_inner(ctx, surface_id, messages, payload, None)
}

/// Like [`ask_ui`], but attaches a `response_schema` to the interrupt so the
/// renderer's action context is validated before it reaches the node.
///
/// The schema applies to [`Action::context_value`] (the resume value of
/// [`ask_ui`]); use this for dynamically generated forms or confirmation
/// cards that need inbound validation, mirroring
/// [`request_approval_ui`]'s built-in approval schema.
pub fn ask_ui_with_schema(
    ctx: &NodeContext,
    surface_id: &str,
    messages: &[AgentMessage],
    payload: impl Into<Value>,
    response_schema: impl Into<Value>,
) -> NodeResult<Value> {
    ask_ui_inner(
        ctx,
        surface_id,
        messages,
        payload,
        Some(response_schema.into()),
    )
}

/// Renders an approval surface and pauses for the answer.
///
/// Attaches the default approval response schema (a boolean, or an object
/// with an `approved` boolean) to the interrupt so untrusted resume input is
/// validated before it reaches the node. Delivery failure of any message
/// fails the node before pausing.
pub fn request_approval_ui(
    ctx: &NodeContext,
    surface_id: &str,
    messages: &[AgentMessage],
    prompt: impl Into<Value>,
) -> NodeResult<bool> {
    let answer = ask_ui_inner(
        ctx,
        surface_id,
        messages,
        json!({
            "kind": "approval",
            "prompt": prompt.into(),
        }),
        Some(approval_response_schema()),
    )?;
    approval_answer(&answer).ok_or_else(|| {
        NodeError::failed("approval resume must be a boolean or object with `approved`")
    })
}

/// Extracts agent messages carried by a stream part.
///
/// `custom` parts whose payload is an A2UI envelope (or wraps one under an
/// `"a2ui"` key) yield that message; all other parts yield nothing.
pub fn outbound_messages(part: &StreamPart) -> Vec<AgentMessage> {
    let data = match part {
        StreamPart::Custom { data, .. } | StreamPart::A2ui { data, .. } => data,
        _ => return Vec::new(),
    };
    parse_custom(data).into_iter().collect()
}

fn parse_custom(data: &Value) -> Option<AgentMessage> {
    if let Some(inner) = data.get("a2ui") {
        return serde_json::from_value(inner.clone()).ok();
    }
    serde_json::from_value(data.clone()).ok()
}

/// Whitelist projection from graph state values to one surface's data model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataModelProjection {
    /// Surface receiving the projected values.
    pub surface_id: String,
    /// Top-level state channels copied into the data model.
    pub channels: Vec<String>,
}

impl DataModelProjection {
    /// Creates a projection for `surface_id` over `channels`.
    pub fn new(surface_id: impl Into<String>, channels: impl IntoIterator<Item = String>) -> Self {
        Self {
            surface_id: surface_id.into(),
            channels: channels.into_iter().collect(),
        }
    }

    /// Builds a whole-model `updateDataModel` from the whitelisted channels
    /// present in `values`, or `None` when none are present. Internal
    /// channels never leak: only named channels are copied.
    pub fn project(&self, values: &Value) -> Option<AgentMessage> {
        let object = values.as_object()?;
        let mut projected = Map::new();
        for channel in &self.channels {
            if let Some(value) = object.get(channel) {
                projected.insert(channel.clone(), value.clone());
            }
        }
        (!projected.is_empty()).then(|| {
            AgentMessage::update_data_model(self.surface_id.clone(), Value::Object(projected))
        })
    }
}

/// Translates a stream part into agent messages: direct `custom` envelopes
/// plus, for `values` parts, one projected `updateDataModel` per projection
/// that has data.
pub fn translate(part: &StreamPart, projections: &[DataModelProjection]) -> Vec<AgentMessage> {
    let mut out = outbound_messages(part);
    if let StreamPart::Values { data, .. } = part {
        out.extend(
            projections
                .iter()
                .filter_map(|projection| projection.project(data)),
        );
    }
    out
}

/// The resume payload for an action: its resolved context object.
pub fn resume_value(action: &Action) -> Value {
    action.context_value()
}

/// Interaction metadata carried by a renderer [`Action`], without the
/// resolved component context.
///
/// Attached to the enriched resume payload produced by
/// [`action_to_command_for_interrupt_with_metadata`] so nodes can route on
/// the action name/component and audit the interaction timestamp without
/// duplicating that data in every button context.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionMetadata {
    /// Event name declared on the originating component.
    pub name: String,
    /// Surface where the interaction originated.
    #[serde(rename = "surfaceId")]
    pub surface_id: String,
    /// Component that triggered the action.
    #[serde(rename = "sourceComponentId")]
    pub source_component_id: String,
    /// Catalog of the originating component, when different from the surface default.
    #[serde(rename = "catalogId", default, skip_serializing_if = "Option::is_none")]
    pub catalog_id: Option<String>,
    /// ISO 8601 timestamp of the interaction.
    pub timestamp: String,
    /// Resolved human-readable message for the conversation, when present.
    #[serde(
        rename = "userMessage",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub user_message: Option<String>,
    /// Optional action-level extension metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

impl From<&Action> for ActionMetadata {
    fn from(action: &Action) -> Self {
        Self {
            name: action.name.clone(),
            surface_id: action.surface_id.clone(),
            source_component_id: action.source_component_id.clone(),
            catalog_id: action.catalog_id.clone(),
            timestamp: action.timestamp.clone(),
            user_message: action.user_message.clone(),
            metadata: action.metadata.clone(),
        }
    }
}

/// Resume payload combining the action context with its interaction metadata.
///
/// Serialized as `{"context": <action.context>, "action": <ActionMetadata>}`.
/// The `context` field is the value validated against the interrupt's
/// `response_schema`; the surrounding envelope never reaches that schema.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionResume {
    /// Resolved `action.context`; this is the value checked by schema validation.
    pub context: Value,
    /// Interaction metadata from the action.
    pub action: ActionMetadata,
}

impl ActionResume {
    /// Builds a resume payload from a renderer action.
    pub fn from_action(action: &Action) -> Self {
        Self {
            context: action.context_value(),
            action: ActionMetadata::from(action),
        }
    }
}

/// The enriched resume payload for an action: context plus intact metadata
/// (action name, source component id, timestamp, user message, and any
/// action-level metadata).
pub fn action_resume_value(action: &Action) -> Value {
    json!(ActionResume::from_action(action))
}

fn validate_action_fields(action: &Action) -> Result<(), BridgeError> {
    if action.name.trim().is_empty() {
        return Err(BridgeError::EmptyActionField { field: "name" });
    }
    if action.surface_id.trim().is_empty() {
        return Err(BridgeError::EmptyActionField { field: "surfaceId" });
    }
    if action.source_component_id.trim().is_empty() {
        return Err(BridgeError::EmptyActionField {
            field: "sourceComponentId",
        });
    }
    if action.timestamp.trim().is_empty() {
        return Err(BridgeError::EmptyActionField { field: "timestamp" });
    }
    if action
        .catalog_id
        .as_deref()
        .is_some_and(|catalog| catalog.trim().is_empty())
    {
        return Err(BridgeError::EmptyActionField { field: "catalogId" });
    }
    Ok(())
}

/// Builds a resume command targeting `interrupt_id` with the action context.
pub fn action_to_command(action: &Action, interrupt_id: &str) -> Result<Command, BridgeError> {
    if interrupt_id.is_empty() {
        return Err(BridgeError::EmptyInterruptId);
    }
    validate_action_fields(action)?;
    Ok(Command::resume(Resume::by_id(
        std::collections::BTreeMap::from([(interrupt_id.to_owned(), resume_value(action))]),
    )))
}

fn validate_action_for_interrupt(
    action: &Action,
    interrupt: &Interrupt,
) -> Result<(), BridgeError> {
    validate_action_fields(action)?;
    if let Some(expected) = interrupt.value.get("surfaceId") {
        let expected = expected.as_str().ok_or_else(|| {
            BridgeError::MalformedInterruptMetadata("surfaceId must be a string".to_owned())
        })?;
        if expected != action.surface_id {
            return Err(BridgeError::SurfaceMismatch {
                expected: expected.to_owned(),
                actual: action.surface_id.clone(),
            });
        }
    }
    check_expected_action(action, interrupt)?;
    if let Some(schema) = &interrupt.response_schema {
        validate_against_schema(&resume_value(action), schema)?;
    }
    if interrupt.id.is_empty() {
        return Err(BridgeError::EmptyInterruptId);
    }
    Ok(())
}

fn check_expected_action(action: &Action, interrupt: &Interrupt) -> Result<(), BridgeError> {
    let Some(expected) = interrupt.value.get("expectedActions") else {
        return Ok(());
    };
    let expected = expected.as_array().ok_or_else(|| {
        BridgeError::MalformedInterruptMetadata("expectedActions must be an array".to_owned())
    })?;
    for entry in expected {
        let object = entry.as_object().ok_or_else(|| {
            BridgeError::MalformedInterruptMetadata(
                "expectedActions entries must be objects".to_owned(),
            )
        })?;
        let name = object.get("name").and_then(Value::as_str).ok_or_else(|| {
            BridgeError::MalformedInterruptMetadata(
                "expectedActions entry is missing string name".to_owned(),
            )
        })?;
        let source_component_id = object
            .get("sourceComponentId")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BridgeError::MalformedInterruptMetadata(
                    "expectedActions entry is missing string sourceComponentId".to_owned(),
                )
            })?;
        if name == action.name && source_component_id == action.source_component_id {
            return Ok(());
        }
    }
    Err(BridgeError::UnexpectedAction {
        name: action.name.clone(),
        source_component_id: action.source_component_id.clone(),
    })
}

/// Builds a resume command for `interrupt`, after checking required action
/// fields, that the action came from the interrupt's surface and declared
/// action name/source component, and that its context satisfies the
/// interrupt's `response_schema`, if declared.
/// Action context is untrusted input — treat it like a tool argument.
///
/// The resumed value is only [`Action::context_value`]. Use
/// [`action_to_command_for_interrupt_with_metadata`] when the node also needs
/// the action name, source component, or timestamp for routing/audit.
pub fn action_to_command_for_interrupt(
    action: &Action,
    interrupt: &Interrupt,
) -> Result<Command, BridgeError> {
    validate_action_for_interrupt(action, interrupt)?;
    Ok(Command::resume(Resume::by_id(
        std::collections::BTreeMap::from([(interrupt.id.clone(), resume_value(action))]),
    )))
}

/// Like [`action_to_command_for_interrupt`], but resumes with an
/// [`ActionResume`] envelope carrying both the validated context and the
/// action metadata (name, source component id, timestamp, user message, and
/// action-level metadata).
///
/// The `response_schema` still validates only `action.context`; validation
/// and expected-action checks are identical to the context-only variant.
pub fn action_to_command_for_interrupt_with_metadata(
    action: &Action,
    interrupt: &Interrupt,
) -> Result<Command, BridgeError> {
    validate_action_for_interrupt(action, interrupt)?;
    Ok(Command::resume(Resume::by_id(
        std::collections::BTreeMap::from([(interrupt.id.clone(), action_resume_value(action))]),
    )))
}

/// Binds an interrupt to its payload surface in `registry`.
pub fn bind_interrupt(registry: &SurfaceRegistry, interrupt: &Interrupt) -> bool {
    registry.bind_interrupts(std::slice::from_ref(interrupt)) == 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn action(surface: &str, context: Value) -> Action {
        Action {
            name: "approve".into(),
            surface_id: surface.into(),
            source_component_id: "btn".into(),
            catalog_id: None,
            timestamp: "2026-12-18T00:00:00Z".into(),
            context: context.as_object().cloned().unwrap_or_default(),
            user_message: None,
            metadata: None,
        }
    }

    #[test]
    fn outbound_extracts_custom_envelopes_only() {
        let message = AgentMessage::delete_surface("s1");
        let part = StreamPart::Custom {
            ns: Vec::new(),
            data: serde_json::to_value(&message).expect("envelope"),
        };
        assert_eq!(outbound_messages(&part), vec![message]);

        let wrapped = StreamPart::Custom {
            ns: Vec::new(),
            data: json!({ "a2ui": { "version": "1.0", "deleteSurface": { "surfaceId": "s2" } } }),
        };
        assert_eq!(outbound_messages(&wrapped).len(), 1);

        let plain = StreamPart::Custom {
            ns: Vec::new(),
            data: json!({ "progress": 50 }),
        };
        assert!(outbound_messages(&plain).is_empty());

        // Native a2ui-mode parts carry the same envelope.
        let native = StreamPart::A2ui {
            ns: Vec::new(),
            data: serde_json::to_value(AgentMessage::delete_surface("s3")).expect("envelope"),
        };
        assert_eq!(outbound_messages(&native).len(), 1);
    }

    #[test]
    fn projection_copies_only_whitelisted_channels() {
        let projection =
            DataModelProjection::new("flights", ["status".to_owned(), "count".to_owned()]);
        let message = projection
            .project(&json!({ "status": "boarding", "count": 3, "secret": "nope" }))
            .expect("projected");
        let encoded = serde_json::to_value(&message).expect("serialize");
        assert_eq!(
            encoded["updateDataModel"]["value"],
            json!({ "status": "boarding", "count": 3 })
        );
        assert!(projection.project(&json!({ "secret": 1 })).is_none());

        let part = StreamPart::Values {
            ns: Vec::new(),
            data: json!({ "status": "done", "secret": true }),
            interrupts: Vec::new(),
        };
        let translated = translate(&part, &[projection]);
        assert_eq!(translated.len(), 1);
        assert_eq!(translated[0].surface_id(), Some("flights"));
    }

    #[test]
    fn action_becomes_resume_command_scoped_to_interrupt() {
        let interrupt = Interrupt::new(json!({ "surfaceId": "approval:1", "kind": "approval" }))
            .with_id("0:review:0")
            .with_response_schema(json!({
                "type": "object",
                "required": ["approved"],
                "properties": { "approved": { "type": "boolean" } }
            }));
        let command = action_to_command_for_interrupt(
            &action("approval:1", json!({ "approved": true })),
            &interrupt,
        )
        .expect("command");
        let encoded = serde_json::to_value(&command).expect("serialize");
        assert_eq!(
            encoded["resume"]["value"]["0:review:0"],
            json!({ "approved": true })
        );

        // Wrong surface is rejected before any resume is built.
        let error = action_to_command_for_interrupt(
            &action("other", json!({ "approved": true })),
            &interrupt,
        )
        .expect_err("surface mismatch");
        assert!(matches!(error, BridgeError::SurfaceMismatch { .. }));

        // Context violating the declared response schema is rejected.
        let error = action_to_command_for_interrupt(
            &action("approval:1", json!({ "approved": "yes" })),
            &interrupt,
        )
        .expect_err("schema violation");
        assert!(matches!(error, BridgeError::Schema(_)));
    }

    #[test]
    fn action_validation_rejects_empty_fields_and_undeclared_actions() {
        let interrupt = Interrupt::new(json!({
            "surfaceId": "approval:1",
            "expectedActions": [{ "name": "approve", "sourceComponentId": "btn" }]
        }))
        .with_id("i1");
        let mut empty_name = action("approval:1", json!({}));
        empty_name.name = "  ".into();
        assert_eq!(
            action_to_command_for_interrupt(&empty_name, &interrupt).expect_err("empty name"),
            BridgeError::EmptyActionField { field: "name" }
        );
        let mut empty_source = action("approval:1", json!({}));
        empty_source.source_component_id = String::new();
        assert_eq!(
            action_to_command_for_interrupt(&empty_source, &interrupt).expect_err("empty source"),
            BridgeError::EmptyActionField {
                field: "sourceComponentId"
            }
        );

        let mut wrong_source = action("approval:1", json!({}));
        wrong_source.source_component_id = "other_btn".into();
        assert!(matches!(
            action_to_command_for_interrupt(&wrong_source, &interrupt),
            Err(BridgeError::UnexpectedAction { .. })
        ));

        let mut wrong_name = action("approval:1", json!({}));
        wrong_name.name = "reject".into();
        assert!(matches!(
            action_to_command_for_interrupt(&wrong_name, &interrupt),
            Err(BridgeError::UnexpectedAction { .. })
        ));

        let malformed = Interrupt::new(json!({ "surfaceId": 42 })).with_id("i2");
        assert!(matches!(
            action_to_command_for_interrupt(&action("approval:1", json!({})), &malformed),
            Err(BridgeError::MalformedInterruptMetadata(_))
        ));
    }

    #[test]
    fn metadata_resume_command_preserves_action_details() {
        let interrupt = Interrupt::new(json!({ "surfaceId": "approval:1" }))
            .with_id("i1")
            .with_response_schema(json!({
                "type": "object",
                "required": ["approved"],
                "properties": { "approved": { "type": "boolean" } }
            }));
        let mut answer = action("approval:1", json!({ "approved": true }));
        answer.user_message = Some("Approved".into());
        answer.metadata = Some(json!({ "client": "web" }));

        let command =
            action_to_command_for_interrupt_with_metadata(&answer, &interrupt).expect("command");
        let encoded = serde_json::to_value(&command).expect("serialize");
        let value = &encoded["resume"]["value"]["i1"];
        assert_eq!(value["context"], json!({ "approved": true }));
        assert_eq!(value["action"]["name"], json!("approve"));
        assert_eq!(value["action"]["surfaceId"], json!("approval:1"));
        assert_eq!(value["action"]["sourceComponentId"], json!("btn"));
        assert_eq!(value["action"]["timestamp"], json!("2026-12-18T00:00:00Z"));
        assert_eq!(value["action"]["userMessage"], json!("Approved"));
        assert_eq!(value["action"]["metadata"], json!({ "client": "web" }));

        // The response schema still validates only the embedded context.
        let error = action_to_command_for_interrupt_with_metadata(
            &action("approval:1", json!({ "approved": "yes" })),
            &interrupt,
        )
        .expect_err("schema violation");
        assert!(matches!(error, BridgeError::Schema(_)));
    }

    #[test]
    fn approval_schema_accepts_boolean_or_approved_object() {
        let schema = approval_response_schema();
        validate_against_schema(&json!(true), &schema).expect("boolean");
        validate_against_schema(&json!({ "approved": false }), &schema).expect("object");
        assert!(validate_against_schema(&json!({}), &schema).is_err());
        assert!(validate_against_schema(&json!({ "approved": "yes" }), &schema).is_err());
    }
}
