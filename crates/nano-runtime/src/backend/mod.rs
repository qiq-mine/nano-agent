//! Workspace backend traits, path normalization, and built-in implementations.

mod composite;
mod local_fs;
mod state;
mod store;

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use nano_stream::CancellationToken;
use nano_types::{GraphError, Result};
use serde::{Deserialize, Serialize};

pub use composite::CompositeBackend;
pub use local_fs::LocalFsBackend;
pub use state::StateBackend;
pub use store::StoreBackend;

/// Directory entry returned by [`Backend::ls`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileInfo {
    /// Normalized POSIX path.
    pub path: String,
    /// Whether the entry is a directory.
    pub is_dir: bool,
    /// File size in bytes when known.
    pub size: Option<u64>,
}

/// Result of [`Backend::read`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadResult {
    /// File contents, possibly truncated to the requested window.
    pub content: String,
    /// Whether the returned window omitted later lines.
    pub truncated: bool,
}

/// Result of [`Backend::write`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteResult {
    /// Normalized path that was written.
    pub path: String,
    /// Number of bytes written.
    pub bytes: usize,
}

/// Result of [`Backend::edit`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditResult {
    /// Normalized path that was edited.
    pub path: String,
    /// Number of replacements applied.
    pub replacements: usize,
}

/// One grep match.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrepHit {
    /// File path.
    pub path: String,
    /// 1-based line number.
    pub line: usize,
    /// Matching line text.
    pub text: String,
}

/// Command execution request for [`HostExecBackend::execute`] and [`SandboxBackend::execute`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecRequest {
    /// Program and arguments. Ignored when `shell` is true and `command` is set.
    #[serde(default)]
    pub argv: Vec<String>,
    /// Optional shell command used only when `shell` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Working directory relative to the backend root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Extra environment variables.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional timeout in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// When true, run `command` through `sh -c`.
    #[serde(default)]
    pub shell: bool,
}

/// Command execution result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecOutput {
    /// Process exit code, if the process exited normally.
    pub exit_code: Option<i32>,
    /// Captured stdout, possibly truncated.
    pub stdout: String,
    /// Captured stderr, possibly truncated.
    pub stderr: String,
    /// Whether the process was killed after the timeout.
    pub timed_out: bool,
    /// Whether stdout or stderr was truncated.
    pub truncated: bool,
    /// Actual backend kind that ran the command.
    #[serde(default = "default_execution_location")]
    pub execution_location: nano_prebuilt::ExecutionLocation,
}

fn default_execution_location() -> nano_prebuilt::ExecutionLocation {
    nano_prebuilt::ExecutionLocation::HostExec
}

/// File and search backend using normalized POSIX paths.
#[async_trait]
pub trait Backend: Send + Sync {
    /// Lists entries under `path`.
    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>>;
    /// Reads a line window from `path`.
    async fn read(&self, path: &str, offset: usize, limit: usize) -> Result<ReadResult>;
    /// Writes `content` to `path`.
    async fn write(&self, path: &str, content: &str, create_only: bool) -> Result<WriteResult>;
    /// Replaces `old` with `new` in `path`.
    async fn edit(&self, path: &str, old: &str, new: &str, replace_all: bool)
    -> Result<EditResult>;
    /// Returns paths matching `pattern` under `base`.
    async fn glob(&self, pattern: &str, base: &str) -> Result<Vec<String>>;
    /// Returns substring matches under `base`.
    async fn grep(&self, query: &str, base: &str, max_hits: usize) -> Result<Vec<GrepHit>>;
}

/// Host process execution.
///
/// This is not isolation. Path confinement and a workspace root do not make
/// host execution a sandbox.
#[async_trait]
pub trait HostExecBackend: Backend {
    /// Returns the execution location recorded for this backend.
    fn execution_location(&self) -> nano_prebuilt::ExecutionLocation {
        nano_prebuilt::ExecutionLocation::HostExec
    }

    /// Executes a command on the host.
    async fn execute(&self, req: ExecRequest) -> Result<ExecOutput>;

    /// Executes a command with cooperative cancellation.
    ///
    /// The default implementation checks the token and drops the `execute`
    /// future on cancellation. Process-spawning backends should override this
    /// to kill and reap the child (and its pipes) explicitly; see
    /// [`LocalFsBackend`].
    async fn execute_with_cancel(
        &self,
        req: ExecRequest,
        cancel: &CancellationToken,
    ) -> Result<ExecOutput> {
        if cancel.is_cancelled() {
            return Err(GraphError::NodeCancelled {
                node: "execute".into(),
            });
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(GraphError::NodeCancelled {
                node: "execute".into(),
            }),
            result = self.execute(req) => result,
        }
    }
}

/// Isolated process execution.
///
/// [`LocalFsBackend`] must not implement this trait. A [`crate::RuntimeProfile`]
/// is not a sandbox; isolated execution requires a provisioned
/// [`crate::Environment`]. The Docker/Podman adapter lives in the separate
/// `nano-sandbox-docker` crate. Host execution stays on [`HostExecBackend`].
#[async_trait]
pub trait SandboxBackend: Backend {
    /// Returns the execution location recorded for this backend.
    fn execution_location(&self) -> nano_prebuilt::ExecutionLocation {
        nano_prebuilt::ExecutionLocation::Sandbox
    }

    /// Executes a command inside an isolation boundary.
    async fn execute(&self, req: ExecRequest) -> Result<ExecOutput>;

    /// Executes a command inside an isolation boundary with cooperative cancellation.
    ///
    /// The default implementation checks `cancel` and drops the `execute`
    /// future on cancellation. Sandbox adapters that manage remote processes
    /// should override this to stop/kill the remote execution and reclaim its
    /// resources; see `DockerSandboxBackend` in `nano-sandbox-docker`.
    async fn execute_with_cancel(
        &self,
        req: ExecRequest,
        cancel: &CancellationToken,
    ) -> Result<ExecOutput> {
        if cancel.is_cancelled() {
            return Err(GraphError::NodeCancelled {
                node: "execute".into(),
            });
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(GraphError::NodeCancelled {
                node: "execute".into(),
            }),
            result = self.execute(req) => result,
        }
    }
}

/// Normalizes `path` to an absolute POSIX path and rejects traversal.
pub fn normalize_virtual_path(path: &str) -> Result<String> {
    if path.contains('\0') {
        return Err(GraphError::InvalidGraph("path contains NUL".into()));
    }
    let raw = path.replace('\\', "/");
    let mut parts = Vec::new();
    for part in raw.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            if parts.pop().is_none() {
                return Err(GraphError::InvalidGraph(format!(
                    "path `{path}` escapes the workspace root"
                )));
            }
            continue;
        }
        parts.push(part);
    }
    Ok(format!("/{}", parts.join("/")))
}

/// Returns the current Unix timestamp in milliseconds.
pub fn now_ms_public() -> u64 {
    now_ms()
}

pub(crate) fn glob_match_for_policy(pattern: &str, value: &str) -> bool {
    glob_match(pattern, value)
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn apply_edit(
    content: &str,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<(String, usize)> {
    if old.is_empty() {
        return Err(GraphError::InvalidGraph(
            "edit old text must not be empty".into(),
        ));
    }
    let matches = content.matches(old).count();
    if matches == 0 {
        return Err(GraphError::InvalidGraph("edit target not found".into()));
    }
    if matches > 1 && !replace_all {
        return Err(GraphError::InvalidGraph(
            "edit target is not unique; pass replace_all to change every match".into(),
        ));
    }
    let updated = if replace_all {
        content.replace(old, new)
    } else {
        content.replacen(old, new, 1)
    };
    Ok((updated, if replace_all { matches } else { 1 }))
}

pub(crate) fn slice_lines(content: &str, offset: usize, limit: usize) -> ReadResult {
    let lines: Vec<&str> = content.lines().collect();
    let start = offset.min(lines.len());
    let end = if limit == 0 {
        lines.len()
    } else {
        start.saturating_add(limit).min(lines.len())
    };
    ReadResult {
        content: lines[start..end].join("\n"),
        truncated: end < lines.len(),
    }
}

pub(crate) fn glob_match(pattern: &str, path: &str) -> bool {
    glob_match_inner(pattern.as_bytes(), path.as_bytes())
}

fn glob_match_inner(pattern: &[u8], path: &[u8]) -> bool {
    match (pattern.first(), path.first()) {
        (None, None) => true,
        (Some(b'*'), _) if pattern.get(1) == Some(&b'*') => {
            let rest = if pattern.get(2) == Some(&b'/') {
                &pattern[3..]
            } else {
                &pattern[2..]
            };
            glob_match_inner(rest, path)
                || (!path.is_empty() && glob_match_inner(pattern, &path[1..]))
        }
        (Some(b'*'), _) => {
            glob_match_inner(&pattern[1..], path)
                || (!path.is_empty() && path[0] != b'/' && glob_match_inner(pattern, &path[1..]))
        }
        (Some(b'?'), Some(ch)) if *ch != b'/' => glob_match_inner(&pattern[1..], &path[1..]),
        (Some(a), Some(b)) if a == b => glob_match_inner(&pattern[1..], &path[1..]),
        _ => false,
    }
}

pub(crate) fn join_virtual(base: &str, name: &str) -> Result<String> {
    let base = normalize_virtual_path(base)?;
    if base == "/" {
        normalize_virtual_path(&format!("/{name}"))
    } else {
        normalize_virtual_path(&format!("{base}/{name}"))
    }
}
