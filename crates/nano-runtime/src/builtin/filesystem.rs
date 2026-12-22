//! Filesystem tools and large-output offloading.

use std::sync::Arc;

use async_trait::async_trait;
use nano_prebuilt::{ExecutionLocation, Tool, ToolCall, ToolContext, ToolDescriptor, ToolOutput};
use nano_stream::CancellationToken;
use nano_types::{ErrorCode, GraphError, Result};
use serde_json::{Value, json};

use crate::backend::{Backend, ExecOutput, ExecRequest, HostExecBackend, SandboxBackend};
use crate::builtin::descriptors::descriptor_for;
use crate::middleware::{HarnessContext, Middleware};

const DEFAULT_OFFLOAD_THRESHOLD: usize = 20_000;
const PREVIEW_CHARS: usize = 400;

/// Process execution attached to [`FilesystemMiddleware`].
#[derive(Clone)]
enum AttachedExec {
    Host(Arc<dyn HostExecBackend>),
    Sandbox(Arc<dyn SandboxBackend>),
}

impl AttachedExec {
    fn execution_location(&self) -> ExecutionLocation {
        match self {
            Self::Host(backend) => backend.execution_location(),
            Self::Sandbox(backend) => backend.execution_location(),
        }
    }

    async fn execute(
        &self,
        req: ExecRequest,
        cancel: Option<&CancellationToken>,
    ) -> Result<ExecOutput> {
        let mut output = match self {
            Self::Host(backend) => match cancel {
                Some(cancel) => backend.execute_with_cancel(req, cancel).await?,
                None => backend.execute(req).await?,
            },
            Self::Sandbox(backend) => match cancel {
                Some(cancel) => backend.execute_with_cancel(req, cancel).await?,
                None => backend.execute(req).await?,
            },
        };
        output.execution_location = self.execution_location();
        Ok(output)
    }
}

/// Middleware that exposes workspace file tools and offloads large outputs.
#[derive(Clone)]
pub struct FilesystemMiddleware {
    backend: Arc<dyn Backend>,
    exec: Option<AttachedExec>,
    offload_threshold_bytes: usize,
    read_only: bool,
}

impl FilesystemMiddleware {
    /// Creates filesystem middleware for `backend`.
    pub fn new(backend: Arc<dyn Backend>) -> Self {
        Self {
            backend,
            exec: None,
            offload_threshold_bytes: DEFAULT_OFFLOAD_THRESHOLD,
            read_only: false,
        }
    }

    /// Attaches host process execution for `execute`.
    ///
    /// Host execution is not a sandbox. Path confinement stays confinement.
    pub fn with_host_exec(mut self, host_exec: Arc<dyn HostExecBackend>) -> Self {
        self.exec = Some(AttachedExec::Host(host_exec));
        self
    }

    /// Attaches isolated sandbox execution for `execute`.
    ///
    /// [`crate::LocalFsBackend`] cannot be passed here. Isolated execution is
    /// provided by a sandbox adapter such as `nano-sandbox-docker`.
    pub fn with_sandbox(mut self, sandbox: Arc<dyn SandboxBackend>) -> Self {
        self.exec = Some(AttachedExec::Sandbox(sandbox));
        self
    }

    /// Sets the large-output offload threshold.
    pub fn with_offload_threshold_bytes(mut self, threshold: usize) -> Self {
        self.offload_threshold_bytes = threshold;
        self
    }

    /// Hides mutating tools when `read_only` is true.
    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }
}

#[async_trait]
impl Middleware for FilesystemMiddleware {
    fn name(&self) -> &str {
        "filesystem"
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let mut tools: Vec<Arc<dyn Tool>> = vec![
            Arc::new(FsTool::new("ls", Arc::clone(&self.backend))),
            Arc::new(FsTool::new("read_file", Arc::clone(&self.backend))),
            Arc::new(FsTool::new("glob", Arc::clone(&self.backend))),
            Arc::new(FsTool::new("grep", Arc::clone(&self.backend))),
        ];
        if !self.read_only {
            tools.push(Arc::new(FsTool::new(
                "write_file",
                Arc::clone(&self.backend),
            )));
            tools.push(Arc::new(FsTool::new(
                "edit_file",
                Arc::clone(&self.backend),
            )));
            if let Some(exec) = &self.exec {
                tools.push(Arc::new(ExecuteTool { exec: exec.clone() }));
            }
        }
        tools
    }

    fn system_prompt(&self, _ctx: &HarnessContext<'_>) -> Option<String> {
        Some(
            "Use ls/read_file/glob/grep to inspect the workspace. Large tool results are stored under /large_tool_results and can be reread with read_file.".into(),
        )
    }

    async fn after_tool(
        &self,
        ctx: &ToolContext<'_>,
        call: &ToolCall,
        output: &mut ToolOutput,
    ) -> Result<()> {
        if matches!(
            call.name.as_str(),
            "ls" | "read_file" | "write_file" | "edit_file" | "glob" | "grep"
        ) {
            return Ok(());
        }
        let rendered = render_content(&output.content);
        if rendered.len() <= self.offload_threshold_bytes {
            return Ok(());
        }
        let path = format!("/large_tool_results/{}.txt", ctx.tool_call_id);
        match self.backend.write(&path, &rendered, false).await {
            Ok(_) => {
                output.content = json!(preview_with_path(&rendered, &path));
            }
            Err(error) => {
                output.content = json!({
                    "content": output.content,
                    "warning": format!("failed to offload large tool output: {error}"),
                });
            }
        }
        Ok(())
    }
}

struct FsTool {
    name: &'static str,
    backend: Arc<dyn Backend>,
}

impl FsTool {
    fn new(name: &'static str, backend: Arc<dyn Backend>) -> Self {
        Self { name, backend }
    }
}

#[async_trait]
impl Tool for FsTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        self.name
    }

    fn descriptor(&self) -> ToolDescriptor {
        descriptor_for(self.name)
    }

    async fn call(&self, arguments: Value) -> Result<Value> {
        run_fs(self.name, &self.backend, arguments).await
    }

    async fn call_with_context(
        &self,
        arguments: Value,
        ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput> {
        ctx.ensure_active()?;
        self.call(arguments).await.map(ToolOutput::ok)
    }
}

struct ExecuteTool {
    exec: AttachedExec,
}

#[async_trait]
impl Tool for ExecuteTool {
    fn name(&self) -> &str {
        "execute"
    }

    fn descriptor(&self) -> ToolDescriptor {
        let mut descriptor = descriptor_for("execute");
        descriptor.execution_location = self.exec.execution_location();
        descriptor
    }

    async fn call(&self, arguments: Value) -> Result<Value> {
        let req = serde_json::from_value(arguments).map_err(GraphError::from)?;
        let output = self.exec.execute(req, None).await?;
        serde_json::to_value(output).map_err(GraphError::from)
    }

    async fn call_with_context(
        &self,
        arguments: Value,
        ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput> {
        ctx.ensure_active()?;
        let req = serde_json::from_value(arguments).map_err(GraphError::from)?;
        match self.exec.execute(req, Some(ctx.cancel_token())).await {
            Ok(output) => serde_json::to_value(output)
                .map(ToolOutput::ok)
                .map_err(GraphError::from),
            Err(GraphError::UnknownOutcome(message)) => Ok(ToolOutput {
                content: json!({
                    "error": message,
                    "error_code": ErrorCode::UnknownOutcome.as_str(),
                }),
                artifacts: Vec::new(),
                state_updates: Default::default(),
                is_error: true,
            }),
            Err(error) => Err(error),
        }
    }
}

async fn run_fs(name: &str, backend: &Arc<dyn Backend>, arguments: Value) -> Result<Value> {
    match name {
        "ls" => {
            let path = arg_str(&arguments, "path").unwrap_or("/");
            Ok(json!(backend.ls(path).await?))
        }
        "read_file" => {
            let path = arg_str(&arguments, "path")
                .ok_or_else(|| GraphError::InvalidGraph("read_file requires path".into()))?;
            let offset = arguments.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let limit = arguments.get("limit").and_then(Value::as_u64).unwrap_or(0) as usize;
            Ok(json!(backend.read(path, offset, limit).await?))
        }
        "write_file" => {
            let path = arg_str(&arguments, "path")
                .ok_or_else(|| GraphError::InvalidGraph("write_file requires path".into()))?;
            let content = arg_str(&arguments, "content").unwrap_or("");
            let create_only = arguments
                .get("create_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Ok(json!(backend.write(path, content, create_only).await?))
        }
        "edit_file" => {
            let path = arg_str(&arguments, "path")
                .ok_or_else(|| GraphError::InvalidGraph("edit_file requires path".into()))?;
            let old = arg_str(&arguments, "old").unwrap_or("");
            let new = arg_str(&arguments, "new").unwrap_or("");
            let replace_all = arguments
                .get("replace_all")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Ok(json!(backend.edit(path, old, new, replace_all).await?))
        }
        "glob" => {
            let pattern = arg_str(&arguments, "pattern").unwrap_or("**/*");
            let base = arg_str(&arguments, "base").unwrap_or("/");
            Ok(json!(backend.glob(pattern, base).await?))
        }
        "grep" => {
            let query = arg_str(&arguments, "query").unwrap_or("");
            let base = arg_str(&arguments, "base").unwrap_or("/");
            let max_hits = arguments
                .get("max_hits")
                .and_then(Value::as_u64)
                .unwrap_or(50) as usize;
            Ok(json!(backend.grep(query, base, max_hits).await?))
        }
        other => Err(GraphError::InvalidGraph(format!(
            "unknown fs tool `{other}`"
        ))),
    }
}

fn arg_str<'a>(arguments: &'a Value, key: &str) -> Option<&'a str> {
    arguments.get(key).and_then(Value::as_str)
}

fn render_content(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn preview_with_path(content: &str, path: &str) -> String {
    let head: String = content.chars().take(PREVIEW_CHARS).collect();
    let tail: String = content
        .chars()
        .rev()
        .take(PREVIEW_CHARS)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!(
        "Large tool output was saved to {path}. Preview:\n{head}\n...\n{tail}\nRead the full file with read_file."
    )
}
