//! PostgreSQL-backed checkpoint saver.

mod saver;
mod schema;

pub use saver::PostgresSaver;
pub use schema::SCHEMA_VERSION;
