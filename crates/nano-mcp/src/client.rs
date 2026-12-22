//! MCP client, toolset, and tool adapters.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use nano_prebuilt::{
    ExecutionLocation, Tool, ToolContext, ToolDescriptor, ToolOutput, ToolRegistry,
};
use nano_stream::CancellationToken;
use nano_types::{GraphError, Result, TimeoutKind};
use serde_json::{Value, json};

use crate::config::{McpServerConfig, McpTransport, default_parameters};
use crate::credentials::{
    CredentialResolver, collect_secret_values, redact_json_value, redact_text, resolve_all,
};
use crate::http::HttpTransport;
use crate::stdio::StdioTransport;
use crate::transport::Transport;

/// MCP client configured for one server.
pub struct McpClient {
    config: McpServerConfig,
    resolver: Arc<dyn CredentialResolver>,
}

impl fmt::Debug for McpClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpClient")
            .field("config", &self.config)
            .finish()
    }
}

impl McpClient {
    /// Validates `config` and creates a client using `resolver`.
    pub fn new(config: McpServerConfig, resolver: Arc<dyn CredentialResolver>) -> Result<Self> {
        config.validate()?;
        Ok(Self { config, resolver })
    }

    /// Creates a client that resolves credentials from environment variables.
    pub fn with_env_credentials(config: McpServerConfig) -> Result<Self> {
        Self::new(config, Arc::new(crate::credentials::EnvCredentialResolver))
    }

    /// Returns the validated server configuration.
    pub fn config(&self) -> &McpServerConfig {
        &self.config
    }

    /// Connects, performs the MCP handshake, discovers tools, applies the
    /// allowlist and descriptor overrides, and returns a reusable toolset.
    pub async fn discover(&self) -> Result<McpToolset> {
        let connection = Arc::new(self.connect().await?);
        let discovered = connection.list_tools().await?;
        let mut seen = BTreeSet::new();
        let mut tools: Vec<Arc<dyn Tool>> = Vec::new();
        for discovered_tool in discovered {
            if !seen.insert(discovered_tool.name.clone()) {
                return Err(GraphError::Internal(format!(
                    "mcp `{}` returned duplicate tool `{}`",
                    self.config.name, discovered_tool.name
                )));
            }
            if !is_allowed(&self.config, &discovered_tool.name) {
                continue;
            }
            let descriptor = self.config.descriptor_for(
                &discovered_tool.name,
                &discovered_tool.description,
                discovered_tool.parameters,
            )?;
            tools.push(Arc::new(McpTool {
                connection: Arc::clone(&connection),
                remote_name: discovered_tool.name,
                descriptor,
            }));
        }
        let execution_location = self.config.execution_location();
        Ok(McpToolset {
            server_name: self.config.name.clone(),
            execution_location,
            connection,
            tools,
        })
    }

    async fn connect(&self) -> Result<McpConnection> {
        let timeout = Duration::from_millis(self.config.timeout_ms);
        let (transport, secrets): (Arc<dyn Transport>, Vec<String>) = match &self.config.transport {
            McpTransport::McpStdio(config) => {
                // Resolve every credential before spawning the server process.
                let credentials = resolve_all(self.resolver.as_ref(), &config.credential_refs)?;
                let secrets = collect_secret_values(&credentials);
                (
                    Arc::new(
                        StdioTransport::spawn(self.config.name.clone(), config, &credentials)
                            .await?,
                    ),
                    secrets,
                )
            }
            McpTransport::McpHttp(config) => {
                // Resolve every credential before issuing a network request.
                let credentials = resolve_all(self.resolver.as_ref(), &config.credential_refs)?;
                let secrets = collect_secret_values(&credentials);
                (
                    Arc::new(HttpTransport::connect(
                        self.config.name.clone(),
                        config,
                        &credentials,
                    )?),
                    secrets,
                )
            }
        };
        let connection = McpConnection {
            server_name: self.config.name.clone(),
            timeout,
            transport,
            secrets,
            next_id: AtomicU64::new(0),
        };
        connection.initialize().await?;
        Ok(connection)
    }
}

async fn wait_for_cancel(cancel: Option<&CancellationToken>) {
    match cancel {
        Some(token) => token.cancelled().await,
        None => std::future::pending::<()>().await,
    }
}

/// Best-effort transport cancellation when the request future is dropped by
/// an outer graph/task cancellation before `request_with_cancel` can run.
struct RequestCancelGuard {
    transport: Arc<dyn Transport>,
    id: u64,
    active: bool,
}

impl RequestCancelGuard {
    fn new(transport: Arc<dyn Transport>, id: u64) -> Self {
        Self {
            transport,
            id,
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for RequestCancelGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let transport = Arc::clone(&self.transport);
        let id = self.id;
        runtime.spawn(async move {
            let _ = transport.cancel(id, "cancelled").await;
        });
    }
}

fn is_allowed(config: &McpServerConfig, tool: &str) -> bool {
    match &config.allowlist {
        None => true,
        Some(allowlist) => allowlist.iter().any(|allowed| allowed == tool),
    }
}

struct DiscoveredTool {
    name: String,
    description: String,
    parameters: Value,
}

struct McpConnection {
    server_name: String,
    timeout: Duration,
    transport: Arc<dyn Transport>,
    secrets: Vec<String>,
    next_id: AtomicU64,
}

impl McpConnection {
    fn sanitize_error(&self, error: GraphError) -> GraphError {
        match error {
            GraphError::NodeCancelled { .. } => error,
            other => GraphError::Internal(redact_text(&other.to_string(), &self.secrets)),
        }
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        self.request_with_cancel(method, params, None).await
    }

    async fn request_with_cancel(
        &self,
        method: &str,
        params: Value,
        cancel: Option<&CancellationToken>,
    ) -> Result<Value> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(GraphError::NodeCancelled {
                node: self.server_name.clone(),
            });
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let timeout = self.timeout;
        let mut cancel_guard = RequestCancelGuard::new(Arc::clone(&self.transport), id);
        enum Stop {
            Cancelled,
            TimedOut,
        }
        let outcome = {
            let request = self.transport.request(id, method, params);
            tokio::pin!(request);
            let cancel_wait = wait_for_cancel(cancel);
            tokio::pin!(cancel_wait);
            tokio::select! {
                biased;
                () = &mut cancel_wait => Err(Stop::Cancelled),
                result = tokio::time::timeout(timeout, &mut request) => match result {
                    Ok(result) => Ok(result.map_err(|error| self.sanitize_error(error))),
                    Err(_) => Err(Stop::TimedOut),
                },
            }
        };
        match outcome {
            Ok(result) => {
                cancel_guard.disarm();
                result
            }
            Err(Stop::Cancelled) => {
                let _ = self.transport.cancel(id, "cancelled").await;
                cancel_guard.disarm();
                Err(GraphError::NodeCancelled {
                    node: self.server_name.clone(),
                })
            }
            Err(Stop::TimedOut) => {
                let _ = self.transport.cancel(id, "timeout").await;
                cancel_guard.disarm();
                Err(GraphError::NodeTimeout {
                    node: self.server_name.clone(),
                    kind: TimeoutKind::Idle,
                    elapsed_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                })
            }
        }
    }

    async fn initialize(&self) -> Result<Value> {
        let result = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {
                        "name": "nano-mcp",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                }),
            )
            .await?;
        let Some(object) = result.as_object() else {
            return Err(GraphError::Internal(format!(
                "mcp `{}` initialize result must be an object",
                self.server_name
            )));
        };
        let protocol_version = object
            .get("protocolVersion")
            .and_then(Value::as_str)
            .filter(|version| !version.is_empty())
            .ok_or_else(|| {
                GraphError::Internal(format!(
                    "mcp `{}` initialize result is missing protocolVersion",
                    self.server_name
                ))
            })?;
        let _ = protocol_version;
        self.transport
            .notify("notifications/initialized", None)
            .await?;
        Ok(result)
    }

    async fn list_tools(&self) -> Result<Vec<DiscoveredTool>> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0usize;
        loop {
            pages += 1;
            if pages > 64 {
                return Err(GraphError::Internal(format!(
                    "mcp `{}` tools/list pagination exceeded 64 pages",
                    self.server_name
                )));
            }
            let params = match &cursor {
                Some(cursor) => json!({ "cursor": cursor }),
                None => json!({}),
            };
            let result = self.request("tools/list", params).await?;
            let Some(object) = result.as_object() else {
                return Err(GraphError::Internal(format!(
                    "mcp `{}` tools/list result must be an object",
                    self.server_name
                )));
            };
            let items = object
                .get("tools")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    GraphError::Internal(format!(
                        "mcp `{}` tools/list result is missing `tools` array",
                        self.server_name
                    ))
                })?;
            for item in items {
                let Some(item) = item.as_object() else {
                    return Err(GraphError::Internal(format!(
                        "mcp `{}` tools/list item must be an object",
                        self.server_name
                    )));
                };
                let name = item.get("name").and_then(Value::as_str).ok_or_else(|| {
                    GraphError::Internal(format!(
                        "mcp `{}` tools/list item is missing string `name`",
                        self.server_name
                    ))
                })?;
                let description = match item.get("description") {
                    Some(Value::String(description)) => description.clone(),
                    Some(Value::Null) | None => String::new(),
                    Some(_) => {
                        return Err(GraphError::Internal(format!(
                            "mcp `{}` tool `{name}` description must be a string",
                            self.server_name
                        )));
                    }
                };
                let parameters = match item.get("inputSchema") {
                    Some(Value::Null) | None => default_parameters(),
                    Some(schema) if schema.is_object() => schema.clone(),
                    Some(_) => {
                        return Err(GraphError::Internal(format!(
                            "mcp `{}` tool `{name}` inputSchema must be an object",
                            self.server_name
                        )));
                    }
                };
                tools.push(DiscoveredTool {
                    name: name.to_owned(),
                    description,
                    parameters,
                });
            }
            match object.get("nextCursor") {
                Some(Value::String(next)) if !next.is_empty() => cursor = Some(next.clone()),
                Some(Value::Null) | None => break,
                Some(_) => {
                    return Err(GraphError::Internal(format!(
                        "mcp `{}` tools/list nextCursor must be a string",
                        self.server_name
                    )));
                }
            }
        }
        Ok(tools)
    }

    async fn call_tool(
        &self,
        remote_name: &str,
        arguments: Value,
        cancel: Option<&CancellationToken>,
    ) -> Result<Value> {
        if !arguments.is_object() {
            return Err(GraphError::InvalidToolArguments(format!(
                "mcp tool `{remote_name}` arguments must be a JSON object"
            )));
        }
        let mut result = self
            .request_with_cancel(
                "tools/call",
                json!({
                    "name": remote_name,
                    "arguments": arguments,
                }),
                cancel,
            )
            .await?;
        redact_json_value(&mut result, &self.secrets);
        if !result.is_object() {
            return Err(GraphError::Internal(format!(
                "mcp `{}` tool `{remote_name}` result must be an object",
                self.server_name
            )));
        }
        Ok(result)
    }

    async fn close(&self) -> Result<()> {
        self.transport.close().await
    }
}

struct McpTool {
    connection: Arc<McpConnection>,
    remote_name: String,
    descriptor: ToolDescriptor,
}

#[async_trait]
impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.descriptor.name
    }

    fn description(&self) -> &str {
        &self.descriptor.description
    }

    fn parameters(&self) -> Value {
        self.descriptor.parameters.clone()
    }

    fn descriptor(&self) -> ToolDescriptor {
        self.descriptor.clone()
    }

    async fn call(&self, arguments: Value) -> Result<Value> {
        let result = self
            .connection
            .call_tool(&self.remote_name, arguments, None)
            .await?;
        if mcp_is_error(&result) {
            return Err(GraphError::Internal(format!(
                "mcp tool `{}` failed: {}",
                self.descriptor.name,
                mcp_error_text(&result)
            )));
        }
        Ok(result)
    }

    async fn call_with_context(
        &self,
        arguments: Value,
        ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput> {
        ctx.ensure_active()?;
        let result = self
            .connection
            .call_tool(&self.remote_name, arguments, Some(ctx.cancel_token()))
            .await?;
        if mcp_is_error(&result) {
            return Ok(ToolOutput {
                content: result,
                artifacts: Vec::new(),
                state_updates: Default::default(),
                is_error: true,
            });
        }
        Ok(ToolOutput::ok(result))
    }
}

fn mcp_is_error(result: &Value) -> bool {
    result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn mcp_error_text(result: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(content) = result.get("content").and_then(Value::as_array) {
        for item in content {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                parts.push(text.to_owned());
            }
        }
    }
    if parts.is_empty() {
        "MCP tool reported isError=true".into()
    } else {
        parts.join("\n")
    }
}

/// Discovered, allowlist-filtered set of MCP tools sharing one connection.
pub struct McpToolset {
    server_name: String,
    execution_location: ExecutionLocation,
    connection: Arc<McpConnection>,
    tools: Vec<Arc<dyn Tool>>,
}

impl McpToolset {
    /// Returns the configured server name.
    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    /// Returns the execution location of every tool in this toolset.
    pub fn execution_location(&self) -> ExecutionLocation {
        self.execution_location
    }

    /// Returns the number of exposed tools.
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Returns `true` when no tools were exposed.
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Returns shared tool handles for registration in a [`ToolRegistry`].
    pub fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.tools.clone()
    }

    /// Returns qualified names of exposed tools in discovery order.
    pub fn tool_names(&self) -> Vec<String> {
        self.tools
            .iter()
            .map(|tool| tool.name().to_owned())
            .collect()
    }

    /// Returns descriptors of exposed tools.
    pub fn descriptors(&self) -> Vec<ToolDescriptor> {
        self.tools.iter().map(|tool| tool.descriptor()).collect()
    }

    /// Inserts every exposed tool into `registry`.
    pub fn insert_into(&self, registry: &mut ToolRegistry) {
        for tool in &self.tools {
            registry.insert(Arc::clone(tool));
        }
    }

    /// Consumes the toolset into its tool handles.
    pub fn into_tools(self) -> Vec<Arc<dyn Tool>> {
        self.tools
    }

    /// Consumes the toolset into a new registry.
    pub fn into_registry(self) -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        for tool in self.tools {
            registry.insert(tool);
        }
        registry
    }

    /// Closes the shared transport and stops any stdio child process.
    pub async fn close(&self) -> Result<()> {
        self.connection.close().await
    }
}

impl fmt::Debug for McpToolset {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpToolset")
            .field("server_name", &self.server_name)
            .field("execution_location", &self.execution_location)
            .field("tools", &self.tool_names())
            .finish()
    }
}

impl IntoIterator for McpToolset {
    type Item = Arc<dyn Tool>;
    type IntoIter = std::vec::IntoIter<Arc<dyn Tool>>;

    fn into_iter(self) -> Self::IntoIter {
        self.tools.into_iter()
    }
}
