//! Model Context Protocol client for `nano-agent`.
//!
//! `nano-mcp` implements JSON-RPC 2.0 over stdio and HTTP, validates
//! `mcp__{server}__{tool}` names, filters discovered tools through an
//! allowlist, applies safe descriptor overrides, and resolves credentials
//! out-of-band before spawning a server or opening a network connection.
//!
//! The crate depends on `nano-prebuilt`, `nano-stream`, and `nano-types` only.
//! It is not a dependency of `nano-engine` or `nano-graph`.

#![warn(missing_docs)]

mod client;
mod config;
mod credentials;
mod http;
mod stdio;
mod transport;

pub use client::{McpClient, McpToolset};
pub use config::{
    DEFAULT_MCP_TIMEOUT_MS, McpCredentialRef, McpHttpConfig, McpServerConfig, McpStdioConfig,
    McpToolOverride, McpTransport, qualified_tool_name, validate_server_name, validate_tool_name,
};
pub use credentials::{
    CredentialResolver, EnvCredentialResolver, MapCredentialResolver, SecretValue,
};
