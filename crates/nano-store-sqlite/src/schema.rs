//! SQLite schema for store items.

use nano_types::{GraphError, Result};
use rusqlite::Connection;

pub(crate) fn db_error(error: rusqlite::Error) -> GraphError {
    GraphError::Internal(format!("sqlite store error: {error}"))
}

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
CREATE TABLE IF NOT EXISTS store_items (
    namespace_json TEXT NOT NULL,
    key TEXT NOT NULL,
    value_json TEXT NOT NULL,
    expires_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (namespace_json, key)
);
"#,
    )
    .map_err(db_error)?;
    Ok(())
}
