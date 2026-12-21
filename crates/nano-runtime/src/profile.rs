//! Declarative runtime profile. A profile is not an execution environment.

use std::collections::{BTreeMap, BTreeSet};

use nano_types::{GraphError, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backend::normalize_virtual_path;
use crate::canonical::{canonical_json_bytes, sha256_hex};

/// Read or write access for a mount or path range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathAccess {
    /// Path may be read and written.
    #[default]
    ReadWrite,
    /// Path may only be read.
    ReadOnly,
}

impl PathAccess {
    /// Returns the stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadWrite => "read_write",
            Self::ReadOnly => "read_only",
        }
    }
}

/// Host path mounted into a provisioned environment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    /// Host source path.
    pub source: String,
    /// Absolute POSIX target inside the environment.
    pub target: String,
    /// Whether the mount is writable.
    #[serde(default)]
    pub access: PathAccess,
}

/// Network policy applied when a profile is provisioned.
///
/// The default is [`NetworkPolicy::Deny`]. An allowlist is the only way to
/// permit egress.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicy {
    /// Deny all network egress.
    #[default]
    Deny,
    /// Allow only the listed hosts or domains.
    Allowlist {
        /// Hosts or domains permitted for egress.
        hosts: Vec<String>,
    },
}

impl NetworkPolicy {
    /// Returns `true` when egress is denied.
    pub fn is_deny(&self) -> bool {
        matches!(self, Self::Deny)
    }
}

/// Named secret injected at provision time.
///
/// The profile stores the secret name and source, never the secret value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretInjection {
    /// Environment variable or mount name that receives the secret.
    pub name: String,
    /// Provisioner-specific source identifier. Not the secret value.
    pub source: String,
}

/// CPU, memory, wall-clock, and process limits.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceLimits {
    /// CPU quota in millicores. `None` means the provisioner default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_millis: Option<u32>,
    /// Memory limit in bytes. `None` means the provisioner default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    /// Wall-clock timeout in milliseconds. `None` means the provisioner default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Maximum process count. `None` means the provisioner default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_processes: Option<u32>,
}

/// Declarative isolation and resource specification.
///
/// A [`RuntimeProfile`] describes the image, mounts, path access, network
/// allowlist, environment, secret injection, and resource limits that a
/// provisioner should apply. It is not an execution environment. Isolated
/// execution is available only after the profile is provisioned into a ready
/// [`crate::Environment`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeProfile {
    /// Image reference used by an isolation adapter. Empty until declared.
    #[serde(default)]
    pub image: String,
    /// Host mounts applied at provision time.
    #[serde(default)]
    pub mounts: Vec<Mount>,
    /// Writable path prefixes inside the environment.
    #[serde(default)]
    pub writable_paths: Vec<String>,
    /// Read-only path prefixes inside the environment.
    #[serde(default)]
    pub readonly_paths: Vec<String>,
    /// Network policy. Defaults to deny.
    #[serde(default)]
    pub network: NetworkPolicy,
    /// Non-secret environment variables.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Secret injection. Empty means no secrets are injected.
    #[serde(default)]
    pub secrets: Vec<SecretInjection>,
    /// CPU, memory, time, and process limits.
    #[serde(default)]
    pub resources: ResourceLimits,
}

impl Default for RuntimeProfile {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeProfile {
    /// Creates a profile with network deny and no secrets.
    pub fn new() -> Self {
        Self {
            image: String::new(),
            mounts: Vec::new(),
            writable_paths: Vec::new(),
            readonly_paths: Vec::new(),
            network: NetworkPolicy::Deny,
            env: BTreeMap::new(),
            secrets: Vec::new(),
            resources: ResourceLimits::default(),
        }
    }

    /// Creates a sandbox-oriented profile for `image`.
    pub fn for_sandbox(image: impl Into<String>) -> Self {
        let mut profile = Self::new();
        profile.image = image.into();
        profile
    }

    /// Sets the image reference.
    pub fn with_image(mut self, image: impl Into<String>) -> Self {
        self.image = image.into();
        self
    }

    /// Adds a mount.
    pub fn with_mount(mut self, mount: Mount) -> Self {
        self.mounts.push(mount);
        self
    }

    /// Adds a writable path prefix.
    pub fn with_writable_path(mut self, path: impl Into<String>) -> Self {
        self.writable_paths.push(path.into());
        self
    }

    /// Adds a read-only path prefix.
    pub fn with_readonly_path(mut self, path: impl Into<String>) -> Self {
        self.readonly_paths.push(path.into());
        self
    }

    /// Sets the network policy.
    pub fn with_network(mut self, network: NetworkPolicy) -> Self {
        self.network = network;
        self
    }

    /// Inserts a non-secret environment variable.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    /// Adds a secret injection. The secret value is not stored on the profile.
    pub fn with_secret(mut self, secret: SecretInjection) -> Self {
        self.secrets.push(secret);
        self
    }

    /// Sets resource limits.
    pub fn with_resources(mut self, resources: ResourceLimits) -> Self {
        self.resources = resources;
        self
    }

    /// Returns `true` when no secrets will be injected.
    pub fn injects_secrets(&self) -> bool {
        !self.secrets.is_empty()
    }

    /// A profile is never itself an isolated environment.
    pub const fn is_isolated_environment(&self) -> bool {
        false
    }

    /// A profile is never provisioned. Provisioning produces an [`crate::Environment`].
    pub const fn is_provisioned(&self) -> bool {
        false
    }

    /// Validates and canonicalizes the profile.
    pub fn canonicalize(&self) -> Result<Self> {
        let mut profile = self.clone();
        profile.image = profile.image.trim().to_owned();
        profile.mounts = canonicalize_mounts(&profile.mounts)?;
        profile.writable_paths = canonicalize_paths(&profile.writable_paths, "writable_paths")?;
        profile.readonly_paths = canonicalize_paths(&profile.readonly_paths, "readonly_paths")?;
        reject_overlapping_access(&profile.writable_paths, &profile.readonly_paths)?;
        profile.network = canonicalize_network(&profile.network)?;
        profile.env = canonicalize_env(&profile.env)?;
        profile.secrets = canonicalize_secrets(&profile.secrets)?;
        validate_resources(&profile.resources)?;
        Ok(profile)
    }

    /// Returns the canonical JSON used for [`Self::runtime_profile_hash`].
    pub fn canonical_value(&self) -> Result<Value> {
        let profile = self.canonicalize()?;
        serde_json::to_value(profile).map_err(GraphError::from)
    }

    /// SHA-256 of the canonical profile JSON, lowercase hex.
    ///
    /// AgentDefinition records this value as `runtime_profile_hash`.
    pub fn runtime_profile_hash(&self) -> Result<String> {
        let value = self.canonical_value()?;
        let bytes = canonical_json_bytes(&value)?;
        Ok(sha256_hex(&bytes))
    }
}

fn canonicalize_mounts(mounts: &[Mount]) -> Result<Vec<Mount>> {
    let mut canonical = Vec::with_capacity(mounts.len());
    let mut targets = BTreeSet::new();
    for mount in mounts {
        if mount.source.trim().is_empty() {
            return Err(GraphError::InvalidGraph(
                "runtime profile mount source must not be empty".into(),
            ));
        }
        if mount.source.contains('\0') {
            return Err(GraphError::InvalidGraph(
                "runtime profile mount source contains NUL".into(),
            ));
        }
        let target = normalize_profile_path(&mount.target, "mount target")?;
        if !targets.insert(target.clone()) {
            return Err(GraphError::InvalidGraph(format!(
                "runtime profile mount target `{target}` is duplicated"
            )));
        }
        canonical.push(Mount {
            source: mount.source.clone(),
            target,
            access: mount.access,
        });
    }
    canonical.sort_by(|left, right| left.target.cmp(&right.target));
    Ok(canonical)
}

fn canonicalize_paths(paths: &[String], field: &str) -> Result<Vec<String>> {
    let mut canonical = BTreeSet::new();
    for path in paths {
        canonical.insert(normalize_profile_path(path, field)?);
    }
    Ok(canonical.into_iter().collect())
}

fn reject_overlapping_access(writable: &[String], readonly: &[String]) -> Result<()> {
    for write in writable {
        if readonly.iter().any(|read| read == write) {
            return Err(GraphError::InvalidGraph(format!(
                "runtime profile path `{write}` cannot be both writable and read-only"
            )));
        }
    }
    Ok(())
}

fn canonicalize_network(network: &NetworkPolicy) -> Result<NetworkPolicy> {
    match network {
        NetworkPolicy::Deny => Ok(NetworkPolicy::Deny),
        NetworkPolicy::Allowlist { hosts } => {
            if hosts.is_empty() {
                return Err(GraphError::InvalidGraph(
                    "runtime profile network allowlist must not be empty".into(),
                ));
            }
            let mut canonical = BTreeSet::new();
            for host in hosts {
                let host = host.trim().to_ascii_lowercase();
                if host.is_empty() || host.contains('\0') || host.contains('/') {
                    return Err(GraphError::InvalidGraph(format!(
                        "runtime profile network host `{host}` is invalid"
                    )));
                }
                canonical.insert(host);
            }
            Ok(NetworkPolicy::Allowlist {
                hosts: canonical.into_iter().collect(),
            })
        }
    }
}

fn canonicalize_env(env: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>> {
    let mut canonical = BTreeMap::new();
    for (key, value) in env {
        let key = key.trim();
        if key.is_empty() || key.contains('\0') || key.contains('=') {
            return Err(GraphError::InvalidGraph(format!(
                "runtime profile env key `{key}` is invalid"
            )));
        }
        if value.contains('\0') {
            return Err(GraphError::InvalidGraph(format!(
                "runtime profile env `{key}` contains NUL"
            )));
        }
        canonical.insert(key.to_owned(), value.clone());
    }
    Ok(canonical)
}

fn canonicalize_secrets(secrets: &[SecretInjection]) -> Result<Vec<SecretInjection>> {
    let mut canonical = Vec::with_capacity(secrets.len());
    let mut names = BTreeSet::new();
    for secret in secrets {
        let name = secret.name.trim();
        let source = secret.source.trim();
        if name.is_empty() || name.contains('\0') || name.contains('=') {
            return Err(GraphError::InvalidGraph(
                "runtime profile secret name is invalid".into(),
            ));
        }
        if source.is_empty() || source.contains('\0') {
            return Err(GraphError::InvalidGraph(format!(
                "runtime profile secret `{name}` is missing a source"
            )));
        }
        if !names.insert(name.to_owned()) {
            return Err(GraphError::InvalidGraph(format!(
                "runtime profile secret `{name}` is duplicated"
            )));
        }
        canonical.push(SecretInjection {
            name: name.to_owned(),
            source: source.to_owned(),
        });
    }
    canonical.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(canonical)
}

fn validate_resources(resources: &ResourceLimits) -> Result<()> {
    if resources.cpu_millis == Some(0) {
        return Err(GraphError::InvalidGraph(
            "runtime profile cpu_millis must be greater than 0".into(),
        ));
    }
    if resources.memory_bytes == Some(0) {
        return Err(GraphError::InvalidGraph(
            "runtime profile memory_bytes must be greater than 0".into(),
        ));
    }
    if resources.timeout_ms == Some(0) {
        return Err(GraphError::InvalidGraph(
            "runtime profile timeout_ms must be greater than 0".into(),
        ));
    }
    if resources.max_processes == Some(0) {
        return Err(GraphError::InvalidGraph(
            "runtime profile max_processes must be greater than 0".into(),
        ));
    }
    Ok(())
}

fn normalize_profile_path(path: &str, field: &str) -> Result<String> {
    normalize_virtual_path(path).map_err(|error| {
        GraphError::InvalidGraph(format!(
            "runtime profile {field} `{path}` is invalid: {error}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_profile_denies_network_and_injects_no_secrets() {
        let profile = RuntimeProfile::new();
        assert!(profile.network.is_deny());
        assert!(!profile.injects_secrets());
        assert!(profile.secrets.is_empty());
        assert!(!profile.is_provisioned());
        assert!(!profile.is_isolated_environment());
    }

    #[test]
    fn hash_is_stable_across_mount_and_host_order() {
        let left = RuntimeProfile::for_sandbox("alpine:3.20")
            .with_mount(Mount {
                source: "/tmp/b".into(),
                target: "/workspace/b".into(),
                access: PathAccess::ReadOnly,
            })
            .with_mount(Mount {
                source: "/tmp/a".into(),
                target: "/workspace/a".into(),
                access: PathAccess::ReadWrite,
            })
            .with_network(NetworkPolicy::Allowlist {
                hosts: vec!["B.Example".into(), "a.example".into()],
            })
            .with_writable_path("/workspace/./out")
            .with_readonly_path("/opt/../opt/share");
        let right = RuntimeProfile::for_sandbox("alpine:3.20")
            .with_mount(Mount {
                source: "/tmp/a".into(),
                target: "/workspace/a".into(),
                access: PathAccess::ReadWrite,
            })
            .with_mount(Mount {
                source: "/tmp/b".into(),
                target: "/workspace/b".into(),
                access: PathAccess::ReadOnly,
            })
            .with_network(NetworkPolicy::Allowlist {
                hosts: vec!["a.example".into(), "b.example".into()],
            })
            .with_writable_path("/workspace/out")
            .with_readonly_path("/opt/share");
        assert_eq!(
            left.runtime_profile_hash().expect("left"),
            right.runtime_profile_hash().expect("right")
        );
    }
}
