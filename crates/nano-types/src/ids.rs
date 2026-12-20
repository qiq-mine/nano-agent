//! Node identifier newtype.

use std::borrow::Borrow;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::constants::{END, START};

/// Identifier of a node in a graph.
///
/// Serializes transparently as a JSON string.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeId(String);

impl NodeId {
    /// Creates a node identifier from any string-like value.
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// Returns the identifier as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consumes the identifier and returns the inner string.
    pub fn into_string(self) -> String {
        self.0
    }

    /// Returns the virtual entry node identifier.
    pub fn start() -> Self {
        Self::new(START)
    }

    /// Returns the virtual exit node identifier.
    pub fn end() -> Self {
        Self::new(END)
    }

    /// Returns `true` if this identifier is the virtual entry node.
    pub fn is_start(&self) -> bool {
        self.0 == START
    }

    /// Returns `true` if this identifier is the virtual exit node.
    pub fn is_end(&self) -> bool {
        self.0 == END
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for NodeId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for NodeId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl From<&String> for NodeId {
    fn from(value: &String) -> Self {
        Self(value.clone())
    }
}

impl AsRef<str> for NodeId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for NodeId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_id_json_roundtrip() {
        let id = NodeId::new("planner");
        let json = serde_json::to_string(&id).expect("serialize node id");
        assert_eq!(json, "\"planner\"");
        let decoded: NodeId = serde_json::from_str(&json).expect("deserialize node id");
        assert_eq!(decoded, id);
    }

    #[test]
    fn virtual_node_ids() {
        assert!(NodeId::start().is_start());
        assert!(!NodeId::start().is_end());
        assert!(NodeId::end().is_end());
        assert_eq!(NodeId::start().as_str(), START);
        assert_eq!(NodeId::end().as_str(), END);
        assert_eq!(NodeId::new("worker").into_string(), "worker");
    }

    #[test]
    fn node_id_is_usable_as_map_key_via_str_borrow() {
        use std::collections::HashMap;
        let mut map = HashMap::new();
        map.insert(NodeId::new("a"), 1);
        assert_eq!(map.get("a"), Some(&1));
    }

    #[test]
    fn node_id_ordering_and_display() {
        let mut ids = [NodeId::new("b"), NodeId::new("a")];
        ids.sort();
        assert_eq!(ids[0].to_string(), "a");
        assert_eq!(ids[1].as_ref(), "b");
    }
}
