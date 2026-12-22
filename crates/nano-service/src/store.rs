//! Durable service storage: leased jobs, session owners, and managed environments.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nano_runtime::Principal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;
use tokio_postgres::{Client, NoTls};

use crate::environment::ManagedEnvironment;
use crate::error::{ServiceError, ServiceResult};
use crate::job::{Job, JobStatus};

/// Durable idempotency record shared by job submission and HTTP execution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IdempotencyRecord {
    /// Endpoint/entrypoint namespace (`job:turn`, `http:messages`, `http:stream`).
    pub scope: String,
    /// Owner principal id.
    pub owner_id: String,
    /// Session id.
    pub session_id: String,
    /// Caller idempotency key, when supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Canonical request fingerprint for duplicate/conflict checks.
    pub request_hash: String,
    /// Stable public run id derived from the key or supplied by the caller.
    pub run_id: String,
    /// Bound turn job id, when the request enqueues a job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// Stored successful response payload, when completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<Value>,
    /// Creation timestamp.
    pub created_at_ms: u64,
    /// Last mutation timestamp.
    pub updated_at_ms: u64,
}

impl IdempotencyRecord {
    /// Deterministic storage id for this record.
    pub fn record_id(&self) -> String {
        idempotency_record_id(
            &self.scope,
            &self.owner_id,
            &self.session_id,
            self.idempotency_key.as_deref(),
            &self.run_id,
        )
    }
}

/// Result of atomically claiming an idempotency record.
#[derive(Clone, Debug, PartialEq)]
pub enum IdempotencyClaim {
    /// The record was newly created; the caller owns execution.
    Created(IdempotencyRecord),
    /// A matching record already exists.
    Existing(IdempotencyRecord),
}

/// Result of atomically creating a turn job with its idempotency record.
#[derive(Clone, Debug, PartialEq)]
pub enum TurnJobOutcome {
    /// A new job was created.
    Created(Job),
    /// A matching prior submission exists and its job is returned.
    Existing(Job),
}

fn idempotency_record_id(
    scope: &str,
    owner_id: &str,
    session_id: &str,
    idempotency_key: Option<&str>,
    run_id: &str,
) -> String {
    let input = match idempotency_key {
        Some(key) => format!("key|{scope}|{owner_id}|{session_id}|{key}"),
        None => format!("run|{scope}|{owner_id}|{session_id}|{run_id}"),
    };
    nano_runtime::canonical::sha256_hex(input.as_bytes())
}

/// Selects the next claimable job in queue order while enforcing same-session
/// write-turn single-flight.
///
/// `jobs` must be sorted in stable enqueue order (oldest first). A write job
/// is skipped while another write job for the same session holds an active
/// lease; expired leases remain reclaimable and are preferred by queue order
/// over later jobs of the same session. Jobs of other sessions and non-write
/// session jobs remain claimable independently.
fn select_claimable_candidate(jobs: &[Job], now_ms: u64) -> Option<&Job> {
    let active_write_sessions: HashSet<&str> = jobs
        .iter()
        .filter(|job| job.requires_session_serialization() && job.has_active_lease(now_ms))
        .filter_map(|job| job.session_id.as_deref())
        .collect();
    jobs.iter().find(|job| {
        if !job.claimable(now_ms) {
            return false;
        }
        if job.requires_session_serialization()
            && job
                .session_id
                .as_deref()
                .is_some_and(|session_id| active_write_sessions.contains(session_id))
        {
            return false;
        }
        true
    })
}

fn resolve_idempotency_claim(
    existing_by_key: Option<IdempotencyRecord>,
    existing_by_run: Option<IdempotencyRecord>,
    incoming: &IdempotencyRecord,
) -> ServiceResult<Option<IdempotencyRecord>> {
    if let Some(existing) = existing_by_key {
        if existing.request_hash == incoming.request_hash && existing.run_id == incoming.run_id {
            return Ok(Some(existing));
        }
        return Err(ServiceError::IdempotencyConflict(format!(
            "idempotency key `{}` was already used with a different request",
            incoming.idempotency_key.as_deref().unwrap_or("")
        )));
    }
    if let Some(existing) = existing_by_run {
        if existing.scope == incoming.scope
            && existing.owner_id == incoming.owner_id
            && existing.session_id == incoming.session_id
            && existing.idempotency_key == incoming.idempotency_key
            && existing.request_hash == incoming.request_hash
        {
            return Ok(Some(existing));
        }
        return Err(ServiceError::RunConflict(format!(
            "run id `{}` was already used by a different submission",
            incoming.run_id
        )));
    }
    Ok(None)
}

/// Persistence boundary for the service layer.
///
/// Memory and Postgres implementations store the same job/owner/environment
/// model. Postgres uses the same database connection conventions as the
/// runtime execution store and creates `nano_agent_jobs`,
/// `nano_agent_session_owners`, `nano_agent_environments`, and
/// `nano_agent_idempotency`.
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
    /// Atomically creates a turn job and its idempotency record, or returns the
    /// existing job for a matching submission. Conflicting reuse of a key or
    /// run id returns structured errors.
    async fn create_turn_job(
        &self,
        job: Job,
        record: IdempotencyRecord,
    ) -> ServiceResult<TurnJobOutcome>;
    /// Atomically claims an idempotency record for HTTP execution.
    async fn claim_idempotency(&self, record: IdempotencyRecord)
    -> ServiceResult<IdempotencyClaim>;
    /// Returns an idempotency record by scoped key.
    async fn get_idempotency(
        &self,
        scope: &str,
        owner_id: &str,
        session_id: &str,
        idempotency_key: &str,
    ) -> ServiceResult<Option<IdempotencyRecord>>;
    /// Returns an idempotency record by run id.
    async fn get_idempotency_by_run(
        &self,
        run_id: &str,
    ) -> ServiceResult<Option<IdempotencyRecord>>;
    /// Stores the successful response payload for a claimed record.
    async fn complete_idempotency(
        &self,
        scope: &str,
        owner_id: &str,
        session_id: &str,
        run_id: &str,
        response: Value,
        now_ms: u64,
    ) -> ServiceResult<IdempotencyRecord>;
    /// Releases an unfinished claim after a failed execution so it can be retried.
    async fn release_idempotency(
        &self,
        scope: &str,
        owner_id: &str,
        session_id: &str,
        run_id: &str,
    ) -> ServiceResult<()>;
}

/// In-memory service store used for tests and single-process deployments.
#[derive(Clone, Default)]
pub struct MemoryServiceStore {
    inner: Arc<Mutex<MemoryServiceState>>,
}

#[derive(Clone, Default)]
struct MemoryServiceState {
    jobs: BTreeMap<String, Job>,
    job_order: BTreeMap<String, u64>,
    next_job_order: u64,
    owners: BTreeMap<String, Principal>,
    environments: BTreeMap<String, ManagedEnvironment>,
    idempotency: BTreeMap<String, IdempotencyRecord>,
}

impl MemoryServiceState {
    fn assign_job_order(&mut self, job_id: &str) -> u64 {
        let order = self.next_job_order.saturating_add(1);
        self.next_job_order = order;
        self.job_order.insert(job_id.to_owned(), order);
        order
    }

    fn ordered_jobs(&self) -> Vec<Job> {
        let mut jobs: Vec<Job> = self.jobs.values().cloned().collect();
        jobs.sort_by(|left, right| {
            let left_order = self
                .job_order
                .get(&left.job_id)
                .copied()
                .unwrap_or(u64::MAX);
            let right_order = self
                .job_order
                .get(&right.job_id)
                .copied()
                .unwrap_or(u64::MAX);
            left_order
                .cmp(&right_order)
                .then_with(|| left.created_at_ms.cmp(&right.created_at_ms))
                .then_with(|| left.job_id.cmp(&right.job_id))
        });
        jobs
    }

    fn idempotency_by_key(
        &self,
        scope: &str,
        owner_id: &str,
        session_id: &str,
        key: &str,
    ) -> Option<IdempotencyRecord> {
        self.idempotency
            .values()
            .find(|record| {
                record.scope == scope
                    && record.owner_id == owner_id
                    && record.session_id == session_id
                    && record.idempotency_key.as_deref() == Some(key)
            })
            .cloned()
    }

    fn idempotency_by_run(&self, run_id: &str) -> Option<IdempotencyRecord> {
        self.idempotency
            .values()
            .find(|record| record.run_id == run_id)
            .cloned()
    }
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
        if !state.jobs.contains_key(&job.job_id) {
            state.assign_job_order(&job.job_id);
        }
        state.jobs.insert(job.job_id.clone(), job);
        Ok(())
    }

    async fn get_job(&self, job_id: &str) -> ServiceResult<Option<Job>> {
        let state = self.lock()?;
        Ok(state.jobs.get(job_id).cloned())
    }

    async fn list_jobs(&self) -> ServiceResult<Vec<Job>> {
        let state = self.lock()?;
        Ok(state.ordered_jobs())
    }

    async fn claim_job(
        &self,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> ServiceResult<Option<Job>> {
        let mut state = self.lock()?;
        let jobs = state.ordered_jobs();
        let Some(job_id) = select_claimable_candidate(&jobs, now_ms).map(|job| job.job_id.clone())
        else {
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

    async fn create_turn_job(
        &self,
        job: Job,
        record: IdempotencyRecord,
    ) -> ServiceResult<TurnJobOutcome> {
        let mut state = self.lock()?;
        let existing_by_key = record.idempotency_key.as_deref().and_then(|key| {
            state.idempotency_by_key(&record.scope, &record.owner_id, &record.session_id, key)
        });
        let existing_by_run = state.idempotency_by_run(&record.run_id);
        if let Some(existing) =
            resolve_idempotency_claim(existing_by_key, existing_by_run, &record)?
        {
            let job_id = existing.job_id.ok_or_else(|| {
                ServiceError::Storage(format!(
                    "idempotency record `{}` has no bound job",
                    existing.run_id
                ))
            })?;
            let existing_job = state.jobs.get(&job_id).cloned().ok_or_else(|| {
                ServiceError::Storage(format!("idempotent job `{job_id}` is missing"))
            })?;
            return Ok(TurnJobOutcome::Existing(existing_job));
        }
        let record_id = record.record_id();
        state.assign_job_order(&job.job_id);
        state.jobs.insert(job.job_id.clone(), job.clone());
        state.idempotency.insert(record_id, record);
        Ok(TurnJobOutcome::Created(job))
    }

    async fn claim_idempotency(
        &self,
        record: IdempotencyRecord,
    ) -> ServiceResult<IdempotencyClaim> {
        let mut state = self.lock()?;
        let existing_by_key = record.idempotency_key.as_deref().and_then(|key| {
            state.idempotency_by_key(&record.scope, &record.owner_id, &record.session_id, key)
        });
        let existing_by_run = state.idempotency_by_run(&record.run_id);
        if let Some(existing) =
            resolve_idempotency_claim(existing_by_key, existing_by_run, &record)?
        {
            return Ok(IdempotencyClaim::Existing(existing));
        }
        let record_id = record.record_id();
        state.idempotency.insert(record_id, record.clone());
        Ok(IdempotencyClaim::Created(record))
    }

    async fn get_idempotency(
        &self,
        scope: &str,
        owner_id: &str,
        session_id: &str,
        idempotency_key: &str,
    ) -> ServiceResult<Option<IdempotencyRecord>> {
        let state = self.lock()?;
        Ok(state.idempotency_by_key(scope, owner_id, session_id, idempotency_key))
    }

    async fn get_idempotency_by_run(
        &self,
        run_id: &str,
    ) -> ServiceResult<Option<IdempotencyRecord>> {
        let state = self.lock()?;
        Ok(state.idempotency_by_run(run_id))
    }

    async fn complete_idempotency(
        &self,
        scope: &str,
        owner_id: &str,
        session_id: &str,
        run_id: &str,
        response: Value,
        now_ms: u64,
    ) -> ServiceResult<IdempotencyRecord> {
        let mut state = self.lock()?;
        let record = state
            .idempotency
            .values_mut()
            .find(|record| {
                record.scope == scope
                    && record.owner_id == owner_id
                    && record.session_id == session_id
                    && record.run_id == run_id
            })
            .ok_or_else(|| {
                ServiceError::Storage(format!(
                    "idempotency record for run `{run_id}` was not found"
                ))
            })?;
        record.response = Some(response);
        record.updated_at_ms = now_ms;
        Ok(record.clone())
    }

    async fn release_idempotency(
        &self,
        scope: &str,
        owner_id: &str,
        session_id: &str,
        run_id: &str,
    ) -> ServiceResult<()> {
        let mut state = self.lock()?;
        let record_id = state
            .idempotency
            .iter()
            .find(|(_, record)| {
                record.scope == scope
                    && record.owner_id == owner_id
                    && record.session_id == session_id
                    && record.run_id == run_id
                    && record.response.is_none()
            })
            .map(|(record_id, _)| record_id.clone());
        if let Some(record_id) = record_id {
            state.idempotency.remove(&record_id);
        }
        Ok(())
    }
}

const POSTGRES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS nano_agent_jobs (
    job_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    lease_expires_at_ms BIGINT,
    payload TEXT NOT NULL,
    enqueue_seq BIGSERIAL NOT NULL
);
ALTER TABLE nano_agent_jobs
    ADD COLUMN IF NOT EXISTS enqueue_seq BIGSERIAL;
CREATE INDEX IF NOT EXISTS nano_agent_jobs_claimable
    ON nano_agent_jobs (status, lease_expires_at_ms, created_at_ms);
CREATE INDEX IF NOT EXISTS nano_agent_jobs_enqueue_order
    ON nano_agent_jobs (enqueue_seq, job_id);

CREATE TABLE IF NOT EXISTS nano_agent_session_owners (
    session_id TEXT PRIMARY KEY,
    payload TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS nano_agent_environments (
    environment_id TEXT PRIMARY KEY,
    payload TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS nano_agent_idempotency (
    record_id TEXT PRIMARY KEY,
    scope TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    idempotency_key TEXT,
    run_id TEXT NOT NULL UNIQUE,
    response TEXT,
    payload TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS nano_agent_idempotency_key_lookup
    ON nano_agent_idempotency (scope, owner_id, session_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL;
"#;

/// Postgres-backed service store using `nano_agent_jobs`,
/// `nano_agent_session_owners`, `nano_agent_environments`, and
/// `nano_agent_idempotency`.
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
                 ORDER BY enqueue_seq ASC, job_id ASC",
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
        loop {
            let tx = client.transaction().await.map_err(pg_error)?;
            let jobs = load_ordered_jobs_tx(&tx).await?;
            let Some(candidate) = select_claimable_candidate(&jobs, now_ms).cloned() else {
                tx.commit().await.map_err(pg_error)?;
                return Ok(None);
            };
            if candidate.requires_session_serialization()
                && let Some(session_id) = candidate.session_id.as_deref()
            {
                lock_session_claim_tx(&tx, session_id).await?;
                // Re-read under the per-session claim lock. Another worker may
                // have claimed/completed a write job for this session while we
                // waited for the lock.
                let jobs = load_ordered_jobs_tx(&tx).await?;
                let Some(selected) = select_claimable_candidate(&jobs, now_ms) else {
                    tx.commit().await.map_err(pg_error)?;
                    return Ok(None);
                };
                if selected.job_id != candidate.job_id {
                    tx.commit().await.map_err(pg_error)?;
                    continue;
                }
                let row = tx
                    .query_opt(
                        "SELECT payload FROM nano_agent_jobs WHERE job_id = $1 FOR UPDATE",
                        &[&candidate.job_id],
                    )
                    .await
                    .map_err(pg_error)?;
                let Some(row) = row else {
                    tx.commit().await.map_err(pg_error)?;
                    continue;
                };
                let payload: String = row.get(0);
                let mut job: Job = serde_json::from_str(&payload)?;
                if !job.claimable(now_ms) {
                    tx.commit().await.map_err(pg_error)?;
                    continue;
                }
                job.claim(worker_id, lease_ms, now_ms);
                save_job_tx(&tx, &job).await?;
                tx.commit().await.map_err(pg_error)?;
                return Ok(Some(job));
            }
            let row = tx
                .query_opt(
                    "SELECT payload FROM nano_agent_jobs WHERE job_id = $1 FOR UPDATE",
                    &[&candidate.job_id],
                )
                .await
                .map_err(pg_error)?;
            let Some(row) = row else {
                tx.commit().await.map_err(pg_error)?;
                continue;
            };
            let payload: String = row.get(0);
            let mut job: Job = serde_json::from_str(&payload)?;
            if !job.claimable(now_ms) {
                tx.commit().await.map_err(pg_error)?;
                continue;
            }
            job.claim(worker_id, lease_ms, now_ms);
            save_job_tx(&tx, &job).await?;
            tx.commit().await.map_err(pg_error)?;
            return Ok(Some(job));
        }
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

    async fn create_turn_job(
        &self,
        job: Job,
        record: IdempotencyRecord,
    ) -> ServiceResult<TurnJobOutcome> {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        lock_idempotency_tx(&tx).await?;
        let existing_by_key = match record.idempotency_key.as_deref() {
            Some(key) => {
                load_idempotency_by_key_tx(
                    &tx,
                    &record.scope,
                    &record.owner_id,
                    &record.session_id,
                    key,
                )
                .await?
            }
            None => None,
        };
        let existing_by_run = load_idempotency_by_run_tx(&tx, &record.run_id).await?;
        if let Some(existing) =
            resolve_idempotency_claim(existing_by_key, existing_by_run, &record)?
        {
            let job_id = existing.job_id.ok_or_else(|| {
                ServiceError::Storage(format!(
                    "idempotency record `{}` has no bound job",
                    existing.run_id
                ))
            })?;
            let existing_job = load_job_tx(&tx, &job_id).await?.ok_or_else(|| {
                ServiceError::Storage(format!("idempotent job `{job_id}` is missing"))
            })?;
            tx.commit().await.map_err(pg_error)?;
            return Ok(TurnJobOutcome::Existing(existing_job));
        }
        insert_job_tx(&tx, &job).await?;
        insert_idempotency_tx(&tx, &record).await?;
        tx.commit().await.map_err(pg_error)?;
        Ok(TurnJobOutcome::Created(job))
    }

    async fn claim_idempotency(
        &self,
        record: IdempotencyRecord,
    ) -> ServiceResult<IdempotencyClaim> {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        lock_idempotency_tx(&tx).await?;
        let existing_by_key = match record.idempotency_key.as_deref() {
            Some(key) => {
                load_idempotency_by_key_tx(
                    &tx,
                    &record.scope,
                    &record.owner_id,
                    &record.session_id,
                    key,
                )
                .await?
            }
            None => None,
        };
        let existing_by_run = load_idempotency_by_run_tx(&tx, &record.run_id).await?;
        if let Some(existing) =
            resolve_idempotency_claim(existing_by_key, existing_by_run, &record)?
        {
            tx.commit().await.map_err(pg_error)?;
            return Ok(IdempotencyClaim::Existing(existing));
        }
        insert_idempotency_tx(&tx, &record).await?;
        tx.commit().await.map_err(pg_error)?;
        Ok(IdempotencyClaim::Created(record))
    }

    async fn get_idempotency(
        &self,
        scope: &str,
        owner_id: &str,
        session_id: &str,
        idempotency_key: &str,
    ) -> ServiceResult<Option<IdempotencyRecord>> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT payload FROM nano_agent_idempotency
                 WHERE scope = $1 AND owner_id = $2 AND session_id = $3
                   AND idempotency_key = $4",
                &[&scope, &owner_id, &session_id, &idempotency_key],
            )
            .await
            .map_err(pg_error)?;
        row.map(|row| {
            let payload: String = row.get(0);
            serde_json::from_str(&payload).map_err(Into::into)
        })
        .transpose()
    }

    async fn get_idempotency_by_run(
        &self,
        run_id: &str,
    ) -> ServiceResult<Option<IdempotencyRecord>> {
        let client = self.client.lock().await;
        let row = client
            .query_opt(
                "SELECT payload FROM nano_agent_idempotency WHERE run_id = $1",
                &[&run_id],
            )
            .await
            .map_err(pg_error)?;
        row.map(|row| {
            let payload: String = row.get(0);
            serde_json::from_str(&payload).map_err(Into::into)
        })
        .transpose()
    }

    async fn complete_idempotency(
        &self,
        scope: &str,
        owner_id: &str,
        session_id: &str,
        run_id: &str,
        response: Value,
        now_ms: u64,
    ) -> ServiceResult<IdempotencyRecord> {
        let mut client = self.client.lock().await;
        let tx = client.transaction().await.map_err(pg_error)?;
        let row = tx
            .query_opt(
                "SELECT payload FROM nano_agent_idempotency
                 WHERE scope = $1 AND owner_id = $2 AND session_id = $3 AND run_id = $4
                 FOR UPDATE",
                &[&scope, &owner_id, &session_id, &run_id],
            )
            .await
            .map_err(pg_error)?
            .ok_or_else(|| {
                ServiceError::Storage(format!(
                    "idempotency record for run `{run_id}` was not found"
                ))
            })?;
        let payload: String = row.get(0);
        let mut record: IdempotencyRecord = serde_json::from_str(&payload)?;
        record.response = Some(response);
        record.updated_at_ms = now_ms;
        let payload = serde_json::to_string(&record)?;
        let response_json = record
            .response
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        tx.execute(
            "UPDATE nano_agent_idempotency
             SET response = $1, payload = $2
             WHERE record_id = $3",
            &[&response_json, &payload, &record.record_id()],
        )
        .await
        .map_err(pg_error)?;
        tx.commit().await.map_err(pg_error)?;
        Ok(record)
    }

    async fn release_idempotency(
        &self,
        scope: &str,
        owner_id: &str,
        session_id: &str,
        run_id: &str,
    ) -> ServiceResult<()> {
        let client = self.client.lock().await;
        client
            .execute(
                "DELETE FROM nano_agent_idempotency
                 WHERE scope = $1 AND owner_id = $2 AND session_id = $3
                   AND run_id = $4 AND response IS NULL",
                &[&scope, &owner_id, &session_id, &run_id],
            )
            .await
            .map_err(pg_error)?;
        Ok(())
    }
}

async fn load_ordered_jobs_tx(tx: &tokio_postgres::Transaction<'_>) -> ServiceResult<Vec<Job>> {
    let rows = tx
        .query(
            "SELECT payload FROM nano_agent_jobs
             ORDER BY enqueue_seq ASC, job_id ASC",
            &[],
        )
        .await
        .map_err(pg_error)?;
    let mut jobs = Vec::with_capacity(rows.len());
    for row in rows {
        let payload: String = row.get(0);
        jobs.push(serde_json::from_str(&payload)?);
    }
    Ok(jobs)
}

async fn lock_session_claim_tx(
    tx: &tokio_postgres::Transaction<'_>,
    session_id: &str,
) -> ServiceResult<()> {
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtext('nano_service_session'), hashtext($1))",
        &[&session_id],
    )
    .await
    .map_err(pg_error)?;
    Ok(())
}

async fn lock_idempotency_tx(tx: &tokio_postgres::Transaction<'_>) -> ServiceResult<()> {
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtext('nano_service_idempotency'))",
        &[],
    )
    .await
    .map_err(pg_error)?;
    Ok(())
}

async fn load_idempotency_by_key_tx(
    tx: &tokio_postgres::Transaction<'_>,
    scope: &str,
    owner_id: &str,
    session_id: &str,
    idempotency_key: &str,
) -> ServiceResult<Option<IdempotencyRecord>> {
    let row = tx
        .query_opt(
            "SELECT payload FROM nano_agent_idempotency
             WHERE scope = $1 AND owner_id = $2 AND session_id = $3
               AND idempotency_key = $4",
            &[&scope, &owner_id, &session_id, &idempotency_key],
        )
        .await
        .map_err(pg_error)?;
    row.map(|row| {
        let payload: String = row.get(0);
        serde_json::from_str(&payload).map_err(Into::into)
    })
    .transpose()
}

async fn load_idempotency_by_run_tx(
    tx: &tokio_postgres::Transaction<'_>,
    run_id: &str,
) -> ServiceResult<Option<IdempotencyRecord>> {
    let row = tx
        .query_opt(
            "SELECT payload FROM nano_agent_idempotency WHERE run_id = $1",
            &[&run_id],
        )
        .await
        .map_err(pg_error)?;
    row.map(|row| {
        let payload: String = row.get(0);
        serde_json::from_str(&payload).map_err(Into::into)
    })
    .transpose()
}

async fn insert_job_tx(tx: &tokio_postgres::Transaction<'_>, job: &Job) -> ServiceResult<()> {
    let payload = serde_json::to_string(job)?;
    tx.execute(
        "INSERT INTO nano_agent_jobs
            (job_id, kind, status, created_at_ms, lease_expires_at_ms, payload)
         VALUES ($1, $2, $3, $4, $5, $6)",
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

async fn insert_idempotency_tx(
    tx: &tokio_postgres::Transaction<'_>,
    record: &IdempotencyRecord,
) -> ServiceResult<()> {
    let payload = serde_json::to_string(record)?;
    let response = record
        .response
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    tx.execute(
        "INSERT INTO nano_agent_idempotency
            (record_id, scope, owner_id, session_id, idempotency_key, run_id, response, payload)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        &[
            &record.record_id(),
            &record.scope,
            &record.owner_id,
            &record.session_id,
            &record.idempotency_key,
            &record.run_id,
            &response,
            &payload,
        ],
    )
    .await
    .map_err(pg_error)?;
    Ok(())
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
