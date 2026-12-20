//! Session facade over thread identifiers, checkpoints, and store.

use std::sync::Arc;

use nano_checkpoint::ListOpts;
use nano_store::Store;
use nano_types::{Command, Result, RunnableConfig, StateSnapshot};
use serde_json::json;

use crate::agent::DeepAgent;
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
        let output = self
            .agent
            .graph()
            .invoke(
                json!({
                    "messages": [MessageRecord::new(
                        format!("user-{}", crate::backend::now_ms_public()),
                        nano_prebuilt::Message::user(text),
                    ).with_source("user")]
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
}

fn decode_state(value: serde_json::Value) -> Result<HarnessState> {
    let mut value = value;
    if let Some(object) = value.as_object_mut() {
        object.remove(nano_types::constants::INTERRUPT);
    }
    serde_json::from_value(value).map_err(nano_types::GraphError::from)
}
