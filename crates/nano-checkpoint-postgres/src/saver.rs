//! PostgreSQL checkpoint saver backed by a connection pool.

use std::collections::BTreeMap;

use async_trait::async_trait;
use deadpool_postgres::{Manager, Pool};
use nano_checkpoint::{
    ChannelVersions, Checkpoint, CheckpointMetadata, CheckpointSaver, CheckpointTuple,
    JsonSerializer, ListOpts, PendingWrite, Serializer, TypedBytes, next_checkpoint_id,
    now_iso8601,
};
use nano_types::{GraphError, Result, RunnableConfig};
use serde_json::Value;

use crate::schema::{SCHEMA_VERSION, migrate, pg_error, pool_error};

const GET_BY_ID_SQL: &str = "SELECT checkpoint_id, parent_checkpoint_id, type_tag, checkpoint, \
     metadata_type_tag, metadata \
     FROM nano_agent_checkpoints \
     WHERE thread_id = $1 AND checkpoint_ns = $2 AND checkpoint_id = $3";

const GET_LATEST_SQL: &str = "SELECT checkpoint_id, parent_checkpoint_id, type_tag, checkpoint, \
     metadata_type_tag, metadata \
     FROM nano_agent_checkpoints \
     WHERE thread_id = $1 AND checkpoint_ns = $2 \
     ORDER BY checkpoint_id DESC LIMIT 1";

const LIST_SQL: &str = "SELECT thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id, \
     type_tag, checkpoint, metadata_type_tag, metadata \
     FROM nano_agent_checkpoints \
     WHERE ($1::text IS NULL OR thread_id = $1) \
       AND ($2::text IS NULL OR checkpoint_ns = $2) \
       AND ($3::text IS NULL OR checkpoint_id = $3) \
       AND ($4::text IS NULL OR checkpoint_id < $4) \
     ORDER BY thread_id ASC, checkpoint_ns ASC, checkpoint_id DESC";

const BLOB_SELECT_SQL: &str = "SELECT type_tag, value FROM nano_agent_checkpoint_blobs \
     WHERE thread_id = $1 AND checkpoint_ns = $2 AND channel = $3 AND version = $4";

const WRITES_SELECT_SQL: &str = "SELECT task_id, channel, type_tag, value \
     FROM nano_agent_checkpoint_writes \
     WHERE thread_id = $1 AND checkpoint_ns = $2 AND checkpoint_id = $3 \
     ORDER BY task_id ASC, idx ASC";

const CHECKPOINT_UPSERT_SQL: &str = "INSERT INTO nano_agent_checkpoints \
        (thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id, type_tag, checkpoint, \
         metadata_type_tag, metadata, created_at) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NOW()) \
     ON CONFLICT (thread_id, checkpoint_ns, checkpoint_id) DO UPDATE SET \
        parent_checkpoint_id = EXCLUDED.parent_checkpoint_id, \
        type_tag = EXCLUDED.type_tag, \
        checkpoint = EXCLUDED.checkpoint, \
        metadata_type_tag = EXCLUDED.metadata_type_tag, \
        metadata = EXCLUDED.metadata";

const BLOB_UPSERT_SQL: &str = "INSERT INTO nano_agent_checkpoint_blobs \
        (thread_id, checkpoint_ns, channel, version, type_tag, value) \
     VALUES ($1, $2, $3, $4, $5, $6) \
     ON CONFLICT (thread_id, checkpoint_ns, channel, version) DO UPDATE SET \
        type_tag = EXCLUDED.type_tag, \
        value = EXCLUDED.value";

const WRITE_INSERT_SQL: &str = "INSERT INTO nano_agent_checkpoint_writes \
        (thread_id, checkpoint_ns, checkpoint_id, task_id, idx, channel, type_tag, value) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
     ON CONFLICT (thread_id, checkpoint_ns, checkpoint_id, task_id, idx) DO NOTHING";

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

/// PostgreSQL-backed [`CheckpointSaver`] using a pluggable [`Serializer`].
///
/// Connections are managed by a pool so concurrent operations can run against
/// separate sessions. Schema creation and migrations run when the saver is
/// connected.
pub struct PostgresSaver<S = JsonSerializer> {
    serializer: S,
    pool: Pool,
    identity: String,
}

fn postgres_identity(config: &tokio_postgres::Config) -> String {
    let host = match config.get_hosts().first() {
        Some(tokio_postgres::config::Host::Tcp(host)) => host.clone(),
        #[cfg(unix)]
        Some(tokio_postgres::config::Host::Unix(path)) => path.to_string_lossy().into_owned(),
        None => String::new(),
    };
    let port = config.get_ports().first().copied().unwrap_or(5432);
    let user = config.get_user().unwrap_or("");
    let dbname = config.get_dbname().unwrap_or("");
    let options = config.get_options().unwrap_or("");
    format!("postgres://{user}@{host}:{port}/{dbname}?options={options}")
}

impl PostgresSaver<JsonSerializer> {
    /// Connects to the database at `url` and applies pending migrations.
    pub async fn connect(url: &str) -> Result<Self> {
        Self::connect_with_serializer(url, JsonSerializer::new()).await
    }
}

impl<S> PostgresSaver<S> {
    /// Connects with a custom serializer and applies pending migrations.
    pub async fn connect_with_serializer(url: &str, serializer: S) -> Result<Self> {
        let config: tokio_postgres::Config = url.parse().map_err(pg_error)?;
        let identity = postgres_identity(&config);
        let manager = Manager::new(config, tokio_postgres::NoTls);
        let pool = Pool::builder(manager)
            .max_size(16)
            .build()
            .map_err(|error| {
                GraphError::Internal(format!("postgres checkpoint pool error: {error}"))
            })?;
        migrate(&pool).await?;
        Ok(Self {
            serializer,
            pool,
            identity,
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

    /// Returns the latest schema version supported by this crate.
    pub const fn latest_schema_version() -> u32 {
        SCHEMA_VERSION
    }

    /// Returns the applied schema version.
    pub async fn schema_version(&self) -> Result<u32> {
        let client = self.pool.get().await.map_err(pool_error)?;
        let row = client
            .query_one(
                "SELECT COALESCE(MAX(version), 0) FROM nano_agent_checkpoint_migrations",
                &[],
            )
            .await
            .map_err(pg_error)?;
        let version: i32 = row.try_get(0).map_err(pg_error)?;
        u32::try_from(version).map_err(|_| {
            GraphError::Internal(format!(
                "invalid postgres checkpoint schema version {version}"
            ))
        })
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
            "channel version {version} exceeds postgres integer range"
        ))
    })
}

fn read_stored(row: &tokio_postgres::Row) -> Result<StoredCheckpoint> {
    Ok(StoredCheckpoint {
        checkpoint_id: row.try_get(0).map_err(pg_error)?,
        parent_checkpoint_id: row.try_get(1).map_err(pg_error)?,
        header: (
            row.try_get(2).map_err(pg_error)?,
            row.try_get(3).map_err(pg_error)?,
        ),
        metadata: (
            row.try_get(4).map_err(pg_error)?,
            row.try_get(5).map_err(pg_error)?,
        ),
    })
}

fn read_scoped(row: &tokio_postgres::Row) -> Result<ScopedStored> {
    Ok(ScopedStored {
        thread_id: row.try_get(0).map_err(pg_error)?,
        checkpoint_ns: row.try_get(1).map_err(pg_error)?,
        stored: StoredCheckpoint {
            checkpoint_id: row.try_get(2).map_err(pg_error)?,
            parent_checkpoint_id: row.try_get(3).map_err(pg_error)?,
            header: (
                row.try_get(4).map_err(pg_error)?,
                row.try_get(5).map_err(pg_error)?,
            ),
            metadata: (
                row.try_get(6).map_err(pg_error)?,
                row.try_get(7).map_err(pg_error)?,
            ),
        },
    })
}

impl<S: Serializer> PostgresSaver<S> {
    async fn materialize(
        &self,
        client: &tokio_postgres::Client,
        base: &RunnableConfig,
        thread_id: &str,
        checkpoint_ns: &str,
        stored: &StoredCheckpoint,
    ) -> Result<CheckpointTuple> {
        let mut checkpoint: Checkpoint = self.serializer.loads_typed(&stored.header)?;
        let metadata: CheckpointMetadata = self.serializer.loads_typed(&stored.metadata)?;
        checkpoint.id = stored.checkpoint_id.clone();

        for (channel, version) in &checkpoint.channel_versions {
            let version_i64 = version_to_i64(*version)?;
            let row = client
                .query_opt(
                    BLOB_SELECT_SQL,
                    &[&thread_id, &checkpoint_ns, channel, &version_i64],
                )
                .await
                .map_err(pg_error)?;
            if let Some(row) = row {
                let tag: Option<String> = row.try_get(0).map_err(pg_error)?;
                let bytes: Option<Vec<u8>> = row.try_get(1).map_err(pg_error)?;
                if let (Some(tag), Some(bytes)) = (tag, bytes) {
                    let value: Value = self.serializer.loads_typed(&(tag, bytes))?;
                    checkpoint.channel_values.insert(channel.clone(), value);
                }
            }
        }

        let write_rows = client
            .query(
                WRITES_SELECT_SQL,
                &[&thread_id, &checkpoint_ns, &stored.checkpoint_id],
            )
            .await
            .map_err(pg_error)?;
        let mut pending_writes = Vec::with_capacity(write_rows.len());
        for row in write_rows {
            let task_id: String = row.try_get(0).map_err(pg_error)?;
            let channel: String = row.try_get(1).map_err(pg_error)?;
            let tag: String = row.try_get(2).map_err(pg_error)?;
            let bytes: Vec<u8> = row.try_get(3).map_err(pg_error)?;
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
impl<S: Serializer> CheckpointSaver for PostgresSaver<S> {
    async fn get_tuple(&self, config: &RunnableConfig) -> Result<Option<CheckpointTuple>> {
        let Some(thread_id) = config
            .thread_id
            .as_deref()
            .filter(|thread_id| !thread_id.is_empty())
        else {
            return Ok(None);
        };
        let checkpoint_ns = config.checkpoint_ns().to_owned();
        let client = self.pool.get().await.map_err(pool_error)?;
        let stored = match config
            .checkpoint_id
            .as_deref()
            .filter(|checkpoint_id| !checkpoint_id.is_empty())
        {
            Some(checkpoint_id) => client
                .query_opt(GET_BY_ID_SQL, &[&thread_id, &checkpoint_ns, &checkpoint_id])
                .await
                .map_err(pg_error)?,
            None => client
                .query_opt(GET_LATEST_SQL, &[&thread_id, &checkpoint_ns])
                .await
                .map_err(pg_error)?,
        };
        let Some(row) = stored else {
            return Ok(None);
        };
        let stored = read_stored(&row)?;
        self.materialize(&client, config, thread_id, &checkpoint_ns, &stored)
            .await
            .map(Some)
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
        let thread_param: Option<&str> = thread_filter;
        let ns_param: Option<&str> = ns_filter;
        let id_param: Option<&str> = id_filter;
        let before_param: Option<&str> = before_id;

        let client = self.pool.get().await.map_err(pool_error)?;
        let rows = client
            .query(
                LIST_SQL,
                &[&thread_param, &ns_param, &id_param, &before_param],
            )
            .await
            .map_err(pg_error)?;
        let mut results = Vec::new();
        for row in rows {
            let scoped = read_scoped(&row)?;
            let metadata: CheckpointMetadata =
                self.serializer.loads_typed(&scoped.stored.metadata)?;
            if !metadata_matches(&metadata, &opts.filter)? {
                continue;
            }
            let tuple = self
                .materialize(
                    &client,
                    config,
                    &scoped.thread_id,
                    &scoped.checkpoint_ns,
                    &scoped.stored,
                )
                .await?;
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

        let mut client = self.pool.get().await.map_err(pool_error)?;
        let tx = client.transaction().await.map_err(pg_error)?;
        tx.execute(
            CHECKPOINT_UPSERT_SQL,
            &[
                &thread_id,
                &checkpoint_ns,
                &checkpoint_id,
                &parent_checkpoint_id,
                &header.0,
                &header.1,
                &metadata.0,
                &metadata.1,
            ],
        )
        .await
        .map_err(pg_error)?;
        for (channel, version, typed) in blobs {
            let (tag, value): (Option<&str>, Option<&[u8]>) = match &typed {
                Some((tag, bytes)) => (Some(tag.as_str()), Some(bytes.as_slice())),
                None => (None, None),
            };
            tx.execute(
                BLOB_UPSERT_SQL,
                &[&thread_id, &checkpoint_ns, &channel, &version, &tag, &value],
            )
            .await
            .map_err(pg_error)?;
        }
        tx.commit().await.map_err(pg_error)?;
        drop(client);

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
            let idx = i32::try_from(idx).map_err(|_| {
                GraphError::InvalidUpdate("pending write index exceeds postgres range".into())
            })?;
            let typed = self.serializer.dumps_typed(&write.value)?;
            typed_writes.push((idx, write.channel.clone(), typed));
        }

        let mut client = self.pool.get().await.map_err(pool_error)?;
        let tx = client.transaction().await.map_err(pg_error)?;
        for (idx, channel, (tag, value)) in typed_writes {
            tx.execute(
                WRITE_INSERT_SQL,
                &[
                    &thread_id,
                    &checkpoint_ns,
                    &checkpoint_id,
                    &task_id,
                    &idx,
                    &channel,
                    &tag,
                    &value,
                ],
            )
            .await
            .map_err(pg_error)?;
        }
        tx.commit().await.map_err(pg_error)?;
        Ok(())
    }

    fn backend_identity(&self) -> Option<String> {
        Some(self.identity.clone())
    }
}
