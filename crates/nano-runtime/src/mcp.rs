//! Middleware bridge for externally discovered tool sets such as MCP tools.

use std::sync::Arc;

use async_trait::async_trait;
use nano_prebuilt::Tool;

use crate::middleware::Middleware;

/// Middleware that exposes a fixed set of managed tools.
///
/// Tools contributed here enter the compiled registry, Policy v2 descriptor
/// table, journal, audit, and trace like caller-registered tools. The
/// `nano-mcp` crate discovers the tools and supplies the handles; this type
/// intentionally avoids a runtime dependency on `nano-mcp`.
#[derive(Clone, Default)]
pub struct McpMiddleware {
    tools: Vec<Arc<dyn Tool>>,
}

impl McpMiddleware {
    /// Creates middleware exposing `tools`.
    pub fn new(tools: impl IntoIterator<Item = Arc<dyn Tool>>) -> Self {
        Self {
            tools: tools.into_iter().collect(),
        }
    }
}

#[async_trait]
impl Middleware for McpMiddleware {
    fn name(&self) -> &str {
        "mcp"
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.tools.clone()
    }
}
