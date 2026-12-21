use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use nano_prebuilt::{ExecutionLocation, FnModel, FnTool, ToolRegistry};
use nano_runtime::{
    Backend, EditResult, Environment, EnvironmentProvisioner, EnvironmentState, ExecOutput,
    ExecRequest, ExecutionLocation as RuntimeLocation, FileInfo, GrepHit, IsolationBoundary,
    MemoryEnvironmentProvisioner, Mount, NetworkPolicy, PathAccess, ReadResult, ResourceLimits,
    RuntimeProfile, SandboxBackend, SecretInjection, WriteResult, create_deep_agent,
};
use nano_types::{GraphError, Result};

fn idle_model() -> FnModel<impl Fn(&[nano_prebuilt::Message]) -> Result<nano_prebuilt::Message>> {
    FnModel::new(|_messages: &[nano_prebuilt::Message]| {
        Ok(nano_prebuilt::Message::assistant("idle"))
    })
}

fn sandbox_profile() -> RuntimeProfile {
    RuntimeProfile::for_sandbox("alpine:3.20")
        .with_mount(Mount {
            source: "/tmp/workspace".into(),
            target: "/workspace".into(),
            access: PathAccess::ReadWrite,
        })
        .with_writable_path("/workspace")
        .with_readonly_path("/opt/share")
        .with_network(NetworkPolicy::Deny)
        .with_env("LANG", "C")
        .with_resources(ResourceLimits {
            cpu_millis: Some(500),
            memory_bytes: Some(64 * 1024 * 1024),
            timeout_ms: Some(5_000),
            max_processes: Some(32),
        })
}

struct FakeSandboxProvisioner;

#[async_trait]
impl EnvironmentProvisioner for FakeSandboxProvisioner {
    fn name(&self) -> &str {
        "fake-sandbox"
    }

    fn isolation_boundary(&self) -> IsolationBoundary {
        IsolationBoundary::Sandbox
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

struct DummySandbox;

#[async_trait]
impl Backend for DummySandbox {
    async fn ls(&self, _path: &str) -> Result<Vec<FileInfo>> {
        Ok(Vec::new())
    }

    async fn read(&self, _path: &str, _offset: usize, _limit: usize) -> Result<ReadResult> {
        Ok(ReadResult {
            content: String::new(),
            truncated: false,
        })
    }

    async fn write(&self, path: &str, content: &str, _create_only: bool) -> Result<WriteResult> {
        Ok(WriteResult {
            path: path.into(),
            bytes: content.len(),
        })
    }

    async fn edit(
        &self,
        path: &str,
        _old: &str,
        _new: &str,
        _replace_all: bool,
    ) -> Result<EditResult> {
        Ok(EditResult {
            path: path.into(),
            replacements: 0,
        })
    }

    async fn glob(&self, _pattern: &str, _base: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    async fn grep(&self, _query: &str, _base: &str, _max_hits: usize) -> Result<Vec<GrepHit>> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl SandboxBackend for DummySandbox {
    async fn execute(&self, _req: ExecRequest) -> Result<ExecOutput> {
        Ok(ExecOutput {
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            truncated: false,
            execution_location: ExecutionLocation::Sandbox,
        })
    }
}

#[test]
fn profile_is_not_an_environment() {
    let profile = sandbox_profile();
    assert!(!profile.is_provisioned());
    assert!(!profile.is_isolated_environment());
    assert!(profile.network.is_deny());
    assert!(!profile.injects_secrets());
    assert_eq!(profile.image, "alpine:3.20");
    assert_eq!(profile.mounts.len(), 1);
    assert_eq!(profile.writable_paths, vec!["/workspace".to_string()]);
    assert_eq!(profile.readonly_paths, vec!["/opt/share".to_string()]);
    assert_eq!(profile.resources.max_processes, Some(32));
}

#[test]
fn default_profile_denies_network_and_injects_no_secrets() {
    let profile = RuntimeProfile::new();
    assert!(matches!(profile.network, NetworkPolicy::Deny));
    assert!(profile.secrets.is_empty());
    assert!(profile.env.is_empty());
}

#[test]
fn profile_hash_changes_when_limits_or_secrets_change() {
    let base = sandbox_profile();
    let with_secret = sandbox_profile().with_secret(SecretInjection {
        name: "TOKEN".into(),
        source: "vault:token".into(),
    });
    let with_cpu = sandbox_profile().with_resources(ResourceLimits {
        cpu_millis: Some(250),
        memory_bytes: Some(64 * 1024 * 1024),
        timeout_ms: Some(5_000),
        max_processes: Some(32),
    });
    let base_hash = base.runtime_profile_hash().expect("base");
    assert_ne!(
        base_hash,
        with_secret.runtime_profile_hash().expect("secret")
    );
    assert_ne!(base_hash, with_cpu.runtime_profile_hash().expect("cpu"));
    assert_eq!(base_hash.len(), 64);
}

#[test]
fn invalid_profile_is_rejected() {
    let overlap = RuntimeProfile::new()
        .with_writable_path("/workspace")
        .with_readonly_path("/workspace");
    assert!(overlap.canonicalize().is_err());

    let empty_allowlist =
        RuntimeProfile::new().with_network(NetworkPolicy::Allowlist { hosts: Vec::new() });
    assert!(empty_allowlist.canonicalize().is_err());

    let zero_cpu = RuntimeProfile::new().with_resources(ResourceLimits {
        cpu_millis: Some(0),
        ..ResourceLimits::default()
    });
    assert!(zero_cpu.canonicalize().is_err());
}

#[tokio::test]
async fn unprovisioned_environment_is_not_isolated() {
    let environment = Environment::unprovisioned(sandbox_profile()).expect("bind");
    assert_eq!(environment.state(), EnvironmentState::Unprovisioned);
    assert!(!environment.is_ready());
    assert!(!environment.is_isolated());
    assert_eq!(environment.isolation(), IsolationBoundary::None);
    assert_eq!(environment.execution_location(), RuntimeLocation::HostExec);
    assert!(environment.require_isolated_ready().is_err());
    assert_eq!(
        environment.profile_hash(),
        sandbox_profile().runtime_profile_hash().expect("hash")
    );
}

#[tokio::test]
async fn lifecycle_provision_stop_and_reprovision() {
    let mut environment = Environment::unprovisioned(sandbox_profile()).expect("bind");
    FakeSandboxProvisioner
        .provision(&mut environment)
        .await
        .expect("provision");
    assert_eq!(environment.state(), EnvironmentState::Ready);
    assert!(environment.is_isolated());
    assert_eq!(environment.execution_location(), RuntimeLocation::Sandbox);
    assert_eq!(environment.provisioner(), Some("fake-sandbox"));
    environment.require_isolated_ready().expect("isolated");

    FakeSandboxProvisioner
        .stop(&mut environment)
        .await
        .expect("stop");
    assert_eq!(environment.state(), EnvironmentState::Stopped);
    assert!(!environment.is_isolated());
    assert_eq!(environment.execution_location(), RuntimeLocation::HostExec);

    FakeSandboxProvisioner
        .provision(&mut environment)
        .await
        .expect("reprovision");
    assert!(environment.is_isolated());
}

#[tokio::test]
async fn memory_provisioner_ready_environment_is_not_a_sandbox() {
    let mut environment = Environment::unprovisioned(sandbox_profile()).expect("bind");
    MemoryEnvironmentProvisioner
        .provision(&mut environment)
        .await
        .expect("provision");
    assert!(environment.is_ready());
    assert!(!environment.is_isolated());
    assert_eq!(environment.isolation(), IsolationBoundary::None);
    assert!(environment.require_isolated_ready().is_err());
}

#[tokio::test]
async fn illegal_lifecycle_transitions_are_rejected() {
    let mut environment = Environment::unprovisioned(sandbox_profile()).expect("bind");
    assert!(environment.mark_ready(IsolationBoundary::Sandbox).is_err());
    assert!(environment.begin_stop().is_err());

    environment.begin_provision("fake-sandbox").expect("begin");
    environment.mark_failed("engine missing").expect("fail");
    assert_eq!(environment.state(), EnvironmentState::Failed);
    assert!(!environment.is_isolated());
    assert_eq!(environment.failure(), Some("engine missing"));
}

#[tokio::test]
async fn sandbox_isolation_requires_an_image() {
    let mut environment = Environment::unprovisioned(RuntimeProfile::new()).expect("bind");
    environment.begin_provision("fake-sandbox").expect("begin");
    let error = environment
        .mark_ready(IsolationBoundary::Sandbox)
        .expect_err("image required");
    assert!(matches!(error, GraphError::InvalidGraph(_)));
}

#[test]
fn attaching_only_a_profile_does_not_enable_sandbox() {
    let agent = create_deep_agent(Arc::new(idle_model()))
        .runtime_profile(sandbox_profile())
        .compile()
        .expect("compile");
    let hash = sandbox_profile().runtime_profile_hash().expect("hash");
    assert_eq!(agent.runtime_profile_hash(), Some(hash.as_str()));
    assert!(agent.environment().is_none());
}

#[test]
fn sandbox_backend_without_environment_is_rejected() {
    let error = match create_deep_agent(Arc::new(idle_model()))
        .runtime_profile(sandbox_profile())
        .sandbox(Arc::new(DummySandbox))
        .compile()
    {
        Ok(_) => panic!("profile is not an environment"),
        Err(error) => error,
    };
    let message = error.to_string();
    assert!(
        message.contains("runtime profile is not an environment"),
        "{message}"
    );
}

#[tokio::test]
async fn unprovisioned_environment_cannot_compile_as_sandbox() {
    let environment = Environment::unprovisioned(sandbox_profile()).expect("bind");
    let error = match create_deep_agent(Arc::new(idle_model()))
        .environment(environment)
        .sandbox(Arc::new(DummySandbox))
        .compile()
    {
        Ok(_) => panic!("unprovisioned environment must not compile as sandbox"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("provisioned ready environment"));
}

#[tokio::test]
async fn memory_environment_cannot_compile_as_sandbox() {
    let mut environment = Environment::unprovisioned(sandbox_profile()).expect("bind");
    MemoryEnvironmentProvisioner
        .provision(&mut environment)
        .await
        .expect("provision");
    let error = match create_deep_agent(Arc::new(idle_model()))
        .environment(environment)
        .sandbox(Arc::new(DummySandbox))
        .compile()
    {
        Ok(_) => panic!("non-isolated environment must not compile as sandbox"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("not an isolated environment"));
}

#[tokio::test]
async fn isolated_ready_environment_compiles_with_sandbox() {
    let mut environment = Environment::unprovisioned(sandbox_profile()).expect("bind");
    FakeSandboxProvisioner
        .provision(&mut environment)
        .await
        .expect("provision");
    let hash = environment.profile_hash().to_owned();
    let agent = create_deep_agent(Arc::new(idle_model()))
        .runtime_profile(sandbox_profile())
        .environment(environment)
        .sandbox(Arc::new(DummySandbox))
        .compile()
        .expect("compile");
    assert_eq!(agent.runtime_profile_hash(), Some(hash.as_str()));
    assert!(agent.environment().expect("environment").is_isolated());
}

#[test]
fn definition_hash_includes_runtime_profile() {
    let without = create_deep_agent(Arc::new(idle_model()))
        .compile()
        .expect("without");
    let with_profile = create_deep_agent(Arc::new(idle_model()))
        .runtime_profile(sandbox_profile())
        .compile()
        .expect("with profile");
    assert_ne!(without.definition_hash(), with_profile.definition_hash());
    assert!(without.runtime_profile_hash().is_none());
}

#[test]
fn tool_registration_declares_execution_location() {
    let mut registry = ToolRegistry::new();
    registry.register(
        FnTool::new("mcp_echo", "mcp", |_args| Ok(serde_json::json!("ok")))
            .with_execution_location(ExecutionLocation::McpStdio),
    );
    registry.register(
        FnTool::new("sandboxed", "sandbox", |_args| Ok(serde_json::json!("ok")))
            .with_execution_location(ExecutionLocation::Sandbox),
    );
    registry.register(
        FnTool::new("hosted", "host", |_args| Ok(serde_json::json!("ok")))
            .with_execution_location(ExecutionLocation::HostExec),
    );
    registry.register(
        FnTool::new("http_mcp", "http", |_args| Ok(serde_json::json!("ok")))
            .with_execution_location(ExecutionLocation::McpHttp),
    );
    registry.register(FnTool::new("callback", "local", |_args| {
        Ok(serde_json::json!("ok"))
    }));

    assert_eq!(
        registry
            .get("mcp_echo")
            .expect("mcp")
            .descriptor()
            .execution_location,
        ExecutionLocation::McpStdio
    );
    assert_eq!(
        registry
            .get("sandboxed")
            .expect("sandbox")
            .descriptor()
            .execution_location
            .as_str(),
        "sandbox"
    );
    assert_eq!(
        registry
            .get("hosted")
            .expect("host")
            .descriptor()
            .execution_location,
        ExecutionLocation::HostExec
    );
    assert_eq!(
        registry
            .get("http_mcp")
            .expect("http")
            .descriptor()
            .execution_location,
        ExecutionLocation::McpHttp
    );
    assert_eq!(
        registry
            .get("callback")
            .expect("callback")
            .descriptor()
            .execution_location,
        ExecutionLocation::ApplicationCallback
    );
}

#[test]
fn engine_and_graph_dependency_trees_exclude_docker_and_podman() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for relative in [
        "crates/nano-engine/Cargo.toml",
        "crates/nano-graph/Cargo.toml",
        "crates/nano-runtime/Cargo.toml",
    ] {
        let manifest = std::fs::read_to_string(workspace.join(relative)).expect(relative);
        let lowered = manifest.to_ascii_lowercase();
        assert!(
            !lowered.contains("docker")
                && !lowered.contains("podman")
                && !lowered.contains("bollard"),
            "{relative} must not depend on Docker or Podman"
        );
    }

    let lock = std::fs::read_to_string(workspace.join("Cargo.lock")).expect("lock");
    for needle in [
        "name = \"bollard\"",
        "name = \"docker\"",
        "name = \"podman\"",
        "name = \"podman-api\"",
        "name = \"docker-compose\"",
    ] {
        assert!(
            !lock.contains(needle),
            "Cargo.lock must not contain {needle}"
        );
    }
}
