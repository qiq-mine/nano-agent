//! Run handles, terminal outcomes, and active-run cancellation registry.

use std::sync::{Arc, Mutex};

use nano_stream::CancellationToken;
use nano_types::{GraphError, Result};
use tokio::task::JoinHandle;

use crate::state::HarnessState;

/// Terminal classification of a cancellable run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    /// The run committed and produced its final state.
    Done,
    /// Cancellation won before the run committed a final result.
    Cancelled,
    /// The run terminated with a non-cancellation error.
    Failed,
}

/// Terminal outcome of a cancellable turn run.
///
/// `Cancelled` always carries [`GraphError::NodeCancelled`]; `Failed` carries
/// the underlying error. The variants are distinct so callers never confuse a
/// successful commit, a cooperative cancellation, and a failure.
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum RunOutcome {
    /// The run completed successfully.
    Done(HarnessState),
    /// The run was cancelled before producing a final committed result.
    Cancelled(GraphError),
    /// The run failed with a non-cancellation error.
    Failed(GraphError),
}

impl RunOutcome {
    /// Returns the terminal status.
    pub const fn status(&self) -> RunStatus {
        match self {
            Self::Done(_) => RunStatus::Done,
            Self::Cancelled(_) => RunStatus::Cancelled,
            Self::Failed(_) => RunStatus::Failed,
        }
    }

    /// Returns `true` for [`RunStatus::Done`].
    pub const fn is_done(&self) -> bool {
        matches!(self, Self::Done(_))
    }

    /// Returns `true` for [`RunStatus::Cancelled`].
    pub const fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled(_))
    }

    /// Returns `true` for [`RunStatus::Failed`].
    pub const fn is_failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }

    /// Converts the outcome into the legacy `Result` shape while preserving
    /// the cancellation error's [`nano_types::ErrorCode::NodeCancelled`].
    pub fn into_result(self) -> Result<HarnessState> {
        match self {
            Self::Done(state) => Ok(state),
            Self::Cancelled(error) | Self::Failed(error) => Err(error),
        }
    }
}

enum RunHandleInner {
    Spawned(Option<JoinHandle<Result<HarnessState>>>),
    Ready(Option<Box<Result<HarnessState>>>),
}

/// Handle to a cancellable runtime run.
///
/// Calling [`cancel`](Self::cancel) flips the run's cooperative token. Waiting
/// with [`wait`](Self::wait) distinguishes `Done`, `Cancelled`, and `Failed`.
/// Dropping an unfinished handle cancels the run.
pub struct RunHandle {
    run_id: Option<String>,
    cancel_token: CancellationToken,
    inner: RunHandleInner,
    finished: bool,
}

impl RunHandle {
    pub(crate) fn spawned(
        run_id: Option<String>,
        cancel_token: CancellationToken,
        handle: JoinHandle<Result<HarnessState>>,
    ) -> Self {
        Self {
            run_id,
            cancel_token,
            inner: RunHandleInner::Spawned(Some(handle)),
            finished: false,
        }
    }

    pub(crate) fn ready(run_id: Option<String>, result: Result<HarnessState>) -> Self {
        Self {
            run_id,
            cancel_token: CancellationToken::new(),
            inner: RunHandleInner::Ready(Some(Box::new(result))),
            finished: true,
        }
    }

    /// Stable public run id bound to this handle, when known.
    pub fn run_id(&self) -> Option<&str> {
        self.run_id.as_deref()
    }

    /// Requests cooperative cancellation of this run.
    pub fn cancel(&self) -> bool {
        self.cancel_token.cancel()
    }

    /// Returns the cancellation token shared with the underlying graph run.
    pub fn cancel_token(&self) -> &CancellationToken {
        &self.cancel_token
    }

    /// Returns `true` once cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.cancel_token.is_cancelled()
    }

    /// Waits for the run to reach a terminal state.
    ///
    /// If the returned future is dropped before completion, the handle is
    /// dropped and requests cancellation.
    pub async fn wait(mut self) -> RunOutcome {
        let spawned = match &mut self.inner {
            RunHandleInner::Spawned(handle) => {
                let joined = match handle.as_mut() {
                    Some(handle) => Some(handle.await),
                    None => None,
                };
                if joined.is_some() {
                    handle.take();
                }
                joined
            }
            RunHandleInner::Ready(_) => None,
        };
        let result = match spawned {
            Some(Ok(result)) => result,
            Some(Err(error)) => Err(GraphError::Internal(format!(
                "run task join error: {error}"
            ))),
            None => match &mut self.inner {
                RunHandleInner::Ready(result) => {
                    result.take().map(|result| *result).unwrap_or_else(|| {
                        Err(GraphError::Internal("run handle already consumed".into()))
                    })
                }
                RunHandleInner::Spawned(_) => {
                    Err(GraphError::Internal("run handle already consumed".into()))
                }
            },
        };
        self.finished = true;
        match result {
            Ok(state) => RunOutcome::Done(state),
            Err(error @ GraphError::NodeCancelled { .. }) => RunOutcome::Cancelled(error),
            Err(error) => RunOutcome::Failed(error),
        }
    }
}

impl Drop for RunHandle {
    fn drop(&mut self) {
        if !self.finished {
            self.cancel_token.cancel();
        }
    }
}

#[derive(Clone)]
struct ActiveRunEntry {
    id: u64,
    session_id: String,
    run_id: Option<String>,
    token: CancellationToken,
}

/// Shared registry of cancellation tokens for active runs.
#[derive(Default)]
pub(crate) struct ActiveRuns {
    next_id: std::sync::atomic::AtomicU64,
    entries: Mutex<Vec<ActiveRunEntry>>,
}

impl ActiveRuns {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn register(
        self: &Arc<Self>,
        session_id: &str,
        run_id: Option<&str>,
        token: &CancellationToken,
    ) -> ActiveRunGuard {
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .saturating_add(1);
        self.entries
            .lock()
            .expect("active run registry poisoned")
            .push(ActiveRunEntry {
                id,
                session_id: session_id.to_owned(),
                run_id: run_id.map(ToOwned::to_owned),
                token: token.clone(),
            });
        ActiveRunGuard {
            registry: Arc::clone(self),
            id,
        }
    }

    pub(crate) fn cancel(&self, session_id: &str, run_id: Option<&str>) -> usize {
        let tokens: Vec<CancellationToken> = self
            .entries
            .lock()
            .expect("active run registry poisoned")
            .iter()
            .filter(|entry| entry.session_id == session_id)
            .filter(|entry| match run_id {
                Some(run_id) => entry.run_id.as_deref() == Some(run_id),
                None => true,
            })
            .map(|entry| entry.token.clone())
            .collect();
        tokens.into_iter().filter(|token| token.cancel()).count()
    }

    pub(crate) fn active_run_ids(&self, session_id: &str) -> Vec<String> {
        self.entries
            .lock()
            .expect("active run registry poisoned")
            .iter()
            .filter(|entry| entry.session_id == session_id)
            .filter_map(|entry| entry.run_id.clone())
            .collect()
    }

    fn remove(&self, id: u64) {
        self.entries
            .lock()
            .expect("active run registry poisoned")
            .retain(|entry| entry.id != id);
    }
}

/// Removes an active run registration when dropped.
pub(crate) struct ActiveRunGuard {
    registry: Arc<ActiveRuns>,
    id: u64,
}

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        self.registry.remove(self.id);
    }
}
