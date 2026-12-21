//! Worker layer: claims leased jobs and executes them against runtime sessions.

use std::sync::Arc;

use nano_runtime::{Clock, SessionManager};
use serde_json::{Value, json};

use crate::environment::EnvironmentManager;
use crate::error::{ServiceError, ServiceResult};
use crate::job::{Job, JobRequest};
use crate::store::ServiceStore;

/// Default worker lease duration in milliseconds.
pub const DEFAULT_WORKER_LEASE_MS: u64 = 30_000;

/// Worker that consumes durable jobs with lease + fencing semantics.
#[derive(Clone)]
pub struct ServiceWorker {
    worker_id: String,
    store: Arc<dyn ServiceStore>,
    clock: Arc<dyn Clock>,
    sessions: SessionManager,
    environments: Option<Arc<EnvironmentManager>>,
    lease_ms: u64,
}

impl ServiceWorker {
    /// Creates a worker using `sessions` for turn/approval/cancel/reconcile jobs.
    pub fn new(
        worker_id: impl Into<String>,
        store: Arc<dyn ServiceStore>,
        clock: Arc<dyn Clock>,
        sessions: SessionManager,
    ) -> Self {
        Self {
            worker_id: worker_id.into(),
            store,
            clock,
            sessions,
            environments: None,
            lease_ms: DEFAULT_WORKER_LEASE_MS,
        }
    }

    /// Attaches an environment manager for environment jobs.
    pub fn with_environments(mut self, environments: Arc<EnvironmentManager>) -> Self {
        self.environments = Some(environments);
        self
    }

    /// Sets the job lease duration in milliseconds.
    pub fn with_lease_ms(mut self, lease_ms: u64) -> Self {
        self.lease_ms = lease_ms.max(1);
        self
    }

    /// Returns the worker id.
    pub fn worker_id(&self) -> &str {
        &self.worker_id
    }

    /// Claims and processes at most one job.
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
        match self.execute(&job).await {
            Ok(result) => {
                let completed = self
                    .store
                    .complete_job(&job.job_id, fencing_token, result, self.clock.now_ms())
                    .await?;
                Ok(Some(completed))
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
                    Err(stale @ ServiceError::StaleLease { .. }) => Err(stale),
                    Err(other) => Err(other),
                }
            }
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

    async fn execute(&self, job: &Job) -> ServiceResult<Value> {
        match &job.request {
            JobRequest::Turn { session_id, text } => {
                let session = self.sessions.open(session_id.clone());
                let state = session.send(text.clone()).await?;
                Ok(json!(state))
            }
            JobRequest::ApprovalResponse {
                session_id,
                approval_id,
                response,
            } => {
                let session = self.sessions.open(session_id.clone());
                let state = session.respond(approval_id, response.clone()).await?;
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
