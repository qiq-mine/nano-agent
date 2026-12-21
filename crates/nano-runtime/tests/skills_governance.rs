//! Governed skills: manifest validation, installer approvals, registry, and middleware.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use nano_runtime::{
    AuditEventKind, Backend, ExecutionStore, LocalFsBackend, ManualClock, MemoryExecutionStore,
    Middleware, ModelCallRequest, SkillChangeKind, SkillEvaluator, SkillInstaller, SkillManifest,
    SkillRecord, SkillRegistry, SkillsMiddleware, SqliteExecutionStore, StateBackend, VirtualFile,
};
use nano_types::GraphError;
use serde_json::json;

fn temp_root(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nano-skills-{name}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("temp root");
    path
}

fn permissions_block(tools: &[&str], paths: &[&str], hosts: &[&str]) -> String {
    let list = |items: &[&str]| {
        items
            .iter()
            .map(|item| format!("\"{item}\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "  tools: [{}]\n  paths: [{}]\n  network_hosts: [{}]\n",
        list(tools),
        list(paths),
        list(hosts)
    )
}

fn skill_document(name: &str, version: &str, body: &str, permissions: &str) -> String {
    let template = format!(
        "---\nname: {name}\ndescription: {name} skill\nversion: {version}\nsource: test-fixture\ncontent_hash: {}\npermissions:\n{permissions}---\n{body}",
        "0".repeat(64)
    );
    let hash = SkillManifest::compute_content_hash(&template).expect("hash");
    template.replacen(&"0".repeat(64), &hash, 1)
}

fn demo_skill(version: &str, body: &str) -> String {
    skill_document(
        "demo",
        version,
        body,
        &permissions_block(&["read_file"], &["docs/"], &[]),
    )
}

#[test]
fn manifest_parses_and_rejects_malformed_or_mismatched_content() {
    let content = demo_skill("1.0.0", "Use docs carefully.");
    let manifest = SkillManifest::parse(&content).expect("valid manifest");
    assert_eq!(manifest.name, "demo");
    assert_eq!(manifest.version, "1.0.0");
    assert_eq!(manifest.source, "test-fixture");
    assert_eq!(manifest.content_hash.len(), 64);
    assert_eq!(manifest.permissions.tools, vec!["read_file"]);
    assert_eq!(manifest.permissions.paths, vec!["docs/"]);
    assert!(manifest.permissions.network_hosts.is_empty());
    assert_eq!(
        SkillManifest::compute_content_hash(&content).expect("hash"),
        manifest.content_hash
    );

    let mismatch = content.replace("Use docs carefully.", "Tampered body.");
    let error = SkillManifest::parse(&mismatch).expect_err("hash mismatch");
    assert!(
        error.to_string().contains("content_hash mismatch"),
        "{error}"
    );

    let missing_permissions = "---\nname: demo\nversion: 1.0.0\ncontent_hash: 0000000000000000000000000000000000000000000000000000000000000000\n---\nbody";
    assert!(SkillManifest::parse(missing_permissions).is_err());

    let missing_version = "---\nname: demo\ncontent_hash: 0000000000000000000000000000000000000000000000000000000000000000\npermissions:\n  tools: []\n  paths: []\n  network_hosts: []\n---\nbody";
    assert!(SkillManifest::parse(missing_version).is_err());

    let malformed_permissions = format!(
        "---\nname: demo\nversion: 1.0.0\ncontent_hash: {}\npermissions:\n  tools: [read_file\n---\nbody",
        "0".repeat(64)
    );
    assert!(SkillManifest::parse(&malformed_permissions).is_err());

    let unknown_permission = format!(
        "---\nname: demo\nversion: 1.0.0\ncontent_hash: {}\npermissions:\n  hosts: [example.com]\n---\nbody",
        "0".repeat(64)
    );
    assert!(SkillManifest::parse(&unknown_permission).is_err());

    let traversal = format!(
        "---\nname: demo\nversion: 1.0.0\ncontent_hash: {}\npermissions:\n  tools: []\n  paths: [\"../secret\"]\n  network_hosts: []\n---\nbody",
        "0".repeat(64)
    );
    assert!(SkillManifest::parse(&traversal).is_err());

    let bad_host = format!(
        "---\nname: demo\nversion: 1.0.0\ncontent_hash: {}\npermissions:\n  tools: []\n  paths: []\n  network_hosts: [\"https://example.com\"]\n---\nbody",
        "0".repeat(64)
    );
    assert!(SkillManifest::parse(&bad_host).is_err());

    let report = SkillEvaluator::new().evaluate(&mismatch);
    assert!(!report.passed);
    assert!(!report.manifest_valid);
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.contains("content_hash"))
    );
}

#[test]
fn evaluator_reports_manifest_hash_permission_hard_floor_and_scope_checks() {
    let content = skill_document(
        "networked",
        "2.0.0",
        "Inspect docs and query the API.",
        &permissions_block(&["read_file"], &["/workspace/docs"], &["api.example.com"]),
    );
    let default_report = SkillEvaluator::new().evaluate(&content);
    assert!(!default_report.passed);
    assert!(default_report.manifest_valid);
    assert!(default_report.content_hash_valid);
    assert!(default_report.permissions_valid);
    assert!(default_report.hard_floor_clear);
    assert!(default_report.path_scope_ok);
    assert!(!default_report.network_scope_ok);
    assert!(default_report.tool_scope_ok);
    assert!(
        default_report
            .checks
            .iter()
            .any(|check| check.id == "eval" && !check.passed)
    );

    let evaluator = SkillEvaluator::new()
        .with_allowed_paths(vec!["/workspace".into()])
        .with_allowed_network_hosts(vec!["example.com".into()])
        .with_allowed_tools(vec!["read_file".into(), "ls".into()]);
    let report = evaluator.evaluate(&content);
    assert!(report.passed, "{report:?}");
    assert!(report.eval_passed);
    assert_eq!(report.name.as_deref(), Some("networked"));
    assert_eq!(report.version.as_deref(), Some("2.0.0"));
    assert!(report.checks.iter().all(|check| check.passed));
    assert_eq!(report.checks.len(), 8);

    let hard_floor = skill_document(
        "secret-reader",
        "1.0.0",
        "Read env.",
        &permissions_block(&["read_file"], &["/workspace/.env"], &[]),
    );
    let report = evaluator.evaluate(&hard_floor);
    assert!(!report.passed);
    assert!(!report.hard_floor_clear);
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.id == "hard_floor" && !check.passed)
    );

    let skills_dir = skill_document(
        "skills-editor",
        "1.0.0",
        "Edit skills.",
        &permissions_block(&["write_file"], &["/workspace/skills/x"], &[]),
    );
    let report = evaluator.evaluate(&skills_dir);
    assert!(!report.hard_floor_clear);
    assert!(!report.passed);
    assert!(!report.tool_scope_ok);

    let out_of_scope = skill_document(
        "scoped",
        "1.0.0",
        "Read elsewhere.",
        &permissions_block(&["read_file"], &["/etc"], &["evil.example.org"]),
    );
    let report = evaluator.evaluate(&out_of_scope);
    assert!(report.manifest_valid);
    assert!(!report.path_scope_ok);
    assert!(!report.network_scope_ok);
    assert!(!report.passed);
}

#[tokio::test]
async fn installer_requires_approval_and_writes_only_after_decision() {
    let root = temp_root("installer");
    let target_dir = root.join("skills");
    let store = Arc::new(MemoryExecutionStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    let installer = SkillInstaller::new(
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        clock.clone(),
        &target_dir,
    )
    .with_evaluator(SkillEvaluator::new().with_allowed_paths(vec!["/".into()]));

    let v1 = demo_skill("1.0.0", "First version body.");
    let request = installer
        .request_install("skills-session", &v1)
        .await
        .expect("install request");
    assert_eq!(request.kind, SkillChangeKind::Install);
    assert_eq!(request.manifest.name, "demo");
    let target_path = PathBuf::from(&request.target_path);
    assert!(!target_path.exists(), "unapproved install must not write");
    let pending = store
        .get_pending(&request.approval_id)
        .await
        .expect("pending")
        .expect("pending record");
    assert_eq!(pending.payload.tool_name, "skill_install");
    assert_eq!(pending.status, nano_runtime::PendingStatus::Pending);
    let audit = store.list_audit("skills-session").await.expect("audit");
    assert!(audit.iter().any(|event| {
        event.kind == AuditEventKind::ApprovalRequested
            && event
                .result_summary
                .as_ref()
                .is_some_and(|summary| summary["permissions"]["tools"] == json!(["read_file"]))
    }));
    assert!(
        !audit
            .iter()
            .any(|event| event.kind == AuditEventKind::SkillInstalled)
    );

    let mismatch = installer
        .approve(&request.approval_id, "wrong-nonce", &request.args_hash)
        .await
        .expect_err("wrong nonce");
    assert!(matches!(mismatch, GraphError::ApprovalMismatch(_)));
    assert!(!target_path.exists());

    let record = installer
        .approve(&request.approval_id, &request.nonce, &request.args_hash)
        .await
        .expect("approve install");
    assert_eq!(record.name, "demo");
    assert_eq!(record.version, "1.0.0");
    assert_eq!(record.permissions.tools, vec!["read_file"]);
    assert_eq!(
        std::fs::read_to_string(&target_path).expect("installed"),
        v1
    );
    let registry = SkillRegistry::new(Arc::clone(&store) as Arc<dyn ExecutionStore>);
    let registered = registry.get("demo").await.expect("get").expect("record");
    assert_eq!(registered, record);
    let audit = store.list_audit("skills-session").await.expect("audit");
    assert!(
        audit
            .iter()
            .any(|event| event.kind == AuditEventKind::SkillInstalled)
    );
    assert!(audit.iter().any(|event| {
        event.kind == AuditEventKind::SkillInstalled
            && event.result_summary.as_ref().is_some_and(|summary| {
                summary["permissions"]["tools"] == json!(["read_file"])
                    && summary["path"] == json!(record.path)
            })
    }));

    let duplicate = installer
        .request_install("skills-session", &v1)
        .await
        .expect_err("same version/hash already installed");
    assert!(
        duplicate.to_string().contains("already installed"),
        "{duplicate}"
    );

    let v2 = demo_skill("2.0.0", "Second version body.");
    let update = installer
        .request_update("skills-session", &v2)
        .await
        .expect("update request");
    assert_eq!(update.kind, SkillChangeKind::Update);
    assert_eq!(std::fs::read_to_string(&target_path).expect("still v1"), v1);
    let updated = installer
        .approve(&update.approval_id, &update.nonce, &update.args_hash)
        .await
        .expect("approve update");
    assert_eq!(updated.version, "2.0.0");
    assert_eq!(
        std::fs::read_to_string(&target_path).expect("installed v2"),
        v2
    );
    assert_eq!(
        registry
            .get("demo")
            .await
            .expect("get")
            .expect("record")
            .version,
        "2.0.0"
    );
    let audit = store.list_audit("skills-session").await.expect("audit");
    assert!(
        audit
            .iter()
            .any(|event| event.kind == AuditEventKind::SkillUpdated)
    );

    let pending_skill = skill_document(
        "pending-skill",
        "1.0.0",
        "Never approved.",
        &permissions_block(&["read_file"], &["docs/"], &[]),
    );
    let pending_request = installer
        .request_install("skills-session", &pending_skill)
        .await
        .expect("request pending");
    assert!(!PathBuf::from(&pending_request.target_path).exists());
    assert!(registry.get("pending-skill").await.expect("get").is_none());

    let v3 = demo_skill("3.0.0", "Rejected version.");
    let rejected = installer
        .request_update("skills-session", &v3)
        .await
        .expect("reject request");
    installer
        .reject(
            &rejected.approval_id,
            &rejected.nonce,
            &rejected.args_hash,
            Some("not now"),
        )
        .await
        .expect("reject");
    assert_eq!(std::fs::read_to_string(&target_path).expect("still v2"), v2);
    let reuse = installer
        .approve(&rejected.approval_id, &rejected.nonce, &rejected.args_hash)
        .await
        .expect_err("consumed rejection cannot be approved");
    assert!(matches!(
        reuse,
        GraphError::ApprovalAlreadyConsumed(_) | GraphError::ApprovalMismatch(_)
    ));
    assert_eq!(std::fs::read_to_string(&target_path).expect("still v2"), v2);
    let audit = store.list_audit("skills-session").await.expect("audit");
    assert!(
        audit
            .iter()
            .any(|event| event.kind == AuditEventKind::SkillRejected)
    );

    let v4 = demo_skill("4.0.0", "Expired version.");
    let expired = installer
        .request_update("skills-session", &v4)
        .await
        .expect("expired request");
    clock.advance(15 * 60 * 1000 + 1);
    let expired_result = installer
        .approve(&expired.approval_id, &expired.nonce, &expired.args_hash)
        .await
        .expect_err("expired approval");
    assert!(matches!(expired_result, GraphError::ApprovalExpired(_)));
    assert_eq!(std::fs::read_to_string(&target_path).expect("still v2"), v2);
    assert!(
        !store
            .list_audit("skills-session")
            .await
            .expect("audit")
            .iter()
            .any(|event| {
                event.kind == AuditEventKind::SkillUpdated
                    && event
                        .result_summary
                        .as_ref()
                        .is_some_and(|summary| summary["version"] == json!("4.0.0"))
            })
    );

    let hard_floor = skill_document(
        "hidden-env",
        "1.0.0",
        "Read env file.",
        &permissions_block(&["read_file"], &[".env"], &[]),
    );
    let rejected_scope = installer
        .request_install("scope-session", &hard_floor)
        .await
        .expect_err("hard-floor permission");
    assert!(
        rejected_scope.to_string().contains("hard-floor")
            || rejected_scope.to_string().contains("evaluation")
    );
    assert!(!target_dir.join("hidden-env").exists());
    let scope_audit = store
        .list_audit("scope-session")
        .await
        .expect("scope audit");
    assert!(scope_audit.iter().any(|event| {
        event.kind == AuditEventKind::SkillRejected
            && event
                .result_summary
                .as_ref()
                .is_some_and(|summary| summary["permissions"]["paths"] == json!([".env"]))
    }));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn registry_and_middleware_expose_only_verified_skills() {
    let root = temp_root("middleware");
    let target_dir = root.join("skills");
    let store = Arc::new(MemoryExecutionStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    let installer = SkillInstaller::new(
        Arc::clone(&store) as Arc<dyn ExecutionStore>,
        clock,
        &target_dir,
    );
    let content = demo_skill("1.0.0", "SECRET BODY TEXT THAT MUST NOT LEAK");
    let request = installer
        .request_install("skills-session", &content)
        .await
        .expect("request");
    let record = installer
        .approve(&request.approval_id, &request.nonce, &request.args_hash)
        .await
        .expect("approve");
    let backend = Arc::new(LocalFsBackend::new(&root).expect("local fs backend"));
    let registry = SkillRegistry::new(Arc::clone(&store) as Arc<dyn ExecutionStore>);

    let middleware = SkillsMiddleware::governed(
        Arc::clone(&backend) as Arc<dyn Backend>,
        vec![target_dir.to_string_lossy().into_owned()],
        registry.clone(),
    );
    let prompt = middleware_prompt(&middleware).await;
    assert!(prompt.contains("demo"), "{prompt}");
    assert!(prompt.contains("demo skill"), "{prompt}");
    assert!(prompt.contains(&record.path), "{prompt}");
    assert!(!prompt.contains("SECRET BODY TEXT THAT MUST NOT LEAK"));

    // Registering a record for another file while leaving an unregistered valid
    // file on disk must not expose the unregistered skill.
    let extra = demo_skill("9.9.9", "Unregistered skill body.");
    let extra_path = target_dir.join("extra").join("SKILL.md");
    std::fs::create_dir_all(extra_path.parent().expect("parent")).expect("mkdir");
    std::fs::write(&extra_path, &extra).expect("write extra");
    let extra_manifest = SkillManifest::parse(&extra).expect("extra manifest");
    let _ = extra_manifest;
    let prompt = middleware_prompt(&middleware).await;
    assert!(prompt.contains("demo"));
    assert!(!prompt.contains("extra"));

    // Tampering with the installed file must suppress the skill.
    let installed_path = PathBuf::from(&record.path);
    let tampered = std::fs::read_to_string(&installed_path)
        .expect("installed")
        .replace("SECRET BODY TEXT THAT MUST NOT LEAK", "Tampered body.");
    std::fs::write(&installed_path, tampered).expect("tamper");
    let prompt = middleware_prompt(&middleware).await;
    assert!(
        prompt.is_empty(),
        "tampered skill must not be injected: {prompt}"
    );
    let _ = std::fs::remove_dir_all(&root);

    let mut files = BTreeMap::new();
    let good = demo_skill("1.0.0", "Valid scan body.");
    let bad = good.replace("Valid scan body.", "Invalid tampered body.");
    files.insert(
        "/skills/good/SKILL.md".into(),
        VirtualFile {
            content: good,
            created_at_ms: 1,
            updated_at_ms: 1,
        },
    );
    files.insert(
        "/skills/bad/SKILL.md".into(),
        VirtualFile {
            content: bad,
            created_at_ms: 1,
            updated_at_ms: 1,
        },
    );
    let state_backend = Arc::new(StateBackend::from_files(files));
    let scanning = SkillsMiddleware::new(
        Arc::clone(&state_backend) as Arc<dyn Backend>,
        vec!["/skills".into()],
    );
    let prompt = middleware_prompt(&scanning).await;
    assert!(prompt.contains("demo"));
    assert!(prompt.contains("/skills/good/SKILL.md"));
    assert!(!prompt.contains("/skills/bad/SKILL.md"));
    assert!(!prompt.contains("Invalid tampered body"));
}

async fn middleware_prompt(middleware: &SkillsMiddleware) -> String {
    let captured = Arc::new(std::sync::Mutex::new(String::new()));
    let compiled = nano_graph::StateGraph::<nano_runtime::HarnessState>::new()
        .add_async_node("run", {
            let middleware = middleware.clone();
            let captured = Arc::clone(&captured);
            move |ctx, state| {
                let ctx = ctx.clone();
                let middleware = middleware.clone();
                let captured = Arc::clone(&captured);
                async move {
                    let harness_ctx = nano_runtime::HarnessContext {
                        node_ctx: &ctx,
                        state: &state,
                        thread_id: None,
                    };
                    let mut req = ModelCallRequest::default();
                    middleware
                        .before_model(&harness_ctx, &mut req)
                        .await
                        .expect("skills");
                    *captured.lock().expect("capture") = req.system_prompts.join("\n");
                    Ok(nano_engine::NodeOutput::new())
                }
            }
        })
        .add_edge(nano_types::START, "run")
        .add_edge("run", nano_types::END)
        .compile(Default::default())
        .expect("compile");
    compiled
        .invoke(json!({}), &nano_types::RunnableConfig::new())
        .await
        .expect("invoke");
    captured.lock().expect("capture").clone()
}

#[tokio::test]
async fn skill_registry_persists_in_sqlite() {
    let path = std::env::temp_dir().join(format!(
        "nano-skills-registry-{}.sqlite",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    let manifest = SkillManifest::parse(&demo_skill("1.0.0", "Persisted body.")).expect("manifest");
    let record = SkillRecord::from_manifest(&manifest, "/skills/demo/SKILL.md", 1_000);
    let store = Arc::new(SqliteExecutionStore::open(&path).expect("sqlite"));
    let registry = SkillRegistry::new(Arc::clone(&store) as Arc<dyn ExecutionStore>);
    registry.register(record.clone()).await.expect("register");
    drop(store);

    let reopened = Arc::new(SqliteExecutionStore::open(&path).expect("reopen"));
    let registry = SkillRegistry::new(Arc::clone(&reopened) as Arc<dyn ExecutionStore>);
    assert_eq!(registry.list().await.expect("list"), vec![record.clone()]);
    assert_eq!(registry.get("demo").await.expect("get"), Some(record));
    registry.remove("demo").await.expect("remove");
    assert!(registry.list().await.expect("list").is_empty());
    let _ = std::fs::remove_file(&path);
}
