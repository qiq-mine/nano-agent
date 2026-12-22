//! Service layer for `nano-agent`: API/worker separation, durable leased jobs,
//! ownership checks, and managed environment lifecycle.
//!
//! The application authenticates callers and supplies a verified
//! [`nano_runtime::Principal`] plus session/environment ownership declarations.
//! [`ServiceApi`] enqueues durable jobs after verifying ownership; a separate
//! [`ServiceWorker`] claims leased jobs with fencing tokens and executes them
//! through [`nano_runtime::SessionManager`] and [`EnvironmentManager`].

#![warn(missing_docs)]

mod api;
mod environment;
mod error;
pub mod http;
mod job;
mod store;
mod worker;

pub use api::ServiceApi;
pub use environment::{EnvironmentManager, ManagedEnvironment};
pub use error::{ServiceError, ServiceResult};
pub use http::{HttpApi, HttpServer};
pub use job::{Job, JobKind, JobRequest, JobStatus};
pub use store::{
    IdempotencyClaim, IdempotencyRecord, MemoryServiceStore, PostgresServiceStore, ServiceStore,
    TurnJobOutcome,
};
pub use worker::{DEFAULT_WORKER_LEASE_MS, LeaseLost, ServiceWorker};

/// Alias for [`ServiceApi`].
pub type ApiService = ServiceApi;
/// Alias for [`ServiceWorker`].
pub type Worker = ServiceWorker;
/// Alias for [`ServiceApi`].
pub type Service = ServiceApi;
