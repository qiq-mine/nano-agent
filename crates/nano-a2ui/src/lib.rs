//! A2UI protocol types and bridge for nano-agent.
//!
//! This crate is the agent-side half of [A2UI](https://a2ui.org): it defines
//! the v1.0 wire messages exchanged with a client renderer and, in later
//! modules, validates them against a catalog, builds surfaces, tracks them
//! across graph runs, and bridges them into nano-agent streaming and
//! interrupts. The renderer itself (web/mobile widgets) lives on the client.
//!
//! ```
//! use nano_a2ui::{AgentMessage, Component};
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

pub mod approval;
pub mod bridge;
pub mod builder;
pub mod catalog;
pub mod functions;
pub mod generate;
pub mod messages;
mod pattern;

pub use functions::{
    AgentFunction, CALL_ID_CONFLICT, FnAgentFunction, FunctionRegistry, HANDLER_ERROR,
    INVALID_FUNCTION_CALL, PendingCalls, PendingError, UNKNOWN_FUNCTION,
};

pub use generate::{A2uiModel, GenerateError, emit_parsed, emit_parsed_node, parse_agent_messages};
pub mod registry;

pub use approval::{
    ApprovalDiffLine, QuestionDisplay, ToolApprovalDisplay, approval_response_from_action,
    argument_diff, question_messages, tool_approval_interrupt_fields, tool_approval_messages,
    tool_approval_response_schema, validate_question_surface, validate_tool_approval_surface,
};

pub use bridge::{
    ActionMetadata, ActionResume, BridgeError, DataModelProjection, action_resume_value,
    action_to_command, action_to_command_for_interrupt,
    action_to_command_for_interrupt_with_metadata, ask_ui, ask_ui_with_schema, bind_interrupt,
    outbound_messages, render, request_approval_ui, resume_value, send, send_all, translate,
    try_send, try_send_all,
};

pub use registry::{RegistryError, SurfaceRecord, SurfaceRegistry, scoped_surface_id};

pub use builder::{
    ChoiceOption, DiffKind, DiffLine, SurfaceBuilder, component, data_path, event_action,
};

pub use catalog::{
    BASIC_CATALOG_ID, BASIC_COMPONENTS, BASIC_FUNCTIONS, Catalog, EXTENDED_CATALOG_ID,
    EXTENDED_COMPONENTS, ValidationError, select_catalog, surface_catalog_supported,
    validate_against_schema,
};

pub use messages::{
    Action, AgentFunctionResponse, AgentMessage, CallAgentFunction, CallRendererFunction,
    Component, CreateSurface, DeleteSurface, FunctionCall, FunctionError, MessageError,
    PROTOCOL_VERSION, RendererCapabilities, RendererDataModel, RendererFunctionResponse,
    RendererMessage, UpdateComponents, UpdateDataModel, VersionCapabilities,
};
