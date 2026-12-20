//! Dynamic dispatch message targeting a node with a custom input.

use serde::{Deserialize, Serialize};

use crate::ids::NodeId;

/// A message that asks the engine to schedule `node` with `arg` as its input.
///
/// Used by conditional edges and node return values to fan out with inputs
/// that differ from the graph state.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Send<T = serde_json::Value> {
    /// Target node identifier.
    pub node: NodeId,
    /// Input passed to the target node.
    pub arg: T,
}

impl<T> Send<T> {
    /// Creates a new send message.
    pub fn new(node: impl Into<NodeId>, arg: T) -> Self {
        Self {
            node: node.into(),
            arg,
        }
    }

    /// Maps the argument to another type while keeping the target node.
    pub fn map_arg<U>(self, f: impl FnOnce(T) -> U) -> Send<U> {
        Send {
            node: self.node,
            arg: f(self.arg),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn send_json_roundtrip() {
        let send = Send::new("worker", json!({ "subject": "cats" }));
        let value = serde_json::to_value(&send).expect("serialize send");
        assert_eq!(
            value,
            json!({ "node": "worker", "arg": { "subject": "cats" } })
        );
        let decoded: Send = serde_json::from_value(value).expect("deserialize send");
        assert_eq!(decoded, send);
    }

    #[test]
    fn send_supports_typed_arguments() {
        let send: Send<u32> = Send::new(NodeId::new("step"), 7);
        let json = serde_json::to_string(&send).expect("serialize typed send");
        assert_eq!(json, r#"{"node":"step","arg":7}"#);
        let decoded: Send<u32> = serde_json::from_str(&json).expect("deserialize typed send");
        assert_eq!(decoded, send);
        let mapped = send.clone().map_arg(|n| n * 2);
        assert_eq!(mapped.node, send.node);
        assert_eq!(mapped.arg, 14);
    }
}
