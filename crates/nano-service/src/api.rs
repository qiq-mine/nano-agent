//! Service API layer: ownership checks and durable job submission.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use nano_runtime::{
    ApprovalResponse, Clock, Principal, ReconcileRequest, RuntimeProfile, SessionManager,
    derive_turn_run_id, fresh_submission_id,
};
use serde_json::{Value, json};

use crate::environment::{EnvironmentManager, ManagedEnvironment};
use crate::error::{ServiceError, ServiceResult};
use crate::job::{Job, JobRequest};
use crate::store::{IdempotencyRecord, ServiceStore, TurnJobOutcome};

const TURN_JOB_SCOPE: &str = "job:turn";

static JOB_COUNTER: AtomicU64 = AtomicU64::new(1);

fn new_job_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let counter = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        "job-{}",
        &nano_runtime::canonical::sha256_hex(format!("{nanos}:{counter}").as_bytes())[..20]
    )
}

fn turn_request_hash(session_id: &str, text: &str) -> ServiceResult<String> {
    let payload = json!({
        "v": 1,
        "kind": "turn",
        "session_id": session_id,
        "text": text,
    });
    let bytes = nano_runtime::canonical::canonical_json_bytes(&payload)?;
    Ok(nano_runtime::canonical::sha256_hex(&bytes))
}

/// API layer for submitting owned jobs and managing owned environments.
///
/// The application authenticates callers and supplies a verified
/// [`Principal`]; this service enforces session/environment ownership and
/// delegates work to durable jobs consumed by a separate worker.
#[derive(Clone)]
pub struct ServiceApi {
    store: Arc<dyn ServiceStore>,
    clock: Arc<dyn Clock>,
    environments: Option<Arc<EnvironmentManager>>,
    sessions: Option<SessionManager>,
}

impl ServiceApi {
    /// Creates an API layer over `store` and `clock`.
    pub fn new(store: Arc<dyn ServiceStore>, clock: Arc<dyn Clock>) -> Self {
        Self {
            store,
            clock,
            environments: None,
            sessions: None,
        }
    }

    /// Attaches an environment manager for environment APIs and ownership checks.
    pub fn with_environments(mut self, environments: Arc<EnvironmentManager>) -> Self {
        self.environments = Some(environments);
        self
    }

    /// Attaches a session manager for embedding/query surfaces.
    pub fn with_sessions(mut self, sessions: SessionManager) -> Self {
        self.sessions = Some(sessions);
        self
    }

    /// Returns the backing service store.
    pub fn store(&self) -> &Arc<dyn ServiceStore> {
        &self.store
    }

    /// Returns the attached session manager, when configured.
    pub fn sessions(&self) -> Option<&SessionManager> {
        self.sessions.as_ref()
    }

    /// Returns the attached environment manager, when configured.
    pub fn environments(&self) -> Option<&Arc<EnvironmentManager>> {
        self.environments.as_ref()
    }

    /// Declares the owner of a session. Re-declaring a different owner fails closed.
    pub async fn assign_session_owner(
        &self,
        session_id: &str,
        owner: Principal,
    ) -> ServiceResult<()> {
        if session_id.trim().is_empty() {
            return Err(ServiceError::InvalidRequest(
                "session_id must not be empty".into(),
            ));
        }
        self.store.put_session_owner(session_id, owner).await
    }

    /// Alias for [`Self::assign_session_owner`].
    pub async fn register_session_owner(
        &self,
        session_id: &str,
        owner: Principal,
    ) -> ServiceResult<()> {
        self.assign_session_owner(session_id, owner).await
    }

    /// Alias for [`Self::assign_session_owner`].
    pub async fn declare_session_owner(
        &self,
        session_id: &str,
        owner: Principal,
    ) -> ServiceResult<()> {
        self.assign_session_owner(session_id, owner).await
    }

    /// Returns the declared owner of a session.
    pub async fn session_owner(&self, session_id: &str) -> ServiceResult<Option<Principal>> {
        self.store.get_session_owner(session_id).await
    }

    /// Verifies that `principal` owns `session_id`.
    pub async fn require_owner(
        &self,
        principal: &Principal,
        session_id: &str,
    ) -> ServiceResult<()> {
        match self.store.get_session_owner(session_id).await? {
            Some(owner) if owner.id == principal.id => Ok(()),
            Some(owner) => Err(ServiceError::OwnershipDenied(format!(
                "session `{session_id}` is owned by `{}`, not `{}`",
                owner.id, principal.id
            ))),
            None => Err(ServiceError::OwnershipDenied(format!(
                "session `{session_id}` has no declared owner"
            ))),
        }
    }

    async fn enqueue(&self, owner: Principal, request: JobRequest) -> ServiceResult<Job> {
        request.validate()?;
        let now_ms = self.clock.now_ms();
        let job = Job::new(new_job_id(), owner, request, now_ms);
        self.store.put_job(job.clone()).await?;
        Ok(job)
    }

    /// Enqueues a turn execution job for `session_id`.
    ///
    /// This legacy entrypoint has no caller idempotency key: every call
    /// creates a new job and a fresh run id equal to the turn submission id.
    pub async fn submit_turn(
        &self,
        principal: &Principal,
        session_id: &str,
        text: impl Into<String>,
    ) -> ServiceResult<Job> {
        self.submit_turn_with_identity(principal, session_id, text, None, None)
            .await
    }

    /// Enqueues a turn with an optional caller idempotency key and run id.
    ///
    /// - Repeating the same `idempotency_key` with the same session/text
    ///   returns the original job without enqueueing a duplicate.
    /// - Reusing the key with a different request returns
    ///   [`ServiceError::IdempotencyConflict`].
    /// - Reusing a `run_id` for a different submission returns
    ///   [`ServiceError::RunConflict`].
    /// - A key without `run_id` derives a stable run id scoped to the job
    ///   entrypoint, owner, and session; different keys never merge.
    pub async fn submit_turn_with_identity(
        &self,
        principal: &Principal,
        session_id: &str,
        text: impl Into<String>,
        idempotency_key: Option<&str>,
        run_id: Option<&str>,
    ) -> ServiceResult<Job> {
        if idempotency_key.is_some_and(|value| value.trim().is_empty()) {
            return Err(ServiceError::InvalidRequest(
                "idempotency_key must not be empty when provided".into(),
            ));
        }
        if run_id.is_some_and(|value| value.trim().is_empty()) {
            return Err(ServiceError::InvalidRequest(
                "run_id must not be empty when provided".into(),
            ));
        }
        self.require_owner(principal, session_id).await?;
        let text = text.into();
        let now_ms = self.clock.now_ms();
        let request_hash = turn_request_hash(session_id, &text)?;
        let idempotency_key = idempotency_key.map(ToOwned::to_owned);
        let run_id = match run_id {
            Some(run_id) => run_id.to_owned(),
            None => match idempotency_key.as_deref() {
                Some(key) => derive_turn_run_id(TURN_JOB_SCOPE, &principal.id, session_id, key),
                None => fresh_submission_id(session_id, now_ms),
            },
        };
        let job = Job::new(
            new_job_id(),
            principal.clone(),
            JobRequest::Turn {
                session_id: session_id.to_owned(),
                text,
                run_id: Some(run_id.clone()),
                idempotency_key: idempotency_key.clone(),
            },
            now_ms,
        );
        job.request.validate()?;
        let record = IdempotencyRecord {
            scope: TURN_JOB_SCOPE.to_owned(),
            owner_id: principal.id.clone(),
            session_id: session_id.to_owned(),
            idempotency_key,
            request_hash,
            run_id,
            job_id: Some(job.job_id.clone()),
            response: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        match self.store.create_turn_job(job, record).await? {
            TurnJobOutcome::Created(job) | TurnJobOutcome::Existing(job) => Ok(job),
        }
    }

    /// Convenience wrapper for idempotent turn submission with a key only.
    pub async fn submit_turn_idempotent(
        &self,
        principal: &Principal,
        session_id: &str,
        text: impl Into<String>,
        idempotency_key: &str,
    ) -> ServiceResult<Job> {
        self.submit_turn_with_identity(principal, session_id, text, Some(idempotency_key), None)
            .await
    }

    /// Enqueues an approval response job for `session_id`.
    pub async fn submit_approval_response(
        &self,
        principal: &Principal,
        session_id: &str,
        approval_id: &str,
        mut response: ApprovalResponse,
    ) -> ServiceResult<Job> {
        self.require_owner(principal, session_id).await?;
        response.approval_id = approval_id.to_owned();
        self.enqueue(
            principal.clone(),
            JobRequest::ApprovalResponse {
                session_id: session_id.to_owned(),
                approval_id: approval_id.to_owned(),
                response,
            },
        )
        .await
    }

    /// Enqueues a cancel job for a pending approval/question interaction.
    pub async fn submit_cancel(
        &self,
        principal: &Principal,
        session_id: &str,
        interaction_id: &str,
    ) -> ServiceResult<Job> {
        self.require_owner(principal, session_id).await?;
        self.enqueue(
            principal.clone(),
            JobRequest::Cancel {
                session_id: session_id.to_owned(),
                interaction_id: interaction_id.to_owned(),
            },
        )
        .await
    }

    /// Enqueues a job that cancels active runs for `session_id`.
    ///
    /// `run_id = Some(..)` cancels only that stable run id; `None` cancels all
    /// active runs currently registered for the session. The job is not a
    /// session write and is not blocked by an in-flight turn.
    pub async fn submit_cancel_run(
        &self,
        principal: &Principal,
        session_id: &str,
        run_id: Option<&str>,
    ) -> ServiceResult<Job> {
        self.require_owner(principal, session_id).await?;
        if run_id.is_some_and(|value| value.trim().is_empty()) {
            return Err(ServiceError::InvalidRequest(
                "run_id must not be empty when provided".into(),
            ));
        }
        self.enqueue(
            principal.clone(),
            JobRequest::CancelRun {
                session_id: session_id.to_owned(),
                run_id: run_id.map(ToOwned::to_owned),
            },
        )
        .await
    }

    /// Enqueues an unknown-outcome reconcile job, binding the actor to the verified principal.
    pub async fn submit_reconcile(
        &self,
        principal: &Principal,
        session_id: &str,
        mut request: ReconcileRequest,
    ) -> ServiceResult<Job> {
        self.require_owner(principal, session_id).await?;
        if request.actor.id == "model" {
            return Err(ServiceError::InvalidRequest(
                "the model cannot reconcile unknown executions".into(),
            ));
        }
        request.actor = principal.clone();
        self.enqueue(
            principal.clone(),
            JobRequest::Reconcile {
                session_id: session_id.to_owned(),
                request,
            },
        )
        .await
    }

    /// Binds a profile into an owned environment.
    pub async fn create_environment(
        &self,
        principal: &Principal,
        profile: RuntimeProfile,
    ) -> ServiceResult<ManagedEnvironment> {
        let environments = self.environments.as_ref().ok_or_else(|| {
            ServiceError::InvalidRequest("environment manager is not configured".into())
        })?;
        environments
            .create_environment(profile, Some(principal.clone()))
            .await
    }

    /// Declares an owner for an unowned environment.
    pub async fn assign_environment_owner(
        &self,
        principal: &Principal,
        environment_id: &str,
    ) -> ServiceResult<ManagedEnvironment> {
        let environments = self.environments.as_ref().ok_or_else(|| {
            ServiceError::InvalidRequest("environment manager is not configured".into())
        })?;
        environments
            .assign_owner(environment_id, principal.clone())
            .await
    }

    /// Lists environments owned by `principal`.
    pub async fn list_environments(
        &self,
        principal: &Principal,
    ) -> ServiceResult<Vec<ManagedEnvironment>> {
        let environments = self.environments.as_ref().ok_or_else(|| {
            ServiceError::InvalidRequest("environment manager is not configured".into())
        })?;
        let all = environments.list_environments().await?;
        Ok(all
            .into_iter()
            .filter(|environment| {
                environment
                    .owner
                    .as_ref()
                    .is_some_and(|owner| owner.id == principal.id)
            })
            .collect())
    }

    /// Enqueues an environment provision job after verifying ownership.
    pub async fn submit_environment_provision(
        &self,
        principal: &Principal,
        environment_id: &str,
    ) -> ServiceResult<Job> {
        let environments = self.environments.as_ref().ok_or_else(|| {
            ServiceError::InvalidRequest("environment manager is not configured".into())
        })?;
        environments
            .require_owner(principal, environment_id)
            .await?;
        self.enqueue(
            principal.clone(),
            JobRequest::EnvironmentProvision {
                environment_id: environment_id.to_owned(),
            },
        )
        .await
    }

    /// Enqueues an environment stop job after verifying ownership.
    pub async fn submit_environment_stop(
        &self,
        principal: &Principal,
        environment_id: &str,
    ) -> ServiceResult<Job> {
        let environments = self.environments.as_ref().ok_or_else(|| {
            ServiceError::InvalidRequest("environment manager is not configured".into())
        })?;
        environments
            .require_owner(principal, environment_id)
            .await?;
        self.enqueue(
            principal.clone(),
            JobRequest::EnvironmentStop {
                environment_id: environment_id.to_owned(),
            },
        )
        .await
    }

    /// Returns a job if it belongs to `principal`.
    pub async fn job(&self, principal: &Principal, job_id: &str) -> ServiceResult<Option<Job>> {
        let Some(job) = self.store.get_job(job_id).await? else {
            return Ok(None);
        };
        if job.owner.id != principal.id {
            return Err(ServiceError::OwnershipDenied(format!(
                "job `{job_id}` is owned by `{}`, not `{}`",
                job.owner.id, principal.id
            )));
        }
        Ok(Some(job))
    }

    /// Lists jobs bound to an owned session.
    pub async fn list_session_jobs(
        &self,
        principal: &Principal,
        session_id: &str,
    ) -> ServiceResult<Vec<Job>> {
        self.require_owner(principal, session_id).await?;
        Ok(self
            .store
            .list_jobs()
            .await?
            .into_iter()
            .filter(|job| job.session_id.as_deref() == Some(session_id))
            .collect())
    }

    /// Lists all jobs (admin/application surface).
    pub async fn list_jobs(&self) -> ServiceResult<Vec<Job>> {
        self.store.list_jobs().await
    }

    /// Enqueues an approval response (alias with explicit response field binding).
    pub async fn enqueue_turn(
        &self,
        principal: &Principal,
        session_id: &str,
        text: impl Into<String>,
    ) -> ServiceResult<Job> {
        self.submit_turn(principal, session_id, text).await
    }

    /// Returns a JSON-friendly snapshot of a job result.
    pub fn result_json(result: Option<&Value>) -> Value {
        result.cloned().unwrap_or(Value::Null)
    }
}
