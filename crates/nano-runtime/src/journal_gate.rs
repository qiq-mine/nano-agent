//! Journal lookup and transitions at the tool execution boundary.

use std::sync::Arc;

use async_trait::async_trait;
use nano_engine::NodeContext;
use nano_prebuilt::{ToolCall, ToolJournal, ToolJournalLookup, ToolOutput};
use nano_types::{ErrorCode, GraphError, Result};
use serde_json::{Value, json};

use crate::audit::{AuditEvent, AuditEventKind, AuditIdentity, audit_write_failed};
use crate::canonical::canonicalize_arguments;
use crate::clock::Clock;
use crate::execution_store::ExecutionStore;
use crate::journal::{ExecutionIdentity, ToolExecution, ToolExecutionState, summary_from_output};

/// Decision after consulting the journal for one call.
#[derive(Clone, Debug)]
pub enum JournalDecision {
    /// Continue with policy and execution.
    Proceed {
        /// Current journal state.
        state: ToolExecutionState,
    },
    /// Read back a stored result.
    Replay(ToolOutput),
    /// Automatic replay is forbidden.
    Unknown {
        /// Internal execution identifier.
        execution_id: String,
    },
}

/// Builds identity for a tool call from node context and harness channels.
pub fn identity_for_call(
    ctx: &NodeContext,
    call: &ToolCall,
    tool_call_index: u32,
) -> ExecutionIdentity {
    let session_id = ctx
        .config()
        .thread_id
        .clone()
        .unwrap_or_else(|| "anonymous".into());
    let submission_id = channel_string(ctx, "submission_id").unwrap_or_else(|| session_id.clone());
    let attempt_id = channel_string(ctx, "attempt_id").unwrap_or_else(|| ctx.task_id().to_owned());
    ExecutionIdentity {
        session_id,
        submission_id,
        attempt_id,
        tool_call_index,
        call_id: call.id.clone(),
    }
}

fn channel_string(ctx: &NodeContext, name: &str) -> Option<String> {
    ctx.get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// Looks up or inserts a journal record and applies recovery rules.
pub async fn lookup_or_propose(
    store: &dyn ExecutionStore,
    clock: &dyn Clock,
    identity: &ExecutionIdentity,
    call: &ToolCall,
    args_hash: &str,
    resumed: bool,
) -> Result<JournalDecision> {
    let execution_id = identity.execution_id();
    if let Some(mut record) = store.get_execution(&execution_id).await? {
        if record.state == ToolExecutionState::Started {
            if resumed {
                return Ok(JournalDecision::Proceed {
                    state: record.state,
                });
            }
            let from = record.state;
            record.state = ToolExecutionState::Unknown;
            record.updated_at_ms = clock.now_ms();
            record.finished_at_ms = Some(clock.now_ms());
            record.error_code = Some(ErrorCode::UnknownOutcome.as_str().into());
            record = store
                .transition_execution(&execution_id, from, record)
                .await?;
        }
        return Ok(decision_for(record));
    }
    let record = ToolExecution::proposed(identity, call.name.clone(), args_hash, clock.now_ms());
    store.insert_execution(record.clone()).await?;
    Ok(JournalDecision::Proceed {
        state: record.state,
    })
}

fn decision_for(record: ToolExecution) -> JournalDecision {
    if record.state.blocks_replay() {
        return JournalDecision::Unknown {
            execution_id: record.execution_id,
        };
    }
    if record.state.is_terminal() {
        let output = record.replay_output().unwrap_or_else(|| ToolOutput {
            content: json!({
                "state": record.state.as_str(),
                "error_code": record.error_code,
            }),
            artifacts: Vec::new(),
            state_updates: Default::default(),
            is_error: record.state != ToolExecutionState::Committed
                && record.state != ToolExecutionState::Reconciled,
        });
        return JournalDecision::Replay(output);
    }
    JournalDecision::Proceed {
        state: record.state,
    }
}

/// Transitions `proposed -> approved`.
pub async fn mark_approved(
    store: &dyn ExecutionStore,
    clock: &dyn Clock,
    execution_id: &str,
    origin: Option<String>,
) -> Result<ToolExecution> {
    let mut record = require_record(store, execution_id).await?;
    if record.state == ToolExecutionState::Approved {
        return Ok(record);
    }
    let from = record.state;
    record.state = ToolExecutionState::Approved;
    record.decision_origin = origin;
    record.updated_at_ms = clock.now_ms();
    store.transition_execution(execution_id, from, record).await
}

/// Transitions `approved -> started`. Intent write failure must prevent the tool from running.
pub async fn mark_started(
    store: &dyn ExecutionStore,
    clock: &dyn Clock,
    execution_id: &str,
) -> Result<ToolExecution> {
    let mut record = require_record(store, execution_id).await?;
    if record.state == ToolExecutionState::Started {
        return Ok(record);
    }
    if record.state == ToolExecutionState::Proposed {
        record = mark_approved(store, clock, execution_id, record.decision_origin.clone()).await?;
    }
    let from = record.state;
    record.state = ToolExecutionState::Started;
    let now = clock.now_ms();
    record.updated_at_ms = now;
    record.started_at_ms = Some(now);
    store.transition_execution(execution_id, from, record).await
}

/// Records a finished tool result.
pub async fn mark_finished(
    store: &dyn ExecutionStore,
    clock: &dyn Clock,
    execution_id: &str,
    output: &ToolOutput,
) -> Result<ToolExecution> {
    let mut record = require_record(store, execution_id).await?;
    let from = record.state;
    let now = clock.now_ms();
    record.state = if output.is_error {
        ToolExecutionState::Failed
    } else {
        ToolExecutionState::Committed
    };
    record.result_summary = Some(summary_from_output(output));
    record.error_code = output
        .content
        .get("error_code")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    record.updated_at_ms = now;
    record.finished_at_ms = Some(now);
    match store.transition_execution(execution_id, from, record).await {
        Ok(record) => Ok(record),
        Err(_) => mark_unknown(store, clock, execution_id).await,
    }
}

/// Transitions `started -> unknown`.
pub async fn mark_unknown(
    store: &dyn ExecutionStore,
    clock: &dyn Clock,
    execution_id: &str,
) -> Result<ToolExecution> {
    let mut record = require_record(store, execution_id).await?;
    if record.state == ToolExecutionState::Unknown {
        return Ok(record);
    }
    let from = record.state;
    record.state = ToolExecutionState::Unknown;
    let now = clock.now_ms();
    record.updated_at_ms = now;
    record.finished_at_ms = Some(now);
    record.error_code = Some(ErrorCode::UnknownOutcome.as_str().into());
    store.transition_execution(execution_id, from, record).await
}

/// Records a terminal deny / expire / cancel before start.
pub async fn mark_terminal(
    store: &dyn ExecutionStore,
    clock: &dyn Clock,
    execution_id: &str,
    state: ToolExecutionState,
    output: &ToolOutput,
    origin: Option<String>,
) -> Result<ToolExecution> {
    let mut record = require_record(store, execution_id).await?;
    if record.state.is_terminal() {
        return Ok(record);
    }
    let from = record.state;
    record.state = state;
    record.decision_origin = origin;
    record.result_summary = Some(summary_from_output(output));
    record.error_code = output
        .content
        .get("error_code")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let now = clock.now_ms();
    record.updated_at_ms = now;
    record.finished_at_ms = Some(now);
    store.transition_execution(execution_id, from, record).await
}

/// Tool output used when replay is forbidden.
pub fn unknown_output(execution_id: &str) -> ToolOutput {
    ToolOutput {
        content: json!({
            "error": format!("unknown outcome for execution `{execution_id}`"),
            "error_code": ErrorCode::UnknownOutcome.as_str(),
        }),
        artifacts: Vec::new(),
        state_updates: Default::default(),
        is_error: true,
    }
}

/// Canonical argument hash, falling back to a stable hash of the raw JSON.
pub fn args_hash_for(call: &ToolCall) -> String {
    let descriptor = crate::builtin::descriptor_for(&call.name);
    canonicalize_arguments(&call.arguments, &descriptor)
        .map(|canonical| canonical.args_hash)
        .unwrap_or_else(|_| crate::canonical::sha256_hex(call.arguments.to_string().as_bytes()))
}

async fn require_record(store: &dyn ExecutionStore, execution_id: &str) -> Result<ToolExecution> {
    store
        .get_execution(execution_id)
        .await?
        .ok_or_else(|| GraphError::Internal(format!("missing journal record `{execution_id}`")))
}

/// [`ToolJournal`] adapter over an [`ExecutionStore`].
pub struct StoreToolJournal {
    store: Arc<dyn ExecutionStore>,
    clock: Arc<dyn Clock>,
}

impl StoreToolJournal {
    /// Wraps `store` and `clock`.
    pub fn new(store: Arc<dyn ExecutionStore>, clock: Arc<dyn Clock>) -> Self {
        Self { store, clock }
    }
}

#[async_trait]
impl ToolJournal for StoreToolJournal {
    async fn lookup(
        &self,
        ctx: &NodeContext,
        call: &ToolCall,
        tool_call_index: u32,
    ) -> Result<ToolJournalLookup> {
        let identity = identity_for_call(ctx, call, tool_call_index);
        match lookup_or_propose(
            self.store.as_ref(),
            self.clock.as_ref(),
            &identity,
            call,
            &args_hash_for(call),
            ctx.resumed(),
        )
        .await?
        {
            JournalDecision::Proceed { state } => {
                if state == ToolExecutionState::Proposed {
                    mark_approved(
                        self.store.as_ref(),
                        self.clock.as_ref(),
                        &identity.execution_id(),
                        Some("tool_node".into()),
                    )
                    .await?;
                }
                Ok(ToolJournalLookup::Proceed)
            }
            JournalDecision::Replay(output) => Ok(ToolJournalLookup::Replay(output)),
            JournalDecision::Unknown { execution_id } => {
                Ok(ToolJournalLookup::Unknown { execution_id })
            }
        }
    }

    async fn mark_started(
        &self,
        ctx: &NodeContext,
        call: &ToolCall,
        tool_call_index: u32,
    ) -> Result<()> {
        let identity = identity_for_call(ctx, call, tool_call_index);
        mark_started(
            self.store.as_ref(),
            self.clock.as_ref(),
            &identity.execution_id(),
        )
        .await
        .map_err(audit_write_failed)?;
        let mut event = AuditEvent::new(
            AuditEventKind::ExecutionStarted,
            &AuditIdentity::default(),
            identity.session_id.clone(),
            self.clock.now_ms(),
            "allow",
            "tool_node",
        );
        event.execution_id = Some(identity.execution_id());
        event.call_id = Some(call.id.clone());
        event.tool_name = Some(call.name.clone());
        event.execution_state = Some(ToolExecutionState::Started);
        self.store
            .append_audit(event)
            .await
            .map_err(audit_write_failed)?;
        Ok(())
    }

    async fn mark_finished(
        &self,
        ctx: &NodeContext,
        call: &ToolCall,
        tool_call_index: u32,
        output: &ToolOutput,
    ) -> Result<()> {
        let identity = identity_for_call(ctx, call, tool_call_index);
        match mark_finished(
            self.store.as_ref(),
            self.clock.as_ref(),
            &identity.execution_id(),
            output,
        )
        .await
        {
            Ok(_) => {
                let mut event = AuditEvent::new(
                    AuditEventKind::ExecutionFinished,
                    &AuditIdentity::default(),
                    identity.session_id.clone(),
                    self.clock.now_ms(),
                    if output.is_error {
                        "failed"
                    } else {
                        "committed"
                    },
                    "tool_node",
                );
                event.execution_id = Some(identity.execution_id());
                event.call_id = Some(call.id.clone());
                event.tool_name = Some(call.name.clone());
                if self.store.append_audit(event).await.is_err() {
                    let _ = mark_unknown(
                        self.store.as_ref(),
                        self.clock.as_ref(),
                        &identity.execution_id(),
                    )
                    .await;
                    return Err(nano_types::GraphError::UnknownOutcome(
                        identity.execution_id(),
                    ));
                }
                Ok(())
            }
            Err(_) => {
                let _ = mark_unknown(
                    self.store.as_ref(),
                    self.clock.as_ref(),
                    &identity.execution_id(),
                )
                .await;
                Err(nano_types::GraphError::UnknownOutcome(
                    identity.execution_id(),
                ))
            }
        }
    }

    async fn mark_cancelled(
        &self,
        ctx: &NodeContext,
        call: &ToolCall,
        tool_call_index: u32,
    ) -> Result<()> {
        let identity = identity_for_call(ctx, call, tool_call_index);
        let execution_id = identity.execution_id();
        let Some(record) = self.store.get_execution(&execution_id).await? else {
            return Ok(());
        };
        match record.state {
            ToolExecutionState::Proposed | ToolExecutionState::Approved => {
                let output = ToolOutput {
                    content: json!({
                        "error": "node cancelled",
                        "error_code": ErrorCode::NodeCancelled.as_str(),
                    }),
                    artifacts: Vec::new(),
                    state_updates: Default::default(),
                    is_error: true,
                };
                mark_terminal(
                    self.store.as_ref(),
                    self.clock.as_ref(),
                    &execution_id,
                    ToolExecutionState::Cancelled,
                    &output,
                    Some("cancel".into()),
                )
                .await?;
            }
            ToolExecutionState::Started => {
                mark_unknown(self.store.as_ref(), self.clock.as_ref(), &execution_id).await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn mark_unknown(
        &self,
        ctx: &NodeContext,
        call: &ToolCall,
        tool_call_index: u32,
    ) -> Result<()> {
        let identity = identity_for_call(ctx, call, tool_call_index);
        mark_unknown(
            self.store.as_ref(),
            self.clock.as_ref(),
            &identity.execution_id(),
        )
        .await?;
        Ok(())
    }
}

/// Re-export identity helper used by policy approvals.
pub fn execution_id_for_call(ctx: &NodeContext, call: &ToolCall, tool_call_index: u32) -> String {
    identity_for_call(ctx, call, tool_call_index).execution_id()
}
