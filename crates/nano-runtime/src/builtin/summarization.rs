//! Conversation summarization and history archiving.

use std::sync::Arc;

use async_trait::async_trait;
use nano_prebuilt::{ChatModel, Message, ModelContext, Tool, ToolDescriptor};
use nano_stream::StreamWriter;
use nano_types::{GraphError, NodeId, Result};
use serde_json::{Value, json};

use crate::backend::Backend;
use crate::builtin::descriptors::descriptor_for;
use crate::middleware::{HarnessContext, Middleware, ModelCallRequest};
use crate::state::MessageRecord;

/// Summarization trigger and retention settings.
#[derive(Clone, Debug)]
pub struct SummarizationConfig {
    /// Token threshold that triggers compaction.
    pub trigger_tokens: u64,
    /// Number of recent messages to keep after compaction.
    pub keep_recent_messages: usize,
    /// Archive directory prefix.
    pub archive_dir: String,
    /// Whether to expose the `compact_conversation` tool.
    pub expose_tool: bool,
}

impl Default for SummarizationConfig {
    fn default() -> Self {
        Self {
            trigger_tokens: 8_000,
            keep_recent_messages: 6,
            archive_dir: "/conversation_history".into(),
            expose_tool: true,
        }
    }
}

/// Middleware that archives and summarizes long histories.
#[derive(Clone)]
pub struct SummarizationMiddleware {
    model: Arc<dyn ChatModel>,
    backend: Arc<dyn Backend>,
    config: SummarizationConfig,
}

impl SummarizationMiddleware {
    /// Creates summarization middleware.
    pub fn new(
        model: Arc<dyn ChatModel>,
        backend: Arc<dyn Backend>,
        config: SummarizationConfig,
    ) -> Self {
        Self {
            model,
            backend,
            config,
        }
    }
}

#[async_trait]
impl Middleware for SummarizationMiddleware {
    fn name(&self) -> &str {
        "summarization"
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        if self.config.expose_tool {
            vec![Arc::new(CompactTool)]
        } else {
            Vec::new()
        }
    }

    async fn before_model(
        &self,
        ctx: &HarnessContext<'_>,
        req: &mut ModelCallRequest,
    ) -> Result<()> {
        let estimate = estimate_tokens(ctx, req);
        if estimate < self.config.trigger_tokens {
            return Ok(());
        }
        compact(self, ctx, req).await
    }
}

struct CompactTool;

#[async_trait]
impl Tool for CompactTool {
    fn name(&self) -> &str {
        "compact_conversation"
    }

    fn descriptor(&self) -> ToolDescriptor {
        descriptor_for("compact_conversation")
    }

    async fn call(&self, _arguments: Value) -> Result<Value> {
        Ok(json!({ "requested": true }))
    }
}

async fn compact(
    middleware: &SummarizationMiddleware,
    ctx: &HarnessContext<'_>,
    req: &mut ModelCallRequest,
) -> Result<()> {
    if req.messages.len() <= middleware.config.keep_recent_messages {
        return Ok(());
    }
    let split = req
        .messages
        .len()
        .saturating_sub(middleware.config.keep_recent_messages);
    let archived = &req.messages[..split];
    let thread = ctx.thread_id.unwrap_or("thread");
    let path = format!(
        "{}/{}/{:04}.md",
        middleware.config.archive_dir.trim_end_matches('/'),
        thread,
        ctx.state.compactions.len() + 1
    );
    let markdown = render_markdown(archived);
    if let Err(error) = middleware.backend.write(&path, &markdown, false).await {
        return Err(GraphError::InvalidGraph(format!(
            "summarization aborted because archive write failed: {error}"
        )));
    }
    let node = NodeId::from("summarize");
    let writer =
        StreamWriter::noop().with_cancel_token(ctx.node_ctx.writer().cancel_token().clone());
    let model_ctx = ModelContext {
        node: &node,
        tools: &[],
        writer: &writer,
    };
    let summary = middleware
        .model
        .invoke_response(
            &[Message::user(format!(
                "Summarize the conversation. Keep goals, completed work, file paths, and open questions.\n\n{markdown}"
            ))],
            &model_ctx,
        )
        .await?;
    let summary_text = summary
        .message
        .text()
        .unwrap_or("conversation compacted")
        .to_owned();
    let mut next = vec![Message::system(format!("Summary: {summary_text}"))];
    next.extend(req.messages[split..].iter().cloned());
    req.messages = next;
    let _ = MessageRecord::new("summary", Message::system(summary_text)).with_source("summary");
    Ok(())
}

fn estimate_tokens(ctx: &HarnessContext<'_>, req: &ModelCallRequest) -> u64 {
    if ctx.state.usage.prompt_tokens > 0 {
        return ctx.state.usage.prompt_tokens;
    }
    req.messages
        .iter()
        .map(|message| message.text().unwrap_or("").len() as u64 / 4)
        .sum()
}

fn render_markdown(messages: &[Message]) -> String {
    let mut out = String::new();
    for message in messages {
        match message {
            Message::System { content } => out.push_str(&format!("## system\n{content}\n\n")),
            Message::User { content } => out.push_str(&format!("## user\n{content}\n\n")),
            Message::Assistant { content, .. } => {
                out.push_str(&format!("## assistant\n{content}\n\n"));
            }
            Message::Tool { name, content, .. } => {
                out.push_str(&format!("## tool {name}\n{content}\n\n"));
            }
        }
    }
    out
}
