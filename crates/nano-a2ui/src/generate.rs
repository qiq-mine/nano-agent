//! LLM-generative UI support: catalog prompt injection and output parsing.
//!
//! [`A2uiModel`] wraps any [`ChatModel`] by prepending the catalog's system
//! prompt. Whatever the model returns is untrusted text until
//! [`parse_agent_messages`] has decoded the envelopes and validated them
//! against the catalog; only then should a node forward them with
//! [`emit_parsed`] (via [`crate::bridge::try_send_all`]).

use async_trait::async_trait;
use nano_engine::{NodeContext, NodeResult};
use nano_prebuilt::{ChatModel, Message, ModelContext};
use nano_stream::StreamWriter;
use nano_types::Result as GraphResult;
use serde_json::Value;
use thiserror::Error;

use crate::bridge::{BridgeError, try_send_all};
use crate::catalog::{Catalog, ValidationError};
use crate::messages::AgentMessage;

/// Error returned when model output cannot be used as A2UI messages.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum GenerateError {
    /// The text contained no parseable A2UI envelope.
    #[error("model output contains no A2UI messages")]
    NotA2ui,
    /// JSON decoding failed.
    #[error("model output is not valid A2UI JSON: {0}")]
    Malformed(String),
    /// A decoded message violated the catalog.
    #[error(transparent)]
    Validation(#[from] ValidationError),
    /// A validated message could not be delivered to the stream.
    #[error(transparent)]
    Delivery(#[from] BridgeError),
}

/// A [`ChatModel`] decorator that teaches the model one catalog.
///
/// The catalog system prompt is prepended once — a leading system message
/// that already carries this catalog's prompt is left untouched, so wrapping
/// a wrapped model stays idempotent.
pub struct A2uiModel<M> {
    inner: M,
    catalog: Catalog,
}

impl<M> A2uiModel<M> {
    /// Wraps `inner` with an explicit `catalog`.
    pub fn new(inner: M, catalog: Catalog) -> Self {
        Self { inner, catalog }
    }

    /// Wraps `inner` with the official basic catalog.
    pub fn basic(inner: M) -> Self
    where
        M: ChatModel,
    {
        Self::new(inner, Catalog::basic())
    }

    /// The catalog this wrapper teaches.
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// Consumes the wrapper, returning the inner model and catalog.
    pub fn into_inner(self) -> (M, Catalog) {
        (self.inner, self.catalog)
    }
}

#[async_trait]
impl<M> ChatModel for A2uiModel<M>
where
    M: ChatModel + 'static,
{
    async fn invoke(&self, messages: &[Message]) -> GraphResult<Message> {
        let prompt = self.catalog.system_prompt();
        let already = matches!(messages.first(), Some(Message::System { content }) if content.contains(&self.catalog.id));
        let response = if already {
            self.inner.invoke(messages).await?
        } else {
            let mut history = Vec::with_capacity(messages.len() + 1);
            history.push(Message::system(prompt));
            history.extend(messages.iter().cloned());
            self.inner.invoke(&history).await?
        };
        Ok(response)
    }

    async fn invoke_with_context(
        &self,
        messages: &[Message],
        ctx: &ModelContext<'_>,
    ) -> GraphResult<Message> {
        // Forward node metadata and tool schemas, but suppress raw unvalidated
        // token streaming until parse_agent_messages has verified the output.
        let noop = StreamWriter::noop().with_cancel_token(ctx.writer.cancel_token().clone());
        let inner_ctx = ModelContext {
            node: ctx.node,
            tools: ctx.tools,
            writer: &noop,
        };
        let prompt = self.catalog.system_prompt();
        let already = matches!(messages.first(), Some(Message::System { content }) if content.contains(&self.catalog.id));
        if already {
            self.inner.invoke_with_context(messages, &inner_ctx).await
        } else {
            let mut history = Vec::with_capacity(messages.len() + 1);
            history.push(Message::system(prompt));
            history.extend(messages.iter().cloned());
            self.inner.invoke_with_context(&history, &inner_ctx).await
        }
    }
}

/// Parses model output into validated agent messages.
///
/// Accepts a single envelope object, a JSON array of envelopes, or JSON
/// Lines (one envelope per non-empty line). Every message is validated
/// against `catalog` before being returned; plain prose is rejected with
/// [`GenerateError::NotA2ui`] so callers can fall back to text rendering.
pub fn parse_agent_messages(
    text: &str,
    catalog: &Catalog,
) -> Result<Vec<AgentMessage>, GenerateError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(GenerateError::NotA2ui);
    }
    let values: Vec<Value> = match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Array(items)) => items,
        Ok(single) => vec![single],
        Err(whole_error) => {
            // Prose output is a legitimate fallback signal, not corruption:
            // envelopes are JSON objects, so anything not opening with one
            // (or an array) is plain text the caller may render as-is.
            if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
                return Err(GenerateError::NotA2ui);
            }
            // Fall back to JSON Lines; if that also fails the JSON is broken.
            let mut lines = Vec::new();
            for line in trimmed.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(line) {
                    Ok(value) => lines.push(value),
                    Err(_) => {
                        return Err(GenerateError::Malformed(format!("{whole_error}")));
                    }
                }
            }
            if lines.len() < 2 {
                return Err(GenerateError::NotA2ui);
            }
            lines
        }
    };
    let mut messages = Vec::with_capacity(values.len());
    for value in values {
        let message: AgentMessage = serde_json::from_value(value)
            .map_err(|error| GenerateError::Malformed(error.to_string()))?;
        catalog.validate_message(&message)?;
        messages.push(message);
    }
    if messages.is_empty() {
        return Err(GenerateError::NotA2ui);
    }
    Ok(messages)
}

/// Parses model output and forwards every message through `ctx`'s writer,
/// returning how many messages were accepted by the stream.
///
/// Delivery is all-or-error: if any message cannot be queued (mode disabled,
/// buffer full, serialization failure, or receiver gone), the call fails
/// rather than reporting a partial count.
pub fn emit_parsed(
    ctx: &NodeContext,
    text: &str,
    catalog: &Catalog,
) -> Result<usize, GenerateError> {
    let messages = parse_agent_messages(text, catalog)?;
    try_send_all(ctx, &messages)?;
    Ok(messages.len())
}

/// Convenience wrapper returning a [`NodeResult`] for node closures.
pub fn emit_parsed_node(ctx: &NodeContext, text: &str, catalog: &Catalog) -> NodeResult<usize> {
    emit_parsed(ctx, text, catalog).map_err(|error| {
        nano_engine::NodeError::failed(format!("A2UI model output error: {error}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::Component;

    fn envelope(surface: &str) -> String {
        serde_json::to_string(&AgentMessage::update_components(
            surface,
            vec![Component::new("root", "Text").with("text", "hi")],
        ))
        .expect("envelope")
    }

    #[test]
    fn parses_single_array_and_json_lines() {
        let catalog = Catalog::basic();
        let single = parse_agent_messages(&envelope("s1"), &catalog).expect("single");
        assert_eq!(single.len(), 1);

        let array = format!("[{},{}]", envelope("s1"), envelope("s2"));
        let parsed = parse_agent_messages(&array, &catalog).expect("array");
        assert_eq!(parsed.len(), 2);

        let lines = format!("{}\n{}\n", envelope("s1"), envelope("s2"));
        let parsed = parse_agent_messages(&lines, &catalog).expect("jsonl");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[1].surface_id(), Some("s2"));
    }

    #[test]
    fn rejects_prose_and_catalog_violations() {
        let catalog = Catalog::basic();
        assert_eq!(
            parse_agent_messages("Sure! Here is your UI.", &catalog),
            Err(GenerateError::NotA2ui)
        );
        assert_eq!(
            parse_agent_messages("  ", &catalog),
            Err(GenerateError::NotA2ui)
        );

        let bad = AgentMessage::update_components("s", vec![Component::new("root", "BarChart")]);
        let text = serde_json::to_string(&bad).expect("envelope");
        let error = parse_agent_messages(&text, &catalog).expect_err("unknown component");
        assert!(matches!(error, GenerateError::Validation(_)), "{error}");
    }

    #[tokio::test]
    async fn wrapper_injects_catalog_prompt_once() {
        let inner = nano_prebuilt::FnModel::new(|messages: &[Message]| {
            let first = messages.first().expect("system prompt first");
            match first {
                Message::System { content } => {
                    assert!(
                        content.contains(crate::catalog::BASIC_CATALOG_ID),
                        "{content}"
                    );
                }
                other => panic!("expected system message, got {other:?}"),
            }
            Ok(Message::assistant("done"))
        });
        let model = A2uiModel::basic(inner);
        let reply = model
            .invoke(&[Message::user("show flights")])
            .await
            .expect("invoke");
        assert_eq!(reply.text(), Some("done"));

        // Re-invoking with a history that already leads with the catalog
        // prompt must not duplicate it.
        let inner = nano_prebuilt::FnModel::new(|messages: &[Message]| {
            let systems = messages
                .iter()
                .filter(|m| matches!(m, Message::System { .. }))
                .count();
            assert_eq!(systems, 1);
            Ok(Message::assistant("again"))
        });
        let model = A2uiModel::basic(inner);
        let history = vec![
            Message::system(Catalog::basic().system_prompt()),
            Message::user("hi"),
        ];
        model.invoke(&history).await.expect("invoke");
    }
}
