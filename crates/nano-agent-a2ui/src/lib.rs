//! A2UI protocol types and bridge for nano-agent.
//!
//! This crate is the agent-side half of [A2UI](https://a2ui.org): it defines
//! the v1.0 wire messages exchanged with a client renderer and, in later
//! modules, validates them against a catalog, builds surfaces, tracks them
//! across graph runs, and bridges them into nano-agent streaming and
//! interrupts. The renderer itself (web/mobile widgets) lives on the client.
//!
//! ```
//! use nano_agent_a2ui::{AgentMessage, Component};
//! use serde_json::json;
//!
//! let message = AgentMessage::update_components(
//!     "main",
//!     vec![Component::new("root", "Text").with("text", "hello")],
//! );
//! let encoded = serde_json::to_value(&message).expect("serialize");
//! assert_eq!(encoded["version"], json!("1.0"));
//! assert!(encoded.get("updateComponents").is_some());
//! ```

#![warn(missing_docs)]

pub mod builder;
pub mod catalog;
pub mod messages;
pub mod registry;

pub use registry::{RegistryError, SurfaceRecord, SurfaceRegistry, scoped_surface_id};

pub use builder::{SurfaceBuilder, component, data_path, event_action};

pub use catalog::{
    BASIC_CATALOG_ID, BASIC_COMPONENTS, BASIC_FUNCTIONS, Catalog, ValidationError, select_catalog,
    surface_catalog_supported, validate_against_schema,
};

pub use messages::{
    Action, AgentFunctionResponse, AgentMessage, CallAgentFunction, CallRendererFunction,
    Component, CreateSurface, DeleteSurface, FunctionCall, FunctionError, MessageError,
    PROTOCOL_VERSION, RendererCapabilities, RendererDataModel, RendererFunctionResponse,
    RendererMessage, UpdateComponents, UpdateDataModel, VersionCapabilities,
};
