//! Stream modes and stream part types shared by the engine and stream crates.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::config::RunnableConfig;
use crate::ids::NodeId;
use crate::interrupt::Interrupt;
use crate::snapshot::TaskSnapshot;

/// How a graph run should emit streaming events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamMode {
    /// Full state values after each step.
    Values,
    /// Per-node state updates after each step.
    Updates,
    /// Checkpoint events in the same shape as state snapshots.
    Checkpoints,
    /// Task start and result events.
    Tasks,
    /// Combined checkpoint and task events for debugging.
    Debug,
    /// Message tokens together with metadata.
    Messages,
    /// Caller-defined data written from inside nodes.
    Custom,
    /// Tool call lifecycle events.
    Tools,
    /// A2UI agent-to-renderer messages (payload is the protocol envelope).
    A2ui,
}

impl StreamMode {
    /// All stream modes in declaration order.
    pub const ALL: [Self; 9] = [
        Self::Values,
        Self::Updates,
        Self::Checkpoints,
        Self::Tasks,
        Self::Debug,
        Self::Messages,
        Self::Custom,
        Self::Tools,
        Self::A2ui,
    ];

    /// Returns the lowercase string form of this mode.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Values => "values",
            Self::Updates => "updates",
            Self::Checkpoints => "checkpoints",
            Self::Tasks => "tasks",
            Self::Debug => "debug",
            Self::Messages => "messages",
            Self::Custom => "custom",
            Self::Tools => "tools",
            Self::A2ui => "a2ui",
        }
    }
}

impl fmt::Display for StreamMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error returned when parsing an unknown stream mode string.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("unknown stream mode: {0}")]
pub struct UnknownStreamMode(pub String);

impl FromStr for StreamMode {
    type Err = UnknownStreamMode;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "values" => Ok(Self::Values),
            "updates" => Ok(Self::Updates),
            "checkpoints" => Ok(Self::Checkpoints),
            "tasks" => Ok(Self::Tasks),
            "debug" => Ok(Self::Debug),
            "messages" => Ok(Self::Messages),
            "custom" => Ok(Self::Custom),
            "tools" => Ok(Self::Tools),
            "a2ui" => Ok(Self::A2ui),
            other => Err(UnknownStreamMode(other.to_owned())),
        }
    }
}

/// Payload for a task start event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskPayload {
    /// Unique identifier of the task.
    pub id: String,
    /// Name of the node being executed.
    pub name: NodeId,
    /// Input passed to the task.
    pub input: Value,
    /// Names of the channels or edges that triggered the task.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub triggers: Vec<String>,
}

/// Payload for a task result event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskResultPayload {
    /// Unique identifier of the task.
    pub id: String,
    /// Name of the node that was executed.
    pub name: NodeId,
    /// Error message if the task failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Interrupts raised during task execution.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interrupts: Vec<Interrupt>,
    /// Channel name to written value mapping.
    #[serde(default)]
    pub result: BTreeMap<String, Value>,
}

/// Task stream event, either a start or a result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TaskStreamEvent {
    /// Task start event.
    Started(TaskPayload),
    /// Task result event.
    Finished(TaskResultPayload),
}

/// Payload for a checkpoint stream event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckpointPayload {
    /// Configuration of this checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<RunnableConfig>,
    /// Metadata associated with the checkpoint.
    #[serde(default)]
    pub metadata: Value,
    /// State values at the time of the checkpoint.
    #[serde(default)]
    pub values: Value,
    /// Nodes scheduled to execute next.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next: Vec<NodeId>,
    /// Configuration of the parent checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_config: Option<RunnableConfig>,
    /// Tasks associated with the checkpoint.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<TaskSnapshot>,
}

/// Debug payload variants.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum DebugEventKind {
    /// A checkpoint was created.
    Checkpoint(Box<CheckpointPayload>),
    /// A task started.
    Task(TaskPayload),
    /// A task produced a result.
    TaskResult(TaskResultPayload),
}

/// Debug stream event with step context.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DebugEvent {
    /// Step number in the graph execution.
    pub step: usize,
    /// Timestamp of when the event occurred.
    pub timestamp: String,
    /// The event itself.
    pub event: DebugEventKind,
}

/// Tool call lifecycle events.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum ToolStreamEvent {
    /// A tool call started.
    ToolStarted {
        /// Identifier of the tool call.
        tool_call_id: String,
        /// Name of the tool being called.
        tool_name: String,
        /// Arguments passed to the tool, absent for plain string inputs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<Value>,
    },
    /// A tool emitted a partial output chunk.
    ToolOutputDelta {
        /// Identifier of the tool call.
        tool_call_id: String,
        /// Partial output chunk.
        delta: Value,
    },
    /// A tool call finished successfully.
    ToolFinished {
        /// Identifier of the tool call.
        tool_call_id: String,
        /// Output of the tool call.
        output: Value,
    },
    /// A tool call failed.
    ToolError {
        /// Identifier of the tool call.
        tool_call_id: String,
        /// Error message.
        message: String,
    },
}

/// Envelope attached to every 0.2.0 session stream event.
///
/// Existing [`StreamPart`] `type` / `ns` / payload stay inside [`Self::part`].
/// Clients deduplicate on `(session_id, seq)` or `event_id`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StreamEnvelope {
    /// Stable event identifier.
    pub event_id: String,
    /// Monotonic sequence number within [`Self::session_id`].
    pub seq: u64,
    /// Session / thread identifier.
    pub session_id: String,
    /// Turn identifier, when a submission is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<String>,
    /// Stable public run identifier, when known (0.2.x defaults to
    /// `submission_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Model attempt identifier, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    /// Internal tool execution identifier, when the event is tool-scoped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    /// `true` when the event is not yet checkpointed or journal-committed.
    pub provisional: bool,
    /// `true` when the event is a committed result. Mutually exclusive with [`Self::provisional`].
    pub committed: bool,
    /// Event timestamp in Unix milliseconds.
    pub ts_ms: u64,
    /// Existing stream fragment.
    pub part: StreamPart,
}

impl StreamEnvelope {
    /// Builds an envelope and enforces the provisional / committed split.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        event_id: impl Into<String>,
        seq: u64,
        session_id: impl Into<String>,
        submission_id: Option<String>,
        attempt_id: Option<String>,
        execution_id: Option<String>,
        ts_ms: u64,
        part: StreamPart,
    ) -> Self {
        let (provisional, committed) = stream_commit_flags(&part);
        Self {
            event_id: event_id.into(),
            seq,
            session_id: session_id.into(),
            submission_id,
            run_id: None,
            attempt_id,
            execution_id,
            provisional,
            committed,
            ts_ms,
            part,
        }
    }

    /// Sets the optional public run identifier on this envelope.
    pub fn with_run_id(mut self, run_id: Option<String>) -> Self {
        self.run_id = run_id;
        self
    }

    /// Dedup key using session and sequence.
    pub fn seq_key(&self) -> (&str, u64) {
        (&self.session_id, self.seq)
    }
}

/// Returns `(provisional, committed)` for a stream fragment.
///
/// Streaming tokens and tool stdout deltas are provisional. Checkpoint, values,
/// updates, and finished tool results are committed.
pub fn stream_commit_flags(part: &StreamPart) -> (bool, bool) {
    match part {
        StreamPart::Messages { .. } => (true, false),
        StreamPart::Tools { data, .. } => match data {
            ToolStreamEvent::ToolStarted { .. } | ToolStreamEvent::ToolOutputDelta { .. } => {
                (true, false)
            }
            ToolStreamEvent::ToolFinished { .. } | ToolStreamEvent::ToolError { .. } => {
                (false, true)
            }
        },
        StreamPart::Custom { .. }
        | StreamPart::Tasks { .. }
        | StreamPart::Debug { .. }
        | StreamPart::A2ui { .. } => (true, false),
        StreamPart::Values { .. } | StreamPart::Updates { .. } | StreamPart::Checkpoints { .. } => {
            (false, true)
        }
    }
}

/// A single event emitted while streaming a graph run.
///
/// Serializes as a JSON object with a `type` discriminator matching the
/// stream mode name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamPart {
    /// Full state after a step.
    Values {
        /// Namespace path of the emitting graph.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ns: Vec<String>,
        /// Full state value.
        data: Value,
        /// Interrupts pending at this step.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        interrupts: Vec<Interrupt>,
    },
    /// Per-node updates after a step.
    Updates {
        /// Namespace path of the emitting graph.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ns: Vec<String>,
        /// Node name to written value mapping.
        data: BTreeMap<String, Value>,
    },
    /// Message tokens with metadata.
    Messages {
        /// Namespace path of the emitting graph.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ns: Vec<String>,
        /// Message and metadata pair.
        data: (Value, Value),
    },
    /// Caller-defined data from inside a node.
    Custom {
        /// Namespace path of the emitting graph.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ns: Vec<String>,
        /// Custom value.
        data: Value,
    },
    /// Checkpoint event.
    Checkpoints {
        /// Namespace path of the emitting graph.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ns: Vec<String>,
        /// Checkpoint payload.
        data: Box<CheckpointPayload>,
    },
    /// Task start or result event.
    Tasks {
        /// Namespace path of the emitting graph.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ns: Vec<String>,
        /// Task event payload.
        data: TaskStreamEvent,
    },
    /// Debug event.
    Debug {
        /// Namespace path of the emitting graph.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ns: Vec<String>,
        /// Debug payload.
        data: DebugEvent,
    },
    /// Tool lifecycle event.
    Tools {
        /// Namespace path of the emitting graph.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ns: Vec<String>,
        /// Tool event payload.
        data: ToolStreamEvent,
    },
    /// A2UI agent-to-renderer message envelope as JSON.
    A2ui {
        /// Namespace path of the emitting graph.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ns: Vec<String>,
        /// A2UI envelope (`{"version":"1.0", <message-key>: {...}}`).
        data: Value,
    },
}

impl StreamPart {
    /// Returns the stream mode that produces this part.
    pub const fn mode(&self) -> StreamMode {
        match self {
            Self::Values { .. } => StreamMode::Values,
            Self::Updates { .. } => StreamMode::Updates,
            Self::Messages { .. } => StreamMode::Messages,
            Self::Custom { .. } => StreamMode::Custom,
            Self::Checkpoints { .. } => StreamMode::Checkpoints,
            Self::Tasks { .. } => StreamMode::Tasks,
            Self::Debug { .. } => StreamMode::Debug,
            Self::Tools { .. } => StreamMode::Tools,
            Self::A2ui { .. } => StreamMode::A2ui,
        }
    }

    /// Returns the namespace path of the emitting graph.
    pub fn namespace(&self) -> &[String] {
        match self {
            Self::Values { ns, .. }
            | Self::Updates { ns, .. }
            | Self::Messages { ns, .. }
            | Self::Custom { ns, .. }
            | Self::Checkpoints { ns, .. }
            | Self::Tasks { ns, .. }
            | Self::Debug { ns, .. }
            | Self::Tools { ns, .. }
            | Self::A2ui { ns, .. } => ns,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stream_mode_string_and_serde_roundtrip() {
        for mode in StreamMode::ALL {
            assert_eq!(mode.as_str().parse::<StreamMode>(), Ok(mode));
            assert_eq!(mode.to_string(), mode.as_str());
            let json = serde_json::to_string(&mode).expect("serialize mode");
            assert_eq!(json, format!("\"{}\"", mode.as_str()));
            let decoded: StreamMode = serde_json::from_str(&json).expect("deserialize mode");
            assert_eq!(decoded, mode);
        }
        assert_eq!(
            "unknown".parse::<StreamMode>(),
            Err(UnknownStreamMode("unknown".into()))
        );
    }

    fn roundtrip(part: &StreamPart, expected_type: &str) {
        let value = serde_json::to_value(part).expect("serialize part");
        assert_eq!(value["type"], json!(expected_type));
        let decoded: StreamPart = serde_json::from_value(value).expect("deserialize part");
        assert_eq!(&decoded, part);
        assert_eq!(part.mode().as_str(), expected_type);
    }

    #[test]
    fn stream_parts_json_roundtrip() {
        let task = TaskPayload {
            id: "t-1".into(),
            name: NodeId::new("worker"),
            input: json!({ "x": 1 }),
            triggers: vec!["start".into()],
        };
        let task_result = TaskResultPayload {
            id: "t-1".into(),
            name: NodeId::new("worker"),
            error: None,
            interrupts: Vec::new(),
            result: BTreeMap::from([("out".to_owned(), json!(2))]),
        };

        roundtrip(
            &StreamPart::Values {
                ns: vec!["sub".into()],
                data: json!({ "counter": 2 }),
                interrupts: Vec::new(),
            },
            "values",
        );
        roundtrip(
            &StreamPart::Updates {
                ns: Vec::new(),
                data: BTreeMap::from([("worker".to_owned(), json!({ "out": 2 }))]),
            },
            "updates",
        );
        roundtrip(
            &StreamPart::Messages {
                ns: Vec::new(),
                data: (json!({ "content": "hi" }), json!({ "node": "worker" })),
            },
            "messages",
        );
        roundtrip(
            &StreamPart::Custom {
                ns: Vec::new(),
                data: json!({ "progress": 50 }),
            },
            "custom",
        );
        roundtrip(
            &StreamPart::Checkpoints {
                ns: Vec::new(),
                data: Box::new(CheckpointPayload {
                    config: Some(RunnableConfig::new().with_checkpoint_id("c-1")),
                    metadata: json!({ "step": 1 }),
                    values: json!({ "counter": 2 }),
                    next: vec![NodeId::new("worker")],
                    parent_config: None,
                    tasks: Vec::new(),
                }),
            },
            "checkpoints",
        );
        roundtrip(
            &StreamPart::Tasks {
                ns: Vec::new(),
                data: TaskStreamEvent::Started(task),
            },
            "tasks",
        );
        roundtrip(
            &StreamPart::Tasks {
                ns: Vec::new(),
                data: TaskStreamEvent::Finished(task_result),
            },
            "tasks",
        );
        roundtrip(
            &StreamPart::Debug {
                ns: Vec::new(),
                data: DebugEvent {
                    step: 1,
                    timestamp: "2026-01-01T00:00:00Z".into(),
                    event: DebugEventKind::Task(TaskPayload {
                        id: "t-1".into(),
                        name: NodeId::new("worker"),
                        input: json!({ "x": 1 }),
                        triggers: Vec::new(),
                    }),
                },
            },
            "debug",
        );
        roundtrip(
            &StreamPart::Tools {
                ns: Vec::new(),
                data: ToolStreamEvent::ToolStarted {
                    tool_call_id: "call-1".into(),
                    tool_name: "search".into(),
                    input: Some(json!({ "q": "rust" })),
                },
            },
            "tools",
        );
        roundtrip(
            &StreamPart::A2ui {
                ns: vec!["sub".into()],
                data: json!({
                    "version": "1.0",
                    "deleteSurface": { "surfaceId": "s1" }
                }),
            },
            "a2ui",
        );
    }

    #[test]
    fn stream_envelope_marks_tokens_provisional_and_values_committed() {
        let token = StreamEnvelope::new(
            "evt-1",
            1,
            "session-a",
            Some("sub-1".into()),
            Some("attempt-1".into()),
            None,
            10,
            StreamPart::Messages {
                ns: Vec::new(),
                data: (json!("hi"), json!({ "node": "model" })),
            },
        );
        assert!(token.provisional);
        assert!(!token.committed);
        assert_eq!(token.seq_key(), ("session-a", 1));

        let committed = StreamEnvelope::new(
            "evt-2",
            2,
            "session-a",
            Some("sub-1".into()),
            Some("attempt-1".into()),
            None,
            11,
            StreamPart::Values {
                ns: Vec::new(),
                data: json!({ "ok": true }),
                interrupts: Vec::new(),
            },
        );
        assert!(!committed.provisional);
        assert!(committed.committed);

        let delta = StreamEnvelope::new(
            "evt-3",
            3,
            "session-a",
            None,
            None,
            Some("exec-1".into()),
            12,
            StreamPart::Tools {
                ns: Vec::new(),
                data: ToolStreamEvent::ToolOutputDelta {
                    tool_call_id: "c".into(),
                    delta: json!("chunk"),
                },
            },
        );
        assert!(delta.provisional);
        assert!(!delta.committed);

        let finished = StreamEnvelope::new(
            "evt-4",
            4,
            "session-a",
            None,
            None,
            Some("exec-1".into()),
            13,
            StreamPart::Tools {
                ns: Vec::new(),
                data: ToolStreamEvent::ToolFinished {
                    tool_call_id: "c".into(),
                    output: json!({ "ok": true }),
                },
            },
        );
        assert!(!finished.provisional);
        assert!(finished.committed);

        let encoded = serde_json::to_value(&finished).expect("serialize envelope");
        let decoded: StreamEnvelope =
            serde_json::from_value(encoded).expect("deserialize envelope");
        assert_eq!(decoded, finished);
    }

    #[test]
    fn tool_stream_event_variants_roundtrip() {
        let events = [
            ToolStreamEvent::ToolStarted {
                tool_call_id: "c".into(),
                tool_name: "t".into(),
                input: None,
            },
            ToolStreamEvent::ToolOutputDelta {
                tool_call_id: "c".into(),
                delta: json!("chunk"),
            },
            ToolStreamEvent::ToolFinished {
                tool_call_id: "c".into(),
                output: json!({ "ok": true }),
            },
            ToolStreamEvent::ToolError {
                tool_call_id: "c".into(),
                message: "boom".into(),
            },
        ];
        for event in &events {
            let json = serde_json::to_string(event).expect("serialize tool event");
            let decoded: ToolStreamEvent =
                serde_json::from_str(&json).expect("deserialize tool event");
            assert_eq!(&decoded, event);
        }
    }

    #[test]
    fn stream_part_namespace_and_mode() {
        let part = StreamPart::Custom {
            ns: vec!["a".into(), "b".into()],
            data: json!(null),
        };
        assert_eq!(part.mode(), StreamMode::Custom);
        assert_eq!(part.namespace(), &["a".to_owned(), "b".to_owned()]);
    }
}
