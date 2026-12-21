//! Managed environment lifecycle with profile hash, ownership, and worker leases.

use std::sync::Arc;

use nano_runtime::{
    Clock, Environment, EnvironmentProvisioner, EnvironmentState, IsolationBoundary,
    MemoryEnvironmentProvisioner, Principal, RuntimeProfile,
};
use serde::{Deserialize, Serialize};

use crate::error::{ServiceError, ServiceResult};
use crate::store::ServiceStore;

/// Persisted managed environment with ownership and lease metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedEnvironment {
    /// Underlying runtime environment with profile hash and lifecycle state.
    pub environment: Environment,
    /// Application-assigned owner principal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<Principal>,
    /// Current lease owner worker id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_owner: Option<String>,
    /// Lease expiry timestamp in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_expires_at_ms: Option<u64>,
    /// Last update timestamp.
    pub updated_at_ms: u64,
}

impl ManagedEnvironment {
    /// Returns the environment id.
    pub fn environment_id(&self) -> &str {
        self.environment.environment_id()
    }

    /// Returns the captured canonical profile hash.
    pub fn profile_hash(&self) -> &str {
        self.environment.profile_hash()
    }

    /// Returns the current lifecycle state.
    pub const fn state(&self) -> EnvironmentState {
        self.environment.state()
    }

    /// Returns the isolation claimed by the provisioner.
    pub const fn isolation(&self) -> IsolationBoundary {
        self.environment.isolation()
    }

    /// Returns `true` when the environment is ready and isolated.
    pub fn is_isolated(&self) -> bool {
        self.environment.is_isolated()
    }

    /// Fails unless the environment is ready and isolated for sandbox use.
    pub fn require_sandbox_ready(&self) -> ServiceResult<()> {
        self.environment
            .require_isolated_ready()
            .map_err(|error| ServiceError::EnvironmentNotReady(error.to_string()))
    }
}

/// Manages `RuntimeProfile -> Environment` lifecycle, leases, ownership, and persistence.
pub struct EnvironmentManager {
    store: Arc<dyn ServiceStore>,
    clock: Arc<dyn Clock>,
    provisioner: Arc<dyn EnvironmentProvisioner>,
}

impl EnvironmentManager {
    /// Creates a manager using the in-process non-isolating memory provisioner.
    pub fn new(store: Arc<dyn ServiceStore>, clock: Arc<dyn Clock>) -> Self {
        Self::with_provisioner(store, clock, Arc::new(MemoryEnvironmentProvisioner))
    }

    /// Creates a manager with a specific provisioner adapter.
    pub fn with_provisioner(
        store: Arc<dyn ServiceStore>,
        clock: Arc<dyn Clock>,
        provisioner: Arc<dyn EnvironmentProvisioner>,
    ) -> Self {
        Self {
            store,
            clock,
            provisioner,
        }
    }

    /// Returns the configured provisioner name.
    pub fn provisioner_name(&self) -> &str {
        self.provisioner.name()
    }

    /// Returns the configured provisioner isolation boundary.
    pub fn isolation_boundary(&self) -> IsolationBoundary {
        self.provisioner.isolation_boundary()
    }

    /// Binds a profile into an unprovisioned managed environment.
    pub async fn create_environment(
        &self,
        profile: RuntimeProfile,
        owner: Option<Principal>,
    ) -> ServiceResult<ManagedEnvironment> {
        let environment = Environment::unprovisioned(profile)?;
        let now_ms = self.clock.now_ms();
        let managed = ManagedEnvironment {
            environment,
            owner,
            lease_owner: None,
            lease_expires_at_ms: None,
            updated_at_ms: now_ms,
        };
        self.store.put_managed_environment(managed.clone()).await?;
        Ok(managed)
    }

    /// Binds a profile into an unprovisioned environment owned by `owner`.
    pub async fn create_owned_environment(
        &self,
        owner: Principal,
        profile: RuntimeProfile,
    ) -> ServiceResult<ManagedEnvironment> {
        self.create_environment(profile, Some(owner)).await
    }

    /// Returns a managed environment by id.
    pub async fn get_environment(&self, environment_id: &str) -> ServiceResult<ManagedEnvironment> {
        self.store
            .get_managed_environment(environment_id)
            .await?
            .ok_or_else(|| ServiceError::EnvironmentNotFound(environment_id.to_owned()))
    }

    /// Lists all managed environments.
    pub async fn list_environments(&self) -> ServiceResult<Vec<ManagedEnvironment>> {
        self.store.list_managed_environments().await
    }

    /// Declares or verifies the owner of an environment.
    pub async fn assign_owner(
        &self,
        environment_id: &str,
        owner: Principal,
    ) -> ServiceResult<ManagedEnvironment> {
        let mut managed = self.get_environment(environment_id).await?;
        if let Some(existing) = &managed.owner {
            if existing.id != owner.id {
                return Err(ServiceError::OwnershipDenied(format!(
                    "environment `{environment_id}` is owned by `{}`",
                    existing.id
                )));
            }
        } else {
            managed.owner = Some(owner);
            managed.updated_at_ms = self.clock.now_ms();
            self.store.put_managed_environment(managed.clone()).await?;
        }
        Ok(managed)
    }

    /// Verifies that `principal` owns the environment.
    pub async fn require_owner(
        &self,
        principal: &Principal,
        environment_id: &str,
    ) -> ServiceResult<ManagedEnvironment> {
        let managed = self.get_environment(environment_id).await?;
        match &managed.owner {
            Some(owner) if owner.id == principal.id => Ok(managed),
            Some(owner) => Err(ServiceError::OwnershipDenied(format!(
                "environment `{environment_id}` is owned by `{}`, not `{}`",
                owner.id, principal.id
            ))),
            None => Err(ServiceError::OwnershipDenied(format!(
                "environment `{environment_id}` has no declared owner"
            ))),
        }
    }

    /// Acquires or renews the environment lease for `worker_id`.
    pub async fn acquire_lease(
        &self,
        environment_id: &str,
        worker_id: &str,
        lease_ms: u64,
    ) -> ServiceResult<ManagedEnvironment> {
        let mut managed = self.get_environment(environment_id).await?;
        let now_ms = self.clock.now_ms();
        acquire_environment_lease(&mut managed, worker_id, lease_ms, now_ms)?;
        self.store.put_managed_environment(managed.clone()).await?;
        Ok(managed)
    }

    /// Releases the lease if `worker_id` currently holds it or it has expired.
    pub async fn release_lease(
        &self,
        environment_id: &str,
        worker_id: &str,
    ) -> ServiceResult<ManagedEnvironment> {
        let mut managed = self.get_environment(environment_id).await?;
        let now_ms = self.clock.now_ms();
        if let Some(owner) = &managed.lease_owner {
            let active = managed
                .lease_expires_at_ms
                .is_some_and(|expires| expires > now_ms);
            if active && owner != worker_id {
                return Err(ServiceError::EnvironmentLeaseConflict(format!(
                    "environment `{environment_id}` lease is held by `{owner}`"
                )));
            }
        }
        managed.lease_owner = None;
        managed.lease_expires_at_ms = None;
        managed.updated_at_ms = now_ms;
        self.store.put_managed_environment(managed.clone()).await?;
        Ok(managed)
    }

    /// Provisions an environment under a worker lease.
    pub async fn provision_environment(
        &self,
        environment_id: &str,
        worker_id: &str,
        lease_ms: u64,
    ) -> ServiceResult<ManagedEnvironment> {
        let mut managed = self.get_environment(environment_id).await?;
        let now_ms = self.clock.now_ms();
        let previous_lease_expired = managed
            .lease_expires_at_ms
            .is_some_and(|expires| expires <= now_ms);
        acquire_environment_lease(&mut managed, worker_id, lease_ms, now_ms)?;
        if managed.environment.state() == EnvironmentState::Ready {
            self.store.put_managed_environment(managed.clone()).await?;
            return Ok(managed);
        }
        if managed.environment.state() == EnvironmentState::Provisioning && previous_lease_expired {
            let _ = managed
                .environment
                .mark_failed("previous provisioning lease expired");
        }
        match self.provisioner.provision(&mut managed.environment).await {
            Ok(()) => {
                managed.updated_at_ms = self.clock.now_ms();
                self.store.put_managed_environment(managed.clone()).await?;
                Ok(managed)
            }
            Err(error) => {
                if managed.environment.state() == EnvironmentState::Provisioning {
                    let _ = managed.environment.mark_failed(error.to_string());
                }
                managed.updated_at_ms = self.clock.now_ms();
                let _ = self.store.put_managed_environment(managed).await;
                Err(ServiceError::Environment(error.to_string()))
            }
        }
    }

    /// Stops a ready environment and releases provisioned resources.
    pub async fn stop_environment(
        &self,
        environment_id: &str,
        worker_id: &str,
        lease_ms: u64,
    ) -> ServiceResult<ManagedEnvironment> {
        let mut managed = self.get_environment(environment_id).await?;
        let now_ms = self.clock.now_ms();
        acquire_environment_lease(&mut managed, worker_id, lease_ms, now_ms)?;
        if managed.environment.state() == EnvironmentState::Stopped {
            self.store.put_managed_environment(managed.clone()).await?;
            return Ok(managed);
        }
        match self.provisioner.stop(&mut managed.environment).await {
            Ok(()) => {
                managed.updated_at_ms = self.clock.now_ms();
                self.store.put_managed_environment(managed.clone()).await?;
                Ok(managed)
            }
            Err(error) => {
                if matches!(
                    managed.environment.state(),
                    EnvironmentState::Provisioning
                        | EnvironmentState::Ready
                        | EnvironmentState::Stopping
                ) {
                    let _ = managed.environment.mark_failed(error.to_string());
                }
                managed.updated_at_ms = self.clock.now_ms();
                let _ = self.store.put_managed_environment(managed).await;
                Err(ServiceError::Environment(error.to_string()))
            }
        }
    }

    /// Returns the environment only when it is ready and isolated for sandbox use.
    pub async fn require_sandbox_ready(
        &self,
        environment_id: &str,
    ) -> ServiceResult<ManagedEnvironment> {
        let managed = self.get_environment(environment_id).await?;
        managed.require_sandbox_ready()?;
        Ok(managed)
    }
}

fn acquire_environment_lease(
    managed: &mut ManagedEnvironment,
    worker_id: &str,
    lease_ms: u64,
    now_ms: u64,
) -> ServiceResult<()> {
    if let Some(owner) = &managed.lease_owner {
        let active = managed
            .lease_expires_at_ms
            .is_some_and(|expires| expires > now_ms);
        if active && owner != worker_id {
            return Err(ServiceError::EnvironmentLeaseConflict(format!(
                "environment `{}` lease is held by `{owner}`",
                managed.environment_id()
            )));
        }
    }
    managed.lease_owner = Some(worker_id.to_owned());
    managed.lease_expires_at_ms = Some(now_ms.saturating_add(lease_ms));
    managed.updated_at_ms = now_ms;
    Ok(())
}
