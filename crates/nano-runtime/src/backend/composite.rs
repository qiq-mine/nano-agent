//! Longest-prefix composite backend.

use std::sync::Arc;

use async_trait::async_trait;
use nano_types::Result;

use super::{
    Backend, EditResult, FileInfo, GrepHit, ReadResult, WriteResult, normalize_virtual_path,
};

/// Routes paths to mounted backends by longest prefix.
pub struct CompositeBackend {
    default: Arc<dyn Backend>,
    mounts: Vec<(String, Arc<dyn Backend>)>,
}

impl CompositeBackend {
    /// Creates a composite backend with a default fallback.
    pub fn new(default: Arc<dyn Backend>) -> Self {
        Self {
            default,
            mounts: Vec::new(),
        }
    }

    /// Mounts `backend` at `prefix`.
    pub fn mount(mut self, prefix: &str, backend: Arc<dyn Backend>) -> Result<Self> {
        let prefix = normalize_virtual_path(prefix)?;
        self.mounts.push((prefix, backend));
        self.mounts
            .sort_by_key(|mount| std::cmp::Reverse(mount.0.len()));
        Ok(self)
    }

    fn route(&self, path: &str) -> Result<(Arc<dyn Backend>, String)> {
        let path = normalize_virtual_path(path)?;
        for (prefix, backend) in &self.mounts {
            if path == *prefix || path.starts_with(&format!("{prefix}/")) || prefix == "/" {
                let stripped = if prefix == "/" {
                    path.clone()
                } else {
                    path.strip_prefix(prefix)
                        .filter(|rest| !rest.is_empty())
                        .map(|rest| rest.to_owned())
                        .unwrap_or_else(|| "/".to_owned())
                };
                return Ok((Arc::clone(backend), stripped));
            }
        }
        Ok((Arc::clone(&self.default), path))
    }
}

#[async_trait]
impl Backend for CompositeBackend {
    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        let (backend, routed) = self.route(path)?;
        backend.ls(&routed).await
    }

    async fn read(&self, path: &str, offset: usize, limit: usize) -> Result<ReadResult> {
        let (backend, routed) = self.route(path)?;
        backend.read(&routed, offset, limit).await
    }

    async fn write(&self, path: &str, content: &str, create_only: bool) -> Result<WriteResult> {
        let (backend, routed) = self.route(path)?;
        let mut result = backend.write(&routed, content, create_only).await?;
        result.path = normalize_virtual_path(path)?;
        Ok(result)
    }

    async fn edit(
        &self,
        path: &str,
        old: &str,
        new: &str,
        replace_all: bool,
    ) -> Result<EditResult> {
        let (backend, routed) = self.route(path)?;
        let mut result = backend.edit(&routed, old, new, replace_all).await?;
        result.path = normalize_virtual_path(path)?;
        Ok(result)
    }

    async fn glob(&self, pattern: &str, base: &str) -> Result<Vec<String>> {
        let (backend, routed) = self.route(base)?;
        backend.glob(pattern, &routed).await
    }

    async fn grep(&self, query: &str, base: &str, max_hits: usize) -> Result<Vec<GrepHit>> {
        let (backend, routed) = self.route(base)?;
        backend.grep(query, &routed, max_hits).await
    }
}
