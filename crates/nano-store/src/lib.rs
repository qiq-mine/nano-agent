//! Cross-thread key-value storage trait and in-memory implementation.

pub mod memory;
pub mod store;

pub use memory::MemoryStore;
pub use store::{Namespace, Store, StoreItem, StoreQuery};
