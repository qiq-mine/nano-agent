//! Todo list middleware and `write_todos` tool.

use std::sync::Arc;

use async_trait::async_trait;
use nano_prebuilt::{Tool, ToolContext, ToolDescriptor, ToolOutput};
use nano_types::Result;
use serde_json::{Value, json};

use crate::builtin::descriptors::descriptor_for;
use crate::middleware::Middleware;
use crate::state::{TodoItem, TodoStatus};

/// Middleware that exposes the `write_todos` tool.
#[derive(Clone, Debug, Default)]
pub struct TodoListMiddleware;

impl TodoListMiddleware {
    /// Creates the middleware.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Middleware for TodoListMiddleware {
    fn name(&self) -> &str {
        "todo_list"
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(WriteTodosTool)]
    }

    fn system_prompt(&self, _ctx: &crate::middleware::HarnessContext<'_>) -> Option<String> {
        Some("Break complex work into todos with write_todos before editing files.".into())
    }
}

struct WriteTodosTool;

#[async_trait]
impl Tool for WriteTodosTool {
    fn name(&self) -> &str {
        "write_todos"
    }

    fn description(&self) -> &str {
        "Replace the current todo list."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "todos": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string" },
                            "content": { "type": "string" },
                            "status": { "type": "string" }
                        },
                        "required": ["id", "content", "status"]
                    }
                }
            },
            "required": ["todos"]
        })
    }

    fn descriptor(&self) -> ToolDescriptor {
        let mut descriptor = descriptor_for("write_todos");
        descriptor.parameters = self.parameters();
        descriptor
    }

    async fn call(&self, arguments: Value) -> Result<Value> {
        Ok(arguments)
    }

    async fn call_with_context(
        &self,
        arguments: Value,
        _ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput> {
        let todos = parse_todos(&arguments)?;
        Ok(ToolOutput::ok(json!({ "todos": todos })).with_state_update("todos", json!(todos)))
    }
}

fn parse_todos(arguments: &Value) -> Result<Vec<TodoItem>> {
    let items = arguments
        .get("todos")
        .cloned()
        .unwrap_or_else(|| arguments.clone());
    let raw: Vec<Value> = serde_json::from_value(items).unwrap_or_default();
    let mut todos = Vec::new();
    for (index, item) in raw.into_iter().enumerate() {
        let status = match item
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("pending")
        {
            "in_progress" => TodoStatus::InProgress,
            "completed" => TodoStatus::Completed,
            "cancelled" => TodoStatus::Cancelled,
            _ => TodoStatus::Pending,
        };
        todos.push(TodoItem {
            id: item
                .get("id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("todo-{}", index + 1)),
            content: item
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            status,
        });
    }
    Ok(todos)
}
