//! State graph DSL and compilation into an executable engine configuration.
//!
//! A typed graph is defined by implementing [`GraphState`] for a serializable
//! state struct, adding nodes and edges to [`StateGraph`], validating, and
//! compiling into a [`CompiledGraph`].
//!
//! # Linear graph
//!
//! ```
//! use nano_agent_engine::NodeOutput;
//! use nano_agent_graph::{GraphState, StateGraph, StateSchema};
//! use nano_agent_types::{RunnableConfig, END, START};
//! use serde::{Deserialize, Serialize};
//! use serde_json::json;
//!
//! #[derive(Debug, Default, Serialize, Deserialize)]
//! #[serde(default)]
//! struct Counter {
//!     count: i64,
//!     log: Vec<String>,
//! }
//!
//! impl GraphState for Counter {
//!     fn schema() -> StateSchema {
//!         StateSchema::new()
//!             .last_value::<i64>("count")
//!             .topic::<String>("log", true)
//!     }
//! }
//!
//! let graph = StateGraph::<Counter>::new()
//!     .add_node("double", |_ctx, state| {
//!         Ok(NodeOutput::update("count", json!(state.count * 2))
//!             .with_update("log", json!("double")))
//!     })
//!     .add_node("add_one", |_ctx, state| {
//!         Ok(NodeOutput::update("count", json!(state.count + 1))
//!             .with_update("log", json!("add_one")))
//!     })
//!     .add_sequence(["double", "add_one"])
//!     .add_edge(START, "double")
//!     .add_edge("add_one", END);
//!
//! let compiled = graph.compile(Default::default()).expect("valid graph");
//! let runtime = tokio::runtime::Runtime::new().expect("runtime");
//! let output = runtime
//!     .block_on(compiled.invoke(json!({ "count": 3 }), &RunnableConfig::new()))
//!     .expect("invoke");
//! assert_eq!(output["count"], json!(7));
//! assert_eq!(output["log"], json!(["double", "add_one"]));
//! ```
//!
//! # Conditional branch
//!
//! ```
//! use nano_agent_engine::NodeOutput;
//! use nano_agent_graph::{GraphState, Next, StateGraph, StateSchema};
//! use nano_agent_types::{RunnableConfig, END, START};
//! use serde::{Deserialize, Serialize};
//! use serde_json::json;
//!
//! #[derive(Debug, Default, Serialize, Deserialize)]
//! #[serde(default)]
//! struct RouteState {
//!     route: String,
//!     taken: Vec<String>,
//! }
//!
//! impl GraphState for RouteState {
//!     fn schema() -> StateSchema {
//!         StateSchema::new()
//!             .last_value::<String>("route")
//!             .topic::<String>("taken", true)
//!     }
//! }
//!
//! let graph = StateGraph::<RouteState>::new()
//!     .add_node("left", |_ctx, _state| {
//!         Ok(NodeOutput::update("taken", json!("left")))
//!     })
//!     .add_node("right", |_ctx, _state| {
//!         Ok(NodeOutput::update("taken", json!("right")))
//!     })
//!     .add_conditional_edges(START, |state| {
//!         if state.route == "left" {
//!             Next::node("left")
//!         } else {
//!             Next::node("right")
//!         }
//!     })
//!     .add_edge("left", END)
//!     .add_edge("right", END);
//!
//! let compiled = graph.compile(Default::default()).expect("valid graph");
//! let runtime = tokio::runtime::Runtime::new().expect("runtime");
//! let output = runtime
//!     .block_on(compiled.invoke(
//!         json!({ "route": "right" }),
//!         &RunnableConfig::new(),
//!     ))
//!     .expect("invoke");
//! assert_eq!(output["taken"], json!(["right"]));
//! ```
//!
//! # Parallel fan-out then join
//!
//! ```
//! use nano_agent_engine::NodeOutput;
//! use nano_agent_graph::{GraphState, StateGraph, StateSchema};
//! use nano_agent_types::{RunnableConfig, END, START};
//! use serde::{Deserialize, Serialize};
//! use serde_json::json;
//!
//! #[derive(Debug, Default, Serialize, Deserialize)]
//! #[serde(default)]
//! struct FanState {
//!     seed: i64,
//!     sum: i64,
//!     log: Vec<String>,
//! }
//!
//! impl GraphState for FanState {
//!     fn schema() -> StateSchema {
//!         StateSchema::new()
//!             .last_value::<i64>("seed")
//!             .aggregate::<i64, _>("sum", |a, b| a + b, 0)
//!             .topic::<String>("log", true)
//!     }
//! }
//!
//! let graph = StateGraph::<FanState>::new()
//!     .add_node("alpha", |_ctx, state| {
//!         Ok(NodeOutput::new()
//!             .with_update("sum", json!(state.seed))
//!             .with_update("log", json!("alpha")))
//!     })
//!     .add_node("beta", |_ctx, state| {
//!         Ok(NodeOutput::new()
//!             .with_update("sum", json!(state.seed))
//!             .with_update("log", json!("beta")))
//!     })
//!     .add_node("join", |_ctx, _state| {
//!         Ok(NodeOutput::update("log", json!("join")))
//!     })
//!     .add_edge(START, "alpha")
//!     .add_edge(START, "beta")
//!     .add_edge("alpha", "join")
//!     .add_edge("beta", "join")
//!     .add_edge("join", END);
//!
//! let compiled = graph.compile(Default::default()).expect("valid graph");
//! let runtime = tokio::runtime::Runtime::new().expect("runtime");
//! let output = runtime
//!     .block_on(compiled.invoke(json!({ "seed": 5 }), &RunnableConfig::new()))
//!     .expect("invoke");
//! assert_eq!(output["sum"], json!(10));
//! assert_eq!(output["log"], json!(["alpha", "beta", "join"]));
//! ```

pub mod functional;
pub mod next;
pub mod schema;
pub mod state_graph;
mod subgraph;

pub use functional::{EntryContext, Entrypoint};
pub use next::Next;
pub use schema::{GraphState, StateSchema};
pub use state_graph::{CompileOptions, CompiledGraph, StateGraph};
