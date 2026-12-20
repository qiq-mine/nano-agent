//! State snapshots returned by `get_state` and history queries.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::RunnableConfig;
use crate::ids::NodeId;
use crate::interrupt::Interrupt;

/// Snapshot of a task scheduled or attempted in a snapshot step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSnapshot {
    /// Unique identifier of the task.
    pub id: String,
    /// Name of the node executed by the task.
    pub name: NodeId,
    /// Path within nested subgraphs, empty at the root.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<String>,
    /// Error message when the task failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Interrupts raised by the task.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interrupts: Vec<Interrupt>,
    /// Subgraph state snapshot or checkpoint config, as opaque JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    /// Result written by the task, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
}

/// Snapshot of the graph state at the beginning of a step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateSnapshot<S = Value> {
    /// Current values of the channels.
    pub values: S,
    /// Nodes scheduled to execute next.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next: Vec<NodeId>,
    /// Configuration used to fetch this snapshot.
    pub config: RunnableConfig,
    /// Snapshot metadata, kept opaque here to avoid a checkpoint dependency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    /// Creation timestamp of the snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// Configuration used to fetch the parent snapshot, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_config: Option<RunnableConfig>,
    /// Tasks scheduled for this step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<TaskSnapshot>,
    /// Interrupts pending for this step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interrupts: Vec<Interrupt>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn state_snapshot_json_roundtrip() {
        let snapshot = StateSnapshot {
            values: json!({ "counter": 2 }),
            next: vec![NodeId::new("worker")],
            config: RunnableConfig::new()
                .with_thread_id("t-1")
                .with_checkpoint_id("c-1"),
            metadata: Some(json!({ "step": 1, "source": "loop" })),
            created_at: Some("2026-01-01T00:00:00Z".into()),
            parent_config: Some(RunnableConfig::new().with_checkpoint_id("c-0")),
            tasks: vec![TaskSnapshot {
                id: "task-1".into(),
                name: NodeId::new("worker"),
                path: vec!["sub".into()],
                error: None,
                interrupts: vec![Interrupt::new(json!({ "ask": "ok?" })).with_id("i-1")],
                state: Some(json!({ "sub": true })),
                result: Some(json!({ "out": 1 })),
            }],
            interrupts: vec![Interrupt::new(json!("pause")).with_id("i-2")],
        };

        let json = serde_json::to_value(&snapshot).expect("serialize snapshot");
        let decoded: StateSnapshot = serde_json::from_value(json).expect("deserialize snapshot");
        assert_eq!(decoded, snapshot);
    }

    #[test]
    fn state_snapshot_omits_empty_optionals() {
        let snapshot = StateSnapshot {
            values: json!({}),
            next: Vec::new(),
            config: RunnableConfig::default(),
            metadata: None,
            created_at: None,
            parent_config: None,
            tasks: Vec::new(),
            interrupts: Vec::new(),
        };
        let json = serde_json::to_value(&snapshot).expect("serialize snapshot");
        assert_eq!(json, json!({ "values": {}, "config": {} }));
    }

    #[test]
    fn state_snapshot_supports_typed_values() {
        let snapshot = StateSnapshot {
            values: vec![1u32, 2, 3],
            next: Vec::new(),
            config: RunnableConfig::default(),
            metadata: None,
            created_at: None,
            parent_config: None,
            tasks: Vec::new(),
            interrupts: Vec::new(),
        };
        let json = serde_json::to_string(&snapshot).expect("serialize typed snapshot");
        let decoded: StateSnapshot<Vec<u32>> =
            serde_json::from_str(&json).expect("deserialize typed snapshot");
        assert_eq!(decoded, snapshot);
    }
}
