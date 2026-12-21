//! Provisioned execution environment lifecycle.
//!
//! [`RuntimeProfile`] is the specification. [`Environment`] is the instance
//! produced by provisioning that specification. An unprovisioned profile is
//! never treated as an isolated environment.

use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use nano_prebuilt::ExecutionLocation;
use nano_types::{GraphError, Result};
use serde::{Deserialize, Serialize};

use crate::backend::now_ms;
use crate::canonical::sha256_hex;
use crate::profile::RuntimeProfile;

static ENVIRONMENT_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Lifecycle of a provisioned execution environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentState {
    /// Bound to a profile; nothing has been provisioned.
    Unprovisioned,
    /// Provisioning is in progress.
    Provisioning,
    /// Provisioned and available for execution.
    Ready,
    /// Teardown is in progress.
    Stopping,
    /// Provisioned resources have been released.
    Stopped,
    /// Provisioning or the live environment failed.
    Failed,
}

impl EnvironmentState {
    /// Returns the stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unprovisioned => "unprovisioned",
            Self::Provisioning => "provisioning",
            Self::Ready => "ready",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
        }
    }

    /// Returns `true` when the environment can accept isolated execution.
    pub const fn is_ready(self) -> bool {
        matches!(self, Self::Ready)
    }
}

/// Isolation claimed by the provisioner that created an [`Environment`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationBoundary {
    /// No isolation. Host execution and in-process provisioners use this.
    #[default]
    None,
    /// The provisioner created a real isolation boundary.
    Sandbox,
}

impl IsolationBoundary {
    /// Returns the stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Sandbox => "sandbox",
        }
    }
}

/// Execution environment produced by provisioning a [`RuntimeProfile`].
///
/// [`Environment`] is distinct from [`RuntimeProfile`]. Holding a profile, or
/// an [`Environment`] that is not ready and isolated, does not grant sandbox
/// execution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environment {
    environment_id: String,
    profile: RuntimeProfile,
    profile_hash: String,
    state: EnvironmentState,
    isolation: IsolationBoundary,
    provisioner: Option<String>,
    provisioned_at_ms: Option<u64>,
    failure: Option<String>,
}

impl Environment {
    /// Binds `profile` without provisioning it.
    ///
    /// The returned environment is [`EnvironmentState::Unprovisioned`] and is
    /// not isolated.
    pub fn unprovisioned(profile: RuntimeProfile) -> Result<Self> {
        let profile = profile.canonicalize()?;
        let profile_hash = profile.runtime_profile_hash()?;
        Ok(Self {
            environment_id: new_environment_id(&profile_hash),
            profile,
            profile_hash,
            state: EnvironmentState::Unprovisioned,
            isolation: IsolationBoundary::None,
            provisioner: None,
            provisioned_at_ms: None,
            failure: None,
        })
    }

    /// Returns the environment identifier.
    pub fn environment_id(&self) -> &str {
        &self.environment_id
    }

    /// Returns the canonical profile snapshot.
    pub fn profile(&self) -> &RuntimeProfile {
        &self.profile
    }

    /// Returns the profile hash captured at bind time.
    pub fn profile_hash(&self) -> &str {
        &self.profile_hash
    }

    /// Returns the current lifecycle state.
    pub const fn state(&self) -> EnvironmentState {
        self.state
    }

    /// Returns the isolation claimed by the provisioner.
    pub const fn isolation(&self) -> IsolationBoundary {
        self.isolation
    }

    /// Returns the provisioner name after provisioning starts.
    pub fn provisioner(&self) -> Option<&str> {
        self.provisioner.as_deref()
    }

    /// Returns when the environment became ready.
    pub const fn provisioned_at_ms(&self) -> Option<u64> {
        self.provisioned_at_ms
    }

    /// Returns the failure reason when [`EnvironmentState::Failed`].
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// Returns `true` when the environment is ready.
    pub const fn is_ready(&self) -> bool {
        self.state.is_ready()
    }

    /// Returns `true` only when the environment is ready and isolated.
    ///
    /// An unprovisioned, stopped, failed, or non-isolating environment is not
    /// isolated, even if it still holds a [`RuntimeProfile`].
    pub fn is_isolated(&self) -> bool {
        self.state == EnvironmentState::Ready && self.isolation == IsolationBoundary::Sandbox
    }

    /// Returns the execution location this environment may claim.
    ///
    /// Only a ready isolated environment reports [`ExecutionLocation::Sandbox`].
    pub fn execution_location(&self) -> ExecutionLocation {
        if self.is_isolated() {
            ExecutionLocation::Sandbox
        } else {
            ExecutionLocation::HostExec
        }
    }

    /// Fails unless this environment is ready and isolated.
    pub fn require_isolated_ready(&self) -> Result<()> {
        if self.is_isolated() {
            Ok(())
        } else {
            Err(GraphError::InvalidGraph(format!(
                "environment `{}` is {} and isolation is {}; an unprovisioned profile is not an isolated environment",
                self.environment_id,
                self.state.as_str(),
                self.isolation.as_str()
            )))
        }
    }

    /// Moves [`EnvironmentState::Unprovisioned`], [`EnvironmentState::Stopped`],
    /// or [`EnvironmentState::Failed`] into [`EnvironmentState::Provisioning`].
    pub fn begin_provision(&mut self, provisioner: impl Into<String>) -> Result<()> {
        match self.state {
            EnvironmentState::Unprovisioned
            | EnvironmentState::Stopped
            | EnvironmentState::Failed => {
                self.state = EnvironmentState::Provisioning;
                self.isolation = IsolationBoundary::None;
                self.provisioner = Some(provisioner.into());
                self.provisioned_at_ms = None;
                self.failure = None;
                Ok(())
            }
            other => Err(illegal_transition(other, EnvironmentState::Provisioning)),
        }
    }

    /// Marks a provisioning environment ready.
    pub fn mark_ready(&mut self, isolation: IsolationBoundary) -> Result<()> {
        if self.state != EnvironmentState::Provisioning {
            return Err(illegal_transition(self.state, EnvironmentState::Ready));
        }
        if isolation == IsolationBoundary::Sandbox && self.profile.image.is_empty() {
            return Err(GraphError::InvalidGraph(
                "sandbox isolation requires a runtime profile image".into(),
            ));
        }
        self.state = EnvironmentState::Ready;
        self.isolation = isolation;
        self.provisioned_at_ms = Some(now_ms());
        self.failure = None;
        Ok(())
    }

    /// Marks the environment failed.
    pub fn mark_failed(&mut self, reason: impl Into<String>) -> Result<()> {
        match self.state {
            EnvironmentState::Provisioning
            | EnvironmentState::Ready
            | EnvironmentState::Stopping => {
                self.state = EnvironmentState::Failed;
                self.isolation = IsolationBoundary::None;
                self.failure = Some(reason.into());
                Ok(())
            }
            other => Err(illegal_transition(other, EnvironmentState::Failed)),
        }
    }

    /// Starts teardown of a ready environment.
    pub fn begin_stop(&mut self) -> Result<()> {
        if self.state != EnvironmentState::Ready {
            return Err(illegal_transition(self.state, EnvironmentState::Stopping));
        }
        self.state = EnvironmentState::Stopping;
        Ok(())
    }

    /// Marks a stopping environment stopped and clears isolation.
    pub fn mark_stopped(&mut self) -> Result<()> {
        if self.state != EnvironmentState::Stopping {
            return Err(illegal_transition(self.state, EnvironmentState::Stopped));
        }
        self.state = EnvironmentState::Stopped;
        self.isolation = IsolationBoundary::None;
        Ok(())
    }
}

/// Provisions and tears down [`Environment`] instances from a [`RuntimeProfile`].
///
/// Docker/Podman adapters implement this trait in `nano-sandbox-docker`.
/// Memory provisioners stay non-isolating.
#[async_trait]
pub trait EnvironmentProvisioner: Send + Sync {
    /// Stable provisioner name recorded on the environment.
    fn name(&self) -> &str;

    /// Isolation this provisioner can actually provide.
    fn isolation_boundary(&self) -> IsolationBoundary;

    /// Provisions `environment` from its bound profile.
    async fn provision(&self, environment: &mut Environment) -> Result<()>;

    /// Stops a ready environment.
    async fn stop(&self, environment: &mut Environment) -> Result<()>;
}

/// In-process provisioner used to exercise lifecycle without isolation.
///
/// Ready environments from this provisioner stay [`IsolationBoundary::None`]
/// and must not be treated as a sandbox.
#[derive(Clone, Debug, Default)]
pub struct MemoryEnvironmentProvisioner;

#[async_trait]
impl EnvironmentProvisioner for MemoryEnvironmentProvisioner {
    fn name(&self) -> &str {
        "memory"
    }

    fn isolation_boundary(&self) -> IsolationBoundary {
        IsolationBoundary::None
    }

    async fn provision(&self, environment: &mut Environment) -> Result<()> {
        environment.begin_provision(self.name())?;
        environment.mark_ready(self.isolation_boundary())
    }

    async fn stop(&self, environment: &mut Environment) -> Result<()> {
        environment.begin_stop()?;
        environment.mark_stopped()
    }
}

fn new_environment_id(profile_hash: &str) -> String {
    let counter = ENVIRONMENT_COUNTER.fetch_add(1, Ordering::Relaxed);
    sha256_hex(format!("{profile_hash}|{}|{counter}", now_ms()).as_bytes())
}

fn illegal_transition(from: EnvironmentState, to: EnvironmentState) -> GraphError {
    GraphError::InvalidGraph(format!(
        "environment cannot move from {} to {}",
        from.as_str(),
        to.as_str()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::RuntimeProfile;

    #[tokio::test]
    async fn memory_provisioner_does_not_create_isolation() {
        let mut environment =
            Environment::unprovisioned(RuntimeProfile::for_sandbox("alpine:3.20")).expect("bind");
        assert!(!environment.is_isolated());
        MemoryEnvironmentProvisioner
            .provision(&mut environment)
            .await
            .expect("provision");
        assert!(environment.is_ready());
        assert!(!environment.is_isolated());
        assert_eq!(
            environment.execution_location(),
            ExecutionLocation::HostExec
        );
        assert!(environment.require_isolated_ready().is_err());
    }
}
