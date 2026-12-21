//! Isolated [`SandboxBackend`] backed by a provisioned Docker/Podman container.

use std::sync::Arc;

use async_trait::async_trait;
use nano_prebuilt::ExecutionLocation;
use nano_runtime::{
    Backend, EditResult, ExecOutput, ExecRequest, FileInfo, GrepHit, LocalFsBackend, ReadResult,
    RuntimeProfile, SandboxBackend, WriteResult, enforce_exec, normalize_virtual_path,
};
use nano_types::{GraphError, Result};

use crate::provisioner::DockerRuntime;
use crate::secrets::filter_request_env;
use crate::spec::{LaunchSpec, exec_args};

const DEFAULT_OUTPUT_LIMIT: usize = 20_000;

/// Sandbox backend that executes inside a provisioned container.
///
/// File tools operate on the provisioned workspace mount. Process execution
/// runs through `docker exec` or `podman exec`. This is isolation, not host
/// execution.
pub struct DockerSandboxBackend {
    runtime: DockerRuntime,
    environment_id: String,
    spec: LaunchSpec,
    profile: RuntimeProfile,
    files: LocalFsBackend,
    max_output_bytes: usize,
}

impl DockerSandboxBackend {
    pub(crate) fn new(
        runtime: DockerRuntime,
        environment_id: String,
        spec: LaunchSpec,
        profile: RuntimeProfile,
    ) -> Result<Self> {
        let files = LocalFsBackend::new(&spec.workspace_root)?;
        Ok(Self {
            runtime,
            environment_id,
            spec,
            profile,
            files,
            max_output_bytes: DEFAULT_OUTPUT_LIMIT,
        })
    }

    /// Sets the stdout/stderr capture limit.
    pub fn with_max_output_bytes(mut self, max_output_bytes: usize) -> Self {
        self.max_output_bytes = max_output_bytes;
        self
    }

    /// Returns the bound environment identifier.
    pub fn environment_id(&self) -> &str {
        &self.environment_id
    }

    fn container_cwd(&self, cwd: Option<&str>) -> Result<String> {
        let Some(cwd) = cwd else {
            return Ok(self.spec.workdir.clone());
        };
        let normalized = normalize_virtual_path(cwd)?;
        if normalized == "/" {
            return Ok(self.spec.workdir.clone());
        }
        if normalized == self.spec.workdir
            || normalized.starts_with(&format!("{}/", self.spec.workdir))
        {
            return Ok(normalized);
        }
        Ok(format!("{}{normalized}", self.spec.workdir))
    }
}

#[async_trait]
impl Backend for DockerSandboxBackend {
    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        self.files.ls(path).await
    }

    async fn read(&self, path: &str, offset: usize, limit: usize) -> Result<ReadResult> {
        self.files.read(path, offset, limit).await
    }

    async fn write(&self, path: &str, content: &str, create_only: bool) -> Result<WriteResult> {
        self.files.write(path, content, create_only).await
    }

    async fn edit(
        &self,
        path: &str,
        old: &str,
        new: &str,
        replace_all: bool,
    ) -> Result<EditResult> {
        self.files.edit(path, old, new, replace_all).await
    }

    async fn glob(&self, pattern: &str, base: &str) -> Result<Vec<String>> {
        self.files.glob(pattern, base).await
    }

    async fn grep(&self, query: &str, base: &str, max_hits: usize) -> Result<Vec<GrepHit>> {
        self.files.grep(query, base, max_hits).await
    }
}

#[async_trait]
impl SandboxBackend for DockerSandboxBackend {
    fn execution_location(&self) -> ExecutionLocation {
        ExecutionLocation::Sandbox
    }

    async fn execute(&self, req: ExecRequest) -> Result<ExecOutput> {
        let spec = self.runtime.spec_for(&self.environment_id)?;
        enforce_exec(&req, Some(self.files.root()))?;
        let cwd = self.container_cwd(req.cwd.as_deref())?;
        let env = filter_request_env(&req.env, &self.profile);
        let args = exec_args(
            &spec,
            &cwd,
            &env,
            &req.argv,
            req.shell,
            req.command.as_deref(),
        )?;
        let timeout_ms = req
            .timeout_ms
            .or(self.profile.resources.timeout_ms)
            .or(Some(30_000));
        let output = self
            .runtime
            .runner()
            .run(
                spec.engine.binary(),
                &args,
                timeout_ms,
                self.max_output_bytes,
            )
            .await?;
        if output.timed_out {
            return Ok(ExecOutput {
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: true,
                truncated: output.truncated,
                execution_location: ExecutionLocation::Sandbox,
            });
        }
        if output.status.is_none() && !output.success() {
            return Err(GraphError::InvalidGraph(format!(
                "sandbox exec failed: {}",
                output.stderr_text()
            )));
        }
        Ok(ExecOutput {
            exit_code: output.status,
            stdout: output.stdout_text(),
            stderr: output.stderr_text(),
            timed_out: false,
            truncated: output.truncated,
            execution_location: ExecutionLocation::Sandbox,
        })
    }
}

/// Convenience constructor used by tests that already hold a runtime.
pub fn sandbox_from_runtime(
    runtime: &DockerRuntime,
    environment: &nano_runtime::Environment,
) -> Result<Arc<DockerSandboxBackend>> {
    Ok(Arc::new(runtime.sandbox_backend(environment)?))
}
