//! Local filesystem backend with path confinement.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use nano_stream::CancellationToken;
use nano_types::{GraphError, Result};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::{
    Backend, EditResult, ExecOutput, ExecRequest, FileInfo, GrepHit, HostExecBackend, ReadResult,
    WriteResult, apply_edit, glob_match, normalize_virtual_path, slice_lines,
};
use crate::hard_floor::{enforce_exec, enforce_resolved_path};

/// Filesystem backend confined to a root directory.
#[derive(Clone, Debug)]
pub struct LocalFsBackend {
    root: PathBuf,
    exec_enabled: bool,
    max_output_bytes: usize,
}

impl LocalFsBackend {
    /// Creates a backend rooted at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        std::fs::create_dir_all(&root).map_err(|error| {
            GraphError::InvalidGraph(format!("failed to create backend root: {error}"))
        })?;
        let root = root.canonicalize().map_err(|error| {
            GraphError::InvalidGraph(format!("failed to canonicalize backend root: {error}"))
        })?;
        Ok(Self {
            root,
            exec_enabled: false,
            max_output_bytes: 20_000,
        })
    }

    /// Enables or disables [`HostExecBackend::execute`].
    pub fn with_exec_enabled(mut self, enabled: bool) -> Self {
        self.exec_enabled = enabled;
        self
    }

    /// Returns the canonical workspace root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Sets the stdout/stderr capture limit.
    pub fn with_max_output_bytes(mut self, max_output_bytes: usize) -> Self {
        self.max_output_bytes = max_output_bytes;
        self
    }

    fn resolve(&self, path: &str) -> Result<PathBuf> {
        if path.contains('\0') {
            return Err(GraphError::InvalidGraph("path contains NUL".into()));
        }
        let raw = Path::new(path);
        if raw.is_absolute() && raw.exists() {
            let canonical = raw.canonicalize().map_err(|error| {
                GraphError::InvalidGraph(format!("failed to resolve `{path}`: {error}"))
            })?;
            if !canonical.starts_with(&self.root) {
                return Err(GraphError::InvalidGraph(format!(
                    "path `{path}` escapes the workspace root"
                )));
            }
            return Ok(canonical);
        }

        let virtual_path = normalize_virtual_path(path)?;
        let joined = self.root.join(virtual_path.trim_start_matches('/'));
        confine(&self.root, &joined)?;
        Ok(joined)
    }

    fn to_virtual(&self, path: &Path) -> Result<String> {
        let relative = path.strip_prefix(&self.root).map_err(|_| {
            GraphError::InvalidGraph(format!(
                "path `{}` escapes the workspace root",
                path.display()
            ))
        })?;
        normalize_virtual_path(&relative.to_string_lossy())
    }
}

fn confine(root: &Path, path: &Path) -> Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(path).map_err(|error| {
                GraphError::InvalidGraph(format!(
                    "failed to read symlink `{}`: {error}",
                    path.display()
                ))
            })?;
            let resolved = if target.is_absolute() {
                target
            } else {
                path.parent().unwrap_or(root).join(target)
            };
            return confine_resolved(root, &resolved, path);
        }
        if path.exists() {
            let canonical = path.canonicalize().map_err(|error| {
                GraphError::InvalidGraph(format!("failed to resolve `{}`: {error}", path.display()))
            })?;
            if !canonical.starts_with(root) {
                return Err(GraphError::InvalidGraph(format!(
                    "path `{}` escapes the workspace root",
                    path.display()
                )));
            }
            return Ok(());
        }
    }

    let mut current = path.parent().unwrap_or(path);
    loop {
        if current.exists() {
            let canonical = current.canonicalize().map_err(|error| {
                GraphError::InvalidGraph(format!(
                    "failed to resolve `{}`: {error}",
                    current.display()
                ))
            })?;
            if !canonical.starts_with(root) {
                return Err(GraphError::InvalidGraph(format!(
                    "path `{}` escapes the workspace root",
                    path.display()
                )));
            }
            return Ok(());
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent,
            _ => {
                return Err(GraphError::InvalidGraph(format!(
                    "path `{}` escapes the workspace root",
                    path.display()
                )));
            }
        }
    }
}

fn confine_resolved(root: &Path, resolved: &Path, original: &Path) -> Result<()> {
    if resolved.exists() {
        let canonical = resolved.canonicalize().map_err(|error| {
            GraphError::InvalidGraph(format!(
                "failed to resolve `{}`: {error}",
                original.display()
            ))
        })?;
        if !canonical.starts_with(root) {
            return Err(GraphError::InvalidGraph(format!(
                "path `{}` escapes the workspace root",
                original.display()
            )));
        }
        return Ok(());
    }
    let mut current = resolved.parent().unwrap_or(resolved);
    loop {
        if current.exists() {
            let canonical = current.canonicalize().map_err(|error| {
                GraphError::InvalidGraph(format!(
                    "failed to resolve `{}`: {error}",
                    current.display()
                ))
            })?;
            if !canonical.starts_with(root) {
                return Err(GraphError::InvalidGraph(format!(
                    "path `{}` escapes the workspace root",
                    original.display()
                )));
            }
            return Ok(());
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent,
            _ => {
                return Err(GraphError::InvalidGraph(format!(
                    "path `{}` escapes the workspace root",
                    original.display()
                )));
            }
        }
    }
}

fn io_error(error: std::io::Error) -> GraphError {
    GraphError::InvalidGraph(error.to_string())
}

#[async_trait]
impl Backend for LocalFsBackend {
    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        let dir = self.resolve(path)?;
        let mut entries = Vec::new();
        let mut reader = tokio::fs::read_dir(&dir).await.map_err(io_error)?;
        while let Some(entry) = reader.next_entry().await.map_err(io_error)? {
            let meta = entry.metadata().await.map_err(io_error)?;
            entries.push(FileInfo {
                path: self.to_virtual(&entry.path())?,
                is_dir: meta.is_dir(),
                size: if meta.is_file() {
                    Some(meta.len())
                } else {
                    None
                },
            });
        }
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(entries)
    }

    async fn read(&self, path: &str, offset: usize, limit: usize) -> Result<ReadResult> {
        let resolved = self.resolve(path)?;
        let content = tokio::fs::read_to_string(&resolved)
            .await
            .map_err(io_error)?;
        Ok(slice_lines(&content, offset, limit))
    }

    async fn write(&self, path: &str, content: &str, create_only: bool) -> Result<WriteResult> {
        let resolved = self.resolve(path)?;
        enforce_resolved_path(&resolved)?;
        if create_only && resolved.exists() {
            return Err(GraphError::InvalidGraph(format!(
                "file `{path}` already exists"
            )));
        }
        if let Some(parent) = resolved.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(io_error)?;
            confine(&self.root, parent)?;
        }
        tokio::fs::write(&resolved, content)
            .await
            .map_err(io_error)?;
        Ok(WriteResult {
            path: self
                .to_virtual(&resolved)
                .unwrap_or_else(|_| path.to_owned()),
            bytes: content.len(),
        })
    }

    async fn edit(
        &self,
        path: &str,
        old: &str,
        new: &str,
        replace_all: bool,
    ) -> Result<EditResult> {
        let resolved = self.resolve(path)?;
        enforce_resolved_path(&resolved)?;
        let content = tokio::fs::read_to_string(&resolved)
            .await
            .map_err(io_error)?;
        let (updated, replacements) = apply_edit(&content, old, new, replace_all)?;
        tokio::fs::write(&resolved, updated)
            .await
            .map_err(io_error)?;
        Ok(EditResult {
            path: normalize_virtual_path(path)?,
            replacements,
        })
    }

    async fn glob(&self, pattern: &str, base: &str) -> Result<Vec<String>> {
        let mut matches = Vec::new();
        let mut stack = vec![self.resolve(base)?];
        while let Some(dir) = stack.pop() {
            let mut reader = match tokio::fs::read_dir(&dir).await {
                Ok(reader) => reader,
                Err(_) => continue,
            };
            while let Some(entry) = reader.next_entry().await.map_err(io_error)? {
                confine(&self.root, &entry.path())?;
                let meta = entry.metadata().await.map_err(io_error)?;
                if meta.is_dir() {
                    stack.push(entry.path());
                    continue;
                }
                let virtual_path = self.to_virtual(&entry.path())?;
                if glob_match(pattern, &virtual_path)
                    || glob_match(pattern, virtual_path.trim_start_matches('/'))
                {
                    matches.push(virtual_path);
                }
            }
        }
        matches.sort();
        Ok(matches)
    }

    async fn grep(&self, query: &str, base: &str, max_hits: usize) -> Result<Vec<GrepHit>> {
        let paths = self.glob("**/*", base).await?;
        let mut hits = Vec::new();
        for path in paths {
            let content = match self.read(&path, 0, 0).await {
                Ok(result) => result.content,
                Err(_) => continue,
            };
            for (index, line) in content.lines().enumerate() {
                if line.contains(query) {
                    hits.push(GrepHit {
                        path: path.clone(),
                        line: index + 1,
                        text: line.to_owned(),
                    });
                    if hits.len() >= max_hits {
                        return Ok(hits);
                    }
                }
            }
        }
        Ok(hits)
    }
}

#[async_trait]
impl HostExecBackend for LocalFsBackend {
    async fn execute(&self, req: ExecRequest) -> Result<ExecOutput> {
        self.execute_inner(req, &CancellationToken::new()).await
    }

    async fn execute_with_cancel(
        &self,
        req: ExecRequest,
        cancel: &CancellationToken,
    ) -> Result<ExecOutput> {
        self.execute_inner(req, cancel).await
    }
}

impl LocalFsBackend {
    async fn execute_inner(
        &self,
        req: ExecRequest,
        cancel: &CancellationToken,
    ) -> Result<ExecOutput> {
        if cancel.is_cancelled() {
            return Err(GraphError::NodeCancelled {
                node: "execute".into(),
            });
        }
        if !self.exec_enabled {
            return Err(GraphError::InvalidGraph(
                "command execution is disabled for this backend".into(),
            ));
        }
        enforce_exec(&req, Some(&self.root))?;
        let cwd = if let Some(cwd) = &req.cwd {
            self.resolve(cwd)?
        } else {
            self.root.clone()
        };
        let mut command = if req.shell {
            let script = req
                .command
                .clone()
                .or_else(|| req.argv.first().cloned())
                .ok_or_else(|| GraphError::InvalidGraph("shell command is empty".into()))?;
            let mut command = Command::new("sh");
            command.arg("-c").arg(script);
            command
        } else {
            let program = req
                .argv
                .first()
                .ok_or_else(|| GraphError::InvalidGraph("argv must not be empty".into()))?;
            let mut command = Command::new(program);
            command.args(req.argv.iter().skip(1));
            command
        };
        command
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .envs(req.env);
        let mut child = command.spawn().map_err(io_error)?;
        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        let max_output_bytes = self.max_output_bytes;
        let execution_location = self.execution_location();
        let timeout_ms = req.timeout_ms.unwrap_or(30_000);
        let task_cancel = cancel.clone();
        let (result_tx, result_rx) = tokio::sync::oneshot::channel();
        // Keep this sender in the caller future so dropping it tells the
        // supervisor to kill and reap the child even when the caller future
        // is dropped by graph cancellation.
        let (caller_tx, caller_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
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
            let mut caller_rx = caller_rx;
            let timeout = Duration::from_millis(timeout_ms);
            let mut wait_result = None;
            let mut cancelled_or_dropped = false;
            let mut timed_out = false;
            tokio::select! {
                biased;
                () = task_cancel.cancelled() => {
                    cancelled_or_dropped = true;
                }
                _ = &mut caller_rx => {
                    cancelled_or_dropped = true;
                }
                result = child.wait() => {
                    wait_result = Some(result);
                }
                () = tokio::time::sleep(timeout) => {
                    timed_out = true;
                }
            }
            if cancelled_or_dropped || timed_out {
                let _ = child.start_kill();
                let _ = child.wait().await;
                stdout_task.abort();
                stderr_task.abort();
                let _ = stdout_task.await;
                let _ = stderr_task.await;
                if cancelled_or_dropped {
                    return;
                }
                let output = ExecOutput {
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: true,
                    truncated: false,
                    execution_location,
                };
                let _ = result_tx.send(Ok(output));
                return;
            }
            let status = match wait_result {
                Some(Ok(status)) => Some(status),
                Some(Err(error)) => {
                    stdout_task.abort();
                    stderr_task.abort();
                    let _ = result_tx.send(Err(io_error(error)));
                    return;
                }
                None => None,
            };
            let mut stdout = stdout_task.await.unwrap_or_default();
            let mut stderr = stderr_task.await.unwrap_or_default();
            let truncated = stdout.len() > max_output_bytes || stderr.len() > max_output_bytes;
            stdout.truncate(max_output_bytes);
            stderr.truncate(max_output_bytes);
            let output = ExecOutput {
                exit_code: status.and_then(|status| status.code()),
                stdout: String::from_utf8_lossy(&stdout).into_owned(),
                stderr: String::from_utf8_lossy(&stderr).into_owned(),
                timed_out: false,
                truncated,
                execution_location,
            };
            let _ = result_tx.send(Ok(output));
        });
        let result = result_rx.await.map_err(|_| {
            if cancel.is_cancelled() {
                GraphError::NodeCancelled {
                    node: "execute".into(),
                }
            } else {
                GraphError::Internal("host exec task ended without a result".into())
            }
        })?;
        drop(caller_tx);
        result
    }
}
