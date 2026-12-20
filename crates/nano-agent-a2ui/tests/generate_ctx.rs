use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nano_agent_a2ui::A2uiModel;
use nano_agent_prebuilt::{ChatModel, Message, ModelContext, ToolDefinition};
use nano_agent_stream::{StreamMode, stream_channel};
use nano_agent_types::{NodeId, Result as GraphResult};
use serde_json::json;

struct CapturingModel {
    tools: Arc<Mutex<Vec<ToolDefinition>>>,
    writer_enabled: Arc<Mutex<bool>>,
    saw_system: Arc<Mutex<bool>>,
}

#[async_trait]
impl ChatModel for CapturingModel {
    async fn invoke(&self, _messages: &[Message]) -> GraphResult<Message> {
        panic!("invoke_with_context should be called instead of invoke");
    }

    async fn invoke_with_context(
        &self,
        messages: &[Message],
        ctx: &ModelContext<'_>,
    ) -> GraphResult<Message> {
        *self.tools.lock().expect("tools") = ctx.tools.to_vec();
        *self.writer_enabled.lock().expect("writer") = ctx.writer.enabled(StreamMode::Messages);
        *self.saw_system.lock().expect("sys") =
            matches!(messages.first(), Some(Message::System { .. }));
        Ok(Message::assistant("ok"))
    }
}

#[tokio::test]
async fn a2ui_model_forwards_tools_and_suppresses_raw_message_stream() {
    let tools_seen = Arc::new(Mutex::new(Vec::new()));
    let writer_enabled = Arc::new(Mutex::new(true));
    let saw_system = Arc::new(Mutex::new(false));
    let inner = CapturingModel {
        tools: Arc::clone(&tools_seen),
        writer_enabled: Arc::clone(&writer_enabled),
        saw_system: Arc::clone(&saw_system),
    };
    let model = A2uiModel::basic(inner);
    let (writer, _rx) = stream_channel([StreamMode::Messages]);
    let node = NodeId::new("model");
    let tools = vec![ToolDefinition {
        name: "lookup".into(),
        description: "Look up data".into(),
        parameters: json!({"type": "object", "properties": {"id": {"type": "string"}}}),
    }];
    let ctx = ModelContext {
        node: &node,
        tools: &tools,
        writer: &writer,
    };

    let reply = model
        .invoke_with_context(&[Message::user("render")], &ctx)
        .await
        .expect("invoke_with_context");
    assert_eq!(reply.text(), Some("ok"));
    assert!(*saw_system.lock().expect("sys"));
    assert_eq!(tools_seen.lock().expect("tools").len(), 1);
    assert!(!*writer_enabled.lock().expect("writer"));
}
