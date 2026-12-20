//! SQLite schema and migrations for the checkpoint saver.

use std::time::Duration;

use nano_checkpoint::now_iso8601;
use nano_types::{GraphError, Result};
use rusqlite::{Connection, TransactionBehavior, params};

/// Current SQLite checkpoint schema version.
pub const SCHEMA_VERSION: u32 = 1;

const MIGRATIONS: &[(u32, &str)] = &[(
    1,
    r#"
CREATE TABLE IF NOT EXISTS nano_harness_checkpoints (
    thread_id TEXT NOT NULL,
    checkpoint_ns TEXT NOT NULL,
    checkpoint_id TEXT NOT NULL,
    parent_checkpoint_id TEXT,
    type_tag TEXT NOT NULL,
    checkpoint BLOB NOT NULL,
    metadata_type_tag TEXT NOT NULL,
    metadata BLOB NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id)
);

CREATE TABLE IF NOT EXISTS nano_harness_checkpoint_blobs (
    thread_id TEXT NOT NULL,
    checkpoint_ns TEXT NOT NULL,
    channel TEXT NOT NULL,
    version INTEGER NOT NULL,
    type_tag TEXT,
    value BLOB,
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
    value BLOB NOT NULL,
    PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id, task_id, idx)
);
"#,
)];

pub(crate) fn db_error(error: rusqlite::Error) -> GraphError {
    GraphError::Internal(format!("sqlite checkpoint error: {error}"))
}

pub(crate) fn configure(conn: &Connection, persistent: bool) -> Result<()> {
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(db_error)?;
    if persistent {
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(db_error)?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(db_error)?;
    }
    Ok(())
}

pub(crate) fn migrate(conn: &mut Connection) -> Result<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS nano_harness_checkpoint_migrations (
            version INTEGER PRIMARY KEY,
            applied_at TEXT NOT NULL
        )",
    )
    .map_err(db_error)?;
    let current: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM nano_harness_checkpoint_migrations",
            [],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    if current > i64::from(SCHEMA_VERSION) {
        return Err(GraphError::Internal(format!(
            "sqlite checkpoint schema version {current} is newer than supported version {SCHEMA_VERSION}"
        )));
    }
    for (version, sql) in MIGRATIONS {
        let version_i64 = i64::from(*version);
        if version_i64 > current {
            tx.execute_batch(sql).map_err(db_error)?;
            tx.execute(
                "INSERT INTO nano_harness_checkpoint_migrations (version, applied_at) VALUES (?1, ?2)",
                params![version_i64, now_iso8601()],
            )
            .map_err(db_error)?;
        }
    }
    tx.commit().map_err(db_error)
}

pub(crate) fn read_schema_version(conn: &Connection) -> Result<u32> {
    let version: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM nano_harness_checkpoint_migrations",
            [],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    u32::try_from(version).map_err(|_| {
        GraphError::Internal(format!(
            "invalid sqlite checkpoint schema version {version}"
        ))
    })
}
