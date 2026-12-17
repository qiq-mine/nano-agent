//! Routing results returned by conditional edges.

use nano_agent_types::{Goto, NodeId, Send as SendMessage};

/// Result of a conditional edge router.
///
/// Returning an empty node list ends that branch without scheduling a node.
#[derive(Clone, Debug, PartialEq)]
pub enum Next {
    /// Route to a single node.
    Node(NodeId),
    /// Route to zero or more nodes.
    Nodes(Vec<NodeId>),
    /// Schedule a single dynamic send.
    Send(SendMessage),
    /// Schedule zero or more dynamic sends.
    Sends(Vec<SendMessage>),
}

impl Next {
    /// Routes to a single node.
    pub fn node(node: impl Into<NodeId>) -> Self {
        Self::Node(node.into())
    }

    /// Routes to multiple nodes.
    pub fn nodes<I, N>(nodes: I) -> Self
    where
        I: IntoIterator<Item = N>,
        N: Into<NodeId>,
    {
        Self::Nodes(nodes.into_iter().map(Into::into).collect())
    }

    /// Schedules a single dynamic send.
    pub const fn send(send: SendMessage) -> Self {
        Self::Send(send)
    }

    /// Schedules multiple dynamic sends.
    pub fn sends<I>(sends: I) -> Self
    where
        I: IntoIterator<Item = SendMessage>,
    {
        Self::Sends(sends.into_iter().collect())
    }

    /// Ends the current route without scheduling any node.
    pub fn end() -> Self {
        Self::Nodes(Vec::new())
    }

    /// Converts this routing result into engine routing targets.
    pub fn into_gotos(self) -> Vec<Goto> {
        match self {
            Self::Node(node) => vec![Goto::Node(node)],
            Self::Nodes(nodes) => nodes.into_iter().map(Goto::Node).collect(),
            Self::Send(send) => vec![Goto::Send(send)],
            Self::Sends(sends) => sends.into_iter().map(Goto::Send).collect(),
        }
    }
}

impl From<NodeId> for Next {
    fn from(value: NodeId) -> Self {
        Self::Node(value)
    }
}

impl From<&str> for Next {
    fn from(value: &str) -> Self {
        Self::Node(NodeId::new(value))
    }
}

impl From<String> for Next {
    fn from(value: String) -> Self {
        Self::Node(NodeId::new(value))
    }
}

impl From<SendMessage> for Next {
    fn from(value: SendMessage) -> Self {
        Self::Send(value)
    }
}

impl From<Vec<NodeId>> for Next {
    fn from(value: Vec<NodeId>) -> Self {
        Self::Nodes(value)
    }
}

impl From<Vec<String>> for Next {
    fn from(value: Vec<String>) -> Self {
        Self::Nodes(value.into_iter().map(NodeId::new).collect())
    }
}

impl<'a> From<Vec<&'a str>> for Next {
    fn from(value: Vec<&'a str>) -> Self {
        Self::Nodes(value.into_iter().map(NodeId::new).collect())
    }
}

impl From<Vec<SendMessage>> for Next {
    fn from(value: Vec<SendMessage>) -> Self {
        Self::Sends(value)
    }
}
