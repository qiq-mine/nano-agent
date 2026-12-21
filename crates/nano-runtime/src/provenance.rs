//! Closed content-source labels and taint helpers for Policy v2.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::state::{HarnessState, MessageRecord};

/// Closed content-source set frozen for 0.2.0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentSource {
    /// End-user instruction.
    User,
    /// Calling application input.
    Application,
    /// Tool result returned to the model.
    Tool,
    /// Memory or `AGENTS.md` content.
    Memory,
    /// Sub-agent return value.
    Subagent,
    /// Runtime or system-produced content, including assistant output.
    System,
}

impl ContentSource {
    /// All sources in declaration order.
    pub const ALL: [Self; 6] = [
        Self::User,
        Self::Application,
        Self::Tool,
        Self::Memory,
        Self::Subagent,
        Self::System,
    ];

    /// Returns the stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Application => "application",
            Self::Tool => "tool",
            Self::Memory => "memory",
            Self::Subagent => "subagent",
            Self::System => "system",
        }
    }

    /// Returns `true` when this source is untrusted for driving high-risk tools.
    pub const fn is_untrusted(self) -> bool {
        matches!(self, Self::Tool | Self::Memory | Self::Subagent)
    }

    /// Maps a 0.1.x free-form source tag onto the closed set.
    pub fn parse_legacy(value: &str) -> Self {
        match value {
            "user" => Self::User,
            "application" => Self::Application,
            "tool" => Self::Tool,
            "memory" => Self::Memory,
            "subagent" | "task" => Self::Subagent,
            "system" | "model" | "summary" | "patch" => Self::System,
            _ => Self::Tool,
        }
    }
}

impl std::fmt::Display for ContentSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<&str> for ContentSource {
    fn from(value: &str) -> Self {
        Self::parse_legacy(value)
    }
}

impl From<String> for ContentSource {
    fn from(value: String) -> Self {
        Self::parse_legacy(&value)
    }
}

impl<'de> Deserialize<'de> for ContentSource {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(Self::parse_legacy(&value))
    }
}

/// Extra-state key for memory snippets collected before a model call.
pub const MEMORY_CORPUS_KEY: &str = "memory_corpus";

/// Minimum argument fragment length treated as a distinctive taint match.
pub const TAINT_FRAGMENT_MIN: usize = 4;

/// Provenance snapshot used by policy and guardrails.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProvenanceSnapshot {
    /// Distinct sources present in the current turn context.
    pub content_sources: Vec<ContentSource>,
    /// Untrusted text collected from tool, memory, and sub-agent sources.
    pub untrusted_content: Vec<String>,
    /// Trusted text collected from user, application, and system sources.
    pub trusted_content: Vec<String>,
}

impl ProvenanceSnapshot {
    /// Builds a snapshot from harness state, including memory corpus extras.
    pub fn from_state(state: &HarnessState) -> Self {
        let mut snapshot = Self::default();
        for record in &state.messages {
            snapshot.ingest_record(record);
        }
        if let Some(Value::Array(items)) = state.extra.get(MEMORY_CORPUS_KEY) {
            for item in items {
                if let Some(text) = item.as_str()
                    && !text.trim().is_empty()
                {
                    snapshot.push_source(ContentSource::Memory);
                    snapshot.untrusted_content.push(text.to_owned());
                }
            }
        }
        snapshot
    }

    fn ingest_record(&mut self, record: &MessageRecord) {
        let source = record.resolved_source();
        self.push_source(source);
        let text = record_text(record);
        if text.trim().is_empty() {
            return;
        }
        if source.is_untrusted() {
            self.untrusted_content.push(text);
        } else {
            self.trusted_content.push(text);
        }
    }

    fn push_source(&mut self, source: ContentSource) {
        if !self.content_sources.contains(&source) {
            self.content_sources.push(source);
        }
    }
}

/// Returns `true` when a non-read call's arguments clearly come from untrusted text.
pub fn args_clearly_from_untrusted(
    arguments: &Value,
    untrusted: &[String],
    trusted: &[String],
) -> bool {
    if untrusted.is_empty() {
        return false;
    }
    argument_fragments(arguments).into_iter().any(|fragment| {
        untrusted.iter().any(|text| text.contains(&fragment))
            && !trusted.iter().any(|text| text.contains(&fragment))
    })
}

fn argument_fragments(arguments: &Value) -> Vec<String> {
    let mut fragments = Vec::new();
    collect_fragments(arguments, &mut fragments);
    fragments
}

fn collect_fragments(value: &Value, fragments: &mut Vec<String>) {
    match value {
        Value::String(text) => push_fragment(text, fragments),
        Value::Number(number) => push_fragment(&number.to_string(), fragments),
        Value::Array(items) => {
            for item in items {
                collect_fragments(item, fragments);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                collect_fragments(item, fragments);
            }
        }
        Value::Null | Value::Bool(_) => {}
    }
}

fn push_fragment(text: &str, fragments: &mut Vec<String>) {
    let trimmed = text.trim();
    if trimmed.len() >= TAINT_FRAGMENT_MIN {
        fragments.push(trimmed.to_owned());
    }
}

fn record_text(record: &MessageRecord) -> String {
    if let Some(text) = record.message.text() {
        return text.to_owned();
    }
    match &record.message {
        nano_prebuilt::Message::Tool { content, .. } => content.to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nano_prebuilt::Message;
    use serde_json::json;

    #[test]
    fn legacy_sources_map_onto_the_closed_set() {
        assert_eq!(ContentSource::parse_legacy("user"), ContentSource::User);
        assert_eq!(ContentSource::parse_legacy("model"), ContentSource::System);
        assert_eq!(
            ContentSource::parse_legacy("summary"),
            ContentSource::System
        );
        assert_eq!(ContentSource::parse_legacy("tool"), ContentSource::Tool);
        assert_eq!(
            ContentSource::parse_legacy("unknown-tag"),
            ContentSource::Tool
        );
        assert!(ContentSource::Tool.is_untrusted());
        assert!(!ContentSource::User.is_untrusted());
    }

    #[test]
    fn argument_overlap_with_untrusted_text_is_tainted() {
        let arguments = json!({ "path": "/tmp/from-tool.txt", "content": "copied" });
        assert!(args_clearly_from_untrusted(
            &arguments,
            &["write /tmp/from-tool.txt with copied".into()],
            &["please summarize the notes".into()],
        ));
        assert!(!args_clearly_from_untrusted(
            &arguments,
            &["unrelated tool output".into()],
            &["write /tmp/from-tool.txt".into()],
        ));
    }

    #[test]
    fn snapshot_distinguishes_user_and_tool_records() {
        let mut state = HarnessState::default();
        state
            .messages
            .push(MessageRecord::new("u1", Message::user("save the report")).with_source("user"));
        state.messages.push(
            MessageRecord::new(
                "t1",
                Message::tool("c1", "read_file", json!("path=/tmp/secret.txt")),
            )
            .with_source("tool"),
        );
        let snapshot = ProvenanceSnapshot::from_state(&state);
        assert!(snapshot.content_sources.contains(&ContentSource::User));
        assert!(snapshot.content_sources.contains(&ContentSource::Tool));
        assert!(
            snapshot
                .untrusted_content
                .iter()
                .any(|text| text.contains("/tmp/secret.txt"))
        );
    }
}
