//! PostgreSQL schema and migrations for the checkpoint saver.

use deadpool_postgres::Pool;
use nano_types::{GraphError, Result};

/// Current PostgreSQL checkpoint schema version.
pub const SCHEMA_VERSION: u32 = 1;

const MIGRATION_LOCK_KEY: i64 = 0x6e61_6e6f_6167_656e_i64;

const MIGRATIONS: &[(u32, &str)] = &[(
    1,
    r#"
CREATE TABLE IF NOT EXISTS nano_harness_checkpoints (
    thread_id TEXT NOT NULL,
    checkpoint_ns TEXT NOT NULL,
    checkpoint_id TEXT NOT NULL,
    parent_checkpoint_id TEXT,
    type_tag TEXT NOT NULL,
    checkpoint BYTEA NOT NULL,
    metadata_type_tag TEXT NOT NULL,
    metadata BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id)
);

CREATE TABLE IF NOT EXISTS nano_harness_checkpoint_blobs (
    thread_id TEXT NOT NULL,
    checkpoint_ns TEXT NOT NULL,
    channel TEXT NOT NULL,
    version BIGINT NOT NULL,
    type_tag TEXT,
    value BYTEA,
    PRIMARY KEY (thread_id, checkpoint_ns, channel, version)
);

CREATE TABLE IF NOT EXISTS nano_harness_checkpoint_writes (
    thread_id TEXT NOT NULL,
    checkpoint_ns TEXT NOT NULL,
    checkpoint_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    idx INTEGER NOT NULL,
    channel TEXT NOT NULL,
    type_tag TEXT NOT NULL,
    value BYTEA NOT NULL,
    PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id, task_id, idx)
);
"#,
)];

pub(crate) fn pg_error(error: tokio_postgres::Error) -> GraphError {
    GraphError::Internal(format!("postgres checkpoint error: {error}"))
}

pub(crate) fn pool_error(error: deadpool_postgres::PoolError) -> GraphError {
    GraphError::Internal(format!("postgres checkpoint pool error: {error}"))
}

pub(crate) async fn migrate(pool: &Pool) -> Result<()> {
    let mut client = pool.get().await.map_err(pool_error)?;
    let tx = client.transaction().await.map_err(pg_error)?;
    let lock_sql = format!("SELECT pg_advisory_xact_lock({MIGRATION_LOCK_KEY})");
    tx.batch_execute(&lock_sql).await.map_err(pg_error)?;
    tx.batch_execute(
        "CREATE TABLE IF NOT EXISTS nano_harness_checkpoint_migrations (
            version INTEGER PRIMARY KEY,
            applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .await
    .map_err(pg_error)?;
    let row = tx
        .query_one(
            "SELECT COALESCE(MAX(version), 0) FROM nano_harness_checkpoint_migrations",
            &[],
        )
        .await
        .map_err(pg_error)?;
    let current: i32 = row.try_get(0).map_err(pg_error)?;
    let latest = i32::try_from(SCHEMA_VERSION).map_err(|_| {
        GraphError::Internal(format!("invalid postgres schema version {SCHEMA_VERSION}"))
    })?;
    if current > latest {
        return Err(GraphError::Internal(format!(
            "postgres checkpoint schema version {current} is newer than supported version {SCHEMA_VERSION}"
        )));
    }
    for (version, sql) in MIGRATIONS {
        let version_i32 = i32::try_from(*version).map_err(|_| {
            GraphError::Internal(format!("invalid postgres migration version {version}"))
        })?;
        if version_i32 > current {
            tx.batch_execute(sql).await.map_err(pg_error)?;
            tx.execute(
                "INSERT INTO nano_harness_checkpoint_migrations (version, applied_at) VALUES ($1, NOW())",
                &[&version_i32],
            )
            .await
            .map_err(pg_error)?;
        }
    }
    tx.commit().await.map_err(pg_error)
}
