//! Worker layer: claims leased jobs and executes them against runtime sessions.

use std::sync::Arc;
use std::time::Duration;

use nano_runtime::{Clock, ContentSource, SessionManager, TurnIdentity};
use nano_stream::CancellationToken;
use serde_json::{Value, json};
use tokio::sync::{broadcast, oneshot};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::environment::EnvironmentManager;
use crate::error::{ServiceError, ServiceResult};
use crate::job::{Job, JobRequest};
use crate::store::ServiceStore;

/// Default worker lease duration in milliseconds.
pub const DEFAULT_WORKER_LEASE_MS: u64 = 30_000;

/// Default broadcast capacity for [`LeaseLost`] notifications.
const LEASE_LOST_CHANNEL_CAPACITY: usize = 64;

/// Notification emitted when a worker's active job lease is fenced away or
/// otherwise lost before the worker could complete the job.
///
/// Subscribe with [`ServiceWorker::subscribe_lease_lost`]. The same condition
/// makes `complete_job`/`fail_job`/`renew_job_lease` return
/// [`ServiceError::StaleLease`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseLost {
    /// Job whose lease was lost.
    pub job_id: String,
    /// Worker id that held the stale lease.
    pub worker_id: String,
    /// Fencing token presented by the stale worker.
    pub fencing_token: u64,
    /// Human-readable reason for the invalidation.
    pub reason: String,
}

/// Worker that consumes durable jobs with lease + fencing semantics.
#[derive(Clone)]
pub struct ServiceWorker {
    worker_id: String,
    store: Arc<dyn ServiceStore>,
    clock: Arc<dyn Clock>,
    sessions: SessionManager,
    environments: Option<Arc<EnvironmentManager>>,
    lease_ms: u64,
    heartbeat_interval_ms: Option<u64>,
    lease_lost_tx: broadcast::Sender<LeaseLost>,
}

impl ServiceWorker {
    /// Creates a worker using `sessions` for turn/approval/cancel/reconcile jobs.
    pub fn new(
        worker_id: impl Into<String>,
        store: Arc<dyn ServiceStore>,
        clock: Arc<dyn Clock>,
        sessions: SessionManager,
    ) -> Self {
        let (lease_lost_tx, _) = broadcast::channel(LEASE_LOST_CHANNEL_CAPACITY);
        Self {
            worker_id: worker_id.into(),
            store,
            clock,
            sessions,
            environments: None,
            lease_ms: DEFAULT_WORKER_LEASE_MS,
            heartbeat_interval_ms: None,
            lease_lost_tx,
        }
    }

    /// Attaches an environment manager for environment jobs.
    pub fn with_environments(mut self, environments: Arc<EnvironmentManager>) -> Self {
        self.environments = Some(environments);
        self
    }

    /// Sets the job lease duration in milliseconds.
    ///
    /// The default heartbeat interval is derived as `lease_ms / 3` (at least
    /// 1 ms) so leases are renewed before expiry while a job is running.
    pub fn with_lease_ms(mut self, lease_ms: u64) -> Self {
        self.lease_ms = lease_ms.max(1);
        self
    }

    /// Sets an explicit background lease-renewal interval in milliseconds.
    ///
    /// Prefer an interval well below [`Self::lease_ms`]. Tests can use a short
    /// interval together with a controllable clock and real waits.
    pub fn with_heartbeat_interval_ms(mut self, interval_ms: u64) -> Self {
        self.heartbeat_interval_ms = Some(interval_ms.max(1));
        self
    }

    /// Returns the configured job lease duration in milliseconds.
    pub fn lease_ms(&self) -> u64 {
        self.lease_ms
    }

    /// Returns the effective background heartbeat interval in milliseconds.
    pub fn heartbeat_interval_ms(&self) -> u64 {
        self.heartbeat_interval_ms
            .unwrap_or_else(|| (self.lease_ms / 3).max(1))
    }

    /// Subscribes to [`LeaseLost`] notifications for jobs processed by this
    /// worker (including clones sharing the same worker id/event channel).
    pub fn subscribe_lease_lost(&self) -> broadcast::Receiver<LeaseLost> {
        self.lease_lost_tx.subscribe()
    }

    /// Returns the worker id.
    pub fn worker_id(&self) -> &str {
        &self.worker_id
    }

    /// Claims and processes at most one job.
    ///
    /// While the job executes, a background heartbeat renews its lease. The
    /// heartbeat stops before completion/failure is committed and is aborted
    /// if this future is dropped. If the lease is fenced away, the heartbeat
    /// emits [`LeaseLost`] and the final completion/failure attempt returns
    /// [`ServiceError::StaleLease`].
    pub async fn process_next_job(&self) -> ServiceResult<Option<Job>> {
        let now_ms = self.clock.now_ms();
        let Some(job) = self
            .store
            .claim_job(&self.worker_id, self.lease_ms, now_ms)
            .await?
        else {
            return Ok(None);
        };
        let fencing_token = job.fencing_token;
        let cancel_token = CancellationToken::new();
        let monitor = self.spawn_lease_heartbeat(&job, cancel_token.clone());
        let execution_result = self.execute(&job, &cancel_token).await;
        let heartbeat_lost = monitor.stop().await;
        match execution_result {
            Ok(result) => {
                match self
                    .store
                    .complete_job(&job.job_id, fencing_token, result, self.clock.now_ms())
                    .await
                {
                    Ok(completed) => Ok(Some(completed)),
                    Err(error) => {
                        self.maybe_notify_lease_lost(
                            &job,
                            fencing_token,
                            &error,
                            heartbeat_lost.is_none(),
                        );
                        Err(error)
                    }
                }
            }
            Err(error) => {
                let error_text = error.to_string();
                match self
                    .store
                    .fail_job(
                        &job.job_id,
                        fencing_token,
                        error_text,
                        false,
                        self.clock.now_ms(),
                    )
                    .await
                {
                    Ok(failed) => Ok(Some(failed)),
                    Err(error) => {
                        self.maybe_notify_lease_lost(
                            &job,
                            fencing_token,
                            &error,
                            heartbeat_lost.is_none(),
                        );
                        Err(error)
                    }
                }
            }
        }
    }

    fn spawn_lease_heartbeat(&self, job: &Job, cancel_token: CancellationToken) -> LeaseMonitor {
        let (stop_tx, stop_rx) = oneshot::channel();
        let store = Arc::clone(&self.store);
        let clock = Arc::clone(&self.clock);
        let lease_lost_tx = self.lease_lost_tx.clone();
        let worker_id = self.worker_id.clone();
        let job_id = job.job_id.clone();
        let fencing_token = job.fencing_token;
        let lease_ms = self.lease_ms;
        let interval_ms = self.heartbeat_interval_ms();
        let handle = tokio::spawn(async move {
            let mut stop_rx = stop_rx;
            let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            // The first interval tick is immediate; consume it so renewal
            // waits one full heartbeat interval after claim.
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = &mut stop_rx => return None,
                    _ = ticker.tick() => {
                        match store
                            .renew_job_lease(
                                &job_id,
                                fencing_token,
                                lease_ms,
                                clock.now_ms(),
                            )
                            .await
                        {
                            Ok(_) => {}
                            Err(error) => {
                                if let Some(lost) = lease_lost_from_error(
                                    &job_id,
                                    &worker_id,
                                    fencing_token,
                                    &error,
                                ) {
                                    // Stale lease: stop graph/model/tool work and
                                    // prevent new side effects before notifying.
                                    cancel_token.cancel();
                                    let _ = lease_lost_tx.send(lost.clone());
                                    return Some(lost);
                                }
                            }
                        }
                    }
                }
            }
        });
        LeaseMonitor {
            stop_tx: Some(stop_tx),
            handle: Some(handle),
        }
    }

    fn maybe_notify_lease_lost(
        &self,
        job: &Job,
        fencing_token: u64,
        error: &ServiceError,
        notify: bool,
    ) {
        if !notify {
            return;
        }
        if let Some(lost) =
            lease_lost_from_error(&job.job_id, &self.worker_id, fencing_token, error)
        {
            let _ = self.lease_lost_tx.send(lost);
        }
    }

    /// Processes up to `max_jobs` available jobs.
    pub async fn process_available(&self, max_jobs: usize) -> ServiceResult<Vec<Job>> {
        let mut processed = Vec::new();
        for _ in 0..max_jobs {
            match self.process_next_job().await? {
                Some(job) => processed.push(job),
                None => break,
            }
        }
        Ok(processed)
    }

    async fn execute(&self, job: &Job, cancel_token: &CancellationToken) -> ServiceResult<Value> {
        match &job.request {
            JobRequest::Turn {
                session_id,
                text,
                run_id,
                idempotency_key,
            } => {
                let session = self.sessions.open(session_id.clone());
                let mut identity = TurnIdentity::new();
                if let Some(run_id) = run_id.clone().or_else(|| job.run_id.clone()) {
                    identity = identity.with_run_id(run_id);
                }
                if let Some(key) = idempotency_key
                    .clone()
                    .or_else(|| job.idempotency_key.clone())
                {
                    identity = identity.with_idempotency_key(key);
                }
                let handle = session
                    .start_send_with_identity_from_with_cancel(
                        text.clone(),
                        identity,
                        ContentSource::User,
                        cancel_token.clone(),
                    )
                    .await?;
                let state = handle.wait().await.into_result()?;
                Ok(json!(state))
            }
            JobRequest::ApprovalResponse {
                session_id,
                approval_id,
                response,
            } => {
                let session = self.sessions.open(session_id.clone());
                let state = session
                    .respond_with_cancel(approval_id, response.clone(), cancel_token.clone())
                    .await?;
                Ok(json!(state))
            }
            JobRequest::Cancel {
                session_id,
                interaction_id,
            } => {
                let session = self.sessions.open(session_id.clone());
                session.cancel_interaction(interaction_id).await?;
                Ok(json!({ "cancelled": interaction_id }))
            }
            JobRequest::CancelRun { session_id, run_id } => {
                let session = self.sessions.open(session_id.clone());
                let cancelled_runs = session.cancel_active_runs(run_id.as_deref());
                Ok(json!({
                    "cancelled_runs": cancelled_runs,
                    "run_id": run_id,
                }))
            }
            JobRequest::Reconcile {
                session_id,
                request,
            } => {
                let session = self.sessions.open(session_id.clone());
                let record = session.reconcile(request.clone()).await?;
                Ok(json!(record))
            }
            JobRequest::EnvironmentProvision { environment_id } => {
                let environments = self.environments.as_ref().ok_or_else(|| {
                    ServiceError::InvalidRequest(
                        "worker has no environment manager configured".into(),
                    )
                })?;
                let environment = environments
                    .provision_environment(environment_id, &self.worker_id, self.lease_ms)
                    .await?;
                Ok(json!(environment))
            }
            JobRequest::EnvironmentStop { environment_id } => {
                let environments = self.environments.as_ref().ok_or_else(|| {
                    ServiceError::InvalidRequest(
                        "worker has no environment manager configured".into(),
                    )
                })?;
                let environment = environments
                    .stop_environment(environment_id, &self.worker_id, self.lease_ms)
                    .await?;
                Ok(json!(environment))
            }
        }
    }
}

struct LeaseMonitor {
    stop_tx: Option<oneshot::Sender<()>>,
    handle: Option<JoinHandle<Option<LeaseLost>>>,
}

impl LeaseMonitor {
    async fn stop(mut self) -> Option<LeaseLost> {
        if let Some(stop_tx) = self.stop_tx.take() {
            let _ = stop_tx.send(());
        }
        match self.handle.take() {
            Some(handle) => handle.await.ok().flatten(),
            None => None,
        }
    }
}

impl Drop for LeaseMonitor {
    fn drop(&mut self) {
        if let Some(stop_tx) = self.stop_tx.take() {
            let _ = stop_tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

fn lease_lost_from_error(
    job_id: &str,
    worker_id: &str,
    fencing_token: u64,
    error: &ServiceError,
) -> Option<LeaseLost> {
    match error {
        ServiceError::StaleLease {
            job_id: stale_job_id,
            presented,
            current,
        } => Some(LeaseLost {
            job_id: stale_job_id.clone(),
            worker_id: worker_id.to_owned(),
            fencing_token: *presented,
            reason: format!(
                "lease for job `{job_id}` was fenced by token {current} (presented {fencing_token})"
            ),
        }),
        ServiceError::JobNotLeased(job_id) => Some(LeaseLost {
            job_id: job_id.clone(),
            worker_id: worker_id.to_owned(),
            fencing_token,
            reason: format!("job `{job_id}` is no longer leased"),
        }),
        _ => None,
    }
}
