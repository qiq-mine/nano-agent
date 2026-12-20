//! Persistent instruction loading from `AGENTS.md`.

use std::sync::Arc;

use async_trait::async_trait;
use nano_types::Result;

use crate::backend::Backend;
use crate::middleware::{HarnessContext, Middleware, ModelCallRequest};

/// Injects `AGENTS.md` contents into the model request.
#[derive(Clone)]
pub struct MemoryMiddleware {
    backend: Arc<dyn Backend>,
    paths: Vec<String>,
}

impl MemoryMiddleware {
    /// Creates memory middleware for the given backend paths.
    pub fn new(backend: Arc<dyn Backend>, paths: Vec<String>) -> Self {
        Self { backend, paths }
    }
}

#[async_trait]
impl Middleware for MemoryMiddleware {
    fn name(&self) -> &str {
        "memory"
    }

    async fn before_model(
        &self,
        _ctx: &HarnessContext<'_>,
        req: &mut ModelCallRequest,
    ) -> Result<()> {
        for path in &self.paths {
            if let Ok(result) = self.backend.read(path, 0, 0).await
                && !result.content.trim().is_empty()
            {
                req.system_prompts
                    .push(format!("Memory from {path}:\n{}", result.content));
            }
        }
        Ok(())
    }
}
