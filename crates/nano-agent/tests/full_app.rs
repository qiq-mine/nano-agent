//! Full application path and builder skill acceptance tests.

use std::path::{Path, PathBuf};

use nano_agent::runtime::{SkillEvaluator, SkillManifest, path_hits_hard_floor};

#[path = "../examples/full_app/scenario.rs"]
mod scenario;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

fn assert_local_links_exist(relative: &str) {
    let root = repo_root();
    let file = root.join(relative);
    let content = std::fs::read_to_string(&file).unwrap_or_else(|error| {
        panic!("cannot read `{}`: {error}", file.display());
    });
    for rest in content.split("](").skip(1) {
        let Some(target) = rest.split(')').next() else {
            continue;
        };
        let target = target.trim().trim_start_matches('<').trim_end_matches('>');
        let target = target.split('#').next().unwrap_or_default().trim();
        if target.is_empty()
            || target.starts_with("http://")
            || target.starts_with("https://")
            || target.starts_with("mailto:")
        {
            continue;
        }
        let resolved = file
            .parent()
            .expect("file parent")
            .join(target)
            .canonicalize();
        assert!(
            resolved.as_ref().is_ok_and(|path| path.exists()),
            "broken local link `{target}` in `{relative}`"
        );
    }
}

#[test]
fn builder_docs_and_links_exist_with_recovery_paths() {
    for relative in [
        "docs/Builder指南.md",
        "docs/兼容性矩阵.md",
        "docs/故障排查.md",
        "docs/服务HTTP接口.md",
        "skills/nano-agent-builder/SKILL.md",
        "README.md",
    ] {
        assert!(
            repo_root().join(relative).is_file(),
            "missing required document `{relative}`"
        );
        assert_local_links_exist(relative);
    }
    let builder =
        std::fs::read_to_string(repo_root().join("docs/Builder指南.md")).expect("builder");
    for term in [
        "PolicyEngine",
        "ProviderConfig",
        "McpServerConfig",
        "SubAgentSpec",
        "SkillEvaluator",
        "SkillInstaller",
        "HttpApi",
        "NanoAgentClient",
        "full_app",
    ] {
        assert!(builder.contains(term), "Builder指南.md missing `{term}`");
    }
    let compatibility =
        std::fs::read_to_string(repo_root().join("docs/兼容性矩阵.md")).expect("compatibility");
    for term in [
        "1.88",
        "MCP",
        "A2UI",
        "Postgres",
        "SQLite",
        "0.2.x",
        "0.3.x",
        "TypeScript",
    ] {
        assert!(
            compatibility.contains(term),
            "兼容性矩阵.md missing `{term}`"
        );
    }
    let troubleshooting =
        std::fs::read_to_string(repo_root().join("docs/故障排查.md")).expect("troubleshooting");
    for code in [
        "APPROVAL_REQUIRED",
        "HARD_FLOOR_DENIED",
        "SESSION_EXECUTION_MISMATCH",
        "UNKNOWN_OUTCOME",
        "AUDIT_WRITE_FAILED",
        "SUBAGENT_BUDGET_EXCEEDED",
        "missing_credential",
        "StaleLease",
        "EnvironmentNotReady",
    ] {
        assert!(
            troubleshooting.contains(code),
            "故障排查.md missing recovery path for `{code}`"
        );
    }
}

#[test]
fn builder_skill_manifest_hash_permissions_and_evaluator_pass() {
    let content = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../skills/nano-agent-builder/SKILL.md"
    ));
    let manifest = SkillManifest::parse(content).expect("builder skill manifest must parse");
    assert_eq!(manifest.name, "nano-agent-builder");
    assert_eq!(manifest.version, "1.0.0");
    assert_eq!(manifest.permissions.tools, vec!["read_file"]);
    assert!(manifest.permissions.network_hosts.is_empty());
    assert!(
        manifest
            .permissions
            .paths
            .iter()
            .all(|path| !path_hits_hard_floor(path)),
        "builder skill must not declare hard-floor paths: {:?}",
        manifest.permissions.paths
    );
    for forbidden in ["write_file", "execute", "skill_install"] {
        assert!(
            !manifest
                .permissions
                .tools
                .iter()
                .any(|tool| tool == forbidden),
            "builder skill must not grant itself `{forbidden}`"
        );
    }
    let report = SkillEvaluator::new().evaluate(content);
    assert!(report.passed, "builder skill evaluation failed: {report:?}");
    assert!(report.manifest_valid);
    assert!(report.content_hash_valid);
    assert!(report.hard_floor_clear);
    assert!(report.path_scope_ok);
    assert!(report.network_scope_ok);
    assert!(report.tool_scope_ok);
    assert!(report.eval_passed);
    assert!(report.checks.iter().all(|check| check.passed));
}

#[tokio::test]
async fn full_app_scenario_integrates_provider_policy_mcp_subagent_skill_and_service() {
    scenario::run().await.expect("full app scenario");
}
