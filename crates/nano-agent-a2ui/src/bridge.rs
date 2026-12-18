//! Bridge between nano-agent streaming/interrupts and A2UI messages.
//!
//! Outbound, agent messages ride the existing `custom` stream (or the
//! native `a2ui` stream when enabled): a node calls [`send`] / [`ask_ui`],
//! and a transport drains [`outbound_messages`] / [`translate`] from the
//! stream handle and forwards each envelope to the renderer (e.g. as SSE
//! lines). Inbound, a transport turns a renderer `action` into a resume
//! [`Command`] with [`action_to_command_for_interrupt`].
//!
//! Note the bounded stream channel drops events when full
//! (`StreamWriter::send_*` returns `false`); transports consuming long runs
//! must drain promptly so `createSurface` envelopes are not lost.

use nano_agent_engine::{NodeContext, NodeError, NodeResult};
use nano_agent_prebuilt::interrupt::approval_answer;
use nano_agent_types::{Command, Interrupt, Resume, StreamMode, StreamPart};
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
}

/// Sends one agent message through the node's stream writer.
///
/// Uses the native `a2ui` stream mode when the run enabled it, and falls
/// back to `custom` otherwise (the P0 transport). Returns `false` when
/// neither mode is enabled, the receiver is gone, or the bounded buffer
/// is full.
pub fn send(ctx: &NodeContext, message: &AgentMessage) -> bool {
    match serde_json::to_value(message) {
        Ok(value) if ctx.writer().enabled(StreamMode::A2ui) => ctx.writer().send_a2ui(value),
        Ok(value) => ctx.writer().send_custom(value),
        Err(_) => false,
    }
}

/// Sends every message, returning how many the writer accepted.
pub fn send_all(ctx: &NodeContext, messages: &[AgentMessage]) -> usize {
    messages.iter().filter(|message| send(ctx, message)).count()
}

/// Emits `messages` without pausing; the caller decides replay policy.
pub fn render(ctx: &NodeContext, messages: &[AgentMessage]) -> NodeResult<usize> {
    Ok(send_all(ctx, messages))
}

/// Emits `messages` (unless this node call is a post-resume replay) and
/// then raises an interrupt carrying `surfaceId`, pausing the graph until
/// an [`action_to_command_for_interrupt`] command resumes it. Returns the
/// resume value — by contract [`Action::context_value`] of the action that
/// answered the surface.
pub fn ask_ui(
    ctx: &NodeContext,
    surface_id: &str,
    messages: &[AgentMessage],
    payload: impl Into<Value>,
) -> NodeResult<Value> {
    if !ctx.resumed() {
        send_all(ctx, messages);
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
    ctx.interrupt(payload)
}

/// Renders an approval surface and pauses for the answer.
///
/// The answering action's context must decode like
/// [`approval_answer`](nano_agent_prebuilt::interrupt::approval_answer):
/// a boolean, or an object with an `approved` boolean.
pub fn request_approval_ui(
    ctx: &NodeContext,
    surface_id: &str,
    messages: &[AgentMessage],
    prompt: impl Into<Value>,
) -> NodeResult<bool> {
    let answer = ask_ui(
        ctx,
        surface_id,
        messages,
        json!({
            "kind": "approval",
            "prompt": prompt.into(),
        }),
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

/// Builds a resume command targeting `interrupt_id` with the action context.
pub fn action_to_command(action: &Action, interrupt_id: &str) -> Result<Command, BridgeError> {
    if interrupt_id.is_empty() {
        return Err(BridgeError::EmptyInterruptId);
    }
    Ok(Command::resume(Resume::by_id(
        std::collections::BTreeMap::from([(interrupt_id.to_owned(), resume_value(action))]),
    )))
}

/// Builds a resume command for `interrupt`, after checking that the action
/// came from the interrupt's surface (when its payload names one) and that
/// its context satisfies the interrupt's `response_schema`, if declared.
/// Action context is untrusted input — treat it like a tool argument.
pub fn action_to_command_for_interrupt(
    action: &Action,
    interrupt: &Interrupt,
) -> Result<Command, BridgeError> {
    if let Some(expected) = interrupt.value.get("surfaceId").and_then(Value::as_str)
        && expected != action.surface_id
    {
        return Err(BridgeError::SurfaceMismatch {
            expected: expected.to_owned(),
            actual: action.surface_id.clone(),
        });
    }
    if let Some(schema) = &interrupt.response_schema {
        validate_against_schema(&resume_value(action), schema)?;
    }
    action_to_command(action, &interrupt.id)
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
}
