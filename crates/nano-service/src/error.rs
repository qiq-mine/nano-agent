//! Error type for the service layer.

use nano_types::GraphError;
use thiserror::Error;

/// Result alias used by `nano-service`.
pub type ServiceResult<T> = std::result::Result<T, ServiceError>;

/// Errors returned by the service API, workers, stores, and environment manager.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ServiceError {
    /// A caller is not the declared owner of the session or environment.
    #[error("ownership denied: {0}")]
    OwnershipDenied(String),
    /// A job id was not found.
    #[error("job not found: {0}")]
    JobNotFound(String),
    /// A job completion/failure/renewal used a stale leasing fence.
    #[error("stale lease for job `{job_id}`: presented fence {presented}, current fence {current}")]
    StaleLease {
        /// Job identifier.
        job_id: String,
        /// Fence token presented by the worker.
        presented: u64,
        /// Current fence token stored on the job.
        current: u64,
    },
    /// A job is not currently leased.
    #[error("job is not leased: {0}")]
    JobNotLeased(String),
    /// An environment id was not found.
    #[error("environment not found: {0}")]
    EnvironmentNotFound(String),
    /// Another active lease owns an environment.
    #[error("environment lease conflict: {0}")]
    EnvironmentLeaseConflict(String),
    /// The environment is not ready and isolated for sandbox execution.
    #[error("environment is not ready for sandbox execution: {0}")]
    EnvironmentNotReady(String),
    /// Invalid service request or payload.
    #[error("invalid service request: {0}")]
    InvalidRequest(String),
    /// Storage backend error.
    #[error("service storage error: {0}")]
    Storage(String),
    /// A caller idempotency key was reused with a different request payload.
    #[error("idempotency conflict: {0}")]
    IdempotencyConflict(String),
    /// A run identifier was reused by a different submission or request.
    #[error("run conflict: {0}")]
    RunConflict(String),
    /// An idempotent request is still executing and has no stored result yet.
    #[error("idempotency in progress: {0}")]
    IdempotencyInProgress(String),
    /// A duplicate stream request cannot be replayed without durable events.
    #[error("idempotency replay unavailable: {0}")]
    IdempotencyReplayUnavailable(String),
    /// Runtime/session error.
    #[error("runtime error: {0}")]
    Runtime(String),
    /// Environment provisioner error.
    #[error("environment error: {0}")]
    Environment(String),
}

impl From<GraphError> for ServiceError {
    fn from(error: GraphError) -> Self {
        match error {
            GraphError::IdempotencyConflict(message) => Self::IdempotencyConflict(message),
            GraphError::RunConflict(message) => Self::RunConflict(message),
            GraphError::IdempotencyInProgress(message) => Self::IdempotencyInProgress(message),
            GraphError::IdempotencyReplayUnavailable(message) => {
                Self::IdempotencyReplayUnavailable(message)
            }
            other => Self::Runtime(other.to_string()),
        }
    }
}

impl From<serde_json::Error> for ServiceError {
    fn from(error: serde_json::Error) -> Self {
        Self::Storage(error.to_string())
    }
}

impl From<ServiceError> for GraphError {
    fn from(error: ServiceError) -> Self {
        match error {
            ServiceError::OwnershipDenied(message) | ServiceError::InvalidRequest(message) => {
                GraphError::PolicyDenied(message)
            }
            ServiceError::EnvironmentNotReady(message) => GraphError::InvalidGraph(message),
            ServiceError::EnvironmentLeaseConflict(message) => GraphError::InvalidPolicy(message),
            ServiceError::IdempotencyConflict(message) => GraphError::IdempotencyConflict(message),
            ServiceError::RunConflict(message) => GraphError::RunConflict(message),
            ServiceError::IdempotencyInProgress(message) => {
                GraphError::IdempotencyInProgress(message)
            }
            ServiceError::IdempotencyReplayUnavailable(message) => {
                GraphError::IdempotencyReplayUnavailable(message)
            }
            other => GraphError::Internal(other.to_string()),
        }
    }
}
