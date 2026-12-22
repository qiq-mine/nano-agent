//! Translate a [`RuntimeProfile`] into Docker/Podman CLI arguments.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nano_runtime::{Mount, NetworkPolicy, PathAccess, ResourceLimits, RuntimeProfile};
use nano_types::{GraphError, Result};

use crate::engine::EngineKind;
use crate::secrets::profile_non_secret_env;

/// Network mode applied to a provisioned sandbox container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetworkMode {
    /// Deny all egress with `--network none`.
    Deny,
    /// Attach a dedicated network. Host networking is never used.
    Allowlist {
        /// Hosts recorded from the profile allowlist.
        hosts: Vec<String>,
    },
}

/// Host bind mount applied at provision time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountSpec {
    /// Host source path.
    pub source: String,
    /// Absolute POSIX target inside the container.
    pub target: String,
    /// Whether the mount is read-only.
    pub read_only: bool,
}

/// Launch specification derived from a runtime profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSpec {
    /// Engine that will run the container.
    pub engine: EngineKind,
    /// Container name.
    pub container_name: String,
    /// Image reference.
    pub image: String,
    /// Network mode. Default is deny.
    pub network: NetworkMode,
    /// Dedicated network name when [`NetworkMode::Allowlist`] is used.
    pub network_name: Option<String>,
    /// Non-secret environment variables injected at create time.
    pub env: BTreeMap<String, String>,
    /// Bind mounts.
    pub mounts: Vec<MountSpec>,
    /// Resource limits.
    pub resources: ResourceLimits,
    /// Working directory inside the container.
    pub workdir: String,
    /// Host workspace mounted at [`Self::workdir`].
    pub workspace_root: PathBuf,
}

impl LaunchSpec {
    /// Returns `true` when no secret environment variables are present.
    pub fn injects_secrets(&self) -> bool {
        self.env
            .keys()
            .any(|key| crate::secrets::looks_like_secret_name(key))
    }
}

/// Builds a launch spec. `resolved_secrets` is empty unless the caller
/// explicitly resolved profile secret injections.
pub fn launch_spec(
    engine: EngineKind,
    environment_id: &str,
    profile: &RuntimeProfile,
    workspace_root: impl AsRef<Path>,
    resolved_secrets: &BTreeMap<String, String>,
) -> Result<LaunchSpec> {
    let profile = profile.canonicalize()?;
    if profile.image.is_empty() {
        return Err(GraphError::InvalidGraph(
            "sandbox isolation requires a runtime profile image".into(),
        ));
    }
    let short_id = short_id(environment_id);
    let workspace_root = workspace_root.as_ref().to_path_buf();
    let mut mounts = mount_specs(&profile.mounts);
    if !mounts.iter().any(|mount| mount.target == "/workspace") {
        mounts.push(MountSpec {
            source: workspace_root.to_string_lossy().into_owned(),
            target: "/workspace".into(),
            read_only: false,
        });
    }
    apply_path_access(
        &mut mounts,
        &profile.writable_paths,
        &profile.readonly_paths,
    );

    let mut env = profile_non_secret_env(&profile);
    for (name, value) in resolved_secrets {
        env.insert(name.clone(), value.clone());
    }

    let (network, network_name) = match &profile.network {
        NetworkPolicy::Deny => (NetworkMode::Deny, None),
        NetworkPolicy::Allowlist { hosts } => (
            NetworkMode::Allowlist {
                hosts: hosts.clone(),
            },
            Some(format!("nano-sbx-net-{short_id}")),
        ),
    };

    Ok(LaunchSpec {
        engine,
        container_name: format!("nano-sbx-{short_id}"),
        image: profile.image,
        network,
        network_name,
        env,
        mounts,
        resources: profile.resources,
        workdir: "/workspace".into(),
        workspace_root,
    })
}

/// CLI arguments for `network create` when an allowlist network is required.
pub fn network_create_args(spec: &LaunchSpec) -> Option<Vec<String>> {
    spec.network_name
        .as_ref()
        .map(|name| vec!["network".into(), "create".into(), name.clone()])
}

/// CLI arguments for `create`. Defaults deny network and omit host secrets.
pub fn create_args(spec: &LaunchSpec) -> Vec<String> {
    let mut args = vec![
        "create".into(),
        "--name".into(),
        spec.container_name.clone(),
        "--cap-drop".into(),
        "ALL".into(),
        "--security-opt".into(),
        "no-new-privileges:true".into(),
        "--read-only".into(),
        "--tmpfs".into(),
        "/tmp:rw,nosuid,nodev,noexec,size=67108864".into(),
        "--workdir".into(),
        spec.workdir.clone(),
    ];
    match &spec.network {
        NetworkMode::Deny => {
            args.push("--network".into());
            args.push("none".into());
        }
        NetworkMode::Allowlist { .. } => {
            args.push("--network".into());
            args.push(
                spec.network_name
                    .clone()
                    .unwrap_or_else(|| "nano-sbx-net".into()),
            );
        }
    }
    if let Some(memory) = spec.resources.memory_bytes {
        args.push("--memory".into());
        args.push(memory.to_string());
    }
    if let Some(cpu_millis) = spec.resources.cpu_millis {
        args.push("--cpus".into());
        args.push(format!("{:.3}", f64::from(cpu_millis) / 1000.0));
    }
    if let Some(pids) = spec.resources.max_processes {
        args.push("--pids-limit".into());
        args.push(pids.to_string());
    }
    for mount in &spec.mounts {
        let mode = if mount.read_only { "ro" } else { "rw" };
        args.push("-v".into());
        args.push(format!("{}:{}:{mode}", mount.source, mount.target));
    }
    for (key, value) in &spec.env {
        args.push("-e".into());
        args.push(format!("{key}={value}"));
    }
    args.push(spec.image.clone());
    args.push("sleep".into());
    args.push("infinity".into());
    args
}

/// CLI arguments for `start`.
pub fn start_args(spec: &LaunchSpec) -> Vec<String> {
    vec!["start".into(), spec.container_name.clone()]
}

/// CLI arguments for `exec`. Request secrets must already be filtered.
pub fn exec_args(
    spec: &LaunchSpec,
    cwd: &str,
    env: &BTreeMap<String, String>,
    argv: &[String],
    shell: bool,
    command: Option<&str>,
) -> Result<Vec<String>> {
    let mut args = vec!["exec".into(), "--workdir".into(), cwd.to_owned()];
    for (key, value) in env {
        args.push("-e".into());
        args.push(format!("{key}={value}"));
    }
    args.push(spec.container_name.clone());
    if shell {
        let script = command
            .map(ToOwned::to_owned)
            .or_else(|| argv.first().cloned())
            .ok_or_else(|| GraphError::InvalidGraph("shell command is empty".into()))?;
        args.push("sh".into());
        args.push("-c".into());
        args.push(script);
    } else {
        if argv.is_empty() {
            return Err(GraphError::InvalidGraph("argv must not be empty".into()));
        }
        args.extend(argv.iter().cloned());
    }
    Ok(args)
}

/// Reserved environment marker used to find descendants of one sandbox exec
/// during cancellation/timeout cleanup. It is injected by the exec wrapper,
/// not accepted from request env.
pub(crate) const SANDBOX_EXEC_MARKER: &str = "NANO_SANDBOX_EXEC_ID";

/// CLI arguments for a tracked `exec` that records its process-group leader
/// PID in `pid_file` and carries [`SANDBOX_EXEC_MARKER`] so cancellation can
/// kill both the process group and any descendants.
pub(crate) fn pid_file_for(exec_id: &str) -> String {
    format!("/tmp/nano-sandbox-{exec_id}.pid")
}

pub(crate) fn tracked_exec_args(
    spec: &LaunchSpec,
    cwd: &str,
    env: &BTreeMap<String, String>,
    argv: &[String],
    shell: bool,
    command: Option<&str>,
    exec_id: &str,
) -> Result<Vec<String>> {
    let pid_file = pid_file_for(exec_id);
    let mut args = vec!["exec".into(), "--workdir".into(), cwd.to_owned()];
    for (key, value) in env {
        if key == SANDBOX_EXEC_MARKER {
            continue;
        }
        args.push("-e".into());
        args.push(format!("{key}={value}"));
    }
    args.push(spec.container_name.clone());
    args.push("sh".into());
    args.push("-c".into());
    // $$ is the exec process and its process-group/session leader. Writing the
    // pid before `exec` lets cleanup kill the group even if the command later
    // daemonizes; keeping the marker env catches descendants that change pgrp.
    if shell {
        let script = command
            .map(ToOwned::to_owned)
            .or_else(|| argv.first().cloned())
            .ok_or_else(|| GraphError::InvalidGraph("shell command is empty".into()))?;
        args.push(format!(
            "export {marker}='{exec_id}'; echo $$ > \"$1\" 2>/dev/null; exec sh -c \"$2\"",
            marker = SANDBOX_EXEC_MARKER,
        ));
        args.push("sh".into());
        args.push(pid_file.clone());
        args.push(script);
    } else {
        if argv.is_empty() {
            return Err(GraphError::InvalidGraph("argv must not be empty".into()));
        }
        args.push(format!(
            "export {marker}='{exec_id}'; echo $$ > \"$1\" 2>/dev/null; shift; exec \"$@\"",
            marker = SANDBOX_EXEC_MARKER,
        ));
        args.push("sh".into());
        args.push(pid_file.clone());
        args.extend(argv.iter().cloned());
    }
    Ok(args)
}

/// CLI arguments that kill the in-container process group and any marked
/// descendants for one tracked exec, then remove its pid file.
pub(crate) fn cleanup_exec_args(spec: &LaunchSpec, exec_id: &str, pid_file: &str) -> Vec<String> {
    let script = format!(
        r#"marker='{marker}={exec_id}'; pidfile="$1";
if [ -f "$pidfile" ]; then
  pid=$(cat "$pidfile" 2>/dev/null);
  if [ -n "$pid" ]; then
    kill -KILL -"$pid" 2>/dev/null;
    kill -KILL "$pid" 2>/dev/null;
  fi;
fi;
for envf in /proc/[0-9]*/environ; do
  [ -r "$envf" ] || continue;
  if tr '\000' '\n' < "$envf" 2>/dev/null | grep -qx "$marker"; then
    p=${{envf#/proc/}};
    p=${{p%/environ}};
    kill -KILL "$p" 2>/dev/null;
  fi;
done;
rm -f "$pidfile""#,
        marker = SANDBOX_EXEC_MARKER,
    );
    vec![
        "exec".into(),
        spec.container_name.clone(),
        "sh".into(),
        "-c".into(),
        script,
        "sh".into(),
        pid_file.to_owned(),
    ]
}

/// CLI arguments for forced removal.
pub fn remove_args(spec: &LaunchSpec) -> Vec<String> {
    vec!["rm".into(), "-f".into(), spec.container_name.clone()]
}

/// CLI arguments for removing an allowlist network.
pub fn network_remove_args(spec: &LaunchSpec) -> Option<Vec<String>> {
    spec.network_name
        .as_ref()
        .map(|name| vec!["network".into(), "rm".into(), name.clone()])
}

/// CLI arguments that check whether the image is present locally.
pub fn image_inspect_args(image: &str) -> Vec<String> {
    vec!["image".into(), "inspect".into(), image.to_owned()]
}

/// Returns `true` when `args` request a forbidden host or privileged mode.
pub fn args_request_unrestricted_host(args: &[String]) -> bool {
    args.windows(2).any(|pair| {
        matches!(
            (pair[0].as_str(), pair[1].as_str()),
            ("--network", "host") | ("--pid", "host") | ("--userns", "host") | ("--ipc", "host")
        )
    }) || args
        .iter()
        .any(|arg| arg == "--privileged" || arg == "--network=host")
}

fn mount_specs(mounts: &[Mount]) -> Vec<MountSpec> {
    mounts
        .iter()
        .map(|mount| MountSpec {
            source: mount.source.clone(),
            target: mount.target.clone(),
            read_only: mount.access == PathAccess::ReadOnly,
        })
        .collect()
}

fn apply_path_access(mounts: &mut [MountSpec], writable: &[String], readonly: &[String]) {
    for mount in mounts {
        if readonly.iter().any(|path| path == &mount.target) {
            mount.read_only = true;
        }
        if writable.iter().any(|path| path == &mount.target) {
            mount.read_only = false;
        }
    }
}

fn short_id(environment_id: &str) -> String {
    environment_id
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .take(12)
        .collect::<String>()
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nano_runtime::{NetworkPolicy, RuntimeProfile};

    #[test]
    fn default_launch_denies_network_and_injects_no_secrets() {
        let spec = launch_spec(
            EngineKind::Docker,
            "abcdef1234567890",
            &RuntimeProfile::for_sandbox("alpine:3.20"),
            "/tmp/workspace",
            &BTreeMap::new(),
        )
        .expect("spec");
        assert_eq!(spec.network, NetworkMode::Deny);
        assert!(spec.env.is_empty());
        assert!(!spec.injects_secrets());
        let args = create_args(&spec);
        assert!(args.windows(2).any(|pair| pair == ["--network", "none"]));
        assert!(!args.iter().any(|arg| arg == "-e"));
        assert!(!args_request_unrestricted_host(&args));
        assert!(args.iter().any(|arg| arg == "--cap-drop"));
        assert!(args.iter().any(|arg| arg == "--read-only"));
    }

    #[test]
    fn allowlist_uses_dedicated_network_not_host() {
        let profile =
            RuntimeProfile::for_sandbox("alpine:3.20").with_network(NetworkPolicy::Allowlist {
                hosts: vec!["example.com".into()],
            });
        let spec = launch_spec(
            EngineKind::Podman,
            "abcdef1234567890",
            &profile,
            "/tmp/workspace",
            &BTreeMap::new(),
        )
        .expect("spec");
        let args = create_args(&spec);
        assert!(!args.windows(2).any(|pair| pair == ["--network", "none"]));
        assert!(!args.windows(2).any(|pair| pair == ["--network", "host"]));
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--network" && pair[1].starts_with("nano-sbx-net-"))
        );
        assert!(!args_request_unrestricted_host(&args));
        let network = network_create_args(&spec).expect("network");
        assert_eq!(network[0], "network");
        assert_eq!(network[1], "create");
    }

    #[test]
    fn profile_env_is_injected_without_host_inheritance() {
        let profile = RuntimeProfile::for_sandbox("alpine:3.20").with_env("LANG", "C");
        let spec = launch_spec(
            EngineKind::Docker,
            "abcdef1234567890",
            &profile,
            "/tmp/workspace",
            &BTreeMap::new(),
        )
        .expect("spec");
        let args = create_args(&spec);
        assert!(args.windows(2).any(|pair| pair == ["-e", "LANG=C"]));
        assert!(!spec.injects_secrets());
    }
}
