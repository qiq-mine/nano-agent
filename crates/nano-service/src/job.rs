//! Durable job model and typed job requests.

use nano_runtime::{ApprovalResponse, Principal, ReconcileRequest};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{ServiceError, ServiceResult};

/// Kind of job processed by a service worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    /// Run one conversation turn through `Session::send`.
    Turn,
    /// Resume/respond to a pending tool approval.
    ApprovalResponse,
    /// Cancel a pending approval or question interaction.
    Cancel,
    /// Cancel active runs for a session (all or one stable run id).
    CancelRun,
    /// Reconcile an unknown tool execution.
    Reconcile,
    /// Provision a managed environment from its bound profile.
    EnvironmentProvision,
    /// Stop a ready managed environment.
    EnvironmentStop,
}

impl JobKind {
    /// Stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Turn => "turn",
            Self::ApprovalResponse => "approval_response",
            Self::Cancel => "cancel",
            Self::CancelRun => "cancel_run",
            Self::Reconcile => "reconcile",
            Self::EnvironmentProvision => "environment_provision",
            Self::EnvironmentStop => "environment_stop",
        }
    }
}

/// Lifecycle status of a durable job.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    /// Waiting to be claimed.
    Queued,
    /// Claimed by a worker under a lease and fencing token.
    Leased,
    /// Completed successfully.
    Completed,
    /// Failed terminally.
    Failed,
    /// Cancelled by an API caller.
    Cancelled,
}

impl JobStatus {
    /// Stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Leased => "leased",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Typed request payload stored in a job.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JobRequest {
    /// Run one user turn.
    Turn {
        /// Target session id.
        session_id: String,
        /// User text.
        text: String,
        /// Stable public run identifier bound to this turn (optional for old JSON).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        /// Caller idempotency key bound to this turn (optional for old JSON).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
    },
    /// Answer a pending tool approval.
    ApprovalResponse {
        /// Target session id.
        session_id: String,
        /// Approval identifier.
        approval_id: String,
        /// Bound approval response.
        response: ApprovalResponse,
    },
    /// Cancel a pending approval or question.
    Cancel {
        /// Target session id.
        session_id: String,
        /// Pending interaction identifier.
        interaction_id: String,
    },
    /// Cancel active runs for a session.
    CancelRun {
        /// Target session id.
        session_id: String,
        /// Specific run id to cancel; omitted cancels all active runs of the session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
    },
    /// Reconcile an unknown tool execution.
    Reconcile {
        /// Target session id.
        session_id: String,
        /// Reconcile request.
        request: ReconcileRequest,
    },
    /// Provision a managed environment.
    EnvironmentProvision {
        /// Environment identifier.
        environment_id: String,
    },
    /// Stop a managed environment.
    EnvironmentStop {
        /// Environment identifier.
        environment_id: String,
    },
}

impl JobRequest {
    /// Returns the request kind.
    pub const fn kind(&self) -> JobKind {
        match self {
            Self::Turn { .. } => JobKind::Turn,
            Self::ApprovalResponse { .. } => JobKind::ApprovalResponse,
            Self::Cancel { .. } => JobKind::Cancel,
            Self::CancelRun { .. } => JobKind::CancelRun,
            Self::Reconcile { .. } => JobKind::Reconcile,
            Self::EnvironmentProvision { .. } => JobKind::EnvironmentProvision,
            Self::EnvironmentStop { .. } => JobKind::EnvironmentStop,
        }
    }

    /// Returns the bound session id for session jobs.
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Turn { session_id, .. }
            | Self::ApprovalResponse { session_id, .. }
            | Self::Cancel { session_id, .. }
            | Self::CancelRun { session_id, .. }
            | Self::Reconcile { session_id, .. } => Some(session_id),
            Self::EnvironmentProvision { .. } | Self::EnvironmentStop { .. } => None,
        }
    }

    /// Returns the bound environment id for environment jobs.
    pub fn environment_id(&self) -> Option<&str> {
        match self {
            Self::EnvironmentProvision { environment_id }
            | Self::EnvironmentStop { environment_id } => Some(environment_id),
            _ => None,
        }
    }

    /// Returns the stable run id for turn jobs.
    pub fn run_id(&self) -> Option<&str> {
        match self {
            Self::Turn { run_id, .. } => run_id.as_deref(),
            _ => None,
        }
    }

    /// Returns the caller idempotency key for turn jobs.
    pub fn idempotency_key(&self) -> Option<&str> {
        match self {
            Self::Turn {
                idempotency_key, ..
            } => idempotency_key.as_deref(),
            _ => None,
        }
    }

    /// Returns whether this request mutates a session's turn graph/checkpoint
    /// and therefore must be serialized with other session write turns.
    ///
    /// `Turn` and `ApprovalResponse` may both write graph checkpoints (an
    /// approval response resumes a paused turn). `Cancel` and `Reconcile`
    /// operate on pending/journal records and stay schedulable while a slow
    /// turn is running.
    pub const fn is_session_write(&self) -> bool {
        matches!(self, Self::Turn { .. } | Self::ApprovalResponse { .. })
    }

    /// Validates request shape before enqueueing.
    pub fn validate(&self) -> ServiceResult<()> {
        match self {
            Self::Turn {
                session_id,
                text,
                run_id,
                idempotency_key,
            } => {
                if session_id.trim().is_empty() || text.trim().is_empty() {
                    return Err(ServiceError::InvalidRequest(
                        "turn job requires non-empty session_id and text".into(),
                    ));
                }
                if run_id
                    .as_deref()
                    .is_some_and(|value| value.trim().is_empty())
                {
                    return Err(ServiceError::InvalidRequest(
                        "turn job run_id must not be empty when provided".into(),
                    ));
                }
                if idempotency_key
                    .as_deref()
                    .is_some_and(|value| value.trim().is_empty())
                {
                    return Err(ServiceError::InvalidRequest(
                        "turn job idempotency_key must not be empty when provided".into(),
                    ));
                }
            }
            Self::ApprovalResponse {
                session_id,
                approval_id,
                response,
            } => {
                if session_id.trim().is_empty() || approval_id.trim().is_empty() {
                    return Err(ServiceError::InvalidRequest(
                        "approval_response job requires session_id and approval_id".into(),
                    ));
                }
                if response.approval_id != *approval_id {
                    return Err(ServiceError::InvalidRequest(
                        "approval response approval_id does not match job approval_id".into(),
                    ));
                }
            }
            Self::Cancel {
                session_id,
                interaction_id,
            } => {
                if session_id.trim().is_empty() || interaction_id.trim().is_empty() {
                    return Err(ServiceError::InvalidRequest(
                        "cancel job requires session_id and interaction_id".into(),
                    ));
                }
            }
            Self::CancelRun { session_id, run_id } => {
                if session_id.trim().is_empty() {
                    return Err(ServiceError::InvalidRequest(
                        "cancel_run job requires non-empty session_id".into(),
                    ));
                }
                if run_id
                    .as_deref()
                    .is_some_and(|value| value.trim().is_empty())
                {
                    return Err(ServiceError::InvalidRequest(
                        "cancel_run job run_id must not be empty when provided".into(),
                    ));
                }
            }
            Self::Reconcile {
                session_id,
                request,
            } => {
                if session_id.trim().is_empty() || request.execution_id.trim().is_empty() {
                    return Err(ServiceError::InvalidRequest(
                        "reconcile job requires session_id and execution_id".into(),
                    ));
                }
                if request.actor.id == "model" {
                    return Err(ServiceError::InvalidRequest(
                        "the model cannot reconcile unknown executions".into(),
                    ));
                }
            }
            Self::EnvironmentProvision { environment_id }
            | Self::EnvironmentStop { environment_id } => {
                if environment_id.trim().is_empty() {
                    return Err(ServiceError::InvalidRequest(
                        "environment job requires environment_id".into(),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Durable job record with lease and fencing metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    /// Stable job identifier.
    pub job_id: String,
    /// Job kind (mirrors `request.kind()`).
    pub kind: JobKind,
    /// Typed request payload.
    pub request: JobRequest,
    /// Principal that submitted the job.
    pub owner: Principal,
    /// Bound session id, when a session job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Stable public run id, when this is a turn job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Caller idempotency key, when this is an idempotent turn job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Current lifecycle status.
    pub status: JobStatus,
    /// Number of claim attempts.
    pub attempts: u32,
    /// Monotonic fencing token incremented on every claim/reclaim.
    pub fencing_token: u64,
    /// Current lease owner worker id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_owner: Option<String>,
    /// Lease expiry timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_expires_at_ms: Option<u64>,
    /// Completed result payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Terminal error message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Creation timestamp.
    pub created_at_ms: u64,
    /// Last mutation timestamp.
    pub updated_at_ms: u64,
}

impl Job {
    /// Creates a queued job from a request and owner.
    pub fn new(
        job_id: impl Into<String>,
        owner: Principal,
        request: JobRequest,
        created_at_ms: u64,
    ) -> Self {
        let kind = request.kind();
        let session_id = request.session_id().map(ToOwned::to_owned);
        let run_id = request.run_id().map(ToOwned::to_owned);
        let idempotency_key = request.idempotency_key().map(ToOwned::to_owned);
        Self {
            job_id: job_id.into(),
            kind,
            request,
            owner,
            session_id,
            run_id,
            idempotency_key,
            status: JobStatus::Queued,
            attempts: 0,
            fencing_token: 0,
            lease_owner: None,
            lease_expires_at_ms: None,
            result: None,
            error: None,
            created_at_ms,
            updated_at_ms: created_at_ms,
        }
    }

    /// Marks the job leased by `worker_id` at `now_ms`.
    pub(crate) fn claim(&mut self, worker_id: &str, lease_ms: u64, now_ms: u64) {
        self.fencing_token = self.fencing_token.saturating_add(1);
        self.attempts = self.attempts.saturating_add(1);
        self.status = JobStatus::Leased;
        self.lease_owner = Some(worker_id.to_owned());
        self.lease_expires_at_ms = Some(now_ms.saturating_add(lease_ms));
        self.updated_at_ms = now_ms;
    }

    /// Returns whether this job is claimable at `now_ms`.
    pub(crate) fn claimable(&self, now_ms: u64) -> bool {
        match self.status {
            JobStatus::Queued => true,
            JobStatus::Leased => self
                .lease_expires_at_ms
                .is_some_and(|expires| expires <= now_ms),
            JobStatus::Completed | JobStatus::Failed | JobStatus::Cancelled => false,
        }
    }

    /// Returns whether this job currently holds an unexpired lease.
    pub(crate) fn has_active_lease(&self, now_ms: u64) -> bool {
        self.status == JobStatus::Leased
            && self
                .lease_expires_at_ms
                .is_none_or(|expires| expires > now_ms)
    }

    /// Returns whether this job is a session write that must be single-flight
    /// with other write jobs of the same session.
    pub fn requires_session_serialization(&self) -> bool {
        self.request.is_session_write()
    }

    pub(crate) fn verify_lease(&self, fencing_token: u64) -> ServiceResult<()> {
        if self.fencing_token != fencing_token {
            return Err(ServiceError::StaleLease {
                job_id: self.job_id.clone(),
                presented: fencing_token,
                current: self.fencing_token,
            });
        }
        if self.status != JobStatus::Leased {
            return Err(ServiceError::JobNotLeased(self.job_id.clone()));
        }
        Ok(())
    }
}
