//! Governed approval surfaces show bound call details and do not authorize.

use nano_a2ui::{
    Action, QuestionDisplay, ToolApprovalDisplay, action_to_command_for_interrupt,
    approval_response_from_action, argument_diff, question_messages,
    tool_approval_interrupt_fields, tool_approval_messages, tool_approval_response_schema,
    validate_against_schema, validate_question_surface, validate_tool_approval_surface,
};
use nano_types::Interrupt;
use serde_json::json;

fn display() -> ToolApprovalDisplay {
    let arguments = json!({ "path": "/tmp/a.txt", "content": "hello" });
    ToolApprovalDisplay {
        approval_id: "approval-1".into(),
        args_hash: "abc123".into(),
        nonce: "nonce-1".into(),
        expires_at_ms: 1_700_000_000_000,
        tool_name: "write_file".into(),
        arguments: arguments.clone(),
        reason: "confirm write".into(),
        risk: "write_local".into(),
        diff: argument_diff("write_file", &arguments, None),
        grant_scope: Some(json!({ "paths": ["/tmp/a.txt"], "hosts": [], "commands": [] })),
    }
}

#[test]
fn approval_surface_shows_arguments_diff_risk_and_grant_scope() {
    let display = display();
    validate_tool_approval_surface(&display).expect("surface");
    let messages = tool_approval_messages(&display);
    let encoded = serde_json::to_value(&messages[0]).expect("json");
    let text = encoded.to_string();
    assert!(text.contains("/tmp/a.txt"));
    assert!(text.contains("hello"));
    assert!(text.contains("write_local"));
    assert!(text.contains("grant scope"));
    assert!(text.contains("approval-1"));
    assert!(text.contains("abc123"));
    assert!(text.contains("nonce-1"));
    assert!(text.contains("Diff"));
}

#[test]
fn interrupt_fields_bind_approval_identity() {
    let display = display();
    let fields = tool_approval_interrupt_fields(&display);
    assert_eq!(fields["surfaceId"], json!("approval:approval-1"));
    assert_eq!(fields["arguments"]["path"], json!("/tmp/a.txt"));
    assert_eq!(fields["grant_scope"]["paths"][0], json!("/tmp/a.txt"));
    assert!(
        fields["diff"]
            .as_array()
            .is_some_and(|lines| !lines.is_empty())
    );
}

#[test]
fn a2ui_schema_accepts_bound_action_but_does_not_authorize() {
    let display = display();
    let schema = tool_approval_response_schema();
    let action = Action {
        name: "approve".into(),
        surface_id: display.surface_id(),
        source_component_id: "approve_btn".into(),
        catalog_id: None,
        timestamp: "2026-12-21T00:00:00Z".into(),
        context: json!({
            "approval_id": "approval-1",
            "nonce": "nonce-1",
            "args_hash": "abc123",
            "action": "approve"
        })
        .as_object()
        .expect("object")
        .clone(),
        user_message: None,
        metadata: None,
    };
    let interrupt = Interrupt::new(json!({
        "kind": "tool_approval",
        "surfaceId": display.surface_id(),
        "approval_id": "approval-1",
        "nonce": "nonce-1",
        "args_hash": "abc123",
        "expectedActions": [
            { "name": "approve", "sourceComponentId": "approve_btn" }
        ]
    }))
    .with_id("task:0")
    .with_response_schema(schema.clone());

    action_to_command_for_interrupt(&action, &interrupt).expect("schema");
    let resume = approval_response_from_action(&action, &interrupt.value).expect("resume");
    validate_against_schema(&resume, &schema).expect("bound resume");
    assert_eq!(resume["approval_id"], json!("approval-1"));
    assert_eq!(resume["action"], json!("approve"));

    let unbound = json!({ "action": "approve" });
    assert!(validate_against_schema(&unbound, &schema).is_err());
}

#[test]
fn question_surface_renders_options_and_free_text_without_authorizing() {
    let display = QuestionDisplay {
        question_id: "q-1".into(),
        question: "Which environment?".into(),
        options: vec!["dev".into(), "prod".into()],
        allow_free_text: false,
        expires_at_ms: 1_700_000_000_000,
    };
    validate_question_surface(&display).expect("question surface");
    let messages = question_messages(&display);
    let encoded = serde_json::to_value(&messages[0]).expect("json");
    let text = encoded.to_string();
    assert!(text.contains("Which environment?"));
    assert!(text.contains("dev | prod"));
    assert!(text.contains("q-1"));
    assert!(text.contains("question:q-1"));
    assert_eq!(display.surface_id(), "question:q-1");
}

#[test]
fn edit_diff_marks_previous_and_replacement_arguments() {
    let previous = json!({ "path": "/tmp/a.txt", "content": "old" });
    let next = json!({ "path": "/tmp/a.txt", "content": "new" });
    let lines = argument_diff("write_file", &next, Some(&previous));
    assert_eq!(lines[0].kind, "removed");
    assert_eq!(lines[1].kind, "added");
    assert!(lines[0].text.contains("old"));
    assert!(lines[1].text.contains("new"));
}
