//! SQLite-backed [`nano_store::Store`].

#![warn(missing_docs)]

mod saver;
mod schema;

pub use saver::SqliteStore;
