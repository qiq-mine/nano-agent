//! Interrupt payload surfaced to callers when a node pauses execution.

use serde::{Deserialize, Serialize};

/// Identifier used when an interrupt is constructed without an explicit id.
pub const DEFAULT_INTERRUPT_ID: &str = "placeholder-id";

fn default_interrupt_id() -> String {
    DEFAULT_INTERRUPT_ID.to_owned()
}

/// Information about an interrupt raised inside a node.
///
/// `id` identifies the interrupt so that a later resume command can target it.
/// `response_schema` is an optional JSON schema describing the expected resume
/// value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interrupt<T = serde_json::Value> {
    /// Value associated with the interrupt.
    pub value: T,
    /// Unique identifier of the interrupt.
    #[serde(default = "default_interrupt_id")]
    pub id: String,
    /// Optional JSON schema for the value expected on resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_schema: Option<serde_json::Value>,
}

impl<T> Interrupt<T> {
    /// Creates an interrupt with the default placeholder id.
    pub fn new(value: T) -> Self {
        Self {
            value,
            id: default_interrupt_id(),
            response_schema: None,
        }
    }

    /// Sets the interrupt identifier.
    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }

    /// Sets the JSON schema describing the expected resume value.
    pub fn with_response_schema(mut self, schema: serde_json::Value) -> Self {
        self.response_schema = Some(schema);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn interrupt_json_roundtrip() {
        let interrupt = Interrupt::new(json!({ "question": "approve?" }))
            .with_id("int-1")
            .with_response_schema(json!({ "type": "boolean" }));
        let json = serde_json::to_string(&interrupt).expect("serialize interrupt");
        let decoded: Interrupt = serde_json::from_str(&json).expect("deserialize interrupt");
        assert_eq!(decoded, interrupt);
        assert_eq!(interrupt.id, "int-1");
    }

    #[test]
    fn interrupt_defaults_placeholder_id() {
        let interrupt = Interrupt::new("hello");
        assert_eq!(interrupt.id, DEFAULT_INTERRUPT_ID);
        let decoded: Interrupt<String> =
            serde_json::from_str(r#"{"value":"hello"}"#).expect("deserialize interrupt without id");
        assert_eq!(decoded.id, DEFAULT_INTERRUPT_ID);
        assert_eq!(decoded.value, "hello");
    }

    #[test]
    fn interrupt_omits_absent_schema() {
        let interrupt = Interrupt::new(1u32).with_id("i");
        let value = serde_json::to_value(&interrupt).expect("serialize interrupt");
        assert_eq!(value, json!({ "value": 1, "id": "i" }));
    }
}
