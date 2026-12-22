//! Optional journal hook consulted by [`crate::ToolNode`] before tool execution.

use async_trait::async_trait;
use nano_engine::NodeContext;
use nano_types::Result;

use crate::message::ToolCall;
use crate::tool::ToolOutput;

/// Lookup result for one tool call.
#[derive(Clone, Debug)]
pub enum ToolJournalLookup {
    /// No durable record; the caller should execute the tool.
    Proceed,
    /// A committed or terminal result that must be read back.
    Replay(ToolOutput),
    /// `started` or `unknown`; automatic replay is forbidden.
    Unknown {
        /// Internal execution identifier.
        execution_id: String,
    },
}

/// Journal consulted by the prebuilt [`crate::ToolNode`].
#[async_trait]
pub trait ToolJournal: Send + Sync {
    /// Looks up the durable record for this call.
    async fn lookup(
        &self,
        ctx: &NodeContext,
        call: &ToolCall,
        tool_call_index: u32,
    ) -> Result<ToolJournalLookup>;

    /// Records intent and marks the call `started` before the tool runs.
    async fn mark_started(
        &self,
        ctx: &NodeContext,
        call: &ToolCall,
        tool_call_index: u32,
    ) -> Result<()>;

    /// Persists the tool result as `committed` or `failed`.
    async fn mark_finished(
        &self,
        ctx: &NodeContext,
        call: &ToolCall,
        tool_call_index: u32,
        output: &ToolOutput,
    ) -> Result<()>;

    /// Marks a call cancelled before it started.
    ///
    /// The default implementation is a no-op so existing journals remain source
    /// compatible. Journals that track `cancelled` should override it.
    async fn mark_cancelled(
        &self,
        ctx: &NodeContext,
        call: &ToolCall,
        tool_call_index: u32,
    ) -> Result<()> {
        let _ = (ctx, call, tool_call_index);
        Ok(())
    }

    /// Marks a started call `unknown` after timeout, cancellation, or a lost
    /// result write.
    async fn mark_unknown(
        &self,
        ctx: &NodeContext,
        call: &ToolCall,
        tool_call_index: u32,
    ) -> Result<()>;
}
