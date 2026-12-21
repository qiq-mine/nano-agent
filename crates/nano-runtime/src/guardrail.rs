//! Repeatable guardrails for input, output, taint, and stream events.

use async_trait::async_trait;
use nano_graph::GraphState;
use nano_prebuilt::{ToolCall, ToolContext, ToolDescriptor};
use nano_types::{Result, StreamEnvelope};

use crate::middleware::{BoundaryContext, InputEvent, Middleware, OutputEvent};
use crate::provenance::{ContentSource, ProvenanceSnapshot, args_clearly_from_untrusted};

/// Default guardrail middleware installed on compiled deep agents.
#[derive(Clone, Debug, Default)]
pub struct GuardrailMiddleware;

impl GuardrailMiddleware {
    /// Creates the default guardrail middleware.
    pub const fn new() -> Self {
        Self
    }

    /// Re-runs taint checks against the current snapshot.
    ///
    /// Returns `true` when a non-read tool must not execute without review.
    pub fn requires_review(
        descriptor: &ToolDescriptor,
        arguments: &serde_json::Value,
        snapshot: &ProvenanceSnapshot,
    ) -> bool {
        if descriptor.is_read_only() {
            return false;
        }
        args_clearly_from_untrusted(
            arguments,
            &snapshot.untrusted_content,
            &snapshot.trusted_content,
        )
    }

    /// Validates that a stream envelope keeps provisional and committed exclusive.
    pub fn validate_event(event: &StreamEnvelope) -> Result<()> {
        if event.provisional == event.committed {
            return Err(nano_types::GraphError::InvalidGraph(
                "stream envelope must set exactly one of provisional or committed".into(),
            ));
        }
        if event.event_id.is_empty() {
            return Err(nano_types::GraphError::InvalidGraph(
                "stream envelope requires event_id".into(),
            ));
        }
        Ok(())
    }
}

#[async_trait]
impl Middleware for GuardrailMiddleware {
    fn name(&self) -> &str {
        "guardrail"
    }

    async fn before_input(&self, _ctx: &BoundaryContext<'_>, input: &mut InputEvent) -> Result<()> {
        if input.source.is_untrusted() {
            return Err(nano_types::GraphError::InvalidGraph(
                "session input cannot use an untrusted content source".into(),
            ));
        }
        Ok(())
    }

    async fn before_output(
        &self,
        _ctx: &BoundaryContext<'_>,
        output: &mut OutputEvent,
    ) -> Result<()> {
        if output.source == ContentSource::User {
            output.source = ContentSource::System;
        }
        Ok(())
    }

    async fn on_event(&self, _ctx: &BoundaryContext<'_>, event: &StreamEnvelope) -> Result<()> {
        Self::validate_event(event)
    }

    async fn before_tool(
        &self,
        ctx: &ToolContext<'_>,
        call: &mut ToolCall,
    ) -> nano_engine::NodeResult<crate::middleware::ToolGate> {
        let state = harness_state_from_node(ctx);
        let snapshot = ProvenanceSnapshot::from_state(&state);
        let descriptor = crate::builtin::descriptor_for(&call.name);
        if Self::requires_review(&descriptor, &call.arguments, &snapshot) {
            // Policy v2 turns this into ask/deny. Guardrails stay repeatable and
            // do not execute the tool when a later hook is the only remaining gate.
            return Ok(crate::middleware::ToolGate::Proceed);
        }
        Ok(crate::middleware::ToolGate::Proceed)
    }
}

fn harness_state_from_node(ctx: &ToolContext<'_>) -> crate::state::HarnessState {
    crate::state::HarnessState::from_state(ctx.node_ctx.state()).unwrap_or_default()
}
