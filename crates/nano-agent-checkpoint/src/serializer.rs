//! Typed serialization protocol with type-tag registration.

use std::any::TypeId;
use std::collections::BTreeMap;

use nano_agent_types::{GraphError, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// A serialized payload tagged with the logical type it encodes.
pub type TypedBytes = (String, Vec<u8>);

/// Default type tag used for types without an explicit registration.
pub const DEFAULT_TYPE_TAG: &str = "json";

/// Typed serialization protocol used by checkpoint savers.
///
/// Implementations convert values to `(type_tag, bytes)` pairs so storage
/// backends can choose JSON, binary, or encrypted representations without
/// changing checkpoint data structures. Unknown or mismatched tags produce
/// explicit serialization errors.
pub trait Serializer: Send + Sync {
    /// Serializes a value and attaches its type tag.
    fn dumps_typed<T>(&self, value: &T) -> Result<TypedBytes>
    where
        T: Serialize + 'static;

    /// Deserializes a value after validating its type tag.
    fn loads_typed<T>(&self, data: &TypedBytes) -> Result<T>
    where
        T: DeserializeOwned + 'static;

    /// Registers a custom type tag for a Rust type.
    fn register<T>(&mut self, tag: impl Into<String>) -> Result<()>
    where
        T: Serialize + DeserializeOwned + 'static;
}

/// Default JSON serializer with an in-memory type tag registry.
#[derive(Clone, Debug, Default)]
pub struct JsonSerializer {
    tags: BTreeMap<TypeId, String>,
    tag_owners: BTreeMap<String, TypeId>,
}

impl JsonSerializer {
    /// Creates a serializer with no custom type registrations.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the tag that will be attached to values of type `T`.
    pub fn tag_for<T: 'static>(&self) -> String {
        self.tags
            .get(&TypeId::of::<T>())
            .cloned()
            .unwrap_or_else(|| DEFAULT_TYPE_TAG.to_owned())
    }
}

impl Serializer for JsonSerializer {
    fn dumps_typed<T>(&self, value: &T) -> Result<TypedBytes>
    where
        T: Serialize + 'static,
    {
        let tag = self.tag_for::<T>();
        let bytes = serde_json::to_vec(value).map_err(|error| {
            GraphError::Serialization(format!("failed to serialize type `{tag}`: {error}"))
        })?;
        Ok((tag, bytes))
    }

    fn loads_typed<T>(&self, data: &TypedBytes) -> Result<T>
    where
        T: DeserializeOwned + 'static,
    {
        let (actual_tag, bytes) = data;
        let expected_tag = self.tag_for::<T>();
        if actual_tag != &expected_tag {
            if actual_tag == DEFAULT_TYPE_TAG || self.tag_owners.contains_key(actual_tag) {
                return Err(GraphError::Serialization(format!(
                    "type tag mismatch: expected `{expected_tag}`, got `{actual_tag}`"
                )));
            }
            return Err(GraphError::Serialization(format!(
                "unknown type tag `{actual_tag}`"
            )));
        }
        serde_json::from_slice(bytes).map_err(|error| {
            GraphError::Serialization(format!(
                "failed to deserialize type `{actual_tag}`: {error}"
            ))
        })
    }

    fn register<T>(&mut self, tag: impl Into<String>) -> Result<()>
    where
        T: Serialize + DeserializeOwned + 'static,
    {
        let tag = tag.into();
        if tag.is_empty() || tag == DEFAULT_TYPE_TAG {
            return Err(GraphError::Serialization(format!(
                "invalid type tag `{tag}`"
            )));
        }
        let type_id = TypeId::of::<T>();
        if let Some(existing) = self.tags.get(&type_id) {
            if existing == &tag {
                return Ok(());
            }
            return Err(GraphError::Serialization(format!(
                "type already registered with tag `{existing}`, cannot re-register as `{tag}`"
            )));
        }
        if let Some(owner) = self.tag_owners.get(&tag)
            && owner != &type_id
        {
            return Err(GraphError::Serialization(format!(
                "type tag `{tag}` is already registered to another type"
            )));
        }
        self.tags.insert(type_id, tag.clone());
        self.tag_owners.insert(tag, type_id);
        Ok(())
    }
}
