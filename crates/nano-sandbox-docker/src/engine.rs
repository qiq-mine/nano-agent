//! Docker and Podman engine selection.

use nano_types::{GraphError, Result};

use crate::runner::{CommandRunner, engine_available};

/// Container engine used by the adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineKind {
    /// Docker CLI and daemon.
    Docker,
    /// Podman CLI. Commands stay Docker-compatible.
    Podman,
}

impl EngineKind {
    /// CLI binary name.
    pub const fn binary(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }

    /// Stable provisioner name recorded on [`nano_runtime::Environment`].
    pub const fn provisioner_name(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }
}

/// Detects an available engine, preferring Docker and then Podman.
pub async fn detect_engine(runner: &dyn CommandRunner) -> Result<EngineKind> {
    if engine_available(runner, EngineKind::Docker.binary()).await {
        return Ok(EngineKind::Docker);
    }
    if engine_available(runner, EngineKind::Podman.binary()).await {
        return Ok(EngineKind::Podman);
    }
    Err(GraphError::InvalidGraph(
        "neither Docker nor Podman is available for sandbox provisioning".into(),
    ))
}
