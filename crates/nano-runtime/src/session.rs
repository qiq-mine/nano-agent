//! Session facade over thread identifiers, checkpoints, and store.

use std::sync::Arc;

use nano_checkpoint::ListOpts;
use nano_store::Store;
use nano_types::{Command, Result, RunnableConfig, StateSnapshot};
use serde_json::json;

use crate::agent::DeepAgent;
use crate::approval::{ApprovalResponse, PendingApproval};
use crate::builtin::Principal;
use crate::journal::{ReconcileRequest, SessionBinding, ToolExecution, ToolExecutionState};
use crate::state::{CompactionRecord, HarnessState, MessageRecord, TodoItem, UsageTotals};

/// Creates and opens sessions for a compiled [`DeepAgent`].
#[derive(Clone)]
pub struct SessionManager {
    agent: DeepAgent,
    store: Option<Arc<dyn Store>>,
}

impl SessionManager {
    /// Creates a session manager.
    pub fn new(agent: DeepAgent, store: Option<Arc<dyn Store>>) -> Self {
        Self { agent, store }
    }

    /// Creates a new session with `id`.
    pub fn create(&self, id: impl Into<String>) -> Session {
        Session {
            id: id.into(),
            agent: self.agent.clone(),
            store: self.store.clone(),
        }
    }

    /// Opens an existing session id.
    pub fn open(&self, id: impl Into<String>) -> Session {
        self.create(id)
    }
}

/// One conversation session bound to a thread identifier.
#[derive(Clone)]
pub struct Session {
    id: String,
    agent: DeepAgent,
    store: Option<Arc<dyn Store>>,
}

impl Session {
    /// Returns the session / thread identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    fn config(&self) -> RunnableConfig {
        RunnableConfig::new()
            .with_thread_id(self.id.clone())
            .with_recursion_limit(self.agent.max_steps())
    }

    /// Sends a user message and runs the agent.
    pub async fn send(&self, user_text: impl Into<String>) -> Result<HarnessState> {
        let text = user_text.into();
        let submission_id = format!(
            "sub-{}",
            crate::canonical::sha256_hex(
                format!("{}:{}", self.id, crate::backend::now_ms_public()).as_bytes()
            )
        );
        self.agent
            .execution_store()
            .put_session_binding(SessionBinding {
                session_id: self.id.clone(),
                definition_id: self.agent.definition_id().to_owned(),
                definition_hash: self.agent.definition_hash().to_owned(),
                submission_id: Some(submission_id.clone()),
            })
            .await?;
        let output = self
            .agent
            .graph()
            .invoke(
                json!({
                    "messages": [MessageRecord::new(
                        format!("user-{}", crate::backend::now_ms_public()),
                        nano_prebuilt::Message::user(text),
                    ).with_source("user")],
                    "submission_id": submission_id,
                    "definition_hash": self.agent.definition_hash(),
                }),
                &self.config(),
            )
            .await?;
        decode_state(output)
    }

    /// Resumes a paused session with `command`.
    pub async fn resume(&self, command: Command) -> Result<HarnessState> {
        let output = self.agent.graph().invoke(command, &self.config()).await?;
        decode_state(output)
    }

    /// Returns checkpoint history.
    pub async fn history(&self) -> Result<Vec<StateSnapshot>> {
        self.agent
            .graph()
            .get_state_history(&self.config(), ListOpts::default())
            .await
    }

    /// Forks this session from `checkpoint_id` into `new_session_id`.
    pub async fn fork(
        &self,
        checkpoint_id: &str,
        new_session_id: impl Into<String>,
    ) -> Result<Session> {
        let saver = self.agent.checkpointer().ok_or_else(|| {
            nano_types::GraphError::InvalidGraph("fork requires a checkpointer".into())
        })?;
        let tuple = saver
            .get_tuple(&self.config().with_checkpoint_id(checkpoint_id.to_owned()))
            .await?
            .ok_or_else(|| {
                nano_types::GraphError::TaskNotFound("checkpoint for the configured thread".into())
            })?;
        let child = Session {
            id: new_session_id.into(),
            agent: self.agent.clone(),
            store: self.store.clone(),
        };
        saver
            .put(
                &child.config(),
                tuple.checkpoint.clone(),
                tuple.metadata,
                tuple.checkpoint.channel_versions,
            )
            .await?;
        Ok(child)
    }

    /// Returns the latest state.
    pub async fn state(&self) -> Result<HarnessState> {
        let snapshot = self.agent.graph().get_state(&self.config()).await?;
        decode_state(snapshot.values)
    }

    /// Returns current todos.
    pub async fn todos(&self) -> Result<Vec<TodoItem>> {
        Ok(self.state().await?.todos)
    }

    /// Returns accumulated usage.
    pub async fn usage(&self) -> Result<UsageTotals> {
        Ok(self.state().await?.usage)
    }

    /// Returns compaction records.
    pub async fn compactions(&self) -> Result<Vec<CompactionRecord>> {
        Ok(self.state().await?.compactions)
    }

    /// Returns pending approval interactions for this session.
    pub async fn pending(&self) -> Result<Vec<PendingApproval>> {
        self.agent.execution_store().list_pending(&self.id).await
    }

    /// Resumes the session by answering `approval_id`.
    pub async fn respond(
        &self,
        approval_id: &str,
        mut response: ApprovalResponse,
    ) -> Result<HarnessState> {
        response.approval_id = approval_id.to_owned();
        self.resume(Command::resume(nano_types::Resume::single(
            serde_json::to_value(response)?,
        )))
        .await
    }

    /// Cancels a pending approval that has not started execution.
    pub async fn cancel(&self, approval_id: &str) -> Result<()> {
        let pending = self
            .agent
            .execution_store()
            .get_pending(approval_id)
            .await?
            .ok_or_else(|| {
                nano_types::GraphError::ApprovalMismatch(format!(
                    "unknown approval `{approval_id}`"
                ))
            })?;
        self.agent
            .execution_store()
            .cancel_pending(approval_id)
            .await?;
        if let Some(mut record) = self
            .agent
            .execution_store()
            .get_execution(&pending.execution_id)
            .await?
            && matches!(
                record.state,
                ToolExecutionState::Proposed | ToolExecutionState::Approved
            )
        {
            let from = record.state;
            record.state = ToolExecutionState::Cancelled;
            record.updated_at_ms = self.agent.clock().now_ms();
            record.finished_at_ms = Some(record.updated_at_ms);
            self.agent
                .execution_store()
                .transition_execution(&record.execution_id.clone(), from, record)
                .await?;
        }
        Ok(())
    }

    /// Returns unknown executions, converting leftover `started` records first.
    pub async fn unknown_executions(&self) -> Result<Vec<ToolExecution>> {
        self.agent
            .execution_store()
            .list_unknown(&self.id, self.agent.clock().now_ms())
            .await
    }

    /// Reconciles an unknown execution. The model cannot call this path.
    pub async fn reconcile(&self, request: ReconcileRequest) -> Result<ToolExecution> {
        if request.actor.id == "model" {
            return Err(nano_types::GraphError::ReconcileRejected(
                "the model cannot reconcile an unknown execution".into(),
            ));
        }
        self.agent
            .execution_store()
            .reconcile_execution(request, self.agent.clock().now_ms())
            .await
    }

    /// Returns the session definition binding written at send time.
    pub async fn binding(&self) -> Result<Option<SessionBinding>> {
        self.agent
            .execution_store()
            .get_session_binding(&self.id)
            .await
    }

    /// Returns the session principal used for reconcile authorization.
    pub fn principal(&self) -> &Principal {
        self.agent.principal()
    }
}

fn decode_state(value: serde_json::Value) -> Result<HarnessState> {
    let mut value = value;
    if let Some(object) = value.as_object_mut() {
        object.remove(nano_types::constants::INTERRUPT);
    }
    serde_json::from_value(value).map_err(nano_types::GraphError::from)
}
