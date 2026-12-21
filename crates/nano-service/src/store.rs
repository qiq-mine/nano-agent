//! Durable service storage: leased jobs, session owners, and managed environments.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nano_runtime::Principal;
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;
use tokio_postgres::{Client, NoTls};

use crate::environment::ManagedEnvironment;
use crate::error::{ServiceError, ServiceResult};
use crate::job::{Job, JobStatus};

/// Persistence boundary for the service layer.
///
/// Memory and Postgres implementations store the same job/owner/environment
/// model. Postgres uses the same database connection conventions as the
/// runtime execution store and creates `nano_agent_jobs`,
/// `nano_agent_session_owners`, and `nano_agent_environments`.
#[async_trait]
pub trait ServiceStore: Send + Sync {
    /// Inserts or replaces a job.
    async fn put_job(&self, job: Job) -> ServiceResult<()>;
    /// Returns a job by id.
    async fn get_job(&self, job_id: &str) -> ServiceResult<Option<Job>>;
    /// Lists all jobs in creation order.
    async fn list_jobs(&self) -> ServiceResult<Vec<Job>>;
    /// Atomically claims the next queued or lease-expired job.
    async fn claim_job(
        &self,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> ServiceResult<Option<Job>>;
    /// Completes a leased job if the fencing token matches.
    async fn complete_job(
        &self,
        job_id: &str,
        fencing_token: u64,
        result: Value,
        now_ms: u64,
    ) -> ServiceResult<Job>;
    /// Fails a leased job if the fencing token matches; `retryable` requeues it.
    async fn fail_job(
        &self,
        job_id: &str,
        fencing_token: u64,
        error: String,
        retryable: bool,
        now_ms: u64,
    ) -> ServiceResult<Job>;
    /// Renews a leased job lease if the fencing token matches.
    async fn renew_job_lease(
        &self,
        job_id: &str,
        fencing_token: u64,
        lease_ms: u64,
        now_ms: u64,
    ) -> ServiceResult<Job>;
    /// Declares the owner of a session; a different existing owner is rejected.
    async fn put_session_owner(&self, session_id: &str, owner: Principal) -> ServiceResult<()>;
    /// Returns the declared session owner.
    async fn get_session_owner(&self, session_id: &str) -> ServiceResult<Option<Principal>>;
    /// Lists declared session owners.
    async fn list_session_owners(&self) -> ServiceResult<Vec<(String, Principal)>>;
    /// Inserts or replaces a managed environment.
    async fn put_managed_environment(&self, environment: ManagedEnvironment) -> ServiceResult<()>;
    /// Returns a managed environment by id.
    async fn get_managed_environment(
        &self,
        environment_id: &str,
    ) -> ServiceResult<Option<ManagedEnvironment>>;
    /// Lists managed environments.
    async fn list_managed_environments(&self) -> ServiceResult<Vec<ManagedEnvironment>>;
}

/// In-memory service store used for tests and single-process deployments.
#[derive(Clone, Default)]
pub struct MemoryServiceStore {
    inner: Arc<Mutex<MemoryServiceState>>,
}

#[derive(Clone, Default)]
struct MemoryServiceState {
    jobs: BTreeMap<String, Job>,
    owners: BTreeMap<String, Principal>,
    environments: BTreeMap<String, ManagedEnvironment>,
}

impl MemoryServiceStore {
    /// Creates an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> ServiceResult<std::sync::MutexGuard<'_, MemoryServiceState>> {
        self.inner
            .lock()
            .map_err(|_| ServiceError::Storage("service store mutex poisoned".into()))
    }
}

#[async_trait]
impl ServiceStore for MemoryServiceStore {
    async fn put_job(&self, job: Job) -> ServiceResult<()> {
        let mut state = self.lock()?;
        state.jobs.insert(job.job_id.clone(), job);
        Ok(())
    }

    async fn get_job(&self, job_id: &str) -> ServiceResult<Option<Job>> {
        let state = self.lock()?;
        Ok(state.jobs.get(job_id).cloned())
    }

    async fn list_jobs(&self) -> ServiceResult<Vec<Job>> {
        let state = self.lock()?;
        let mut jobs: Vec<Job> = state.jobs.values().cloned().collect();
        jobs.sort_by(|left, right| {
            left.created_at_ms
                .cmp(&right.created_at_ms)
                .then_with(|| left.job_id.cmp(&right.job_id))
        });
        Ok(jobs)
    }

    async fn claim_job(
        &self,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> ServiceResult<Option<Job>> {
        let mut state = self.lock()?;
        let candidate = state
            .jobs
            .values()
            .filter(|job| job.claimable(now_ms))
            .min_by(|left, right| {
                left.created_at_ms
                    .cmp(&right.created_at_ms)
                    .then_with(|| left.job_id.cmp(&right.job_id))
            })
            .map(|job| job.job_id.clone());
        let Some(job_id) = candidate else {
            return Ok(None);
        };
        let job = state
            .jobs
            .get_mut(&job_id)
            .ok_or_else(|| ServiceError::JobNotFound(job_id.clone()))?;
        job.claim(worker_id, lease_ms, now_ms);
        Ok(Some(job.clone()))
    }

    async fn complete_job(
        &self,
        job_id: &str,
        fencing_token: u64,
        result: Value,
        now_ms: u64,
    ) -> ServiceResult<Job> {
        let mut state = self.lock()?;
        let job = state
            .jobs
            .get_mut(job_id)
            .ok_or_else(|| ServiceError::JobNotFound(job_id.to_owned()))?;
        job.verify_lease(fencing_token)?;
        job.status = JobStatus::Completed;
        job.result = Some(result);
        job.error = None;
        job.lease_owner = None;
        job.lease_expires_at_ms = None;
        job.updated_at_ms = now_ms;
        Ok(job.clone())
    }

    async fn fail_job(
        &self,
        job_id: &str,
        fencing_token: u64,
        error: String,
        retryable: bool,
        now_ms: u64,
    ) -> ServiceResult<Job> {
        let mut state = self.lock()?;
        let job = state
            .jobs
            .get_mut(job_id)
            .ok_or_else(|| ServiceError::JobNotFound(job_id.to_owned()))?;
        job.verify_lease(fencing_token)?;
        job.status = if retryable {
            JobStatus::Queued
        } else {
            JobStatus::Failed
        };
        job.error = Some(error);
        job.lease_owner = None;
        job.lease_expires_at_ms = None;
        job.updated_at_ms = now_ms;
        Ok(job.clone())
    }

    async fn renew_job_lease(
        &self,
        job_id: &str,
        fencing_token: u64,
        lease_ms: u64,
        now_ms: u64,
    ) -> ServiceResult<Job> {
        let mut state = self.lock()?;
        let job = state
            .jobs
            .get_mut(job_id)
            .ok_or_else(|| ServiceError::JobNotFound(job_id.to_owned()))?;
        job.verify_lease(fencing_token)?;
        job.lease_expires_at_ms = Some(now_ms.saturating_add(lease_ms));
        job.updated_at_ms = now_ms;
        Ok(job.clone())
    }

    async fn put_session_owner(&self, session_id: &str, owner: Principal) -> ServiceResult<()> {
        let mut state = self.lock()?;
        if let Some(existing) = state.owners.get(session_id)
            && existing.id != owner.id
        {
            return Err(ServiceError::OwnershipDenied(format!(
                "session `{session_id}` is owned by `{}`",
                existing.id
            )));
        }
        state.owners.insert(session_id.to_owned(), owner);
        Ok(())
    }

    async fn get_session_owner(&self, session_id: &str) -> ServiceResult<Option<Principal>> {
        let state = self.lock()?;
        Ok(state.owners.get(session_id).cloned())
    }

    async fn list_session_owners(&self) -> ServiceResult<Vec<(String, Principal)>> {
        let state = self.lock()?;
        Ok(state
            .owners
            .iter()
            .map(|(session_id, owner)| (session_id.clone(), owner.clone()))
            .collect())
    }

    async fn put_managed_environment(&self, environment: ManagedEnvironment) -> ServiceResult<()> {
        let mut state = self.lock()?;
        state
            .environments
            .insert(environment.environment_id().to_owned(), environment);
        Ok(())
    }

    async fn get_managed_environment(
        &self,
        environment_id: &str,
    ) -> ServiceResult<Option<ManagedEnvironment>> {
        let state = self.lock()?;
        Ok(state.environments.get(environment_id).cloned())
    }

    async fn list_managed_environments(&self) -> ServiceResult<Vec<ManagedEnvironment>> {
        let state = self.lock()?;
        Ok(state.environments.values().cloned().collect())
    }
}

const POSTGRES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS nano_agent_jobs (
    job_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    lease_expires_at_ms BIGINT,
    payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS nano_agent_jobs_claimable
    ON nano_agent_jobs (status, lease_expires_at_ms, created_at_ms);

CREATE TABLE IF NOT EXISTS nano_agent_session_owners (
    session_id TEXT PRIMARY KEY,
    payload TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS nano_agent_environments (
    environment_id TEXT PRIMARY KEY,
    payload TEXT NOT NULL
);
"#;

/// Postgres-backed service store using `nano_agent_jobs`,
/// `nano_agent_session_owners`, and `nano_agent_environments`.
pub struct PostgresServiceStore {
    client: AsyncMutex<Client>,
}

impl PostgresServiceStore {
    /// Connects to `url` and ensures the service tables exist.
    pub async fn connect(url: &str) -> ServiceResult<Self> {
        let (client, connection) = tokio_postgres::connect(url, NoTls)
            .await
            .map_err(pg_error)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        client
            .batch_execute("SELECT pg_advisory_lock(hashtext('nano_service_schema'))")
            .await
            .map_err(pg_error)?;
        let schema_result = client.batch_execute(POSTGRES_SCHEMA).await;
        let unlock_result = client
            .batch_execute("SELECT pg_advisory_unlock(hashtext('nano_service_schema'))")
            .await;
        schema_result.map_err(pg_error)?;
        unlock_result.map_err(pg_error)?;
        Ok(Self {
            client: AsyncMutex::new(client),
        })
    }
}

#[async_trait]
impl ServiceStore for PostgresServiceStore {
    async fn put_job(&self, job: Job) -> ServiceResult<()> {
        let client = self.client.lock().await;
        let payload = serde_json::to_string(&job)?;
        client
            .execute(
                "INSERT INTO nano_agent_jobs
                    (job_id, kind, status, created_at_ms, lease_expires_at_ms, payload)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (job_id) DO UPDATE SET
                    kind = EXCLUDED.kind,
                    status = EXCLUDED.status,
                    created_at_ms = EXCLUDED.created_at_ms,
                    lease_expires_at_ms = EXCLUDED.lease_expires_at_ms,
                    payload = EXCLUDED.payload",
                &[
                    &job.job_id,
                    &job.kind.as_str(),
                    &job.status.as_str(),
                    &(job.created_at_ms as i64),
                    &job.lease_expires_at_ms.map(|value| value as i64),
                    &payload,
                ],
            )
            .await
            .map_err(pg_error)?;
        Ok(())
    }

    async fn get_job(&self, job_id: &str) -> ServiceResult<Option<Job>> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT payload FROM nano_agent_jobs WHERE job_id = $1",
                &[&job_id],
            )
            .await
            .map_err(pg_error)?;
        row.map(|row| {
            let payload: String = row.get(0);
            serde_json::from_str(&payload).map_err(Into::into)
        })
        .transpose()
    }

    async fn list_jobs(&self) -> ServiceResult<Vec<Job>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_jobs
                 ORDER BY created_at_ms ASC, job_id ASC",
                &[],
            )
            .await
            .map_err(pg_error)?;
        let mut jobs = Vec::new();
        for row in rows {
            let payload: String = row.get(0);
            jobs.push(serde_json::from_str(&payload)?);
        }
        Ok(jobs)
    }

    async fn claim_job(
        &self,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> ServiceResult<Option<Job>> {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        let row = tx
            .query_opt(
                "SELECT payload FROM nano_agent_jobs
                 WHERE status = 'queued'
                    OR (status = 'leased'
                        AND lease_expires_at_ms IS NOT NULL
                        AND lease_expires_at_ms <= $1)
                 ORDER BY created_at_ms ASC, job_id ASC
                 LIMIT 1
                 FOR UPDATE SKIP LOCKED",
                &[&(now_ms as i64)],
            )
            .await
            .map_err(pg_error)?;
        let Some(row) = row else {
            tx.commit().await.map_err(pg_error)?;
            return Ok(None);
        };
        let payload: String = row.get(0);
        let mut job: Job = serde_json::from_str(&payload)?;
        job.claim(worker_id, lease_ms, now_ms);
        save_job_tx(&tx, &job).await?;
        tx.commit().await.map_err(pg_error)?;
        Ok(Some(job))
    }

    async fn complete_job(
        &self,
        job_id: &str,
        fencing_token: u64,
        result: Value,
        now_ms: u64,
    ) -> ServiceResult<Job> {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        let Some(mut job) = load_job_tx(&tx, job_id).await? else {
            return Err(ServiceError::JobNotFound(job_id.to_owned()));
        };
        job.verify_lease(fencing_token)?;
        job.status = JobStatus::Completed;
        job.result = Some(result);
        job.error = None;
        job.lease_owner = None;
        job.lease_expires_at_ms = None;
        job.updated_at_ms = now_ms;
        save_job_tx(&tx, &job).await?;
        tx.commit().await.map_err(pg_error)?;
        Ok(job)
    }

    async fn fail_job(
        &self,
        job_id: &str,
        fencing_token: u64,
        error: String,
        retryable: bool,
        now_ms: u64,
    ) -> ServiceResult<Job> {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        let Some(mut job) = load_job_tx(&tx, job_id).await? else {
            return Err(ServiceError::JobNotFound(job_id.to_owned()));
        };
        job.verify_lease(fencing_token)?;
        job.status = if retryable {
            JobStatus::Queued
        } else {
            JobStatus::Failed
        };
        job.error = Some(error);
        job.lease_owner = None;
        job.lease_expires_at_ms = None;
        job.updated_at_ms = now_ms;
        save_job_tx(&tx, &job).await?;
        tx.commit().await.map_err(pg_error)?;
        Ok(job)
    }

    async fn renew_job_lease(
        &self,
        job_id: &str,
        fencing_token: u64,
        lease_ms: u64,
        now_ms: u64,
    ) -> ServiceResult<Job> {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        let Some(mut job) = load_job_tx(&tx, job_id).await? else {
            return Err(ServiceError::JobNotFound(job_id.to_owned()));
        };
        job.verify_lease(fencing_token)?;
        job.lease_expires_at_ms = Some(now_ms.saturating_add(lease_ms));
        job.updated_at_ms = now_ms;
        save_job_tx(&tx, &job).await?;
        tx.commit().await.map_err(pg_error)?;
        Ok(job)
    }

    async fn put_session_owner(&self, session_id: &str, owner: Principal) -> ServiceResult<()> {
        let client = self.client.lock().await;
        let payload = serde_json::to_string(&owner)?;
        let row = client
            .query_opt(
                "SELECT payload FROM nano_agent_session_owners WHERE session_id = $1",
                &[&session_id],
            )
            .await
            .map_err(pg_error)?;
        if let Some(row) = row {
            let existing_payload: String = row.get(0);
            let existing: Principal = serde_json::from_str(&existing_payload)?;
            if existing.id != owner.id {
                return Err(ServiceError::OwnershipDenied(format!(
                    "session `{session_id}` is owned by `{}`",
                    existing.id
                )));
            }
            return Ok(());
        }
        client
            .execute(
                "INSERT INTO nano_agent_session_owners (session_id, payload)
                 VALUES ($1, $2)
                 ON CONFLICT (session_id) DO NOTHING",
                &[&session_id, &payload],
            )
            .await
            .map_err(pg_error)?;
        Ok(())
    }

    async fn get_session_owner(&self, session_id: &str) -> ServiceResult<Option<Principal>> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT payload FROM nano_agent_session_owners WHERE session_id = $1",
                &[&session_id],
            )
            .await
            .map_err(pg_error)?;
        row.map(|row| {
            let payload: String = row.get(0);
            serde_json::from_str(&payload).map_err(Into::into)
        })
        .transpose()
    }

    async fn list_session_owners(&self) -> ServiceResult<Vec<(String, Principal)>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT session_id, payload FROM nano_agent_session_owners
                 ORDER BY session_id ASC",
                &[],
            )
            .await
            .map_err(pg_error)?;
        let mut owners = Vec::new();
        for row in rows {
            let session_id: String = row.get(0);
            let payload: String = row.get(1);
            owners.push((session_id, serde_json::from_str(&payload)?));
        }
        Ok(owners)
    }

    async fn put_managed_environment(&self, environment: ManagedEnvironment) -> ServiceResult<()> {
        let client = self.client.lock().await;
        let payload = serde_json::to_string(&environment)?;
        client
            .execute(
                "INSERT INTO nano_agent_environments (environment_id, payload)
                 VALUES ($1, $2)
                 ON CONFLICT (environment_id) DO UPDATE SET payload = EXCLUDED.payload",
                &[&environment.environment_id(), &payload],
            )
            .await
            .map_err(pg_error)?;
        Ok(())
    }

    async fn get_managed_environment(
        &self,
        environment_id: &str,
    ) -> ServiceResult<Option<ManagedEnvironment>> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT payload FROM nano_agent_environments WHERE environment_id = $1",
                &[&environment_id],
            )
            .await
            .map_err(pg_error)?;
        row.map(|row| {
            let payload: String = row.get(0);
            serde_json::from_str(&payload).map_err(Into::into)
        })
        .transpose()
    }

    async fn list_managed_environments(&self) -> ServiceResult<Vec<ManagedEnvironment>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT payload FROM nano_agent_environments ORDER BY environment_id ASC",
                &[],
            )
            .await
            .map_err(pg_error)?;
        let mut environments = Vec::new();
        for row in rows {
            let payload: String = row.get(0);
            environments.push(serde_json::from_str(&payload)?);
        }
        Ok(environments)
    }
}

async fn load_job_tx(
    tx: &tokio_postgres::Transaction<'_>,
    job_id: &str,
) -> ServiceResult<Option<Job>> {
    let row = tx
        .query_opt(
            "SELECT payload FROM nano_agent_jobs WHERE job_id = $1 FOR UPDATE",
            &[&job_id],
        )
        .await
        .map_err(pg_error)?;
    row.map(|row| {
        let payload: String = row.get(0);
        serde_json::from_str(&payload).map_err(Into::into)
    })
    .transpose()
}

async fn save_job_tx(tx: &tokio_postgres::Transaction<'_>, job: &Job) -> ServiceResult<()> {
    let payload = serde_json::to_string(job)?;
    tx.execute(
        "UPDATE nano_agent_jobs
         SET kind = $1, status = $2, created_at_ms = $3,
             lease_expires_at_ms = $4, payload = $5
         WHERE job_id = $6",
        &[
            &job.kind.as_str(),
            &job.status.as_str(),
            &(job.created_at_ms as i64),
            &job.lease_expires_at_ms.map(|value| value as i64),
            &payload,
            &job.job_id,
        ],
    )
    .await
    .map_err(pg_error)?;
    Ok(())
}

fn pg_error(error: tokio_postgres::Error) -> ServiceError {
    ServiceError::Storage(format!("postgres service store error: {error}"))
}
