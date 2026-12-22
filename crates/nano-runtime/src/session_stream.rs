//! Session stream envelopes with monotonic seq and provisional/committed flags.

use std::sync::Arc;

use nano_stream::{CancellationToken, StreamHandle, StreamPart};
use nano_types::{Result, StreamEnvelope};
use serde_json::Value;

use crate::canonical::sha256_hex;
use crate::clock::Clock;
use crate::execution_store::ExecutionStore;
use crate::journal::SessionBinding;
use crate::run::ActiveRunGuard;
use crate::session::Session;

pub(crate) struct StreamTurnCompletion {
    pub(crate) session: Session,
    pub(crate) tracked: bool,
    pub(crate) run_id: String,
    pub(crate) submission_id: String,
    pub(crate) idempotency_key: Option<String>,
    pub(crate) request_hash: String,
    pub(crate) previous_binding: Option<SessionBinding>,
    pub(crate) guard: ActiveRunGuard,
}

/// Wraps graph [`StreamPart`] values in [`StreamEnvelope`] records.
pub struct EnvelopeStream {
    inner: StreamHandle,
    session_id: String,
    submission_id: Option<String>,
    run_id: Option<String>,
    attempt_id: Option<String>,
    next_seq: u64,
    clock_now_ms: u64,
    execution_store: Option<Arc<dyn ExecutionStore>>,
    completion: Option<StreamTurnCompletion>,
    finalized: bool,
    terminal: Option<Result<Value>>,
}

impl EnvelopeStream {
    /// Creates an envelope stream that continues from `last_seq`.
    pub fn new(
        inner: StreamHandle,
        session_id: impl Into<String>,
        submission_id: Option<String>,
        attempt_id: Option<String>,
        last_seq: u64,
        clock: &dyn Clock,
    ) -> Self {
        Self {
            inner,
            session_id: session_id.into(),
            submission_id,
            run_id: None,
            attempt_id,
            next_seq: last_seq.saturating_add(1),
            clock_now_ms: clock.now_ms(),
            execution_store: None,
            completion: None,
            finalized: false,
            terminal: None,
        }
    }

    /// Attaches the stable public run identifier to every emitted envelope.
    pub fn with_run_id(mut self, run_id: Option<String>) -> Self {
        self.run_id = run_id;
        self
    }

    /// Persists emitted envelopes through `execution_store` before yielding
    /// them. Built-in stores enforce unique `(session_id, seq)` / `event_id`
    /// and maintain a per-session replay watermark.
    pub fn with_execution_store(mut self, execution_store: Arc<dyn ExecutionStore>) -> Self {
        self.execution_store = Some(execution_store);
        self
    }

    pub(crate) fn with_turn_completion(mut self, completion: StreamTurnCompletion) -> Self {
        self.completion = Some(completion);
        self
    }

    /// Returns the stable public run identifier attached to this stream.
    pub fn run_id(&self) -> Option<&str> {
        self.run_id.as_deref()
    }

    /// Last sequence number that will have been issued after the previous event.
    pub fn last_seq(&self) -> u64 {
        self.next_seq.saturating_sub(1)
    }

    /// Requests cancellation of the underlying graph run.
    pub fn cancel(&self) -> bool {
        self.inner.cancel()
    }

    /// Returns the shared cancellation token for this stream.
    pub fn cancel_token(&self) -> &CancellationToken {
        self.inner.cancel_token()
    }

    /// Returns `true` once cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }

    /// Yields the next enveloped event.
    ///
    /// When the event channel closes, the completion future is awaited and the
    /// terminal result (including completed-turn recording or binding restore)
    /// is finalized before `None` is returned. Call [`finish`](Self::finish)
    /// to observe whether the run was done, cancelled, or failed.
    pub async fn next(&mut self) -> Option<StreamEnvelope> {
        let part = match self.inner.next().await {
            Some(part) => part,
            None => {
                let _ = self.finalize_once().await;
                return None;
            }
        };
        let event = self.wrap(part);
        if let Some(store) = &self.execution_store
            && let Err(error) = store.append_stream_event(event.clone()).await
        {
            self.inner.cancel();
            let outcome = self.apply_completion(Err(error)).await;
            self.finalized = true;
            self.terminal = Some(outcome);
            return None;
        }
        Some(event)
    }

    /// Collects every envelope and the final state.
    pub async fn collect(mut self) -> Result<(Vec<StreamEnvelope>, Value)> {
        let mut events = Vec::new();
        while let Some(event) = self.next().await {
            events.push(event);
        }
        let value = self.finalize_once().await?;
        Ok((events, value))
    }

    /// Drains any remaining events and awaits the terminal result.
    ///
    /// Successful completion returns the final graph state; cancellation
    /// returns [`nano_types::GraphError::NodeCancelled`]; failures return the
    /// underlying graph error. The three cases are never collapsed into a
    /// successful EOF.
    pub async fn finish(mut self) -> Result<Value> {
        self.finalize_once().await
    }

    async fn finalize_once(&mut self) -> Result<Value> {
        if let Some(result) = self.terminal.take() {
            self.finalized = true;
            return result;
        }
        let result = self.inner.finish_in_place().await;
        let outcome = self.apply_completion(result).await;
        self.finalized = true;
        self.terminal = Some(outcome.clone());
        outcome
    }

    async fn apply_completion(&mut self, result: Result<Value>) -> Result<Value> {
        let Some(completion) = self.completion.take() else {
            return result;
        };
        let StreamTurnCompletion {
            session,
            tracked,
            run_id,
            submission_id,
            idempotency_key,
            request_hash,
            previous_binding,
            guard,
        } = completion;
        let outcome = match result {
            Ok(value) => match session
                .complete_stream_turn(
                    &run_id,
                    &submission_id,
                    idempotency_key,
                    &request_hash,
                    tracked,
                )
                .await
            {
                Ok(()) => Ok(value),
                Err(error) => {
                    let _ = session.restore_binding(previous_binding).await;
                    Err(error)
                }
            },
            Err(error) => {
                let _ = session.restore_binding(previous_binding).await;
                Err(error)
            }
        };
        drop(guard);
        outcome
    }

    fn wrap(&mut self, part: StreamPart) -> StreamEnvelope {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let event_id = sha256_hex(format!("{}:{seq}", self.session_id).as_bytes());
        StreamEnvelope::new(
            event_id,
            seq,
            self.session_id.clone(),
            self.submission_id.clone(),
            self.attempt_id.clone(),
            execution_id_from_part(&part),
            self.clock_now_ms,
            part,
        )
        .with_run_id(self.run_id.clone())
    }
}

impl Drop for EnvelopeStream {
    fn drop(&mut self) {
        if self.finalized {
            return;
        }
        self.inner.cancel();
        if let Some(completion) = self.completion.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                let StreamTurnCompletion {
                    session,
                    previous_binding,
                    guard,
                    ..
                } = completion;
                let _ = session.restore_binding(previous_binding).await;
                drop(guard);
            });
        }
    }
}

/// Drops duplicate envelopes by `(session_id, seq)` or `event_id`.
pub fn dedup_envelopes(events: Vec<StreamEnvelope>) -> Vec<StreamEnvelope> {
    let mut seen_seq = std::collections::BTreeSet::new();
    let mut seen_ids = std::collections::BTreeSet::new();
    let mut kept = Vec::new();
    for event in events {
        let seq_key = (event.session_id.clone(), event.seq);
        if !seen_seq.insert(seq_key) || !seen_ids.insert(event.event_id.clone()) {
            continue;
        }
        kept.push(event);
    }
    kept
}

fn execution_id_from_part(part: &StreamPart) -> Option<String> {
    match part {
        StreamPart::Tools { .. } => None,
        _ => None,
    }
}
