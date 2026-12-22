//! Sub-agent delegation through the `task` tool.

use std::sync::Arc;

use async_trait::async_trait;
use nano_prebuilt::{ChatModel, Tool, ToolContext, ToolDescriptor, ToolOutput};
use nano_stream::CancellationToken;
use nano_types::{GraphError, Result};
use serde_json::{Value, json};

use crate::audit::AuditConfig;
use crate::builtin::descriptors::descriptor_for;
use crate::builtin::{PolicyEngine, Principal};
use crate::clock::SystemClock;
use crate::execution_store::MemoryExecutionStore;
use crate::middleware::{HarnessContext, Middleware};
use crate::subagent::SubAgentManager;

pub use crate::subagent::{SubAgentBudgets, SubAgentSpec};

/// Middleware that exposes the `task` tool backed by a [`SubAgentManager`].
pub struct SubAgentMiddleware {
    manager: Arc<SubAgentManager>,
}

impl SubAgentMiddleware {
    /// Creates sub-agent middleware with an in-memory execution store.
    pub fn new(default_model: Arc<dyn ChatModel>, specs: Vec<SubAgentSpec>) -> Self {
        let manager = Arc::new(SubAgentManager::new(
            default_model,
            specs,
            PolicyEngine::default(),
            Arc::new(MemoryExecutionStore::new()),
            Arc::new(SystemClock),
            Principal::default(),
            Vec::new(),
            AuditConfig::default(),
            "nano-agent".into(),
            "0.2.0".into(),
        ));
        Self { manager }
    }

    pub(crate) fn from_manager(manager: Arc<SubAgentManager>) -> Self {
        Self { manager }
    }

    /// Returns the backing sub-agent manager.
    pub fn manager(&self) -> &Arc<SubAgentManager> {
        &self.manager
    }
}

#[async_trait]
impl Middleware for SubAgentMiddleware {
    fn name(&self) -> &str {
        "subagent"
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(TaskTool {
            manager: Arc::clone(&self.manager),
        })]
    }

    fn system_prompt(&self, _ctx: &HarnessContext<'_>) -> Option<String> {
        let names = self
            .manager
            .specs()
            .iter()
            .map(|spec| spec.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(
            "Delegate isolated work with the task tool. Available subagent_type values: {names}."
        ))
    }
}

struct TaskTool {
    manager: Arc<SubAgentManager>,
}

#[async_trait]
impl Tool for TaskTool {
    fn name(&self) -> &str {
        "task"
    }

    fn description(&self) -> &str {
        "Delegate a prompt to a named sub-agent."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "subagent_type": { "type": "string" },
                "prompt": { "type": "string" }
            },
            "required": ["subagent_type", "prompt"]
        })
    }

    fn descriptor(&self) -> ToolDescriptor {
        let mut descriptor = descriptor_for("task");
        descriptor.parameters = self.parameters();
        descriptor
    }

    async fn call(&self, arguments: Value) -> Result<Value> {
        self.run(arguments, None).await
    }

    async fn call_with_context(
        &self,
        arguments: Value,
        ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput> {
        ctx.ensure_active()?;
        let value = self.run(arguments, Some(ctx)).await?;
        Ok(ToolOutput::ok(value))
    }
}

impl TaskTool {
    async fn run(&self, arguments: Value, ctx: Option<&ToolContext<'_>>) -> Result<Value> {
        let cancel = ctx.map(|ctx| ctx.cancel_token().clone());
        if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Err(GraphError::NodeCancelled {
                node: "task".into(),
            });
        }
        let kind = arguments
            .get("subagent_type")
            .and_then(Value::as_str)
            .unwrap_or("general-purpose");
        let prompt = arguments
            .get("prompt")
            .and_then(Value::as_str)
            .ok_or_else(|| GraphError::InvalidGraph("task requires prompt".into()))?;
        let parent_session_id = ctx
            .and_then(|ctx| ctx.node_ctx.config().thread_id.clone())
            .unwrap_or_else(|| "anonymous".to_owned());
        let trace_parent = ctx.and_then(|ctx| {
            self.manager
                .take_pending_task_event(&parent_session_id, ctx.tool_call_id)
        });
        if let Some(ctx) = ctx {
            ctx.node_ctx
                .writer()
                .with_namespace(format!("subagent:{kind}"))
                .send_custom(json!({ "prompt": prompt }));
        }
        let record = self
            .manager
            .create_subagent(&parent_session_id, kind, Some(prompt))
            .await?;
        self.manager.clear_pending_task_event(
            &parent_session_id,
            ctx.map(|ctx| ctx.tool_call_id).unwrap_or_default(),
        );
        if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            let _ = self.manager.cancel(&record.session_id).await;
            return Err(GraphError::NodeCancelled {
                node: "task".into(),
            });
        }
        let result = self
            .manager
            .run_subagent_with_trace_cancel(&record.session_id, trace_parent, cancel)
            .await?;
        Ok(json!(result.response))
    }
}

/// Builds a default general-purpose spec.
pub fn default_subagent_spec() -> SubAgentSpec {
    SubAgentSpec {
        name: "general-purpose".into(),
        description: "General delegated work".into(),
        system_prompt: "Complete the delegated task and return a concise summary.".into(),
        tools: nano_prebuilt::ToolRegistry::new(),
        model: Some(Arc::new(nano_prebuilt::FnModel::new(
            |messages: &[nano_prebuilt::Message]| {
                let prompt = messages
                    .iter()
                    .rev()
                    .find_map(nano_prebuilt::Message::text)
                    .unwrap_or_default();
                Ok(nano_prebuilt::Message::assistant(format!(
                    "subagent done: {prompt}"
                )))
            },
        ))),
        max_steps: Some(8),
        budgets: SubAgentBudgets::default(),
    }
}
