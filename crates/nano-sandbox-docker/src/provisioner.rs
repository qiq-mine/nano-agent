//! Docker/Podman [`EnvironmentProvisioner`] and shared runtime state.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nano_runtime::{Environment, EnvironmentProvisioner, IsolationBoundary};
use nano_types::{GraphError, Result};

use crate::backend::DockerSandboxBackend;
use crate::engine::{EngineKind, detect_engine};
use crate::runner::{CommandRunner, TokioCommandRunner};
use crate::spec::{
    LaunchSpec, create_args, image_inspect_args, launch_spec, network_create_args,
    network_remove_args, remove_args, start_args,
};

const CLI_OUTPUT_LIMIT: usize = 64 * 1024;

/// Resolves a profile secret source to a value at provision time.
#[async_trait]
pub trait SecretResolver: Send + Sync {
    /// Returns the secret value for `source`. The value is never stored on the profile.
    async fn resolve(&self, source: &str) -> Result<String>;
}

struct LiveContainer {
    spec: LaunchSpec,
}

struct DockerRuntimeInner {
    engine: EngineKind,
    runner: Arc<dyn CommandRunner>,
    secrets: Mutex<Option<Arc<dyn SecretResolver>>>,
    workspace_parent: Mutex<PathBuf>,
    containers: Mutex<HashMap<String, LiveContainer>>,
}

/// Shared Docker/Podman runtime used by the provisioner and sandbox backend.
#[derive(Clone)]
pub struct DockerRuntime {
    inner: Arc<DockerRuntimeInner>,
}

impl DockerRuntime {
    /// Creates a runtime for `engine` using the Tokio CLI runner.
    pub fn new(engine: EngineKind) -> Self {
        Self::with_runner(engine, Arc::new(TokioCommandRunner))
    }

    /// Creates a runtime with an injected command runner.
    pub fn with_runner(engine: EngineKind, runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            inner: Arc::new(DockerRuntimeInner {
                engine,
                runner,
                secrets: Mutex::new(None),
                workspace_parent: Mutex::new(std::env::temp_dir().join("nano-sandbox-docker")),
                containers: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Detects Docker or Podman and builds a runtime.
    pub async fn detect() -> Result<Self> {
        let runner = Arc::new(TokioCommandRunner);
        let engine = detect_engine(runner.as_ref()).await?;
        Ok(Self::with_runner(engine, runner))
    }

    /// Sets an explicit secret resolver. Default is no resolver and no injection.
    pub fn with_secret_resolver(self, resolver: Arc<dyn SecretResolver>) -> Self {
        if let Ok(mut secrets) = self.inner.secrets.lock() {
            *secrets = Some(resolver);
        }
        self
    }

    /// Sets the parent directory used for implicit workspace mounts.
    pub fn with_workspace_parent(self, parent: impl Into<PathBuf>) -> Self {
        if let Ok(mut workspace_parent) = self.inner.workspace_parent.lock() {
            *workspace_parent = parent.into();
        }
        self
    }

    /// Returns the selected engine.
    pub fn engine(&self) -> EngineKind {
        self.inner.engine
    }

    /// Builds a sandbox backend bound to a ready isolated environment.
    pub fn sandbox_backend(&self, environment: &Environment) -> Result<DockerSandboxBackend> {
        environment.require_isolated_ready()?;
        let containers = self
            .inner
            .containers
            .lock()
            .map_err(|_| GraphError::InvalidGraph("sandbox container map poisoned".into()))?;
        let live = containers
            .get(environment.environment_id())
            .ok_or_else(|| {
                GraphError::InvalidGraph(format!(
                    "environment `{}` has no provisioned sandbox container",
                    environment.environment_id()
                ))
            })?;
        DockerSandboxBackend::new(
            self.clone(),
            environment.environment_id().to_owned(),
            live.spec.clone(),
            environment.profile().clone(),
        )
    }

    pub(crate) fn runner_arc(&self) -> Arc<dyn CommandRunner> {
        Arc::clone(&self.inner.runner)
    }

    pub(crate) fn spec_for(&self, environment_id: &str) -> Result<LaunchSpec> {
        let containers = self
            .inner
            .containers
            .lock()
            .map_err(|_| GraphError::InvalidGraph("sandbox container map poisoned".into()))?;
        containers
            .get(environment_id)
            .map(|live| live.spec.clone())
            .ok_or_else(|| {
                GraphError::InvalidGraph(format!(
                    "environment `{environment_id}` has no provisioned sandbox container"
                ))
            })
    }

    async fn resolve_secrets(&self, environment: &Environment) -> Result<BTreeMap<String, String>> {
        let secrets = &environment.profile().secrets;
        if secrets.is_empty() {
            return Ok(BTreeMap::new());
        }
        let resolver = self
            .inner
            .secrets
            .lock()
            .map_err(|_| GraphError::InvalidGraph("sandbox secret resolver poisoned".into()))?
            .clone();
        let Some(resolver) = resolver else {
            return Err(GraphError::InvalidGraph(
                "sandbox profile declares secrets but no secret resolver is configured; default injection is disabled".into(),
            ));
        };
        let mut resolved = BTreeMap::new();
        for secret in secrets {
            let value = resolver.resolve(&secret.source).await?;
            resolved.insert(secret.name.clone(), value);
        }
        Ok(resolved)
    }

    fn workspace_for(&self, environment: &Environment) -> Result<PathBuf> {
        if let Some(mount) = environment
            .profile()
            .mounts
            .iter()
            .find(|mount| mount.target == "/workspace")
        {
            let path = PathBuf::from(&mount.source);
            std::fs::create_dir_all(&path).map_err(|error| {
                GraphError::InvalidGraph(format!(
                    "failed to create sandbox workspace `{}`: {error}",
                    path.display()
                ))
            })?;
            return Ok(path);
        }
        let parent = self
            .inner
            .workspace_parent
            .lock()
            .map_err(|_| GraphError::InvalidGraph("sandbox workspace parent poisoned".into()))?
            .clone();
        let path = parent.join(environment.environment_id());
        std::fs::create_dir_all(&path).map_err(|error| {
            GraphError::InvalidGraph(format!(
                "failed to create sandbox workspace `{}`: {error}",
                path.display()
            ))
        })?;
        Ok(path)
    }

    async fn run_cli(&self, args: &[String]) -> Result<crate::runner::CommandOutput> {
        self.inner
            .runner
            .run(
                self.inner.engine.binary(),
                args,
                Some(30_000),
                CLI_OUTPUT_LIMIT,
            )
            .await
    }

    async fn require_success(&self, args: &[String], action: &str) -> Result<()> {
        let output = self.run_cli(args).await?;
        if output.success() {
            Ok(())
        } else {
            Err(GraphError::InvalidGraph(format!(
                "{action} failed: {}",
                first_line(&output.stderr_text(), &output.stdout_text())
            )))
        }
    }
}

/// Docker/Podman provisioner that creates a real isolation boundary.
#[derive(Clone)]
pub struct DockerEnvironmentProvisioner {
    runtime: DockerRuntime,
}

impl DockerEnvironmentProvisioner {
    /// Creates a provisioner for `engine`.
    pub fn new(engine: EngineKind) -> Self {
        Self {
            runtime: DockerRuntime::new(engine),
        }
    }

    /// Creates a provisioner around an existing runtime.
    pub fn from_runtime(runtime: DockerRuntime) -> Self {
        Self { runtime }
    }

    /// Detects Docker or Podman.
    pub async fn detect() -> Result<Self> {
        Ok(Self {
            runtime: DockerRuntime::detect().await?,
        })
    }

    /// Returns the shared runtime.
    pub fn runtime(&self) -> &DockerRuntime {
        &self.runtime
    }
}

#[async_trait]
impl EnvironmentProvisioner for DockerEnvironmentProvisioner {
    fn name(&self) -> &str {
        self.runtime.engine().provisioner_name()
    }

    fn isolation_boundary(&self) -> IsolationBoundary {
        IsolationBoundary::Sandbox
    }

    async fn provision(&self, environment: &mut Environment) -> Result<()> {
        environment.begin_provision(self.name())?;
        match self.provision_inner(environment).await {
            Ok(()) => environment.mark_ready(self.isolation_boundary()),
            Err(error) => {
                let _ = environment.mark_failed(error.to_string());
                Err(error)
            }
        }
    }

    async fn stop(&self, environment: &mut Environment) -> Result<()> {
        environment.begin_stop()?;
        let spec = self.runtime.spec_for(environment.environment_id()).ok();
        if let Some(spec) = spec {
            let _ = self
                .runtime
                .require_success(&remove_args(&spec), "remove")
                .await;
            if let Some(args) = network_remove_args(&spec) {
                let _ = self.runtime.run_cli(&args).await;
            }
            if let Ok(mut containers) = self.runtime.inner.containers.lock() {
                containers.remove(environment.environment_id());
            }
        }
        environment.mark_stopped()
    }
}

impl DockerEnvironmentProvisioner {
    async fn provision_inner(&self, environment: &Environment) -> Result<()> {
        let workspace = self.runtime.workspace_for(environment)?;
        let secrets = self.runtime.resolve_secrets(environment).await?;
        let spec = launch_spec(
            self.runtime.engine(),
            environment.environment_id(),
            environment.profile(),
            &workspace,
            &secrets,
        )?;
        self.runtime
            .require_success(&image_inspect_args(&spec.image), "image inspect")
            .await?;
        if let Some(args) = network_create_args(&spec) {
            self.runtime
                .require_success(&args, "network create")
                .await?;
        }
        self.runtime
            .require_success(&create_args(&spec), "create")
            .await?;
        self.runtime
            .require_success(&start_args(&spec), "start")
            .await?;
        let mut containers = self
            .runtime
            .inner
            .containers
            .lock()
            .map_err(|_| GraphError::InvalidGraph("sandbox container map poisoned".into()))?;
        containers.insert(
            environment.environment_id().to_owned(),
            LiveContainer { spec },
        );
        Ok(())
    }
}

fn first_line(stderr: &str, stdout: &str) -> String {
    stderr
        .lines()
        .chain(stdout.lines())
        .find(|line| !line.trim().is_empty())
        .unwrap_or("container engine command failed")
        .to_owned()
}
