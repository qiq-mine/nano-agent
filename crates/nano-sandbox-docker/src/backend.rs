//! Isolated [`SandboxBackend`] backed by a provisioned Docker/Podman container.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use nano_prebuilt::ExecutionLocation;
use nano_runtime::{
    Backend, EditResult, ExecOutput, ExecRequest, FileInfo, GrepHit, LocalFsBackend, ReadResult,
    RuntimeProfile, SandboxBackend, WriteResult, enforce_exec, normalize_virtual_path,
};
use nano_stream::CancellationToken;
use nano_types::{GraphError, Result};

use crate::provisioner::DockerRuntime;
use crate::secrets::filter_request_env;
use crate::spec::{LaunchSpec, cleanup_exec_args, pid_file_for, tracked_exec_args};

const DEFAULT_OUTPUT_LIMIT: usize = 20_000;
const CLEANUP_TIMEOUT_MS: u64 = 3_000;
static EXEC_COUNTER: AtomicU64 = AtomicU64::new(1);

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

    /// Returns the container name owned by this task environment.
    pub fn container_name(&self) -> &str {
        &self.spec.container_name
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
        self.execute_inner(req, None).await
    }

    async fn execute_with_cancel(
        &self,
        req: ExecRequest,
        cancel: &CancellationToken,
    ) -> Result<ExecOutput> {
        self.execute_inner(req, Some(cancel.clone())).await
    }
}

impl DockerSandboxBackend {
    async fn execute_inner(
        &self,
        req: ExecRequest,
        cancel: Option<CancellationToken>,
    ) -> Result<ExecOutput> {
        if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Err(GraphError::NodeCancelled {
                node: "execute".into(),
            });
        }
        let spec = self.runtime.spec_for(&self.environment_id)?;
        enforce_exec(&req, Some(self.files.root()))?;
        let cwd = self.container_cwd(req.cwd.as_deref())?;
        let env = filter_request_env(&req.env, &self.profile);
        let exec_id = format!(
            "{}-{}",
            std::process::id(),
            EXEC_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let pid_file = pid_file_for(&exec_id);
        let args = tracked_exec_args(
            &spec,
            &cwd,
            &env,
            &req.argv,
            req.shell,
            req.command.as_deref(),
            &exec_id,
        )?;
        let cleanup_args = cleanup_exec_args(&spec, &exec_id, &pid_file);
        let timeout_ms = req
            .timeout_ms
            .or(self.profile.resources.timeout_ms)
            .or(Some(30_000));
        let runner = self.runtime.runner_arc();
        let program = spec.engine.binary().to_owned();
        let max_output_bytes = self.max_output_bytes;
        let task_cancel = cancel.clone().unwrap_or_default();
        let (result_tx, result_rx) = tokio::sync::oneshot::channel();
        // Keep this sender in the caller future so dropping it (graph/tool
        // cancellation at the engine boundary) tells the supervisor to stop
        // the command and clean up even when the outer future is dropped.
        let (caller_tx, caller_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let run_cancel = CancellationToken::new();
            let run = runner.run_with_cancel(
                &program,
                &args,
                timeout_ms,
                max_output_bytes,
                Some(&run_cancel),
            );
            tokio::pin!(run);
            let mut caller_rx = caller_rx;
            let trigger = async {
                tokio::select! {
                    biased;
                    () = task_cancel.cancelled() => "cancel",
                    _ = &mut caller_rx => "drop",
                }
            };
            tokio::pin!(trigger);
            enum Trigger {
                Cancel,
                Drop,
            }
            let (runner_result, trigger_reason) = tokio::select! {
                biased;
                reason = &mut trigger => {
                    run_cancel.cancel();
                    // Let the runner kill and reap the host CLI child. Bound
                    // the wait so cleanup can still attempt the in-container
                    // kill if the runner is unresponsive.
                    let _ = tokio::time::timeout(Duration::from_secs(2), &mut run).await;
                    let reason = if reason == "cancel" { Trigger::Cancel } else { Trigger::Drop };
                    (None, Some(reason))
                }
                result = &mut run => (Some(result), None),
            };
            let runner_result = match (runner_result, &trigger_reason) {
                (Some(result), _) => result,
                (None, Some(Trigger::Cancel)) => Err(GraphError::NodeCancelled {
                    node: "execute".into(),
                }),
                (None, Some(Trigger::Drop)) => {
                    let _ = tokio::time::timeout(
                        Duration::from_millis(CLEANUP_TIMEOUT_MS),
                        runner.run_with_cancel(
                            &program,
                            &cleanup_args,
                            Some(CLEANUP_TIMEOUT_MS),
                            4_096,
                            None,
                        ),
                    )
                    .await;
                    return;
                }
                (None, None) => Err(GraphError::Internal(
                    "sandbox exec supervisor ended without a result".into(),
                )),
            };
            let needs_cleanup = trigger_reason.is_some()
                || matches!(&runner_result, Ok(output) if output.timed_out)
                || runner_result.is_err();
            if needs_cleanup {
                let _ = tokio::time::timeout(
                    Duration::from_millis(CLEANUP_TIMEOUT_MS),
                    runner.run_with_cancel(
                        &program,
                        &cleanup_args,
                        Some(CLEANUP_TIMEOUT_MS),
                        4_096,
                        None,
                    ),
                )
                .await;
            }
            if trigger_reason.is_some() {
                let _ = result_tx.send(Err(GraphError::NodeCancelled {
                    node: "execute".into(),
                }));
                return;
            }
            let result = map_exec_output(runner_result, &exec_id);
            let _ = result_tx.send(result);
        });
        let result = result_rx.await.map_err(|_| {
            if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
                GraphError::NodeCancelled {
                    node: "execute".into(),
                }
            } else {
                GraphError::Internal("sandbox exec task ended without a result".into())
            }
        })?;
        drop(caller_tx);
        result
    }
}

fn map_exec_output(
    runner_result: Result<crate::runner::CommandOutput>,
    exec_id: &str,
) -> Result<ExecOutput> {
    match runner_result {
        Ok(output) if output.timed_out => Ok(ExecOutput {
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
            truncated: output.truncated,
            execution_location: ExecutionLocation::Sandbox,
        }),
        Ok(output) if output.status.is_none() && !output.success() => {
            Err(GraphError::UnknownOutcome(format!(
                "sandbox exec `{exec_id}` ended without an exit status; outcome is unknown"
            )))
        }
        Ok(output) => Ok(ExecOutput {
            exit_code: output.status,
            stdout: output.stdout_text(),
            stderr: output.stderr_text(),
            timed_out: false,
            truncated: output.truncated,
            execution_location: ExecutionLocation::Sandbox,
        }),
        Err(GraphError::NodeCancelled { .. }) => Err(GraphError::NodeCancelled {
            node: "execute".into(),
        }),
        Err(GraphError::UnknownOutcome(message)) => Err(GraphError::UnknownOutcome(message)),
        Err(GraphError::InvalidGraph(message)) => Err(GraphError::InvalidGraph(message)),
        Err(error) => Err(GraphError::UnknownOutcome(format!(
            "sandbox exec `{exec_id}` outcome unknown after runner error: {error}"
        ))),
    }
}

/// Convenience constructor used by tests that already hold a runtime.
pub fn sandbox_from_runtime(
    runtime: &DockerRuntime,
    environment: &nano_runtime::Environment,
) -> Result<Arc<DockerSandboxBackend>> {
    Ok(Arc::new(runtime.sandbox_backend(environment)?))
}
