//! Docker/Podman sandbox adapter.
//!
//! This crate is the first isolated execution adapter. It is separate from
//! `nano-engine` and `nano-graph`. Host execution stays on
//! [`nano_runtime::HostExecBackend`]; only this adapter implements
//! [`nano_runtime::SandboxBackend`] for a real isolation boundary.
//!
//! Defaults:
//!
//! - no secret injection
//! - network deny (`--network none`) unless the profile declares an allowlist
//! - request `env` secrets are stripped before `exec`
//!
//! [`nano_runtime::RuntimeProfile`] is not an environment. Provision with
//! [`DockerEnvironmentProvisioner`] before compiling sandbox execution.

#![warn(missing_docs)]

mod backend;
mod engine;
mod provisioner;
mod runner;
mod secrets;
mod spec;

pub use backend::{DockerSandboxBackend, sandbox_from_runtime};
pub use engine::{EngineKind, detect_engine};
pub use provisioner::{DockerEnvironmentProvisioner, DockerRuntime, SecretResolver};
pub use runner::{CommandOutput, CommandRunner, TokioCommandRunner, engine_available};
pub use secrets::{filter_request_env, looks_like_secret_name, profile_non_secret_env};
pub use spec::{
    LaunchSpec, MountSpec, NetworkMode, args_request_unrestricted_host, create_args, exec_args,
    launch_spec,
};
