use nano_prebuilt::{ChatModel, FnModel, Message, ModelContext, ModelOutput};
use nano_stream::StreamWriter;
use nano_types::NodeId;

struct LegacyModel;

#[async_trait::async_trait]
impl ChatModel for LegacyModel {
    async fn invoke(&self, messages: &[Message]) -> nano_types::Result<Message> {
        let text = messages
            .last()
            .and_then(Message::text)
            .unwrap_or_default()
            .to_owned();
        Ok(Message::assistant(format!("echo: {text}")))
    }
}

fn empty_context<'a>(node: &'a NodeId, writer: &'a StreamWriter) -> ModelContext<'a> {
    ModelContext {
        node,
        tools: &[],
        writer,
    }
}

#[tokio::test]
async fn default_invoke_response_wraps_message() {
    let model = LegacyModel;
    let node = NodeId::from("model");
    let writer = StreamWriter::noop();
    let ctx = empty_context(&node, &writer);
    let messages = [Message::user("hello")];

    let output = model
        .invoke_response(&messages, &ctx)
        .await
        .expect("invoke_response");

    assert_eq!(output.message, Message::assistant("echo: hello"));
    assert_eq!(output.usage, None);
    assert_eq!(output.finish_reason, None);
    assert_eq!(output.model, None);
    assert_eq!(output.id, None);
    assert_eq!(output, ModelOutput::new(Message::assistant("echo: hello")));
}

#[tokio::test]
async fn fn_model_invoke_response_uses_default_wrapper() {
    let model = FnModel::new(|_messages: &[Message]| Ok(Message::assistant("ok")));
    let node = NodeId::from("model");
    let writer = StreamWriter::noop();
    let ctx = empty_context(&node, &writer);

    let output = model
        .invoke_response(&[Message::user("ping")], &ctx)
        .await
        .expect("fn model response");
    assert_eq!(output.message, Message::assistant("ok"));
    assert!(output.usage.is_none());
}
