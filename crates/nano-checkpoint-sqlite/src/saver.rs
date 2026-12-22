//! SQLite checkpoint saver with migrations and transactional writes.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use nano_checkpoint::{
    ChannelVersions, Checkpoint, CheckpointMetadata, CheckpointSaver, CheckpointTuple,
    JsonSerializer, ListOpts, PendingWrite, Serializer, TypedBytes, next_checkpoint_id,
    now_iso8601,
};
use nano_types::{GraphError, Result, RunnableConfig};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use serde_json::Value;

use crate::schema::{SCHEMA_VERSION, configure, db_error, migrate, read_schema_version};

struct StoredCheckpoint {
    checkpoint_id: String,
    parent_checkpoint_id: Option<String>,
    header: TypedBytes,
    metadata: TypedBytes,
}

struct ScopedStored {
    thread_id: String,
    checkpoint_ns: String,
    stored: StoredCheckpoint,
}

/// SQLite-backed [`CheckpointSaver`] using a pluggable [`Serializer`].
///
/// The saver keeps one connection guarded by a mutex. Schema creation and
/// migrations run when the saver is opened; checkpoint headers, channel blobs,
/// and pending writes are stored in separate tables.
static MEMORY_SQLITE_SAVER_IDS: AtomicU64 = AtomicU64::new(0);

pub struct SqliteSaver<S = JsonSerializer> {
    serializer: S,
    conn: Mutex<Connection>,
    identity: String,
}

fn sqlite_identity(path: &Path) -> String {
    if path == Path::new(":memory:") {
        let id = MEMORY_SQLITE_SAVER_IDS.fetch_add(1, Ordering::Relaxed);
        return format!("sqlite:memory:{}:{id}", std::process::id());
    }
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|dir| dir.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    });
    format!("sqlite:{}", resolved.display())
}

impl SqliteSaver<JsonSerializer> {
    /// Opens (or creates) a database file and applies pending migrations.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::with_serializer(path, JsonSerializer::new())
    }

    /// Creates an in-memory database and applies migrations.
    pub fn open_in_memory() -> Result<Self> {
        Self::in_memory_with_serializer(JsonSerializer::new())
    }
}

impl<S> SqliteSaver<S> {
    /// Opens (or creates) a database file with a custom serializer.
    pub fn with_serializer(path: impl AsRef<Path>, serializer: S) -> Result<Self> {
        let path = path.as_ref();
        let mut conn = Connection::open(path).map_err(db_error)?;
        configure(&conn, true)?;
        migrate(&mut conn)?;
        Ok(Self {
            serializer,
            conn: Mutex::new(conn),
            identity: sqlite_identity(path),
        })
    }

    /// Creates an in-memory database with a custom serializer.
    pub fn in_memory_with_serializer(serializer: S) -> Result<Self> {
        let mut conn = Connection::open_in_memory().map_err(db_error)?;
        configure(&conn, false)?;
        migrate(&mut conn)?;
        let id = MEMORY_SQLITE_SAVER_IDS.fetch_add(1, Ordering::Relaxed);
        Ok(Self {
            serializer,
            conn: Mutex::new(conn),
            identity: format!("sqlite:memory:{}:{id}", std::process::id()),
        })
    }

    /// Returns a shared reference to the serializer.
    pub const fn serializer(&self) -> &S {
        &self.serializer
    }

    /// Returns a mutable reference to the serializer.
    pub const fn serializer_mut(&mut self) -> &mut S {
        &mut self.serializer
    }

    /// Returns the applied schema version.
    pub fn schema_version(&self) -> Result<u32> {
        let conn = self.lock_conn()?;
        read_schema_version(&conn)
    }

    /// Returns the latest schema version supported by this crate.
    pub const fn latest_schema_version() -> u32 {
        SCHEMA_VERSION
    }

    fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| GraphError::Internal("sqlite checkpoint mutex poisoned".into()))
    }
}

fn configured(
    base: &RunnableConfig,
    thread_id: &str,
    checkpoint_ns: &str,
    checkpoint_id: &str,
) -> RunnableConfig {
    let mut config = base.clone();
    config.thread_id = Some(thread_id.to_owned());
    config.checkpoint_ns = if checkpoint_ns.is_empty() {
        None
    } else {
        Some(checkpoint_ns.to_owned())
    };
    config.checkpoint_id = Some(checkpoint_id.to_owned());
    config
}

fn metadata_matches(
    metadata: &CheckpointMetadata,
    filter: &BTreeMap<String, Value>,
) -> Result<bool> {
    if filter.is_empty() {
        return Ok(true);
    }
    let value = serde_json::to_value(metadata)?;
    let Some(object) = value.as_object() else {
        return Ok(false);
    };
    Ok(filter
        .iter()
        .all(|(key, expected)| object.get(key) == Some(expected)))
}

fn version_to_i64(version: u64) -> Result<i64> {
    i64::try_from(version).map_err(|_| {
        GraphError::InvalidUpdate(format!(
            "channel version {version} exceeds sqlite integer range"
        ))
    })
}

fn read_stored_checkpoint(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredCheckpoint> {
    Ok(StoredCheckpoint {
        checkpoint_id: row.get(0)?,
        parent_checkpoint_id: row.get(1)?,
        header: (row.get(2)?, row.get(3)?),
        metadata: (row.get(4)?, row.get(5)?),
    })
}

fn read_scoped_stored(row: &rusqlite::Row<'_>) -> rusqlite::Result<ScopedStored> {
    Ok(ScopedStored {
        thread_id: row.get(0)?,
        checkpoint_ns: row.get(1)?,
        stored: StoredCheckpoint {
            checkpoint_id: row.get(2)?,
            parent_checkpoint_id: row.get(3)?,
            header: (row.get(4)?, row.get(5)?),
            metadata: (row.get(6)?, row.get(7)?),
        },
    })
}

impl<S: Serializer> SqliteSaver<S> {
    fn materialize(
        &self,
        base: &RunnableConfig,
        thread_id: &str,
        checkpoint_ns: &str,
        stored: &StoredCheckpoint,
        conn: &Connection,
    ) -> Result<CheckpointTuple> {
        let mut checkpoint: Checkpoint = self.serializer.loads_typed(&stored.header)?;
        let metadata: CheckpointMetadata = self.serializer.loads_typed(&stored.metadata)?;
        checkpoint.id = stored.checkpoint_id.clone();

        for (channel, version) in &checkpoint.channel_versions {
            let version_i64 = version_to_i64(*version)?;
            let blob: Option<(Option<String>, Option<Vec<u8>>)> = conn
                .query_row(
                    "SELECT type_tag, value FROM nano_agent_checkpoint_blobs
                     WHERE thread_id = ?1 AND checkpoint_ns = ?2 AND channel = ?3 AND version = ?4",
                    params![thread_id, checkpoint_ns, channel, version_i64],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(db_error)?;
            if let Some((Some(tag), Some(bytes))) = blob {
                let value: Value = self.serializer.loads_typed(&(tag, bytes))?;
                checkpoint.channel_values.insert(channel.clone(), value);
            }
        }

        let mut stmt = conn
            .prepare(
                "SELECT task_id, channel, type_tag, value FROM nano_agent_checkpoint_writes
                 WHERE thread_id = ?1 AND checkpoint_ns = ?2 AND checkpoint_id = ?3
                 ORDER BY task_id ASC, idx ASC",
            )
            .map_err(db_error)?;
        let rows = stmt
            .query_map(
                params![thread_id, checkpoint_ns, stored.checkpoint_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Vec<u8>>(3)?,
                    ))
                },
            )
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        drop(stmt);
        let mut pending_writes = Vec::with_capacity(rows.len());
        for (task_id, channel, tag, bytes) in rows {
            let value: Value = self.serializer.loads_typed(&(tag, bytes))?;
            pending_writes.push(PendingWrite {
                task_id,
                channel,
                value,
            });
        }

        let parent_config = stored.parent_checkpoint_id.as_ref().map(|parent_id| {
            let mut config = RunnableConfig::new()
                .with_thread_id(thread_id.to_owned())
                .with_checkpoint_id(parent_id.clone());
            if !checkpoint_ns.is_empty() {
                config = config.with_checkpoint_ns(checkpoint_ns.to_owned());
            }
            config
        });

        Ok(CheckpointTuple {
            config: configured(base, thread_id, checkpoint_ns, &stored.checkpoint_id),
            checkpoint,
            metadata,
            parent_config,
            pending_writes,
        })
    }
}

#[async_trait]
impl<S: Serializer> CheckpointSaver for SqliteSaver<S> {
    async fn get_tuple(&self, config: &RunnableConfig) -> Result<Option<CheckpointTuple>> {
        let Some(thread_id) = config
            .thread_id
            .as_deref()
            .filter(|thread_id| !thread_id.is_empty())
        else {
            return Ok(None);
        };
        let checkpoint_ns = config.checkpoint_ns().to_owned();
        let conn = self.lock_conn()?;
        let stored = match config
            .checkpoint_id
            .as_deref()
            .filter(|checkpoint_id| !checkpoint_id.is_empty())
        {
            Some(checkpoint_id) => conn
                .query_row(
                    "SELECT checkpoint_id, parent_checkpoint_id, type_tag, checkpoint,
                            metadata_type_tag, metadata
                     FROM nano_agent_checkpoints
                     WHERE thread_id = ?1 AND checkpoint_ns = ?2 AND checkpoint_id = ?3",
                    params![thread_id, checkpoint_ns, checkpoint_id],
                    read_stored_checkpoint,
                )
                .optional()
                .map_err(db_error)?,
            None => conn
                .query_row(
                    "SELECT checkpoint_id, parent_checkpoint_id, type_tag, checkpoint,
                            metadata_type_tag, metadata
                     FROM nano_agent_checkpoints
                     WHERE thread_id = ?1 AND checkpoint_ns = ?2
                     ORDER BY checkpoint_id DESC LIMIT 1",
                    params![thread_id, checkpoint_ns],
                    read_stored_checkpoint,
                )
                .optional()
                .map_err(db_error)?,
        };
        match stored {
            Some(stored) => self
                .materialize(config, thread_id, &checkpoint_ns, &stored, &conn)
                .map(Some),
            None => Ok(None),
        }
    }

    async fn list(&self, config: &RunnableConfig, opts: ListOpts) -> Result<Vec<CheckpointTuple>> {
        let limit = opts.limit.unwrap_or(usize::MAX);
        if limit == 0 {
            return Ok(Vec::new());
        }
        let thread_filter = config.thread_id.as_deref();
        let ns_filter = match thread_filter {
            Some(_) => Some(config.checkpoint_ns()),
            None => config.checkpoint_ns.as_deref(),
        };
        let id_filter = config.checkpoint_id.as_deref();
        let before_id = opts
            .before
            .as_ref()
            .and_then(|before| before.checkpoint_id.as_deref());

        let mut sql = String::from(
            "SELECT thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id,
                    type_tag, checkpoint, metadata_type_tag, metadata
             FROM nano_agent_checkpoints WHERE 1 = 1",
        );
        let mut query_params: Vec<SqlValue> = Vec::new();
        if let Some(thread_id) = thread_filter {
            sql.push_str(" AND thread_id = ?");
            query_params.push(thread_id.to_owned().into());
        }
        if let Some(namespace) = ns_filter {
            sql.push_str(" AND checkpoint_ns = ?");
            query_params.push(namespace.to_owned().into());
        }
        if let Some(checkpoint_id) = id_filter {
            sql.push_str(" AND checkpoint_id = ?");
            query_params.push(checkpoint_id.to_owned().into());
        }
        if let Some(before) = before_id {
            sql.push_str(" AND checkpoint_id < ?");
            query_params.push(before.to_owned().into());
        }
        sql.push_str(" ORDER BY thread_id ASC, checkpoint_ns ASC, checkpoint_id DESC");

        let conn = self.lock_conn()?;
        let rows = {
            let mut stmt = conn.prepare(&sql).map_err(db_error)?;
            let mapped = stmt
                .query_map(params_from_iter(query_params), read_scoped_stored)
                .map_err(db_error)?;
            mapped
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_error)?
        };

        let mut results = Vec::new();
        for row in rows {
            let metadata: CheckpointMetadata = self.serializer.loads_typed(&row.stored.metadata)?;
            if !metadata_matches(&metadata, &opts.filter)? {
                continue;
            }
            let tuple = self.materialize(
                config,
                &row.thread_id,
                &row.checkpoint_ns,
                &row.stored,
                &conn,
            )?;
            results.push(tuple);
            if results.len() >= limit {
                break;
            }
        }
        Ok(results)
    }

    async fn put(
        &self,
        config: &RunnableConfig,
        mut checkpoint: Checkpoint,
        metadata: CheckpointMetadata,
        new_versions: ChannelVersions,
    ) -> Result<RunnableConfig> {
        let Some(thread_id) = config
            .thread_id
            .as_deref()
            .filter(|thread_id| !thread_id.is_empty())
            .map(str::to_owned)
        else {
            return Err(GraphError::InvalidUpdate(
                "thread_id is required to store checkpoints".into(),
            ));
        };
        let checkpoint_ns = config.checkpoint_ns().to_owned();
        if checkpoint.id.is_empty() {
            checkpoint.id = next_checkpoint_id();
        }
        if checkpoint.ts.is_empty() {
            checkpoint.ts = now_iso8601();
        }
        let checkpoint_id = checkpoint.id.clone();
        let parent_checkpoint_id = config
            .checkpoint_id
            .as_deref()
            .filter(|checkpoint_id| !checkpoint_id.is_empty())
            .map(str::to_owned);

        let mut blobs = Vec::with_capacity(new_versions.len());
        for (channel, version) in &new_versions {
            let typed = match checkpoint.channel_values.get(channel) {
                Some(value) => Some(self.serializer.dumps_typed(value)?),
                None => None,
            };
            blobs.push((channel.clone(), version_to_i64(*version)?, typed));
        }
        let mut header = checkpoint;
        header.channel_values.clear();
        let header = self.serializer.dumps_typed(&header)?;
        let metadata = self.serializer.dumps_typed(&metadata)?;

        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        tx.execute(
            "INSERT INTO nano_agent_checkpoints
                (thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id,
                 type_tag, checkpoint, metadata_type_tag, metadata, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(thread_id, checkpoint_ns, checkpoint_id) DO UPDATE SET
                parent_checkpoint_id = excluded.parent_checkpoint_id,
                type_tag = excluded.type_tag,
                checkpoint = excluded.checkpoint,
                metadata_type_tag = excluded.metadata_type_tag,
                metadata = excluded.metadata",
            params![
                thread_id,
                checkpoint_ns,
                checkpoint_id,
                parent_checkpoint_id,
                header.0,
                header.1,
                metadata.0,
                metadata.1,
                now_iso8601(),
            ],
        )
        .map_err(db_error)?;
        for (channel, version, typed) in blobs {
            let (tag, value): (Option<String>, Option<Vec<u8>>) = match typed {
                Some((tag, bytes)) => (Some(tag), Some(bytes)),
                None => (None, None),
            };
            tx.execute(
                "INSERT INTO nano_agent_checkpoint_blobs
                    (thread_id, checkpoint_ns, channel, version, type_tag, value)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(thread_id, checkpoint_ns, channel, version) DO UPDATE SET
                    type_tag = excluded.type_tag,
                    value = excluded.value",
                params![thread_id, checkpoint_ns, channel, version, tag, value],
            )
            .map_err(db_error)?;
        }
        tx.commit().map_err(db_error)?;
        drop(conn);

        Ok(configured(
            config,
            &thread_id,
            &checkpoint_ns,
            &checkpoint_id,
        ))
    }

    async fn put_writes(
        &self,
        config: &RunnableConfig,
        writes: &[PendingWrite],
        task_id: &str,
    ) -> Result<()> {
        let Some(thread_id) = config
            .thread_id
            .as_deref()
            .filter(|thread_id| !thread_id.is_empty())
            .map(str::to_owned)
        else {
            return Err(GraphError::InvalidUpdate(
                "thread_id is required to store pending writes".into(),
            ));
        };
        let Some(checkpoint_id) = config
            .checkpoint_id
            .as_deref()
            .filter(|checkpoint_id| !checkpoint_id.is_empty())
            .map(str::to_owned)
        else {
            return Err(GraphError::InvalidUpdate(
                "checkpoint_id is required to store pending writes".into(),
            ));
        };
        let checkpoint_ns = config.checkpoint_ns().to_owned();

        let mut typed_writes = Vec::with_capacity(writes.len());
        for (idx, write) in writes.iter().enumerate() {
            let typed = self.serializer.dumps_typed(&write.value)?;
            typed_writes.push((idx, write.channel.clone(), typed));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        for (idx, channel, (tag, value)) in typed_writes {
            let idx = i64::try_from(idx).map_err(|_| {
                GraphError::InvalidUpdate("pending write index exceeds sqlite range".into())
            })?;
            tx.execute(
                "INSERT OR IGNORE INTO nano_agent_checkpoint_writes
                    (thread_id, checkpoint_ns, checkpoint_id, task_id, idx, channel, type_tag, value)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    thread_id,
                    checkpoint_ns,
                    checkpoint_id,
                    task_id,
                    idx,
                    channel,
                    tag,
                    value
                ],
            )
            .map_err(db_error)?;
        }
        tx.commit().map_err(db_error)?;
        Ok(())
    }

    fn backend_identity(&self) -> Option<String> {
        Some(self.identity.clone())
    }
}
