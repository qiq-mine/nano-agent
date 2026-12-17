//! Commands returned by nodes to update state, route execution, or resume interrupts.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ids::NodeId;
use crate::send::Send;

/// Graph that a command is addressed to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphTarget {
    /// The graph currently being executed.
    #[default]
    Current,
    /// The closest parent graph.
    Parent,
}

/// Value carried by a resume command.
///
/// The wire format is explicitly tagged so that a single object-valued answer
/// cannot be confused with a map keyed by interrupt id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Resume<T = serde_json::Value> {
    /// A single value used to resume the next pending interrupt.
    Single(T),
    /// Mapping from interrupt id to the value that resumes it.
    ById(BTreeMap<String, T>),
}

impl<T> Resume<T> {
    /// Creates a single-value resume payload.
    pub fn single(value: T) -> Self {
        Self::Single(value)
    }

    /// Creates an id-keyed resume payload.
    pub fn by_id(map: BTreeMap<String, T>) -> Self {
        Self::ById(map)
    }
}

/// Routing target used by a command's `goto` field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Goto<T = serde_json::Value> {
    /// Jump to a node and pass the current graph state.
    Node(NodeId),
    /// Schedule a node with a custom input.
    Send(Send<T>),
}

impl<T> From<NodeId> for Goto<T> {
    fn from(value: NodeId) -> Self {
        Self::Node(value)
    }
}

impl<T> From<&str> for Goto<T> {
    fn from(value: &str) -> Self {
        Self::Node(NodeId::new(value))
    }
}

impl<T> From<String> for Goto<T> {
    fn from(value: String) -> Self {
        Self::Node(NodeId::new(value))
    }
}

impl<T> From<Send<T>> for Goto<T> {
    fn from(value: Send<T>) -> Self {
        Self::Send(value)
    }
}

/// One or more actions for the engine: update state, route execution, or
/// resume an interrupt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command<T = serde_json::Value> {
    /// Target graph; omitted means the current graph.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<GraphTarget>,
    /// State update to apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<T>,
    /// Resume payload for a pending interrupt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<Resume<T>>,
    /// Nodes or dynamic sends to route to next.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub goto: Vec<Goto<T>>,
}

impl<T> Default for Command<T> {
    fn default() -> Self {
        Self {
            graph: None,
            update: None,
            resume: None,
            goto: Vec::new(),
        }
    }
}

impl<T> Command<T> {
    /// Creates an empty command.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a command that only applies a state update.
    pub fn update(update: T) -> Self {
        Self {
            update: Some(update),
            ..Self::default()
        }
    }

    /// Creates a command that only resumes an interrupt.
    pub fn resume(resume: Resume<T>) -> Self {
        Self {
            resume: Some(resume),
            ..Self::default()
        }
    }

    /// Sets the target graph of this command.
    pub fn with_graph(mut self, graph: GraphTarget) -> Self {
        self.graph = Some(graph);
        self
    }

    /// Appends a routing target.
    pub fn goto(mut self, target: impl Into<Goto<T>>) -> Self {
        self.goto.push(target.into());
        self
    }

    /// Returns `true` when the command carries no action.
    pub fn is_empty(&self) -> bool {
        self.graph.is_none()
            && self.update.is_none()
            && self.resume.is_none()
            && self.goto.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn default_command_is_empty() {
        let command: Command = Command::default();
        assert!(command.is_empty());
        let value = serde_json::to_value(&command).expect("serialize command");
        assert_eq!(value, json!({}));
    }

    #[test]
    fn command_json_roundtrip() {
        let command = Command::update(json!({ "status": "done" }))
            .with_graph(GraphTarget::Parent)
            .goto("planner")
            .goto(Send::new("worker", json!({ "item": 1 })));

        let value = serde_json::to_value(&command).expect("serialize command");
        assert_eq!(
            value,
            json!({
                "graph": "parent",
                "update": { "status": "done" },
                "goto": ["planner", { "node": "worker", "arg": { "item": 1 } }]
            })
        );
        let decoded: Command = serde_json::from_value(value).expect("deserialize command");
        assert_eq!(decoded, command);
    }

    #[test]
    fn resume_single_and_by_id_roundtrip() {
        let single = Resume::single(json!("yes"));
        let value = serde_json::to_value(&single).expect("serialize resume");
        assert_eq!(value, json!({ "type": "single", "value": "yes" }));
        let decoded: Resume = serde_json::from_value(value).expect("deserialize resume");
        assert_eq!(decoded, single);

        let mut map = BTreeMap::new();
        map.insert("int-1".to_owned(), json!({ "approved": true }));
        let by_id = Resume::by_id(map);
        let value = serde_json::to_value(&by_id).expect("serialize resume map");
        let decoded: Resume = serde_json::from_value(value).expect("deserialize resume map");
        assert_eq!(decoded, by_id);
    }

    #[test]
    fn command_resume_roundtrip() {
        let command: Command = Command::resume(Resume::single(json!({ "answer": 42 })));
        let value = serde_json::to_value(&command).expect("serialize command");
        let decoded: Command = serde_json::from_value(value).expect("deserialize command");
        assert_eq!(decoded, command);
    }
}
