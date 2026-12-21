//! Sub-agent delegation through the `task` tool.

use std::sync::Arc;

use async_trait::async_trait;
use nano_prebuilt::{
    ChatModel, FnModel, Message, Tool, ToolContext, ToolDescriptor, ToolOutput, ToolRegistry,
};
use nano_types::{GraphError, Result};
use serde_json::{Value, json};

use crate::builtin::descriptors::descriptor_for;
use crate::middleware::{HarnessContext, Middleware};

/// Specification for one named sub-agent.
#[derive(Clone)]
pub struct SubAgentSpec {
    /// Sub-agent name used as `subagent_type`.
    pub name: String,
    /// Description shown to the parent model.
    pub description: String,
    /// System prompt for the sub-agent.
    pub system_prompt: String,
    /// Tools available to the sub-agent.
    pub tools: ToolRegistry,
    /// Optional model override.
    pub model: Option<Arc<dyn ChatModel>>,
    /// Optional step limit.
    pub max_steps: Option<usize>,
}

/// Middleware that exposes the `task` tool.
pub struct SubAgentMiddleware {
    default_model: Arc<dyn ChatModel>,
    specs: Vec<SubAgentSpec>,
}

impl SubAgentMiddleware {
    /// Creates sub-agent middleware.
    pub fn new(default_model: Arc<dyn ChatModel>, specs: Vec<SubAgentSpec>) -> Self {
        Self {
            default_model,
            specs,
        }
    }
}

#[async_trait]
impl Middleware for SubAgentMiddleware {
    fn name(&self) -> &str {
        "subagent"
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(TaskTool {
            default_model: Arc::clone(&self.default_model),
            specs: self.specs.clone(),
        })]
    }

    fn system_prompt(&self, _ctx: &HarnessContext<'_>) -> Option<String> {
        let names = self
            .specs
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
    default_model: Arc<dyn ChatModel>,
    specs: Vec<SubAgentSpec>,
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
        let value = self.run(arguments, Some(ctx)).await?;
        Ok(ToolOutput::ok(value))
    }
}

impl TaskTool {
    async fn run(&self, arguments: Value, ctx: Option<&ToolContext<'_>>) -> Result<Value> {
        let kind = arguments
            .get("subagent_type")
            .and_then(Value::as_str)
            .unwrap_or("general-purpose");
        let prompt = arguments
            .get("prompt")
            .and_then(Value::as_str)
            .ok_or_else(|| GraphError::InvalidGraph("task requires prompt".into()))?;
        let spec = self.specs.iter().find(|spec| spec.name == kind);
        let model = spec
            .and_then(|spec| spec.model.clone())
            .unwrap_or_else(|| Arc::clone(&self.default_model));
        let system = spec
            .map(|spec| spec.system_prompt.clone())
            .unwrap_or_else(|| "You are a focused sub-agent.".into());
        if let Some(ctx) = ctx {
            ctx.node_ctx
                .writer()
                .with_namespace(format!("subagent:{kind}"))
                .send_custom(json!({ "prompt": prompt }));
        }
        let _ = spec.map(|spec| &spec.tools);
        let message = model
            .invoke(&[Message::system(system), Message::user(prompt.to_owned())])
            .await?;
        Ok(json!(message.text().unwrap_or_default()))
    }
}

/// Builds a default general-purpose spec.
pub fn default_subagent_spec() -> SubAgentSpec {
    SubAgentSpec {
        name: "general-purpose".into(),
        description: "General delegated work".into(),
        system_prompt: "Complete the delegated task and return a concise summary.".into(),
        tools: ToolRegistry::new(),
        model: Some(Arc::new(FnModel::new(|messages: &[Message]| {
            let prompt = messages
                .iter()
                .rev()
                .find_map(Message::text)
                .unwrap_or_default();
            Ok(Message::assistant(format!("subagent done: {prompt}")))
        }))),
        max_steps: Some(8),
    }
}
