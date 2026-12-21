//! Host command runner used to invoke the Docker or Podman CLI.

use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use nano_types::{GraphError, Result};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

/// Captured output from a host CLI invocation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandOutput {
    /// Process exit code when the process exited normally.
    pub status: Option<i32>,
    /// Captured stdout, possibly truncated.
    pub stdout: Vec<u8>,
    /// Captured stderr, possibly truncated.
    pub stderr: Vec<u8>,
    /// Whether the process was killed after the timeout.
    pub timed_out: bool,
    /// Whether stdout or stderr was truncated.
    pub truncated: bool,
}

impl CommandOutput {
    /// Returns stdout as lossy UTF-8.
    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Returns stderr as lossy UTF-8.
    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }

    /// Returns `true` when the process exited with status 0.
    pub fn success(&self) -> bool {
        !self.timed_out && self.status == Some(0)
    }
}

/// Runs a host program with arguments.
#[async_trait]
pub trait CommandRunner: Send + Sync {
    /// Runs `program` with `args`.
    async fn run(
        &self,
        program: &str,
        args: &[String],
        timeout_ms: Option<u64>,
        max_output_bytes: usize,
    ) -> Result<CommandOutput>;
}

/// Tokio process runner for the Docker or Podman CLI.
#[derive(Clone, Debug, Default)]
pub struct TokioCommandRunner;

#[async_trait]
impl CommandRunner for TokioCommandRunner {
    async fn run(
        &self,
        program: &str,
        args: &[String],
        timeout_ms: Option<u64>,
        max_output_bytes: usize,
    ) -> Result<CommandOutput> {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default());
        if let Ok(home) = std::env::var("HOME") {
            command.env("HOME", home);
        }
        if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR") {
            command.env("XDG_RUNTIME_DIR", runtime);
        }
        if let Ok(docker_host) = std::env::var("DOCKER_HOST") {
            command.env("DOCKER_HOST", docker_host);
        }
        if let Ok(container_host) = std::env::var("CONTAINER_HOST") {
            command.env("CONTAINER_HOST", container_host);
        }

        let mut child = command.spawn().map_err(|error| {
            GraphError::InvalidGraph(format!("failed to spawn `{program}`: {error}"))
        })?;
        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        let stdout_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(out) = stdout_pipe.as_mut() {
                let _ = out.read_to_end(&mut buf).await;
            }
            buf
        });
        let stderr_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(err) = stderr_pipe.as_mut() {
                let _ = err.read_to_end(&mut buf).await;
            }
            buf
        });
        let timeout = Duration::from_millis(timeout_ms.unwrap_or(30_000));
        let waited = tokio::time::timeout(timeout, child.wait()).await;
        let (timed_out, status) = match waited {
            Ok(status) => (
                false,
                Some(status.map_err(|error| GraphError::InvalidGraph(error.to_string()))?),
            ),
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                (true, None)
            }
        };
        let mut stdout = stdout_task.await.unwrap_or_default();
        let mut stderr = stderr_task.await.unwrap_or_default();
        let truncated = stdout.len() > max_output_bytes || stderr.len() > max_output_bytes;
        stdout.truncate(max_output_bytes);
        stderr.truncate(max_output_bytes);
        Ok(CommandOutput {
            status: status.and_then(|status| status.code()),
            stdout,
            stderr,
            timed_out,
            truncated,
        })
    }
}

/// Returns `true` when `program` responds to `info`.
pub async fn engine_available(runner: &dyn CommandRunner, program: &str) -> bool {
    runner
        .run(program, &["info".into()], Some(5_000), 4_096)
        .await
        .map(|output| output.success())
        .unwrap_or(false)
}
