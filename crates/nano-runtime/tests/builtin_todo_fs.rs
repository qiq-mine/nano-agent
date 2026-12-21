use std::sync::Arc;

use nano_prebuilt::{ToolCall, ToolContext, ToolOutput};
use nano_runtime::{
    Backend, FilesystemMiddleware, HarnessState, LocalFsBackend, Middleware, StateBackend,
    TodoListMiddleware,
};
use nano_types::RunnableConfig;
use serde_json::json;

fn temp_dir() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nano-runtime-todo-fs-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("temp");
    path
}

#[tokio::test]
async fn write_todos_updates_state_channel() {
    let middleware = TodoListMiddleware::new();
    let tool = middleware
        .tools()
        .into_iter()
        .find(|tool| tool.name() == "write_todos")
        .expect("write_todos");
    let compiled = nano_graph::StateGraph::<HarnessState>::new()
        .add_async_node("run", move |ctx, _state| {
            let tool = Arc::clone(&tool);
            let ctx = ctx.clone();
            async move {
                let tool_ctx = ToolContext {
                    tool_call_id: "c1",
                    node: ctx.node(),
                    node_ctx: &ctx,
                    remaining_timeout: None,
                    tool_call_index: 0,
                };
                let output = tool
                    .call_with_context(
                        json!({
                            "todos": [{ "id": "t1", "content": "plan", "status": "in_progress" }]
                        }),
                        &tool_ctx,
                    )
                    .await
                    .expect("write todos");
                Ok(nano_engine::NodeOutput::update(
                    "todos",
                    output.state_updates["todos"].clone(),
                ))
            }
        })
        .add_edge(nano_types::START, "run")
        .add_edge("run", nano_types::END)
        .compile(Default::default())
        .expect("compile");
    let output = compiled
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect("invoke");
    assert_eq!(output["todos"][0]["content"], json!("plan"));
}

#[tokio::test]
async fn filesystem_offloads_large_tool_output() {
    let root = temp_dir();
    let backend = Arc::new(LocalFsBackend::new(&root).expect("backend"));
    let middleware = FilesystemMiddleware::new(Arc::clone(&backend) as Arc<dyn Backend>)
        .with_offload_threshold_bytes(20_000);
    let large = "x".repeat(30_000);
    let compiled = nano_graph::StateGraph::<HarnessState>::new()
        .add_async_node("run", {
            let large = large.clone();
            let middleware = middleware.clone();
            move |ctx, _state| {
                let ctx = ctx.clone();
                let large = large.clone();
                let middleware = middleware.clone();
                async move {
                    let tool_ctx = ToolContext {
                        tool_call_id: "call-large",
                        node: ctx.node(),
                        node_ctx: &ctx,
                        remaining_timeout: None,
                        tool_call_index: 0,
                    };
                    let call = ToolCall::new("call-large", "echo", json!({}));
                    let mut output = ToolOutput::ok(json!(large));
                    middleware
                        .after_tool(&tool_ctx, &call, &mut output)
                        .await
                        .expect("offload");
                    let preview = output.content.as_str().unwrap_or_default().to_owned();
                    assert!(preview.len() < 4_000);
                    assert!(preview.contains("/large_tool_results/call-large.txt"));
                    Ok(nano_engine::NodeOutput::update(
                        "extra",
                        json!({ "preview": preview }),
                    ))
                }
            }
        })
        .add_edge(nano_types::START, "run")
        .add_edge("run", nano_types::END)
        .compile(Default::default())
        .expect("compile");
    compiled
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect("invoke");
    let restored = backend
        .read("/large_tool_results/call-large.txt", 0, 0)
        .await
        .expect("read offload");
    assert_eq!(restored.content.len(), 30_000);
}

struct FailingBackend;

#[async_trait::async_trait]
impl Backend for FailingBackend {
    async fn ls(&self, _path: &str) -> nano_types::Result<Vec<nano_runtime::FileInfo>> {
        Ok(Vec::new())
    }
    async fn read(
        &self,
        _path: &str,
        _offset: usize,
        _limit: usize,
    ) -> nano_types::Result<nano_runtime::ReadResult> {
        Err(nano_types::GraphError::InvalidGraph("nope".into()))
    }
    async fn write(
        &self,
        _path: &str,
        _content: &str,
        _create_only: bool,
    ) -> nano_types::Result<nano_runtime::WriteResult> {
        Err(nano_types::GraphError::InvalidGraph("write failed".into()))
    }
    async fn edit(
        &self,
        _path: &str,
        _old: &str,
        _new: &str,
        _replace_all: bool,
    ) -> nano_types::Result<nano_runtime::EditResult> {
        Err(nano_types::GraphError::InvalidGraph("nope".into()))
    }
    async fn glob(&self, _pattern: &str, _base: &str) -> nano_types::Result<Vec<String>> {
        Ok(Vec::new())
    }
    async fn grep(
        &self,
        _query: &str,
        _base: &str,
        _max_hits: usize,
    ) -> nano_types::Result<Vec<nano_runtime::GrepHit>> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn filesystem_keeps_original_output_if_offload_write_fails() {
    let middleware =
        FilesystemMiddleware::new(Arc::new(FailingBackend)).with_offload_threshold_bytes(10);
    let compiled = nano_graph::StateGraph::<HarnessState>::new()
        .add_async_node("run", move |ctx, _state| {
            let ctx = ctx.clone();
            let middleware = middleware.clone();
            async move {
                let tool_ctx = ToolContext {
                    tool_call_id: "c1",
                    node: ctx.node(),
                    node_ctx: &ctx,
                    remaining_timeout: None,
                    tool_call_index: 0,
                };
                let call = ToolCall::new("c1", "echo", json!({}));
                let original = json!("abcdefghijklmnopqrstuvwxyz");
                let mut output = ToolOutput::ok(original.clone());
                middleware
                    .after_tool(&tool_ctx, &call, &mut output)
                    .await
                    .expect("after_tool");
                assert_eq!(output.content["content"], original);
                assert!(
                    output.content["warning"]
                        .as_str()
                        .unwrap()
                        .contains("failed")
                );
                Ok(nano_engine::NodeOutput::new())
            }
        })
        .add_edge(nano_types::START, "run")
        .add_edge("run", nano_types::END)
        .compile(Default::default())
        .expect("compile");
    compiled
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect("invoke");
}

#[test]
fn filesystem_read_only_hides_write_edit_and_execute() {
    let middleware = FilesystemMiddleware::new(Arc::new(StateBackend::new())).with_read_only(true);
    let names: Vec<_> = middleware
        .tools()
        .iter()
        .map(|tool| tool.name().to_owned())
        .collect();
    assert_eq!(names, vec!["ls", "read_file", "glob", "grep"]);
}
