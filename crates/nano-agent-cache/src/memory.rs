//! In-memory [`Cache`] with lazy TTL expiration.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use nano_agent_types::{GraphError, Result};
use serde_json::Value;

use crate::cache::Cache;

struct Entry {
    value: Value,
    expires_at: Option<Instant>,
}

impl Entry {
    fn is_expired(&self, now: Instant) -> bool {
        self.expires_at.is_some_and(|expires_at| expires_at <= now)
    }
}

type EntryKey = (Vec<String>, String);

/// In-memory [`Cache`] protected by a mutex.
///
/// Expired entries are ignored on reads and removed lazily.
#[derive(Default)]
pub struct MemoryCache {
    entries: Mutex<BTreeMap<EntryKey, Entry>>,
}

impl MemoryCache {
    /// Creates an empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<MutexGuard<'_, BTreeMap<EntryKey, Entry>>> {
        self.entries
            .lock()
            .map_err(|_| GraphError::Internal("cache mutex poisoned".into()))
    }
}

#[async_trait]
impl Cache for MemoryCache {
    async fn get(&self, namespace: &[String], key: &str) -> Result<Option<Value>> {
        let mut entries = self.lock()?;
        let entry_key = (namespace.to_vec(), key.to_owned());
        let now = Instant::now();
        if entries
            .get(&entry_key)
            .is_some_and(|entry| entry.is_expired(now))
        {
            entries.remove(&entry_key);
            return Ok(None);
        }
        Ok(entries.get(&entry_key).map(|entry| entry.value.clone()))
    }

    async fn put(
        &self,
        namespace: &[String],
        key: &str,
        value: Value,
        ttl: Option<Duration>,
    ) -> Result<()> {
        let now = Instant::now();
        let expires_at = ttl.and_then(|ttl| now.checked_add(ttl));
        self.lock()?.insert(
            (namespace.to_vec(), key.to_owned()),
            Entry { value, expires_at },
        );
        Ok(())
    }

    async fn delete(&self, namespace: &[String], key: &str) -> Result<()> {
        let _ = self.lock()?.remove(&(namespace.to_vec(), key.to_owned()));
        Ok(())
    }
}
