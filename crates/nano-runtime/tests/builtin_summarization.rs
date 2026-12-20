use std::sync::Arc;

use nano_prebuilt::{FnModel, Message};
use nano_runtime::{
    Backend, HarnessContext, HarnessState, LocalFsBackend, Middleware, ModelCallRequest,
    SummarizationConfig, SummarizationMiddleware,
};
use nano_types::RunnableConfig;
use serde_json::json;

fn temp_dir() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nano-runtime-sum-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("temp");
    path
}

#[tokio::test]
async fn summarization_archives_before_replacing_history() {
    let root = temp_dir();
    let backend = Arc::new(LocalFsBackend::new(&root).expect("backend"));
    let model = Arc::new(FnModel::new(|_messages: &[Message]| {
        Ok(Message::assistant("compact summary"))
    }));
    let middleware = SummarizationMiddleware::new(
        model,
        Arc::clone(&backend) as Arc<dyn Backend>,
        SummarizationConfig {
            trigger_tokens: 4,
            keep_recent_messages: 1,
            archive_dir: "/conversation_history".into(),
            expose_tool: true,
        },
    );
    let compiled = nano_graph::StateGraph::<HarnessState>::new()
        .add_async_node("run", move |ctx, state| {
            let ctx = ctx.clone();
            let middleware = middleware.clone();
            async move {
                let harness_ctx = HarnessContext {
                    node_ctx: &ctx,
                    state: &state,
                    thread_id: Some("t1"),
                };
                let mut req = ModelCallRequest {
                    messages: vec![
                        Message::user("one ".repeat(20)),
                        Message::assistant("two"),
                        Message::user("three"),
                    ],
                    tools: Vec::new(),
                    system_prompts: Vec::new(),
                };
                middleware
                    .before_model(&harness_ctx, &mut req)
                    .await
                    .expect("summarize");
                assert!(req.messages[0].text().unwrap().contains("Summary:"));
                assert_eq!(req.messages.last().unwrap().text(), Some("three"));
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
    let archived = backend
        .read("/conversation_history/t1/0001.md", 0, 0)
        .await
        .expect("archive");
    assert!(archived.content.contains("one"));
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
async fn summarization_aborts_if_archive_write_fails() {
    let model = Arc::new(FnModel::new(|_messages: &[Message]| {
        Ok(Message::assistant("compact summary"))
    }));
    let middleware = SummarizationMiddleware::new(
        model,
        Arc::new(FailingBackend),
        SummarizationConfig {
            trigger_tokens: 1,
            keep_recent_messages: 1,
            archive_dir: "/conversation_history".into(),
            expose_tool: false,
        },
    );
    let compiled = nano_graph::StateGraph::<HarnessState>::new()
        .add_async_node("run", move |ctx, state| {
            let ctx = ctx.clone();
            let middleware = middleware.clone();
            async move {
                let harness_ctx = HarnessContext {
                    node_ctx: &ctx,
                    state: &state,
                    thread_id: Some("t1"),
                };
                let original = vec![Message::user("keep me"), Message::assistant("and me")];
                let mut req = ModelCallRequest {
                    messages: original.clone(),
                    tools: Vec::new(),
                    system_prompts: Vec::new(),
                };
                let error = middleware
                    .before_model(&harness_ctx, &mut req)
                    .await
                    .expect_err("archive failure");
                assert!(error.to_string().contains("archive write failed"));
                assert_eq!(req.messages, original);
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
fn summarization_tool_triggers_manual_compaction() {
    let middleware = SummarizationMiddleware::new(
        Arc::new(FnModel::new(|_messages: &[Message]| {
            Ok(Message::assistant("ok"))
        })),
        Arc::new(nano_runtime::StateBackend::new()),
        SummarizationConfig {
            expose_tool: true,
            ..SummarizationConfig::default()
        },
    );
    assert!(
        middleware
            .tools()
            .iter()
            .any(|tool| tool.name() == "compact_conversation")
    );
}
