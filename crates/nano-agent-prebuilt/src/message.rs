//! Chat message representation and graph state.

use nano_agent_graph::{GraphState, StateSchema};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A request from an assistant message to invoke a named tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Identifier correlating this call with its tool result message.
    pub id: String,
    /// Registered tool name.
    pub name: String,
    /// JSON arguments passed to the tool.
    #[serde(default)]
    pub arguments: Value,
}

impl ToolCall {
    /// Creates a tool call from its identifier, name, and JSON arguments.
    pub fn new(id: impl Into<String>, name: impl Into<String>, arguments: Value) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            arguments,
        }
    }
}

/// One message in a conversation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Message {
    /// Instructions for the model.
    System {
        /// Text content.
        content: String,
    },
    /// Input from the user.
    User {
        /// Text content.
        content: String,
    },
    /// Output from the model, optionally requesting tool calls.
    Assistant {
        /// Text content.
        content: String,
        /// Requested tool calls.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCall>,
        /// Optional reasoning / thinking text emitted by reasoning models.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning_content: Option<String>,
    },
    /// Result returned by a tool node.
    Tool {
        /// Identifier of the call this message answers.
        tool_call_id: String,
        /// Name of the invoked tool.
        name: String,
        /// JSON result or error payload.
        content: Value,
    },
}

impl Message {
    /// Creates a system message.
    pub fn system(content: impl Into<String>) -> Self {
        Self::System {
            content: content.into(),
        }
    }

    /// Creates a user message.
    pub fn user(content: impl Into<String>) -> Self {
        Self::User {
            content: content.into(),
        }
    }

    /// Creates an assistant message without tool calls.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::Assistant {
            content: content.into(),
            tool_calls: Vec::new(),
            reasoning_content: None,
        }
    }

    /// Creates an assistant message requesting tool calls.
    pub fn assistant_with_tool_calls(
        content: impl Into<String>,
        tool_calls: Vec<ToolCall>,
    ) -> Self {
        Self::Assistant {
            content: content.into(),
            tool_calls,
            reasoning_content: None,
        }
    }

    /// Attaches reasoning / thinking content to an assistant message.
    ///
    /// Non-assistant messages are returned unchanged.
    pub fn with_reasoning_content(self, reasoning: impl Into<String>) -> Self {
        match self {
            Self::Assistant {
                content,
                tool_calls,
                ..
            } => Self::Assistant {
                content,
                tool_calls,
                reasoning_content: Some(reasoning.into()),
            },
            other => other,
        }
    }

    /// Returns the reasoning / thinking content attached to an assistant message.
    pub fn reasoning_content(&self) -> Option<&str> {
        match self {
            Self::Assistant {
                reasoning_content, ..
            } => reasoning_content.as_deref(),
            _ => None,
        }
    }

    /// Creates a tool result message.
    pub fn tool(tool_call_id: impl Into<String>, name: impl Into<String>, content: Value) -> Self {
        Self::Tool {
            tool_call_id: tool_call_id.into(),
            name: name.into(),
            content,
        }
    }

    /// Returns the tool calls requested by this message, if any.
    pub fn tool_calls(&self) -> &[ToolCall] {
        match self {
            Self::Assistant { tool_calls, .. } => tool_calls,
            _ => &[],
        }
    }

    /// Returns the text content for text-bearing message kinds.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::System { content } | Self::User { content } | Self::Assistant { content, .. } => {
                Some(content)
            }
            Self::Tool { .. } => None,
        }
    }
}

/// Conversation state accumulating messages in a topic channel.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatState {
    /// Messages in chronological order.
    pub messages: Vec<Message>,
}

impl ChatState {
    /// Creates a state from an initial message list.
    pub fn new(messages: Vec<Message>) -> Self {
        Self { messages }
    }

    /// Returns the last message, if any.
    pub fn last_message(&self) -> Option<&Message> {
        self.messages.last()
    }

    /// Returns tool calls from the last message when it is an assistant message.
    pub fn tool_calls(&self) -> &[ToolCall] {
        match self.messages.last() {
            Some(message) => message.tool_calls(),
            None => &[],
        }
    }

    /// Returns `true` when the last message requests at least one tool call.
    pub fn has_tool_calls(&self) -> bool {
        !self.tool_calls().is_empty()
    }
}

impl GraphState for ChatState {
    fn schema() -> StateSchema {
        StateSchema::new().topic::<Message>("messages", true)
    }
}
