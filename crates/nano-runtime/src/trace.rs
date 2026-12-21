//! Independent append-only execution trace events and tree construction.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use nano_prebuilt::{ModelUsage, ProviderDiagnostics};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::canonical::sha256_hex;

/// Closed set of trace event kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceEventKind {
    /// One model attempt / call.
    Model,
    /// One tool execution.
    Tool,
    /// One sub-agent delegation or child execution.
    Subagent,
    /// One eval case or eval run linked to runtime events.
    Eval,
}

impl TraceEventKind {
    /// Stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Tool => "tool",
            Self::Subagent => "subagent",
            Self::Eval => "eval",
        }
    }
}

/// Terminal or in-progress status of a trace event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceStatus {
    /// Recorded when execution starts.
    Started,
    /// Completed successfully.
    Succeeded,
    /// Completed with an error.
    Failed,
    /// Outcome is unknown and must not be treated as success or failure.
    Unknown,
    /// Cancelled before a result was produced.
    Cancelled,
}

impl TraceStatus {
    /// Stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Token usage where missing provider usage is distinct from an explicit zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TraceUsage {
    /// The provider did not report usage. This is not the same as zero tokens.
    #[default]
    Unknown,
    /// The provider reported usage; counters may legitimately all be zero.
    Known {
        /// Prompt / input token count.
        prompt_tokens: u64,
        /// Completion / output token count.
        completion_tokens: u64,
        /// Total token count.
        total_tokens: u64,
    },
}

impl TraceUsage {
    /// Converts optional provider usage without collapsing missing usage to zero.
    pub fn from_model_usage(usage: Option<&ModelUsage>) -> Self {
        match usage {
            Some(usage) => Self::Known {
                prompt_tokens: usage.prompt_tokens,
                completion_tokens: usage.completion_tokens,
                total_tokens: usage.total_tokens,
            },
            None => Self::Unknown,
        }
    }

    /// Returns `true` when provider usage was not reported.
    pub const fn is_unknown(self) -> bool {
        matches!(self, Self::Unknown)
    }
}

/// One append-only trace event, separate from the audit ledger.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceEvent {
    /// Stable event identifier.
    pub event_id: String,
    /// Session identifier.
    pub session_id: String,
    /// Turn / submission identifier when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<String>,
    /// Model attempt identifier when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    /// Journal execution identifier when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    /// Parent trace event for execution-tree composition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_event_id: Option<String>,
    /// Event kind.
    pub kind: TraceEventKind,
    /// Model, tool, subagent type, or eval case name.
    pub name: String,
    /// Event status.
    pub status: TraceStatus,
    /// Unix timestamp in milliseconds when recorded.
    pub ts_ms: u64,
    /// Duration in milliseconds when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Number of retries before this attempt.
    #[serde(default)]
    pub retry_count: u32,
    /// Token usage with unknown / zero distinction.
    #[serde(default)]
    pub usage: TraceUsage,
    /// Redacted provider diagnostics for model events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<ProviderDiagnostics>,
    /// Non-sensitive structured attributes.
    #[serde(default)]
    pub attributes: Value,
}

impl TraceEvent {
    /// Creates a trace event with a fresh identifier and `started` status.
    pub fn started(
        kind: TraceEventKind,
        name: impl Into<String>,
        session_id: impl Into<String>,
        ts_ms: u64,
    ) -> Self {
        Self {
            event_id: new_trace_event_id(kind),
            session_id: session_id.into(),
            submission_id: None,
            attempt_id: None,
            execution_id: None,
            parent_event_id: None,
            kind,
            name: name.into(),
            status: TraceStatus::Started,
            ts_ms,
            duration_ms: None,
            retry_count: 0,
            usage: TraceUsage::Unknown,
            diagnostics: None,
            attributes: json!({}),
        }
    }

    /// Sets the submission identifier.
    pub fn with_submission(mut self, submission_id: impl Into<String>) -> Self {
        let value = submission_id.into();
        self.submission_id = (!value.is_empty()).then_some(value);
        self
    }

    /// Sets the attempt identifier.
    pub fn with_attempt(mut self, attempt_id: impl Into<String>) -> Self {
        let value = attempt_id.into();
        self.attempt_id = (!value.is_empty()).then_some(value);
        self
    }

    /// Sets the execution identifier.
    pub fn with_execution(mut self, execution_id: impl Into<String>) -> Self {
        self.execution_id = Some(execution_id.into());
        self
    }

    /// Sets the parent event identifier.
    pub fn with_parent(mut self, parent_event_id: impl Into<String>) -> Self {
        self.parent_event_id = Some(parent_event_id.into());
        self
    }
}

/// Node in a trace execution tree.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceTreeNode {
    /// Event stored at this node.
    pub event: TraceEvent,
    /// Events whose `parent_event_id` references this event.
    #[serde(default)]
    pub children: Vec<TraceTreeNode>,
}

/// Organizes events into a forest ordered by timestamp and identifier.
///
/// Orphan parents become roots. Self-references and cycles are broken so an
/// invalid row cannot hide events or recurse forever.
pub fn build_trace_tree(events: Vec<TraceEvent>) -> Vec<TraceTreeNode> {
    let mut ordered = events;
    ordered.sort_by(|left, right| {
        left.ts_ms
            .cmp(&right.ts_ms)
            .then_with(|| left.event_id.cmp(&right.event_id))
    });
    let index_by_id: HashMap<String, usize> = ordered
        .iter()
        .enumerate()
        .map(|(index, event)| (event.event_id.clone(), index))
        .collect();
    let mut parent: Vec<Option<usize>> = ordered
        .iter()
        .map(|event| {
            event
                .parent_event_id
                .as_ref()
                .and_then(|parent_id| index_by_id.get(parent_id).copied())
                .filter(|parent_index| *parent_index != index_by_id[&event.event_id])
        })
        .collect();

    for root in 0..ordered.len() {
        let mut seen = HashSet::new();
        let mut current = Some(root);
        while let Some(index) = current {
            if !seen.insert(index) {
                parent[index] = None;
                break;
            }
            current = parent[index];
        }
    }

    let mut children_by_parent: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut roots = Vec::new();
    for (index, parent_index) in parent.iter().enumerate() {
        match parent_index {
            Some(parent_index) => children_by_parent
                .entry(*parent_index)
                .or_default()
                .push(index),
            None => roots.push(index),
        }
    }

    let mut visited = HashSet::new();
    roots
        .into_iter()
        .map(|index| build_node(index, &ordered, &children_by_parent, &mut visited))
        .collect()
}

fn build_node(
    index: usize,
    events: &[TraceEvent],
    children_by_parent: &HashMap<usize, Vec<usize>>,
    visited: &mut HashSet<usize>,
) -> TraceTreeNode {
    visited.insert(index);
    let children = children_by_parent
        .get(&index)
        .map(|indices| {
            let next: Vec<usize> = indices
                .iter()
                .copied()
                .filter(|child| !visited.contains(child))
                .collect();
            next.into_iter()
                .map(|child| build_node(child, events, children_by_parent, visited))
                .collect()
        })
        .unwrap_or_default();
    TraceTreeNode {
        event: events[index].clone(),
        children,
    }
}

fn new_trace_event_id(kind: TraceEventKind) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        "trace-{}",
        &sha256_hex(
            format!(
                "trace:{}:{}:{sequence}:{}",
                kind.as_str(),
                std::process::id(),
                crate::backend::now_ms_public()
            )
            .as_bytes()
        )[..24]
    )
}
