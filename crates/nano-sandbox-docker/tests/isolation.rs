use std::path::Path;
use std::process::Command;

use nano_runtime::{HostExecBackend, LocalFsBackend};

#[test]
fn local_fs_is_host_exec_not_sandbox() {
    let root = std::env::temp_dir().join("nano-sandbox-docker-host-exec");
    std::fs::create_dir_all(&root).expect("root");
    let backend = LocalFsBackend::new(&root).expect("backend");
    assert_eq!(
        HostExecBackend::execution_location(&backend).as_str(),
        "host_exec"
    );
}

#[test]
fn engine_and_graph_manifests_exclude_docker_and_podman() {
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
                && !lowered.contains("bollard")
                && !lowered.contains("nano-sandbox-docker"),
            "{relative} must not depend on Docker, Podman, or the sandbox adapter"
        );
    }
}

#[test]
fn engine_and_graph_dependency_trees_exclude_container_engines() {
    for package in ["nano-engine", "nano-graph"] {
        let output = Command::new("cargo")
            .args(["tree", "-p", package, "--locked", "--prefix", "none"])
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .output()
            .expect("cargo tree");
        assert!(
            output.status.success(),
            "cargo tree -p {package} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let tree = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
        for needle in [
            "nano-sandbox-docker",
            "bollard",
            "podman-api",
            "docker-compose",
        ] {
            assert!(
                !tree.contains(needle),
                "{package} dependency tree must not contain {needle}: {tree}"
            );
        }
        assert!(
            !tree.lines().any(|line| {
                let name = line.split_whitespace().next().unwrap_or("");
                name == "docker" || name == "podman"
            }),
            "{package} dependency tree must not contain docker or podman crates"
        );
    }
}
