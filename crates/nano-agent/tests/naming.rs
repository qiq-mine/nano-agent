//! Product naming for the 0.2.0 facade, repository URL, and env vars.

use std::fs;
use std::path::PathBuf;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn workspace_repository_url_matches_nano_agent() {
    let manifest =
        fs::read_to_string(workspace_root().join("Cargo.toml")).expect("workspace manifest");
    assert!(
        manifest.contains("repository = \"https://github.com/qiq-mine/nano-agent\""),
        "workspace repository URL must point at qiq-mine/nano-agent"
    );
    assert!(
        !manifest.contains("qiq-mine/nano-harness"),
        "workspace repository URL must not keep the nano-harness path"
    );
}

#[test]
fn facade_manifest_uses_nano_agent_package_name() {
    let manifest = fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .expect("facade manifest");
    assert!(manifest.contains("name = \"nano-agent\""));
    assert!(!manifest.contains("name = \"nano-harness\""));
}

#[test]
fn postgres_test_env_var_uses_nano_agent_prefix() {
    let readme = fs::read_to_string(workspace_root().join("README.md")).expect("readme");
    assert!(readme.contains("NANO_AGENT_TEST_POSTGRES_URL"));
    assert!(!readme.contains("NANO_HARNESS_TEST_POSTGRES_URL"));
}
