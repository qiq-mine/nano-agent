use std::collections::BTreeMap;

use nano_runtime::{
    Environment, EnvironmentProvisioner, ExecRequest, RuntimeProfile, SandboxBackend,
};
use nano_sandbox_docker::TokioCommandRunner;
use nano_sandbox_docker::{DockerEnvironmentProvisioner, EngineKind, engine_available};

async fn live_engine() -> Option<EngineKind> {
    let runner = TokioCommandRunner;
    if engine_available(&runner, "docker").await {
        Some(EngineKind::Docker)
    } else if engine_available(&runner, "podman").await {
        Some(EngineKind::Podman)
    } else {
        None
    }
}

#[tokio::test]
async fn live_sandbox_denies_network_and_injects_no_secrets() {
    let Some(engine) = live_engine().await else {
        eprintln!("skipping live Docker/Podman test: neither engine is available");
        return;
    };
    let image = "alpine:3.20";
    let inspect = std::process::Command::new(engine.binary())
        .args(["image", "inspect", image])
        .output();
    if inspect
        .map(|output| !output.status.success())
        .unwrap_or(true)
    {
        eprintln!("skipping live Docker/Podman test: {image} is not present locally");
        return;
    }

    let provisioner = DockerEnvironmentProvisioner::new(engine);
    let mut environment =
        Environment::unprovisioned(RuntimeProfile::for_sandbox(image)).expect("bind");
    provisioner
        .provision(&mut environment)
        .await
        .expect("provision");
    let backend = provisioner
        .runtime()
        .sandbox_backend(&environment)
        .expect("backend");

    let mut env = BTreeMap::new();
    env.insert("API_TOKEN".into(), "should-not-leak".into());
    let printed = backend
        .execute(ExecRequest {
            argv: vec![
                "sh".into(),
                "-c".into(),
                "printf 'token=%s' \"${API_TOKEN-unset}\"".into(),
            ],
            command: None,
            cwd: None,
            env,
            timeout_ms: Some(10_000),
            shell: false,
        })
        .await
        .expect("print env");
    assert_eq!(printed.stdout, "token=unset");
    assert_eq!(
        printed.execution_location,
        nano_runtime::ExecutionLocation::Sandbox
    );

    let network = backend
        .execute(ExecRequest {
            argv: vec![
                "sh".into(),
                "-c".into(),
                "wget -q -T 2 -O - http://example.com >/dev/null".into(),
            ],
            command: None,
            cwd: None,
            env: BTreeMap::new(),
            timeout_ms: Some(10_000),
            shell: false,
        })
        .await
        .expect("network probe");
    assert_ne!(
        network.exit_code,
        Some(0),
        "default sandbox network must be denied"
    );

    provisioner.stop(&mut environment).await.expect("stop");
}
