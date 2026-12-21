//! In-state virtual filesystem backend.

use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use nano_types::{GraphError, Result};

use super::{
    Backend, EditResult, FileInfo, GrepHit, ReadResult, WriteResult, apply_edit, glob_match,
    join_virtual, normalize_virtual_path, now_ms, slice_lines,
};
use crate::hard_floor::enforce_write_path;
use crate::state::VirtualFile;

/// Backend that reads and writes an in-memory file snapshot.
#[derive(Debug, Default)]
pub struct StateBackend {
    files: Mutex<BTreeMap<String, VirtualFile>>,
}

impl StateBackend {
    /// Creates an empty state backend.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a backend from an existing file snapshot.
    pub fn from_files(files: BTreeMap<String, VirtualFile>) -> Self {
        Self {
            files: Mutex::new(files),
        }
    }

    /// Returns the current file snapshot.
    pub fn snapshot(&self) -> BTreeMap<String, VirtualFile> {
        self.files.lock().expect("state backend mutex").clone()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, BTreeMap<String, VirtualFile>>> {
        self.files
            .lock()
            .map_err(|_| GraphError::Internal("state backend mutex poisoned".into()))
    }
}

#[async_trait]
impl Backend for StateBackend {
    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        let dir = normalize_virtual_path(path)?;
        let prefix = if dir == "/" {
            "/".to_owned()
        } else {
            format!("{dir}/")
        };
        let files = self.lock()?;
        let mut entries = BTreeMap::new();
        for (file_path, file) in files.iter() {
            if file_path == &dir {
                entries.insert(
                    file_path.clone(),
                    FileInfo {
                        path: file_path.clone(),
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
        let files = self.lock()?;
        let file = files
            .get(&path)
            .ok_or_else(|| GraphError::InvalidGraph(format!("file `{path}` not found")))?;
        Ok(slice_lines(&file.content, offset, limit))
    }

    async fn write(&self, path: &str, content: &str, create_only: bool) -> Result<WriteResult> {
        let path = normalize_virtual_path(path)?;
        enforce_write_path(&path, None)?;
        let mut files = self.lock()?;
        if create_only && files.contains_key(&path) {
            return Err(GraphError::InvalidGraph(format!(
                "file `{path}` already exists"
            )));
        }
        let now = now_ms();
        let created = files
            .get(&path)
            .map(|file| file.created_at_ms)
            .unwrap_or(now);
        files.insert(
            path.clone(),
            VirtualFile {
                content: content.to_owned(),
                created_at_ms: created,
                updated_at_ms: now,
            },
        );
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
        let mut files = self.lock()?;
        let file = files
            .get(&path)
            .ok_or_else(|| GraphError::InvalidGraph(format!("file `{path}` not found")))?;
        let (updated, replacements) = apply_edit(&file.content, old, new, replace_all)?;
        let created = file.created_at_ms;
        files.insert(
            path.clone(),
            VirtualFile {
                content: updated,
                created_at_ms: created,
                updated_at_ms: now_ms(),
            },
        );
        Ok(EditResult { path, replacements })
    }

    async fn glob(&self, pattern: &str, base: &str) -> Result<Vec<String>> {
        let base = normalize_virtual_path(base)?;
        let files = self.lock()?;
        let mut matches: Vec<String> = files
            .keys()
            .filter(|path| path.starts_with(&base) || base == "/")
            .filter(|path| {
                glob_match(pattern, path) || glob_match(pattern, path.trim_start_matches('/'))
            })
            .cloned()
            .collect();
        matches.sort();
        Ok(matches)
    }

    async fn grep(&self, query: &str, base: &str, max_hits: usize) -> Result<Vec<GrepHit>> {
        let base = normalize_virtual_path(base)?;
        let files = self.lock()?;
        let mut hits = Vec::new();
        for (path, file) in files.iter() {
            if base != "/" && path != &base && !path.starts_with(&format!("{base}/")) {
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
