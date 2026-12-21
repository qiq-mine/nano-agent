//! Store-backed virtual filesystem.

use std::sync::Arc;

use super::{
    Backend, EditResult, FileInfo, GrepHit, ReadResult, WriteResult, apply_edit, glob_match,
    join_virtual, normalize_virtual_path, now_ms, slice_lines,
};
use crate::hard_floor::enforce_write_path;
use crate::state::VirtualFile;
use async_trait::async_trait;
use nano_store::{Namespace, Store, StoreQuery};
use nano_types::{GraphError, Result};

/// Backend that persists files in a [`Store`] namespace.
pub struct StoreBackend {
    store: Arc<dyn Store>,
    namespace_prefix: Namespace,
}

impl StoreBackend {
    /// Creates a store backend under `namespace_prefix`.
    pub fn new(store: Arc<dyn Store>, namespace_prefix: Namespace) -> Self {
        Self {
            store,
            namespace_prefix,
        }
    }

    fn namespace_for(&self, path: &str) -> Namespace {
        let mut namespace = self.namespace_prefix.clone();
        namespace.push(path.to_owned());
        namespace
    }

    async fn load(&self, path: &str) -> Result<VirtualFile> {
        let value = self
            .store
            .get(&self.namespace_for(path), "file")
            .await?
            .ok_or_else(|| GraphError::InvalidGraph(format!("file `{path}` not found")))?;
        serde_json::from_value(value).map_err(GraphError::from)
    }

    async fn save(&self, path: &str, file: &VirtualFile) -> Result<()> {
        self.store
            .put(
                &self.namespace_for(path),
                "file",
                serde_json::to_value(file)?,
                None,
            )
            .await
    }

    async fn all_files(&self) -> Result<Vec<(String, VirtualFile)>> {
        let items = self
            .store
            .search(&self.namespace_prefix, StoreQuery::new())
            .await?;
        let mut files = Vec::new();
        for item in items {
            if item.key != "file" {
                continue;
            }
            let Some(path) = item.namespace.last() else {
                continue;
            };
            if let Ok(file) = serde_json::from_value::<VirtualFile>(item.value) {
                files.push((path.clone(), file));
            }
        }
        files.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(files)
    }
}

#[async_trait]
impl Backend for StoreBackend {
    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        let dir = normalize_virtual_path(path)?;
        let prefix = if dir == "/" {
            "/".to_owned()
        } else {
            format!("{dir}/")
        };
        let mut entries = std::collections::BTreeMap::new();
        for (file_path, file) in self.all_files().await? {
            if file_path == dir {
                entries.insert(
                    file_path.clone(),
                    FileInfo {
                        path: file_path,
                        is_dir: false,
                        size: Some(file.content.len() as u64),
                    },
                );
                continue;
            }
            let Some(rest) = file_path.strip_prefix(&prefix) else {
                continue;
            };
            let name = rest.split('/').next().unwrap_or(rest);
            let child = join_virtual(&dir, name)?;
            let is_dir = rest.contains('/');
            entries.entry(child.clone()).or_insert(FileInfo {
                path: child,
                is_dir,
                size: if is_dir {
                    None
                } else {
                    Some(file.content.len() as u64)
                },
            });
        }
        Ok(entries.into_values().collect())
    }

    async fn read(&self, path: &str, offset: usize, limit: usize) -> Result<ReadResult> {
        let path = normalize_virtual_path(path)?;
        let file = self.load(&path).await?;
        Ok(slice_lines(&file.content, offset, limit))
    }

    async fn write(&self, path: &str, content: &str, create_only: bool) -> Result<WriteResult> {
        let path = normalize_virtual_path(path)?;
        enforce_write_path(&path, None)?;
        if create_only
            && self
                .store
                .get(&self.namespace_for(&path), "file")
                .await?
                .is_some()
        {
            return Err(GraphError::InvalidGraph(format!(
                "file `{path}` already exists"
            )));
        }
        let now = now_ms();
        let created = self
            .load(&path)
            .await
            .map(|file| file.created_at_ms)
            .unwrap_or(now);
        self.save(
            &path,
            &VirtualFile {
                content: content.to_owned(),
                created_at_ms: created,
                updated_at_ms: now,
            },
        )
        .await?;
        Ok(WriteResult {
            path,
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
        let path = normalize_virtual_path(path)?;
        enforce_write_path(&path, None)?;
        let file = self.load(&path).await?;
        let (updated, replacements) = apply_edit(&file.content, old, new, replace_all)?;
        self.save(
            &path,
            &VirtualFile {
                content: updated,
                created_at_ms: file.created_at_ms,
                updated_at_ms: now_ms(),
            },
        )
        .await?;
        Ok(EditResult { path, replacements })
    }

    async fn glob(&self, pattern: &str, base: &str) -> Result<Vec<String>> {
        let base = normalize_virtual_path(base)?;
        let mut matches: Vec<String> = self
            .all_files()
            .await?
            .into_iter()
            .map(|(path, _)| path)
            .filter(|path| base == "/" || path == &base || path.starts_with(&format!("{base}/")))
            .filter(|path| {
                glob_match(pattern, path) || glob_match(pattern, path.trim_start_matches('/'))
            })
            .collect();
        matches.sort();
        Ok(matches)
    }

    async fn grep(&self, query: &str, base: &str, max_hits: usize) -> Result<Vec<GrepHit>> {
        let base = normalize_virtual_path(base)?;
        let mut hits = Vec::new();
        for (path, file) in self.all_files().await? {
            if base != "/" && path != base && !path.starts_with(&format!("{base}/")) {
                continue;
            }
            for (index, line) in file.content.lines().enumerate() {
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
