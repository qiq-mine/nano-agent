use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nano_runtime::{
    Environment, EnvironmentProvisioner, ExecRequest, IsolationBoundary, RuntimeProfile,
    SandboxBackend, SecretInjection,
};
use nano_sandbox_docker::{
    CommandOutput, CommandRunner, DockerEnvironmentProvisioner, DockerRuntime, EngineKind,
    create_args, launch_spec,
};
use nano_types::{GraphError, Result};

#[derive(Default)]
struct RecordingRunner {
    calls: Mutex<Vec<(String, Vec<String>)>>,
}

impl RecordingRunner {
    fn calls(&self) -> Vec<(String, Vec<String>)> {
        self.calls.lock().expect("calls").clone()
    }
}

#[async_trait]
impl CommandRunner for RecordingRunner {
    async fn run(
        &self,
        program: &str,
        args: &[String],
        _timeout_ms: Option<u64>,
        _max_output_bytes: usize,
    ) -> Result<CommandOutput> {
        self.calls
            .lock()
            .expect("calls")
            .push((program.to_owned(), args.to_vec()));
        let stdout = if args.first().map(String::as_str) == Some("exec") {
            b"sandboxed".to_vec()
        } else {
            b"ok".to_vec()
        };
        Ok(CommandOutput {
            status: Some(0),
            stdout,
            stderr: Vec::new(),
            timed_out: false,
            truncated: false,
        })
    }
}

fn workspace() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nano-sandbox-docker-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("workspace");
    path
}

#[test]
fn default_profile_launch_denies_network_and_injects_no_secrets() {
    let spec = launch_spec(
        EngineKind::Docker,
        "0123456789abffff",
        &RuntimeProfile::for_sandbox("alpine:3.20"),
        workspace(),
        &BTreeMap::new(),
    )
    .expect("spec");
    let args = create_args(&spec);
    assert!(matches!(
        spec.network,
        nano_sandbox_docker::NetworkMode::Deny
    ));
    assert!(spec.env.is_empty());
    assert!(!spec.injects_secrets());
    assert!(args.windows(2).any(|pair| pair == ["--network", "none"]));
    assert!(!args.iter().any(|arg| arg.starts_with("API_TOKEN=")));
    assert!(!args.iter().any(|arg| arg == "--privileged"));
}

#[tokio::test]
async fn mock_provision_records_deny_network_and_no_secret_env() {
    let runner = Arc::new(RecordingRunner::default());
    let runtime = DockerRuntime::with_runner(EngineKind::Docker, runner.clone())
        .with_workspace_parent(workspace());
    let provisioner = DockerEnvironmentProvisioner::from_runtime(runtime.clone());
    let mut environment =
        Environment::unprovisioned(RuntimeProfile::for_sandbox("alpine:3.20")).expect("bind");
    provisioner
        .provision(&mut environment)
        .await
        .expect("provision");
    assert!(environment.is_isolated());
    assert_eq!(environment.isolation(), IsolationBoundary::Sandbox);
    assert_eq!(environment.provisioner(), Some("docker"));
    assert_eq!(
        environment.execution_location(),
        nano_runtime::ExecutionLocation::Sandbox
    );

    let create = runner
        .calls()
        .into_iter()
        .find(|(_, args)| args.first().map(String::as_str) == Some("create"))
        .expect("create call");
    assert_eq!(create.0, "docker");
    assert!(
        create
            .1
            .windows(2)
            .any(|pair| pair == ["--network", "none"])
    );
    assert!(!create.1.iter().any(|arg| arg == "-e"));
    assert!(!create.1.iter().any(|arg| arg.contains("TOKEN")));

    let backend = runtime.sandbox_backend(&environment).expect("backend");
    assert_eq!(
        backend.execution_location(),
        nano_runtime::ExecutionLocation::Sandbox
    );
    let mut env = BTreeMap::new();
    env.insert("LANG".into(), "C".into());
    env.insert("API_TOKEN".into(), "should-not-leak".into());
    let output = backend
        .execute(ExecRequest {
            argv: vec!["printf".into(), "sandboxed".into()],
            command: None,
            cwd: None,
            env,
            timeout_ms: Some(2_000),
            shell: false,
        })
        .await
        .expect("execute");
    assert_eq!(output.stdout, "sandboxed");
    assert_eq!(
        output.execution_location,
        nano_runtime::ExecutionLocation::Sandbox
    );
    assert_eq!(output.execution_location.as_str(), "sandbox");

    let exec = runner
        .calls()
        .into_iter()
        .find(|(_, args)| args.first().map(String::as_str) == Some("exec"))
        .expect("exec call");
    assert!(exec.1.windows(2).any(|pair| pair == ["-e", "LANG=C"]));
    assert!(!exec.1.iter().any(|arg| arg.contains("API_TOKEN")));
    assert!(!exec.1.iter().any(|arg| arg.contains("should-not-leak")));

    provisioner.stop(&mut environment).await.expect("stop");
    assert!(!environment.is_isolated());
}

#[tokio::test]
async fn declared_secrets_fail_closed_without_resolver() {
    let runner = Arc::new(RecordingRunner::default());
    let runtime =
        DockerRuntime::with_runner(EngineKind::Podman, runner).with_workspace_parent(workspace());
    let provisioner = DockerEnvironmentProvisioner::from_runtime(runtime);
    let profile = RuntimeProfile::for_sandbox("alpine:3.20").with_secret(SecretInjection {
        name: "TOKEN".into(),
        source: "vault:token".into(),
    });
    let mut environment = Environment::unprovisioned(profile).expect("bind");
    let error = provisioner
        .provision(&mut environment)
        .await
        .expect_err("secrets require a resolver");
    assert!(matches!(error, GraphError::InvalidGraph(_)));
    assert!(error.to_string().contains("no secret resolver"));
    assert!(!environment.is_isolated());
}

#[tokio::test]
async fn missing_image_is_rejected_before_create() {
    struct MissingImageRunner;

    #[async_trait]
    impl CommandRunner for MissingImageRunner {
        async fn run(
            &self,
            _program: &str,
            args: &[String],
            _timeout_ms: Option<u64>,
            _max_output_bytes: usize,
        ) -> Result<CommandOutput> {
            if args.first().map(String::as_str) == Some("image") {
                return Ok(CommandOutput {
                    status: Some(1),
                    stdout: Vec::new(),
                    stderr: b"No such image".to_vec(),
                    timed_out: false,
                    truncated: false,
                });
            }
            Ok(CommandOutput {
                status: Some(0),
                stdout: b"ok".to_vec(),
                stderr: Vec::new(),
                timed_out: false,
                truncated: false,
            })
        }
    }

    let runtime = DockerRuntime::with_runner(EngineKind::Docker, Arc::new(MissingImageRunner))
        .with_workspace_parent(workspace());
    let provisioner = DockerEnvironmentProvisioner::from_runtime(runtime);
    let mut environment =
        Environment::unprovisioned(RuntimeProfile::for_sandbox("missing:latest")).expect("bind");
    let error = provisioner
        .provision(&mut environment)
        .await
        .expect_err("missing image");
    assert!(error.to_string().contains("image inspect failed"));
}
