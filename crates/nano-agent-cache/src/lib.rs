//! Node result cache trait and in-memory implementation.

pub mod cache;
pub mod memory;

pub use cache::{Cache, hash_key};
pub use memory::MemoryCache;
