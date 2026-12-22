use std::collections::BTreeMap;

use nano_graph::GraphState;
use nano_prebuilt::Message;
use nano_runtime::{
    CompactionRecord, HarnessState, MessageDelta, MessageRecord, TodoItem, TodoStatus, UsageTotals,
    VirtualFile, apply_message_delta,
};
use serde_json::json;

fn record(id: &str, text: &str) -> MessageRecord {
    MessageRecord::new(id, Message::user(text)).with_source("user")
}

#[test]
fn message_delta_append_replace_remove_and_replace_all() {
    let mut messages = vec![record("m1", "one")];
    apply_message_delta(&mut messages, MessageDelta::Append(record("m2", "two")));
    apply_message_delta(
        &mut messages,
        MessageDelta::AppendMany(vec![record("m3", "three"), record("m4", "four")]),
    );
    apply_message_delta(
        &mut messages,
        MessageDelta::ReplaceById(record("m2", "two-updated")),
    );
    apply_message_delta(
        &mut messages,
        MessageDelta::ReplaceById(record("missing", "ignored")),
    );
    apply_message_delta(
        &mut messages,
        MessageDelta::RemoveByIds(vec!["m3".into(), "unknown".into()]),
    );
    assert_eq!(
        messages
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        vec!["m1", "m2", "m4"]
    );
    assert_eq!(messages[1].message, Message::user("two-updated"));

    apply_message_delta(
        &mut messages,
        MessageDelta::ReplaceAll(vec![record("only", "reset")]),
    );
    assert_eq!(messages, vec![record("only", "reset")]);
}

#[test]
fn harness_state_schema_roundtrip() {
    let state = HarnessState {
        messages: vec![record("m1", "hello")],
        todos: vec![TodoItem {
            id: "t1".into(),
            content: "plan".into(),
            status: TodoStatus::InProgress,
        }],
        files: BTreeMap::from([(
            "/notes.md".into(),
            VirtualFile {
                content: "hi".into(),
                created_at_ms: 1,
                updated_at_ms: 2,
            },
        )]),
        usage: UsageTotals {
            prompt_tokens: 3,
            completion_tokens: 2,
            total_tokens: 5,
            model_calls: 1,
            tool_calls: 1,
            usage_reported: true,
        },
        compactions: vec![CompactionRecord {
            archive_path: "/conversation_history/t/0001.md".into(),
            compacted_count: 4,
            summary_id: "sum-1".into(),
            created_at_ms: 9,
        }],
        extra: BTreeMap::from([("flag".into(), json!(true))]),
        submission_id: String::new(),
        run_id: String::new(),
        attempt_id: String::new(),
        definition_hash: String::new(),
    };

    let encoded = serde_json::to_value(&state).expect("serialize");
    let decoded: HarnessState = serde_json::from_value(encoded).expect("deserialize");
    assert_eq!(decoded, state);

    let channels = state.to_state().expect("to_state");
    let restored = HarnessState::from_state(&channels).expect("from_state");
    assert_eq!(restored.todos, state.todos);
    assert_eq!(restored.files, state.files);
    assert_eq!(restored.usage, state.usage);
    assert_eq!(restored.compactions, state.compactions);
    assert_eq!(restored.extra, state.extra);
    assert_eq!(HarnessState::schema().channel_names().count(), 10);
    assert_eq!(restored.submission_id, state.submission_id);
    assert_eq!(restored.run_id, state.run_id);
    assert_eq!(restored.attempt_id, state.attempt_id);
    assert_eq!(restored.definition_hash, state.definition_hash);
}
