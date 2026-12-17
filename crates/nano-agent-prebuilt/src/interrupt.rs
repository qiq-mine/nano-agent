//! Helpers for pausing a graph for human input or approval.

use nano_agent_engine::{NodeContext, NodeError, NodeResult};
use nano_agent_types::{Command, Resume};
use serde_json::{Value, json};

/// Asks a question through a node interrupt and returns the resumed answer.
pub fn ask(ctx: &NodeContext, prompt: impl Into<Value>) -> NodeResult<Value> {
    ctx.interrupt(json!({
        "kind": "question",
        "prompt": prompt.into(),
    }))
}

/// Requests an approval through a node interrupt and decodes a boolean answer.
///
/// Resume values may be a boolean or an object with an `approved` boolean.
pub fn request_approval(ctx: &NodeContext, prompt: impl Into<Value>) -> NodeResult<bool> {
    let answer = ctx.interrupt(json!({
        "kind": "approval",
        "prompt": prompt.into(),
    }))?;
    approval_answer(&answer).ok_or_else(|| {
        NodeError::failed("approval resume must be a boolean or object with `approved`")
    })
}

/// Decodes a boolean approval from a resume payload.
pub fn approval_answer(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(approved) => Some(*approved),
        Value::Object(map) => map.get("approved").and_then(Value::as_bool),
        _ => None,
    }
}

/// Builds a command resuming an approval interrupt.
pub fn approval_command(approved: bool) -> Command {
    Command::resume(Resume::single(json!(approved)))
}

/// Builds a command resuming an interrupt with an arbitrary value.
pub fn resume_command(value: Value) -> Command {
    Command::resume(Resume::single(value))
}
