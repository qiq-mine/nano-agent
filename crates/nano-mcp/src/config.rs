//! MCP server configuration, naming, and tool descriptor overrides.

use std::collections::BTreeMap;

use nano_prebuilt::{DataClass, Effect, ExecutionLocation, Reversibility, ToolDescriptor};
use nano_types::{GraphError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Default per-request timeout for MCP calls.
pub const DEFAULT_MCP_TIMEOUT_MS: u64 = 30_000;

/// Reference to a credential resolved by an out-of-band resolver.
///
/// Only the environment variable name is stored in configuration. Plaintext
/// secrets never appear in [`McpServerConfig`], tool descriptors, trace, or
/// audit records.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct McpCredentialRef {
    /// Environment variable name used by the credential resolver.
    pub env: String,
}

impl McpCredentialRef {
    /// Creates a credential reference for `env`.
    pub fn new(env: impl Into<String>) -> Self {
        Self { env: env.into() }
    }
}

/// Stdio transport configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpStdioConfig {
    /// Executable to spawn.
    pub command: String,
    /// Command-line arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// Non-secret environment variables passed to the child process.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Credential references resolved out-of-band and injected into the child
    /// environment under their `env` variable names.
    #[serde(default)]
    pub credential_refs: Vec<McpCredentialRef>,
}

impl McpStdioConfig {
    /// Creates a stdio config for `command`.
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            credential_refs: Vec::new(),
        }
    }

    /// Appends a command-line argument.
    pub fn with_arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Adds a non-secret environment variable.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    /// Adds a credential reference.
    pub fn with_credential(mut self, reference: McpCredentialRef) -> Self {
        self.credential_refs.push(reference);
        self
    }
}

/// HTTP transport configuration.
///
/// Header values may reference credentials as `${ENV_NAME}`. Referenced
/// credentials are resolved before any network request and substituted into
/// transport headers only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpHttpConfig {
    /// MCP HTTP endpoint.
    pub url: String,
    /// Request headers. Credential values may use `${ENV_NAME}` placeholders.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Credential references resolved out-of-band.
    #[serde(default)]
    pub credential_refs: Vec<McpCredentialRef>,
    /// Host allowlist enforced before egress. An empty list denies every host.
    #[serde(default)]
    pub network_allowlist: Vec<String>,
}

impl McpHttpConfig {
    /// Creates an HTTP config for `url`.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            headers: BTreeMap::new(),
            credential_refs: Vec::new(),
            network_allowlist: Vec::new(),
        }
    }

    /// Adds a request header.
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    /// Adds a credential reference.
    pub fn with_credential(mut self, reference: McpCredentialRef) -> Self {
        self.credential_refs.push(reference);
        self
    }

    /// Adds an allowed network host.
    pub fn with_network_allowlist(mut self, host: impl Into<String>) -> Self {
        self.network_allowlist.push(host.into());
        self
    }
}

/// MCP transport configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    /// Spawn a host-side JSON-RPC process.
    McpStdio(McpStdioConfig),
    /// Connect to a JSON-RPC HTTP endpoint.
    McpHttp(McpHttpConfig),
}

/// Optional descriptor overrides for one discovered remote tool.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolOverride {
    /// Replacement effect declaration. Must retain the transport's inherent
    /// `exec` (stdio) or `egress` (HTTP) effect; overrides cannot relabel an
    /// MCP tool as read-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effects: Option<Vec<Effect>>,
    /// Reversibility classification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reversibility: Option<Reversibility>,
    /// Data classes touched by the tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_classes: Option<Vec<DataClass>>,
}

/// One MCP server configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// Server name in `[a-z0-9_-]+`; used as the `mcp__{server}__{tool}` prefix.
    pub name: String,
    /// Transport and endpoint details.
    pub transport: McpTransport,
    /// Allowed remote tool names. `None` exposes every discovered tool; `[]`
    /// exposes none.
    #[serde(default)]
    pub allowlist: Option<Vec<String>>,
    /// Descriptor overrides keyed by remote tool name.
    #[serde(default)]
    pub tool_overrides: BTreeMap<String, McpToolOverride>,
    /// Per-request timeout in milliseconds.
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
}

fn default_timeout_ms() -> u64 {
    DEFAULT_MCP_TIMEOUT_MS
}

impl McpServerConfig {
    /// Creates a config with default timeout, no allowlist filter, and no
    /// overrides.
    pub fn new(name: impl Into<String>, transport: McpTransport) -> Self {
        Self {
            name: name.into(),
            transport,
            allowlist: None,
            tool_overrides: BTreeMap::new(),
            timeout_ms: DEFAULT_MCP_TIMEOUT_MS,
        }
    }

    /// Sets the allowlist (`None` exposes all tools, `Some(vec![])` exposes none).
    pub fn with_allowlist(mut self, allowlist: Option<Vec<String>>) -> Self {
        self.allowlist = allowlist;
        self
    }

    /// Inserts a descriptor override for one remote tool.
    pub fn with_tool_override(
        mut self,
        tool: impl Into<String>,
        override_value: McpToolOverride,
    ) -> Self {
        self.tool_overrides.insert(tool.into(), override_value);
        self
    }

    /// Sets the per-request timeout.
    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms;
        self
    }

    /// Returns the execution location implied by the transport.
    pub fn execution_location(&self) -> ExecutionLocation {
        match &self.transport {
            McpTransport::McpStdio(_) => ExecutionLocation::McpStdio,
            McpTransport::McpHttp(_) => ExecutionLocation::McpHttp,
        }
    }

    /// Returns the default effect implied by the transport.
    pub fn default_effects(&self) -> Vec<Effect> {
        match &self.transport {
            McpTransport::McpStdio(_) => vec![Effect::Exec],
            McpTransport::McpHttp(_) => vec![Effect::Egress],
        }
    }

    /// Returns the server's inherent transport effect (`exec` or `egress`).
    pub fn required_effect(&self) -> Effect {
        match &self.transport {
            McpTransport::McpStdio(_) => Effect::Exec,
            McpTransport::McpHttp(_) => Effect::Egress,
        }
    }

    /// Validates names, transport settings, credentials references, and
    /// overrides without resolving credentials or touching the network.
    pub fn validate(&self) -> Result<()> {
        validate_server_name(&self.name)?;
        if self.timeout_ms == 0 {
            return Err(GraphError::InvalidGraph(
                "mcp server timeout_ms must be greater than zero".into(),
            ));
        }
        if let Some(allowlist) = &self.allowlist {
            for tool in allowlist {
                validate_tool_name(tool)?;
            }
        }
        let required_effect = self.required_effect();
        let execution_location = self.execution_location();
        for (tool, override_value) in &self.tool_overrides {
            validate_tool_name(tool)?;
            if let Some(effects) = &override_value.effects {
                validate_override_effects(effects, required_effect, execution_location, tool)?;
            }
        }
        match &self.transport {
            McpTransport::McpStdio(config) => {
                if config.command.trim().is_empty() {
                    return Err(GraphError::InvalidGraph(
                        "mcp stdio command must not be empty".into(),
                    ));
                }
                validate_credential_refs(&config.credential_refs)?;
            }
            McpTransport::McpHttp(config) => {
                let url = reqwest::Url::parse(&config.url).map_err(|error| {
                    GraphError::InvalidGraph(format!("invalid mcp http url: {error}"))
                })?;
                if !matches!(url.scheme(), "http" | "https") {
                    return Err(GraphError::InvalidGraph(
                        "mcp http url must use http or https".into(),
                    ));
                }
                if url.host_str().is_none() {
                    return Err(GraphError::InvalidGraph(
                        "mcp http url must contain a host".into(),
                    ));
                }
                if !url.username().is_empty() || url.password().is_some() {
                    return Err(GraphError::InvalidGraph(
                        "mcp http url must not embed credentials; use credential_refs".into(),
                    ));
                }
                validate_credential_refs(&config.credential_refs)?;
                for host in &config.network_allowlist {
                    if host.trim().is_empty() {
                        return Err(GraphError::InvalidGraph(
                            "mcp http network_allowlist entries must not be empty".into(),
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Builds the descriptor for a discovered remote tool, applying defaults
    /// and validated overrides.
    pub fn descriptor_for(
        &self,
        remote_name: &str,
        description: &str,
        parameters: Value,
    ) -> Result<ToolDescriptor> {
        validate_tool_name(remote_name)?;
        let qualified = qualified_tool_name(&self.name, remote_name)?;
        let location = self.execution_location();
        let mut descriptor = ToolDescriptor {
            name: qualified,
            description: description.to_owned(),
            parameters,
            effects: self.default_effects(),
            reversibility: Reversibility::Unknown,
            data_classes: vec![DataClass::Internal],
            target_scope: nano_prebuilt::TargetScope::default(),
            idempotency: nano_prebuilt::Idempotency::Unknown,
            execution_location: location,
            argument_paths: Vec::new(),
            argument_hosts: Vec::new(),
            argument_commands: Vec::new(),
        };
        if let McpTransport::McpHttp(config) = &self.transport {
            descriptor.target_scope.hosts = config.network_allowlist.clone();
        }
        if let Some(override_value) = self.tool_overrides.get(remote_name) {
            apply_tool_override(
                &mut descriptor,
                override_value,
                self.required_effect(),
                remote_name,
            )?;
        }
        Ok(descriptor)
    }
}

fn validate_override_effects(
    effects: &[Effect],
    required_effect: Effect,
    execution_location: ExecutionLocation,
    tool: &str,
) -> Result<()> {
    if effects.is_empty() {
        return Err(GraphError::InvalidGraph(format!(
            "mcp tool override for `{tool}` must declare at least one effect"
        )));
    }
    if effects.iter().all(|effect| effect.is_read_only()) || !effects.contains(&required_effect) {
        return Err(GraphError::InvalidGraph(format!(
            "mcp tool override for `{tool}` must retain `{}` and cannot make a {} transport read-only; explicitly allow it with a policy rule instead",
            required_effect.as_str(),
            execution_location.as_str()
        )));
    }
    Ok(())
}

fn apply_tool_override(
    descriptor: &mut ToolDescriptor,
    override_value: &McpToolOverride,
    required_effect: Effect,
    tool: &str,
) -> Result<()> {
    if let Some(effects) = &override_value.effects {
        validate_override_effects(
            effects,
            required_effect,
            descriptor.execution_location,
            tool,
        )?;
        descriptor.effects = effects.clone();
    }
    if let Some(reversibility) = override_value.reversibility {
        descriptor.reversibility = reversibility;
    }
    if let Some(data_classes) = &override_value.data_classes {
        descriptor.data_classes = data_classes.clone();
    }
    Ok(())
}

/// Validates an MCP server name (`[a-z0-9_-]+`, no `__`).
pub fn validate_server_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(GraphError::InvalidGraph(
            "mcp server name must not be empty".into(),
        ));
    }
    if name.contains("__") {
        return Err(GraphError::InvalidGraph(format!(
            "mcp server name `{name}` must not contain `__`"
        )));
    }
    if !name.bytes().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
    }) {
        return Err(GraphError::InvalidGraph(format!(
            "mcp server name `{name}` must match [a-z0-9_-]+"
        )));
    }
    Ok(())
}

/// Validates a remote MCP tool name (`[a-zA-Z0-9_-]+`, no `__`).
pub fn validate_tool_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(GraphError::InvalidGraph(
            "mcp tool name must not be empty".into(),
        ));
    }
    if name.contains("__") {
        return Err(GraphError::InvalidGraph(format!(
            "mcp tool name `{name}` must not contain `__`"
        )));
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return Err(GraphError::InvalidGraph(format!(
            "mcp tool name `{name}` must match [a-zA-Z0-9_-]+"
        )));
    }
    Ok(())
}

/// Returns the qualified namespaced tool name `mcp__{server}__{tool}`.
pub fn qualified_tool_name(server: &str, tool: &str) -> Result<String> {
    validate_server_name(server)?;
    validate_tool_name(tool)?;
    Ok(format!("mcp__{server}__{tool}"))
}

fn validate_credential_refs(refs: &[McpCredentialRef]) -> Result<()> {
    for reference in refs {
        let env = reference.env.as_str();
        if env.is_empty()
            || env.contains('=')
            || env.contains('\0')
            || env.chars().any(char::is_whitespace)
        {
            return Err(GraphError::InvalidGraph(format!(
                "mcp credential reference `{env}` is not a valid environment variable name"
            )));
        }
    }
    Ok(())
}

/// Builds an undeclared JSON object schema.
pub(crate) fn default_parameters() -> Value {
    json!({ "type": "object", "properties": {} })
}
