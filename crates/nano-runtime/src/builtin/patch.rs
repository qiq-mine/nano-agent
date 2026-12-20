//! Orphan tool-call patching.

use async_trait::async_trait;
use nano_prebuilt::Message;
use nano_types::Result;

use crate::middleware::{HarnessContext, Middleware, ModelCallRequest};

/// Inserts synthetic tool results for unanswered tool calls.
#[derive(Clone, Debug, Default)]
pub struct PatchToolCallsMiddleware;

impl PatchToolCallsMiddleware {
    /// Creates the middleware.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Middleware for PatchToolCallsMiddleware {
    fn name(&self) -> &str {
        "patch_tool_calls"
    }

    async fn before_model(
        &self,
        _ctx: &HarnessContext<'_>,
        req: &mut ModelCallRequest,
    ) -> Result<()> {
        req.messages = patch_messages(&req.messages);
        Ok(())
    }
}

/// Returns a patched copy of `messages` with missing tool results filled in.
pub fn patch_messages(messages: &[Message]) -> Vec<Message> {
    let mut patched = Vec::new();
    let mut index = 0;
    while index < messages.len() {
        let message = &messages[index];
        patched.push(message.clone());
        if let Message::Assistant { tool_calls, .. } = message
            && !tool_calls.is_empty()
        {
            let mut answered = Vec::new();
            let mut look = index + 1;
            while look < messages.len() {
                match &messages[look] {
                    Message::Tool { tool_call_id, .. } => {
                        answered.push(tool_call_id.clone());
                        patched.push(messages[look].clone());
                        look += 1;
                    }
                    _ => break,
                }
            }
            for call in tool_calls {
                if !answered.iter().any(|id| id == &call.id) {
                    patched.push(Message::tool(
                        call.id.clone(),
                        call.name.clone(),
                        serde_json::json!({
                            "error": "missing tool result; patched after interrupt, crash, or trim"
                        }),
                    ));
                }
            }
            index = look;
            continue;
        }
        index += 1;
    }
    patched
}
