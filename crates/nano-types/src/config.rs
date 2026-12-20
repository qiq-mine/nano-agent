//! Runtime configuration passed to graph invocations and checkpointer calls.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Configuration for a graph run, including checkpoint coordinates.
///
/// Unknown keys are preserved in `extra` so that configuration can round-trip
/// through callers that attach their own entries.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunnableConfig {
    /// Identifier of the conversation thread, used to scope checkpoints.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Namespace of the checkpoint within nested subgraphs, empty for the root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint_ns: Option<String>,
    /// Identifier of a specific checkpoint to read or continue from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
    /// Maximum number of supersteps before failing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recursion_limit: Option<usize>,
    /// Additional caller-defined configuration entries.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl RunnableConfig {
    /// Creates an empty configuration.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the thread identifier.
    pub fn with_thread_id(mut self, thread_id: impl Into<String>) -> Self {
        self.thread_id = Some(thread_id.into());
        self
    }

    /// Sets the checkpoint namespace.
    pub fn with_checkpoint_ns(mut self, checkpoint_ns: impl Into<String>) -> Self {
        self.checkpoint_ns = Some(checkpoint_ns.into());
        self
    }

    /// Sets the checkpoint identifier.
    pub fn with_checkpoint_id(mut self, checkpoint_id: impl Into<String>) -> Self {
        self.checkpoint_id = Some(checkpoint_id.into());
        self
    }

    /// Sets the recursion limit.
    pub fn with_recursion_limit(mut self, recursion_limit: usize) -> Self {
        self.recursion_limit = Some(recursion_limit);
        self
    }

    /// Returns the checkpoint namespace, or the empty string for the root graph.
    pub fn checkpoint_ns(&self) -> &str {
        self.checkpoint_ns.as_deref().unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn runnable_config_json_roundtrip() {
        let mut config = RunnableConfig::new()
            .with_thread_id("thread-1")
            .with_checkpoint_ns("sub")
            .with_checkpoint_id("ckpt-1")
            .with_recursion_limit(25);
        config
            .extra
            .insert("user_key".into(), json!({ "nested": [1, 2, 3] }));

        let json = serde_json::to_value(&config).expect("serialize config");
        assert_eq!(
            json,
            json!({
                "thread_id": "thread-1",
                "checkpoint_ns": "sub",
                "checkpoint_id": "ckpt-1",
                "recursion_limit": 25,
                "user_key": { "nested": [1, 2, 3] }
            })
        );
        let decoded: RunnableConfig = serde_json::from_value(json).expect("deserialize config");
        assert_eq!(decoded, config);
        assert_eq!(config.checkpoint_ns(), "sub");
        assert_eq!(RunnableConfig::new().checkpoint_ns(), "");
    }
}
