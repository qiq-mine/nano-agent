//! SQLite-backed checkpoint saver.

mod saver;
mod schema;

pub use saver::SqliteSaver;
pub use schema::SCHEMA_VERSION;
