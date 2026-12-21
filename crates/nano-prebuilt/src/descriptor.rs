//! Structured tool descriptors consumed by Policy v2.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Side effect declared by a tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// Read-only access to local or session data.
    Read,
    /// Mutation of workspace or local state.
    WriteLocal,
    /// Process start or equivalent execution.
    Exec,
    /// Network egress.
    Egress,
    /// External side effect such as payment or remote mutation.
    External,
}

impl Effect {
    /// Returns the stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::WriteLocal => "write_local",
            Self::Exec => "exec",
            Self::Egress => "egress",
            Self::External => "external",
        }
    }

    /// Returns `true` when this effect is read-only.
    pub const fn is_read_only(self) -> bool {
        matches!(self, Self::Read)
    }
}

/// Whether a tool invocation can be undone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reversibility {
    /// The effect can be reversed.
    Reversible,
    /// The effect cannot be reversed.
    Irreversible,
    /// Reversibility is not known.
    #[default]
    Unknown,
}

/// Sensitivity class of data a tool may touch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataClass {
    /// Public data.
    Public,
    /// Internal data.
    Internal,
    /// Confidential data.
    Confidential,
    /// Secret material.
    Secret,
    /// Credential material.
    Credential,
}

/// Whether repeating a call is safe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Idempotency {
    /// Repeating the call is safe.
    Idempotent,
    /// Repeating the call is not safe.
    NonIdempotent,
    /// Idempotency is not known.
    #[default]
    Unknown,
}

/// Where a tool actually runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionLocation {
    /// In-process application callback.
    #[default]
    ApplicationCallback,
    /// Host process execution.
    HostExec,
    /// Isolated sandbox execution.
    Sandbox,
    /// MCP stdio server.
    McpStdio,
    /// MCP HTTP server.
    McpHttp,
}

impl ExecutionLocation {
    /// Returns the stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ApplicationCallback => "application_callback",
            Self::HostExec => "host_exec",
            Self::Sandbox => "sandbox",
            Self::McpStdio => "mcp_stdio",
            Self::McpHttp => "mcp_http",
        }
    }
}

/// Path, host, and command categories a tool may touch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetScope {
    /// Path categories.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Host or domain categories.
    #[serde(default)]
    pub hosts: Vec<String>,
    /// Command categories.
    #[serde(default)]
    pub commands: Vec<String>,
}

/// Structured description of a registered tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolDescriptor {
    /// Registered tool name.
    pub name: String,
    /// Human-readable description.
    pub description: String,
    /// JSON Schema for arguments.
    pub parameters: Value,
    /// Declared effects. Empty means undeclared.
    #[serde(default)]
    pub effects: Vec<Effect>,
    /// Whether the effect can be reversed.
    #[serde(default)]
    pub reversibility: Reversibility,
    /// Data classes the tool may touch.
    #[serde(default = "default_data_classes")]
    pub data_classes: Vec<DataClass>,
    /// Declared target categories.
    #[serde(default)]
    pub target_scope: TargetScope,
    /// Whether repeating the call is safe.
    #[serde(default)]
    pub idempotency: Idempotency,
    /// Where the tool runs.
    #[serde(default)]
    pub execution_location: ExecutionLocation,
    /// Argument names that hold filesystem paths.
    #[serde(default)]
    pub argument_paths: Vec<String>,
    /// Argument names that hold hosts or domains.
    #[serde(default)]
    pub argument_hosts: Vec<String>,
    /// Argument names that hold commands.
    #[serde(default)]
    pub argument_commands: Vec<String>,
}

fn default_data_classes() -> Vec<DataClass> {
    vec![DataClass::Internal]
}

impl ToolDescriptor {
    /// Builds a descriptor with undeclared effects.
    pub fn undeclared(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters,
            effects: Vec::new(),
            reversibility: Reversibility::Unknown,
            data_classes: default_data_classes(),
            target_scope: TargetScope::default(),
            idempotency: Idempotency::Unknown,
            execution_location: ExecutionLocation::ApplicationCallback,
            argument_paths: Vec::new(),
            argument_hosts: Vec::new(),
            argument_commands: Vec::new(),
        }
    }

    /// Builds a descriptor for a tool with the given effects.
    pub fn with_effects(
        name: impl Into<String>,
        description: impl Into<String>,
        effects: Vec<Effect>,
    ) -> Self {
        let mut descriptor = Self::undeclared(name, description, json!({ "type": "object" }));
        descriptor.effects = effects;
        descriptor
    }

    /// Declares where this tool runs.
    pub fn with_execution_location(mut self, location: ExecutionLocation) -> Self {
        self.execution_location = location;
        self
    }

    /// Returns `true` when the tool did not declare effects.
    pub fn effects_undeclared(&self) -> bool {
        self.effects.is_empty()
    }

    /// Returns declared effects, or `exec` plus `external` when undeclared.
    pub fn effective_effects(&self) -> Vec<Effect> {
        if self.effects.is_empty() {
            vec![Effect::Exec, Effect::External]
        } else {
            self.effects.clone()
        }
    }

    /// Returns `true` when every declared effect is read-only.
    pub fn is_read_only(&self) -> bool {
        !self.effects.is_empty() && self.effects.iter().copied().all(Effect::is_read_only)
    }

    /// Returns `true` when the tool may mutate local state or start a process.
    pub fn has_mutating_effect(&self) -> bool {
        self.effective_effects().iter().any(|effect| {
            matches!(
                effect,
                Effect::WriteLocal | Effect::Exec | Effect::Egress | Effect::External
            )
        })
    }

    /// Returns `true` when data classes include secret or credential material.
    pub fn touches_secret(&self) -> bool {
        self.data_classes
            .iter()
            .any(|class| matches!(class, DataClass::Secret | DataClass::Credential))
    }
}
