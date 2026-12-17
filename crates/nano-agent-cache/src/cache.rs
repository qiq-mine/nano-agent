//! Node result cache trait and deterministic content hashing.

use std::time::Duration;

use async_trait::async_trait;
use nano_agent_types::Result;
use serde_json::Value;

/// Cache contract for node results keyed by namespace and hash key.
#[async_trait]
pub trait Cache: Send + Sync {
    /// Fetches a cached value, returning `None` when missing or expired.
    async fn get(&self, namespace: &[String], key: &str) -> Result<Option<Value>>;

    /// Stores a value under `namespace` and `key` with an optional TTL.
    async fn put(
        &self,
        namespace: &[String],
        key: &str,
        value: Value,
        ttl: Option<Duration>,
    ) -> Result<()>;

    /// Removes a cached value, if present.
    async fn delete(&self, namespace: &[String], key: &str) -> Result<()>;
}

/// Computes a stable 128-bit content hash of a JSON value as a hex key.
pub fn hash_key(value: &Value) -> Result<String> {
    let bytes = serde_json::to_vec(value)?;
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    Ok(format!("{hash:032x}"))
}
