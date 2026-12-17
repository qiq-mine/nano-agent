//! Store trait, namespace addressing, and search queries.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use nano_agent_types::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A hierarchical namespace path addressing store entries.
pub type Namespace = Vec<String>;

/// One stored entry returned by [`Store::search`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoreItem {
    /// Full namespace path of the entry.
    pub namespace: Namespace,
    /// Entry key within its namespace.
    pub key: String,
    /// Stored JSON value.
    pub value: Value,
}

/// Query options for [`Store::search`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoreQuery {
    /// Top-level field equality filter applied to object values.
    pub filter: BTreeMap<String, Value>,
    /// Maximum number of matching entries to return.
    pub limit: Option<usize>,
    /// Number of matching entries to skip before collecting results.
    pub offset: Option<usize>,
}

impl StoreQuery {
    /// Creates an empty query matching every live entry in the namespace prefix.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the top-level equality filter.
    pub fn with_filter(mut self, filter: BTreeMap<String, Value>) -> Self {
        self.filter = filter;
        self
    }

    /// Sets the maximum number of returned entries.
    pub const fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Sets the number of matching entries to skip.
    pub const fn with_offset(mut self, offset: usize) -> Self {
        self.offset = Some(offset);
        self
    }
}

/// Cross-thread JSON key-value storage contract.
#[async_trait]
pub trait Store: Send + Sync {
    /// Fetches the value stored under `namespace` and `key`.
    async fn get(&self, namespace: &[String], key: &str) -> Result<Option<Value>>;

    /// Stores or replaces `value` under `namespace` and `key`.
    ///
    /// When `ttl` is provided, the entry expires once the duration elapses.
    async fn put(
        &self,
        namespace: &[String],
        key: &str,
        value: Value,
        ttl: Option<Duration>,
    ) -> Result<()>;

    /// Removes the entry under `namespace` and `key`, if it exists.
    async fn delete(&self, namespace: &[String], key: &str) -> Result<()>;

    /// Searches live entries whose namespace starts with `namespace_prefix`.
    async fn search(
        &self,
        namespace_prefix: &[String],
        query: StoreQuery,
    ) -> Result<Vec<StoreItem>>;

    /// Lists distinct namespaces with live entries that start with `prefix`.
    async fn list_namespaces(&self, prefix: &[String]) -> Result<Vec<Namespace>>;
}
