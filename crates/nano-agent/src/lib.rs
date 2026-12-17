//! Facade crate for the nano-agent graph orchestration engine.
//!
//! This crate re-exports the workspace crates so downstream users can depend on
//! a single entry point.
//!
//! ```
//! assert_eq!(nano_agent::WORKSPACE_VERSION, "0.1.0");
//! ```

/// Workspace version shared by all crates.
pub const WORKSPACE_VERSION: &str = env!("CARGO_PKG_VERSION");

pub use nano_agent_cache as cache;
pub use nano_agent_channels as channels;
pub use nano_agent_checkpoint as checkpoint;
pub use nano_agent_checkpoint_postgres as checkpoint_postgres;
pub use nano_agent_checkpoint_sqlite as checkpoint_sqlite;
pub use nano_agent_engine as engine;
pub use nano_agent_graph as graph;
pub use nano_agent_prebuilt as prebuilt;
pub use nano_agent_store as store;
pub use nano_agent_stream as stream;
pub use nano_agent_types as types;
