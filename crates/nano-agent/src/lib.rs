//! Facade crate for the nano-agent governed runtime and graph orchestration engine.
//!
//! Depend on this crate and use the modules below. Each module is one workspace
//! crate. Behavior is checked against a Python graph library; this is not an
//! official port of that library.
//!
//! ```
//! use nano_agent::engine::NodeOutput;
//! use nano_agent::graph::{GraphState, StateGraph, StateSchema};
//! use nano_agent::types::{RunnableConfig, END, START};
//! use serde::{Deserialize, Serialize};
//! use serde_json::json;
//!
//! #[derive(Debug, Default, Serialize, Deserialize)]
//! #[serde(default)]
//! struct Counter {
//!     count: i64,
//! }
//!
//! impl GraphState for Counter {
//!     fn schema() -> StateSchema {
//!         StateSchema::new().last_value::<i64>("count")
//!     }
//! }
//!
//! # tokio::runtime::Runtime::new().unwrap().block_on(async {
//! let graph = StateGraph::<Counter>::new()
//!     .add_node("double", |_ctx, state| {
//!         Ok(NodeOutput::update("count", json!(state.count * 2)))
//!     })
//!     .add_edge(START, "double")
//!     .add_edge("double", END);
//! let compiled = graph.compile(Default::default()).expect("compile");
//! let output = compiled
//!     .invoke(json!({ "count": 3 }), &RunnableConfig::new())
//!     .await
//!     .expect("invoke");
//! assert_eq!(output["count"], json!(6));
//! # });
//! ```

#![warn(missing_docs)]

/// Workspace version shared by all crates.
pub const WORKSPACE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// A2UI protocol types and graph bridge.
pub use nano_a2ui as a2ui;
/// In-memory node result cache.
pub use nano_cache as cache;
/// Channel trait and the built-in state reducers.
pub use nano_channels as channels;
/// Checkpoint trait, memory saver, and serialization.
pub use nano_checkpoint as checkpoint;
/// Postgres checkpoint saver.
pub use nano_checkpoint_postgres as checkpoint_postgres;
/// SQLite checkpoint saver.
pub use nano_checkpoint_sqlite as checkpoint_sqlite;
/// Super-step execution engine.
pub use nano_engine as engine;
/// State-graph builder and compiler.
pub use nano_graph as graph;
/// Governed Model Context Protocol client over stdio and HTTP.
pub use nano_mcp as mcp;
/// OpenAI-compatible HTTP/SSE client for chat, embeddings, and models.
pub use nano_openai as openai;
/// Prebuilt chat, tool, and approval helpers.
pub use nano_prebuilt as prebuilt;
/// Provider and credential abstractions with retries and diagnostics.
pub use nano_provider as provider;
/// Product runtime: middleware, workspace backends, and deep agent sessions.
pub use nano_runtime as runtime;
/// API/worker service layer with leased durable jobs, stable HTTP/SSE API, and environment lifecycle.
pub use nano_service as service;
/// Cross-thread store trait and memory backend.
pub use nano_store as store;
/// SQLite-backed cross-thread store.
pub use nano_store_sqlite as store_sqlite;
/// Stream modes, parts, and the stream handle.
pub use nano_stream as stream;
/// Shared types: errors, commands, interrupts, and config.
pub use nano_types as types;
