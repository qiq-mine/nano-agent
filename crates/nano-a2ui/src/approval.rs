//! Governed tool-approval surfaces.
//!
//! A2UI presents the pending call: exact arguments, argument diff, risk, and
//! the offered grant scope. Surface and schema checks live here. Authorization,
//! replay protection, and expiry stay in the runtime.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::builder::{DiffKind, DiffLine, SurfaceBuilder};
use crate::catalog::Catalog;
use crate::messages::{Action, AgentMessage};

/// Display snapshot bound to one pending tool approval.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolApprovalDisplay {
    /// Approval identifier.
    pub approval_id: String,
    /// Canonical argument hash.
    pub args_hash: String,
    /// One-time nonce.
    pub nonce: String,
    /// Expiry timestamp in milliseconds.
    pub expires_at_ms: u64,
    /// Tool name.
    pub tool_name: String,
    /// Exact arguments shown to the approver (secrets already redacted).
    pub arguments: Value,
    /// Why approval is required.
    pub reason: String,
    /// Short risk label.
    pub risk: String,
    /// Argument diff lines.
    pub diff: Vec<ApprovalDiffLine>,
    /// Grant scope offered with `allow_session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_scope: Option<Value>,
}

/// One highlighted line on the approval diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalDiffLine {
    /// Line text.
    pub text: String,
    /// `unchanged` / `added` / `removed` / `from_ctx`.
    pub kind: String,
}

impl ToolApprovalDisplay {
    /// Surface id derived from the approval identifier.
    pub fn surface_id(&self) -> String {
        format!("approval:{}", self.approval_id)
    }
}

/// Builds the argument diff shown on the approval card.
pub fn argument_diff(
    tool_name: &str,
    arguments: &Value,
    previous: Option<&Value>,
) -> Vec<ApprovalDiffLine> {
    let mut lines = Vec::new();
    if let Some(previous) = previous {
        lines.push(ApprovalDiffLine {
            text: format!("previous: {}", compact_json(previous)),
            kind: "removed".into(),
        });
        lines.push(ApprovalDiffLine {
            text: format!("edited: {}", compact_json(arguments)),
            kind: "added".into(),
        });
        return lines;
    }
    match tool_name {
        "write_file" | "write" => {
            if let Some(path) = arguments.get("path").and_then(Value::as_str) {
                lines.push(ApprovalDiffLine {
                    text: format!("path: {path}"),
                    kind: "unchanged".into(),
                });
            }
            if let Some(content) = arguments.get("content") {
                lines.push(ApprovalDiffLine {
                    text: format!("content: {}", compact_json(content)),
                    kind: "added".into(),
                });
            }
        }
        "edit_file" | "edit" => {
            if let Some(path) = arguments.get("path").and_then(Value::as_str) {
                lines.push(ApprovalDiffLine {
                    text: format!("path: {path}"),
                    kind: "unchanged".into(),
                });
            }
            if let Some(old) = arguments.get("old_string").or_else(|| arguments.get("old")) {
                lines.push(ApprovalDiffLine {
                    text: compact_json(old),
                    kind: "removed".into(),
                });
            }
            if let Some(new) = arguments.get("new_string").or_else(|| arguments.get("new")) {
                lines.push(ApprovalDiffLine {
                    text: compact_json(new),
                    kind: "added".into(),
                });
            }
        }
        "execute" => {
            lines.push(ApprovalDiffLine {
                text: format!("command: {}", compact_json(arguments)),
                kind: "added".into(),
            });
        }
        _ => {
            lines.push(ApprovalDiffLine {
                text: compact_json(arguments),
                kind: "unchanged".into(),
            });
        }
    }
    if lines.is_empty() {
        lines.push(ApprovalDiffLine {
            text: compact_json(arguments),
            kind: "unchanged".into(),
        });
    }
    lines
}

/// JSON Schema for a governed approval resume value.
pub fn tool_approval_response_schema() -> Value {
    json!({
        "type": "object",
        "required": ["approval_id", "nonce", "args_hash", "action"],
        "properties": {
            "approval_id": { "type": "string", "minLength": 1 },
            "nonce": { "type": "string", "minLength": 1 },
            "args_hash": { "type": "string", "minLength": 1 },
            "action": { "type": "string", "enum": ["approve", "reject", "edit", "allow_session"] },
            "arguments": { "type": "object" },
            "grant_scope": { "type": "object" },
            "grant_ttl_ms": { "type": "integer" },
            "reason": { "type": "string" }
        },
        "additionalProperties": true
    })
}

/// Builds the A2UI surface for a pending tool approval.
pub fn tool_approval_messages(display: &ToolApprovalDisplay) -> Vec<AgentMessage> {
    let surface_id = display.surface_id();
    let binding = bound_context(display, "approve");
    let reject = bound_context(display, "reject");
    let allow_session = bound_context(display, "allow_session");
    let mut edit = bound_context(display, "edit");
    edit.insert("arguments".into(), json!({ "@path": "/edit_arguments" }));

    let grant_text = display
        .grant_scope
        .as_ref()
        .map(compact_json)
        .unwrap_or_else(|| "none (exact call only)".into());
    let diff_lines: Vec<DiffLine> = display
        .diff
        .iter()
        .map(|line| DiffLine::new(line.text.clone(), diff_kind(&line.kind)))
        .collect();

    let surface = SurfaceBuilder::new(surface_id)
        .extended_catalog()
        .send_data_model(true)
        .column(
            "root",
            vec![
                "heading".into(),
                "reason".into(),
                "binding".into(),
                "arguments".into(),
                "risk".into(),
                "grant_scope".into(),
                "diff_view".into(),
                "edit_field".into(),
                "actions".into(),
            ],
        )
        .text("heading", format!("Approve `{}`?", display.tool_name))
        .text("reason", display.reason.clone())
        .text(
            "binding",
            format!(
                "approval_id={} args_hash={} nonce={} expires_at_ms={}",
                display.approval_id, display.args_hash, display.nonce, display.expires_at_ms
            ),
        )
        .text(
            "arguments",
            format!("arguments: {}", compact_json(&display.arguments)),
        )
        .text("risk", format!("risk: {}", display.risk))
        .text("grant_scope", format!("grant scope: {grant_text}"))
        .diff("diff_view", diff_lines)
        .text_field(
            "edit_field",
            "Replacement arguments (JSON, edit only)",
            "/edit_arguments",
        )
        .row(
            "actions",
            vec![
                "approve_btn".into(),
                "reject_btn".into(),
                "session_btn".into(),
                "edit_btn".into(),
            ],
        )
        .text("approve_label", "Approve once")
        .button("approve_btn", "approve_label", "approve", binding)
        .text("reject_label", "Reject")
        .button("reject_btn", "reject_label", "reject", reject)
        .text("session_label", "Allow in session")
        .button(
            "session_btn",
            "session_label",
            "allow_session",
            allow_session,
        )
        .text("edit_label", "Edit arguments")
        .button("edit_btn", "edit_label", "edit", edit)
        .data("edit_arguments", json!({}))
        .data("approval_id", display.approval_id.clone())
        .data("nonce", display.nonce.clone())
        .data("args_hash", display.args_hash.clone());

    vec![surface.create_surface()]
}

/// Display snapshot for one pending runtime question.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuestionDisplay {
    /// Question interaction identifier.
    pub question_id: String,
    /// Question text.
    pub question: String,
    /// Allowed answers.
    #[serde(default)]
    pub options: Vec<String>,
    /// Whether free-text input is allowed.
    #[serde(default)]
    pub allow_free_text: bool,
    /// Expiry timestamp in milliseconds.
    pub expires_at_ms: u64,
}

impl QuestionDisplay {
    /// Surface id derived from the question identifier.
    pub fn surface_id(&self) -> String {
        format!("question:{}", self.question_id)
    }
}

/// Builds the A2UI question card. Rendering only; runtime enforces one-shot answers and expiry.
pub fn question_messages(display: &QuestionDisplay) -> Vec<AgentMessage> {
    let mut context = Map::new();
    context.insert("question_id".into(), json!(display.question_id));
    context.insert("action".into(), json!("answer_question"));
    let mut answer_context = context.clone();
    answer_context.insert("answer".into(), json!({ "@path": "/answer_text" }));

    let options_text = if display.options.is_empty() {
        "free text".to_owned()
    } else {
        display.options.join(" | ")
    };
    let surface = SurfaceBuilder::new(display.surface_id())
        .extended_catalog()
        .send_data_model(true)
        .column(
            "root",
            vec![
                "heading".into(),
                "question".into(),
                "options".into(),
                "binding".into(),
                "answer_field".into(),
                "actions".into(),
            ],
        )
        .text("heading", "Input needed")
        .text("question", display.question.clone())
        .text("options", format!("options: {options_text}"))
        .text(
            "binding",
            format!(
                "question_id={} expires_at_ms={}",
                display.question_id, display.expires_at_ms
            ),
        )
        .text_field(
            "answer_field",
            if display.options.is_empty() {
                "Your answer"
            } else {
                "Choose or type an allowed answer"
            },
            "/answer_text",
        )
        .row("actions", vec!["answer_btn".into()])
        .text("answer_label", "Submit answer")
        .button(
            "answer_btn",
            "answer_label",
            "answer_question",
            answer_context,
        )
        .data("answer_text", "")
        .data("question_id", display.question_id.clone());

    vec![surface.create_surface()]
}

/// Validates a question surface against the extended catalog.
pub fn validate_question_surface(display: &QuestionDisplay) -> Result<(), String> {
    let catalog = Catalog::extended();
    for message in question_messages(display) {
        catalog
            .validate_message(&message)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Interrupt fields A2UI needs in addition to the runtime approval request.
pub fn tool_approval_interrupt_fields(display: &ToolApprovalDisplay) -> Map<String, Value> {
    let messages = tool_approval_messages(display);
    let mut fields = Map::new();
    fields.insert("surfaceId".into(), json!(display.surface_id()));
    fields.insert("arguments".into(), display.arguments.clone());
    fields.insert("diff".into(), json!(display.diff));
    fields.insert(
        "grant_scope".into(),
        display.grant_scope.clone().unwrap_or(Value::Null),
    );
    fields.insert(
        "expectedActions".into(),
        json!([
            { "name": "approve", "sourceComponentId": "approve_btn" },
            { "name": "reject", "sourceComponentId": "reject_btn" },
            { "name": "allow_session", "sourceComponentId": "session_btn" },
            { "name": "edit", "sourceComponentId": "edit_btn" }
        ]),
    );
    fields.insert(
        "a2ui".into(),
        serde_json::to_value(&messages).unwrap_or(Value::Null),
    );
    fields
}

/// Validates the approval surface against the extended catalog.
pub fn validate_tool_approval_surface(display: &ToolApprovalDisplay) -> Result<(), String> {
    let catalog = Catalog::extended();
    for message in tool_approval_messages(display) {
        catalog
            .validate_message(&message)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Copies bound approval fields from the interrupt onto an action context.
///
/// This only shapes the resume payload. It does not authorize the call.
pub fn approval_response_from_action(
    action: &Action,
    interrupt_value: &Value,
) -> Result<Value, String> {
    let mut context = match action.context_value() {
        Value::Object(map) => map,
        other => {
            return Err(format!(
                "approval action context must be an object, got {other}"
            ));
        }
    };
    for key in ["approval_id", "nonce", "args_hash"] {
        if context
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
            && let Some(value) = interrupt_value.get(key)
        {
            context.insert(key.to_owned(), value.clone());
        }
    }
    if context
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .is_empty()
    {
        context.insert("action".into(), json!(action.name));
    }
    if action.name == "edit"
        && context.get("arguments").is_none()
        && let Some(arguments) = context.get("edit_arguments").cloned()
    {
        context.insert("arguments".into(), arguments);
    }
    Ok(Value::Object(context))
}

fn bound_context(display: &ToolApprovalDisplay, action: &str) -> Map<String, Value> {
    let mut context = Map::new();
    context.insert("approval_id".into(), json!(display.approval_id));
    context.insert("nonce".into(), json!(display.nonce));
    context.insert("args_hash".into(), json!(display.args_hash));
    context.insert("action".into(), json!(action));
    context
}

fn compact_json(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| value.to_string())
}

fn diff_kind(kind: &str) -> DiffKind {
    match kind {
        "added" => DiffKind::Added,
        "removed" => DiffKind::Removed,
        "from_ctx" => DiffKind::FromContext,
        _ => DiffKind::Unchanged,
    }
}
