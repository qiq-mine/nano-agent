//! SQLite store implementation.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use nano_store::{Namespace, Store, StoreItem, StoreQuery};
use nano_types::{GraphError, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::schema::{db_error, migrate};

/// SQLite-backed [`Store`].
pub struct SqliteStore {
    conn: Mutex<Connection>,
}

impl SqliteStore {
    /// Opens or creates a database file.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path).map_err(db_error)?;
        migrate(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Creates an in-memory database.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(db_error)?;
        migrate(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| GraphError::Internal("sqlite store mutex poisoned".into()))
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn encode_ns(namespace: &[String]) -> Result<String> {
    serde_json::to_string(namespace).map_err(GraphError::from)
}

fn decode_ns(raw: &str) -> Result<Namespace> {
    serde_json::from_str(raw).map_err(GraphError::from)
}

fn purge_expired(conn: &Connection) -> Result<()> {
    conn.execute(
        "DELETE FROM store_items WHERE expires_at_ms IS NOT NULL AND expires_at_ms <= ?1",
        params![now_ms()],
    )
    .map_err(db_error)?;
    Ok(())
}

fn matches_filter(value: &Value, filter: &std::collections::BTreeMap<String, Value>) -> bool {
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

#[async_trait]
impl Store for SqliteStore {
    async fn get(&self, namespace: &[String], key: &str) -> Result<Option<Value>> {
        let conn = self.lock()?;
        purge_expired(&conn)?;
        let value: Option<String> = conn
            .query_row(
                "SELECT value_json FROM store_items WHERE namespace_json = ?1 AND key = ?2",
                params![encode_ns(namespace)?, key],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?;
        value
            .map(|raw| serde_json::from_str(&raw).map_err(GraphError::from))
            .transpose()
    }

    async fn put(
        &self,
        namespace: &[String],
        key: &str,
        value: Value,
        ttl: Option<Duration>,
    ) -> Result<()> {
        let conn = self.lock()?;
        let now = now_ms();
        let expires = ttl.map(|ttl| now.saturating_add(ttl.as_millis() as i64));
        conn.execute(
            "INSERT INTO store_items (namespace_json, key, value_json, expires_at_ms, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(namespace_json, key) DO UPDATE SET
                value_json = excluded.value_json,
                expires_at_ms = excluded.expires_at_ms,
                updated_at_ms = excluded.updated_at_ms",
            params![
                encode_ns(namespace)?,
                key,
                serde_json::to_string(&value)?,
                expires,
                now
            ],
        )
        .map_err(db_error)?;
        Ok(())
    }

    async fn delete(&self, namespace: &[String], key: &str) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM store_items WHERE namespace_json = ?1 AND key = ?2",
            params![encode_ns(namespace)?, key],
        )
        .map_err(db_error)?;
        Ok(())
    }

    async fn search(
        &self,
        namespace_prefix: &[String],
        query: StoreQuery,
    ) -> Result<Vec<StoreItem>> {
        let conn = self.lock()?;
        purge_expired(&conn)?;
        let mut stmt = conn
            .prepare("SELECT namespace_json, key, value_json FROM store_items")
            .map_err(db_error)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(db_error)?;
        let mut items = Vec::new();
        for row in rows {
            let (namespace_json, key, value_json) = row.map_err(db_error)?;
            let namespace = decode_ns(&namespace_json)?;
            if !namespace.starts_with(namespace_prefix) {
                continue;
            }
            let value: Value = serde_json::from_str(&value_json)?;
            if !matches_filter(&value, &query.filter) {
                continue;
            }
            items.push(StoreItem {
                namespace,
                key,
                value,
            });
        }
        items.sort_by(|left, right| {
            left.namespace
                .cmp(&right.namespace)
                .then(left.key.cmp(&right.key))
        });
        let offset = query.offset.unwrap_or(0);
        let items = items.into_iter().skip(offset);
        Ok(match query.limit {
            Some(limit) => items.take(limit).collect(),
            None => items.collect(),
        })
    }

    async fn list_namespaces(&self, prefix: &[String]) -> Result<Vec<Namespace>> {
        let conn = self.lock()?;
        purge_expired(&conn)?;
        let mut stmt = conn
            .prepare("SELECT DISTINCT namespace_json FROM store_items")
            .map_err(db_error)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(db_error)?;
        let mut namespaces = BTreeSet::new();
        for row in rows {
            let namespace = decode_ns(&row.map_err(db_error)?)?;
            if namespace.starts_with(prefix) {
                namespaces.insert(namespace);
            }
        }
        Ok(namespaces.into_iter().collect())
    }
}
