//! Rewriteable harness state and message-delta reducers.

use std::collections::BTreeMap;

use nano_graph::{GraphState, StateSchema};
use nano_prebuilt::Message;
use nano_types::{GraphError, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::provenance::ContentSource;

/// One conversation message with a stable identifier.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MessageRecord {
    /// Stable identifier used by replace and remove operations.
    pub id: String,
    /// Underlying chat message.
    pub message: Message,
    /// Optional token estimate for summarization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_estimate: Option<u64>,
    /// Closed content source. Legacy 0.1.x tags deserialize onto this set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ContentSource>,
}

impl MessageRecord {
    /// Creates a record with the given identifier and message.
    pub fn new(id: impl Into<String>, message: Message) -> Self {
        Self {
            id: id.into(),
            message,
            token_estimate: None,
            source: None,
        }
    }

    /// Sets the origin tag.
    pub fn with_source(mut self, source: impl Into<ContentSource>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// Returns the closed source, inferring from the message role when missing.
    pub fn resolved_source(&self) -> ContentSource {
        if let Some(source) = self.source {
            return source;
        }
        match &self.message {
            Message::User { .. } => ContentSource::User,
            Message::Tool { name, .. } if name == "task" => ContentSource::Subagent,
            Message::Tool { .. } => ContentSource::Tool,
            Message::Assistant { .. } | Message::System { .. } => ContentSource::System,
        }
    }
}

/// Mutation applied to the rewriteable message history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MessageDelta {
    /// Appends one record.
    Append(MessageRecord),
    /// Appends many records.
    AppendMany(Vec<MessageRecord>),
    /// Replaces the record with the same identifier, skipping unknown ids.
    ReplaceById(MessageRecord),
    /// Removes records whose identifiers are listed, skipping unknown ids.
    RemoveByIds(Vec<String>),
    /// Replaces the entire history.
    ReplaceAll(Vec<MessageRecord>),
}

/// Applies one [`MessageDelta`] to `messages`.
pub fn apply_message_delta(messages: &mut Vec<MessageRecord>, delta: MessageDelta) {
    match delta {
        MessageDelta::Append(record) => messages.push(record),
        MessageDelta::AppendMany(records) => messages.extend(records),
        MessageDelta::ReplaceById(record) => {
            if let Some(existing) = messages.iter_mut().find(|item| item.id == record.id) {
                *existing = record;
            }
        }
        MessageDelta::RemoveByIds(ids) => {
            messages.retain(|item| !ids.iter().any(|id| id == &item.id));
        }
        MessageDelta::ReplaceAll(records) => *messages = records,
    }
}

/// Todo item tracked by the harness planner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    /// Stable todo identifier.
    pub id: String,
    /// Todo text.
    pub content: String,
    /// Current status.
    pub status: TodoStatus,
}

/// Status of a [`TodoItem`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    /// Not started.
    #[default]
    Pending,
    /// Currently being worked.
    InProgress,
    /// Finished.
    Completed,
    /// Abandoned.
    Cancelled,
}

/// In-memory virtual file stored in [`HarnessState::files`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualFile {
    /// File contents.
    pub content: String,
    /// Creation timestamp in Unix milliseconds.
    pub created_at_ms: u64,
    /// Last update timestamp in Unix milliseconds.
    pub updated_at_ms: u64,
}

/// Accumulated token and call counters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageTotals {
    /// Prompt tokens.
    pub prompt_tokens: u64,
    /// Completion tokens.
    pub completion_tokens: u64,
    /// Total tokens.
    pub total_tokens: u64,
    /// Number of model calls.
    pub model_calls: u64,
    /// Number of tool calls.
    pub tool_calls: u64,
    /// Whether at least one model reported usage. When `false`, token counters
    /// are unknown (not an explicit zero). Legacy snapshots default to `false`.
    #[serde(default)]
    pub usage_reported: bool,
}

impl UsageTotals {
    /// Adds another totals snapshot into this one.
    pub fn accumulate(&mut self, other: &Self) {
        self.prompt_tokens = self.prompt_tokens.saturating_add(other.prompt_tokens);
        self.completion_tokens = self
            .completion_tokens
            .saturating_add(other.completion_tokens);
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens);
        self.model_calls = self.model_calls.saturating_add(other.model_calls);
        self.tool_calls = self.tool_calls.saturating_add(other.tool_calls);
        self.usage_reported = self.usage_reported || other.usage_reported;
    }
}

/// Record of one summarization compaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionRecord {
    /// Backend path of the archived history.
    pub archive_path: String,
    /// Number of messages compacted.
    pub compacted_count: usize,
    /// Identifier of the summary message.
    pub summary_id: String,
    /// Creation timestamp in Unix milliseconds.
    pub created_at_ms: u64,
}

/// Graph state used by the product runtime.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HarnessState {
    /// Rewriteable conversation history.
    pub messages: Vec<MessageRecord>,
    /// Current todo list.
    pub todos: Vec<TodoItem>,
    /// Virtual files for the state backend.
    pub files: BTreeMap<String, VirtualFile>,
    /// Accumulated usage counters.
    pub usage: UsageTotals,
    /// Compaction history.
    pub compactions: Vec<CompactionRecord>,
    /// Custom middleware state.
    pub extra: BTreeMap<String, Value>,
    /// Current turn identifier generated by `Session::send`.
    #[serde(default)]
    pub submission_id: String,
    /// Stable public run identifier for the current turn (0.2.x: equal to
    /// `submission_id`).
    #[serde(default)]
    pub run_id: String,
    /// Current model attempt identifier.
    #[serde(default)]
    pub attempt_id: String,
    /// Definition hash recorded for this session.
    #[serde(default)]
    pub definition_hash: String,
}

impl HarnessState {
    /// Projects stored records into plain chat messages.
    pub fn chat_messages(&self) -> Vec<Message> {
        self.messages
            .iter()
            .map(|record| record.message.clone())
            .collect()
    }
}

impl GraphState for HarnessState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .aggregate::<Value, _>("messages", reduce_messages, json_empty_array())
            .last_value::<Vec<TodoItem>>("todos")
            .aggregate::<BTreeMap<String, VirtualFile>, _>(
                "files",
                |mut current, update| {
                    current.extend(update);
                    current
                },
                BTreeMap::new(),
            )
            .aggregate::<UsageTotals, _>(
                "usage",
                |mut current, update| {
                    current.accumulate(&update);
                    current
                },
                UsageTotals::default(),
            )
            .topic::<CompactionRecord>("compactions", true)
            .aggregate::<BTreeMap<String, Value>, _>(
                "extra",
                |mut current, update| {
                    current.extend(update);
                    current
                },
                BTreeMap::new(),
            )
            .last_value::<String>("submission_id")
            .last_value::<String>("run_id")
            .last_value::<String>("attempt_id")
            .last_value::<String>("definition_hash")
    }

    fn from_state(values: &BTreeMap<String, Value>) -> Result<Self> {
        let mut object = serde_json::Map::with_capacity(values.len());
        for (name, value) in values {
            if name == "messages" {
                object.insert(name.clone(), json_records(decode_records(value)));
            } else {
                object.insert(name.clone(), value.clone());
            }
        }
        serde_json::from_value(Value::Object(object)).map_err(GraphError::from)
    }
}

fn json_empty_array() -> Value {
    Value::Array(Vec::new())
}

fn json_records(records: Vec<MessageRecord>) -> Value {
    serde_json::to_value(records).unwrap_or_else(|_| Value::Array(Vec::new()))
}

fn decode_records(value: &Value) -> Vec<MessageRecord> {
    serde_json::from_value(value.clone()).unwrap_or_default()
}

fn reduce_messages(current: Value, update: Value) -> Value {
    let mut records = decode_records(&current);
    apply_message_update(&mut records, update);
    json_records(records)
}

fn apply_message_update(records: &mut Vec<MessageRecord>, update: Value) {
    if let Ok(delta) = serde_json::from_value::<MessageDelta>(update.clone()) {
        apply_message_delta(records, delta);
        return;
    }
    if let Ok(deltas) = serde_json::from_value::<Vec<MessageDelta>>(update.clone()) {
        for delta in deltas {
            apply_message_delta(records, delta);
        }
        return;
    }
    if let Ok(record) = serde_json::from_value::<MessageRecord>(update.clone()) {
        records.push(record);
        return;
    }
    if let Ok(incoming) = serde_json::from_value::<Vec<MessageRecord>>(update) {
        records.extend(incoming);
    }
}
