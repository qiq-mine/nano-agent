//! In-memory [`Store`] with lazy TTL expiration.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use nano_agent_types::{GraphError, Result};
use serde_json::Value;

use crate::store::{Namespace, Store, StoreItem, StoreQuery};

struct Entry {
    value: Value,
    expires_at: Option<Instant>,
}

impl Entry {
    fn is_expired(&self, now: Instant) -> bool {
        self.expires_at.is_some_and(|expires_at| expires_at <= now)
    }
}

type EntryKey = (Namespace, String);

/// In-memory [`Store`] protected by a mutex.
///
/// Expired entries are ignored on reads and lazily purged during lookups,
/// searches, and namespace listings.
#[derive(Default)]
pub struct MemoryStore {
    entries: Mutex<BTreeMap<EntryKey, Entry>>,
}

impl MemoryStore {
    /// Creates an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<MutexGuard<'_, BTreeMap<EntryKey, Entry>>> {
        self.entries
            .lock()
            .map_err(|_| GraphError::Internal("store mutex poisoned".into()))
    }

    fn purge_expired(entries: &mut BTreeMap<EntryKey, Entry>) {
        let now = Instant::now();
        entries.retain(|_, entry| !entry.is_expired(now));
    }
}

#[async_trait]
impl Store for MemoryStore {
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

    async fn search(
        &self,
        namespace_prefix: &[String],
        query: StoreQuery,
    ) -> Result<Vec<StoreItem>> {
        let mut entries = self.lock()?;
        Self::purge_expired(&mut entries);
        let mut items = Vec::new();
        for ((namespace, key), entry) in entries.iter() {
            if !namespace.starts_with(namespace_prefix)
                || !matches_filter(&entry.value, &query.filter)
            {
                continue;
            }
            items.push(StoreItem {
                namespace: namespace.clone(),
                key: key.clone(),
                value: entry.value.clone(),
            });
        }
        let offset = query.offset.unwrap_or(0);
        let items = items.into_iter().skip(offset);
        Ok(match query.limit {
            Some(limit) => items.take(limit).collect(),
            None => items.collect(),
        })
    }

    async fn list_namespaces(&self, prefix: &[String]) -> Result<Vec<Namespace>> {
        let mut entries = self.lock()?;
        Self::purge_expired(&mut entries);
        let mut namespaces = BTreeSet::new();
        for (namespace, _) in entries.keys() {
            if namespace.starts_with(prefix) {
                namespaces.insert(namespace.clone());
            }
        }
        Ok(namespaces.into_iter().collect())
    }
}

fn matches_filter(value: &Value, filter: &BTreeMap<String, Value>) -> bool {
    if filter.is_empty() {
        return true;
    }
    let Some(object) = value.as_object() else {
        return false;
    };
    filter
        .iter()
        .all(|(field, expected)| object.get(field) == Some(expected))
}
