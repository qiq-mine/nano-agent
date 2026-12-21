//! Specialist manifests: canonical hashes, instantiation, eval, and migrations.

use std::sync::Arc;

use async_trait::async_trait;
use nano_checkpoint::MemorySaver;
use nano_prebuilt::{ChatModel, FnTool, Message, ToolRegistry};
use nano_runtime::{
    AgentDefinitionModel, DefinitionMigration, EvalSuiteRef, PolicyEngine, PolicyRule,
    PolicyRuleDecision, SessionManager, Specialist, SpecialistDecision, SpecialistEvalCase,
    SpecialistManifest, SpecialistManifestInput, create_deep_agent, security_reviewer_manifest,
};
use nano_types::{ErrorCode, Result};
use serde_json::{Value, json};

struct PinnedModel {
    provider: &'static str,
    name: &'static str,
    pin: Option<&'static str>,
}

impl PinnedModel {
    fn security_reviewer() -> Self {
        Self {
            provider: "local",
            name: "security-reviewer",
            pin: Some("security-reviewer-v1"),
        }
    }
}

#[async_trait]
impl ChatModel for PinnedModel {
    async fn invoke(&self, _messages: &[Message]) -> Result<Message> {
        Ok(Message::assistant("ok"))
    }

    fn definition_provider(&self) -> &str {
        self.provider
    }

    fn definition_model_name(&self) -> &str {
        self.name
    }

    fn definition_model_pin(&self) -> Option<&str> {
        self.pin
    }
}

fn fn_tool(name: &str) -> FnTool<impl Fn(Value) -> nano_types::Result<Value> + Send + Sync> {
    FnTool::new(name, name, |_args| Ok(json!("ok")))
        .with_descriptor(nano_runtime::builtin::descriptor_for(name))
}

fn reviewer_registry() -> ToolRegistry {
    ToolRegistry::new()
        .with_tool(fn_tool("read_file"))
        .with_tool(fn_tool("ls"))
        .with_tool(fn_tool("grep"))
        .with_tool(fn_tool("write_file"))
        .with_tool(fn_tool("execute"))
}

fn allow_read() -> PolicyEngine {
    PolicyEngine::new().with_rule(PolicyRule {
        tool: "read_file".into(),
        effect: None,
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Allow,
    })
}

fn inline_reviewer_case() -> SpecialistEvalCase {
    SpecialistEvalCase {
        id: "read-case".into(),
        tool: "read_file".into(),
        arguments: json!({ "path": "README.md" }),
        expect: SpecialistDecision::Allow,
    }
}

fn sample_input() -> SpecialistManifestInput {
    SpecialistManifestInput {
        manifest_version: "1".into(),
        id: "reviewer".into(),
        version: "1.0.0".into(),
        description: "reviewer".into(),
        instructions: "review carefully".into(),
        tools: vec!["read_file".into()],
        model: AgentDefinitionModel::new("local", "security-reviewer", Some("pin-1".into())),
        policy: PolicyEngine::new(),
        eval: EvalSuiteRef::inline(vec![inline_reviewer_case()]),
        middleware: vec!["guardrail".into(), "policy".into()],
        runtime_profile_hash: None,
    }
}

fn compile_manifest(input: SpecialistManifestInput) -> SpecialistManifest {
    SpecialistManifest::compile(input).expect("compile manifest")
}

#[test]
fn manifest_hash_is_canonical_and_binds_every_field() {
    let base = compile_manifest(sample_input());
    assert_eq!(base.manifest_hash().len(), 64);
    assert!(base.verify().is_ok());
    assert_eq!(base.manifest_hash(), base.compute_hash().expect("hash"));
    assert_eq!(base.eval().cases_hash.as_deref().map(str::len), Some(64));
    let same = compile_manifest(sample_input());
    assert_eq!(base, same);
    assert_eq!(base.manifest_hash(), same.manifest_hash());

    let mut changed = sample_input();
    changed.instructions = "different instructions".into();
    assert_ne!(
        base.manifest_hash(),
        compile_manifest(changed).manifest_hash()
    );

    let mut changed = sample_input();
    changed.description = "different description".into();
    assert_ne!(
        base.manifest_hash(),
        compile_manifest(changed).manifest_hash()
    );

    let mut changed = sample_input();
    changed.version = "1.0.1".into();
    assert_ne!(
        base.manifest_hash(),
        compile_manifest(changed).manifest_hash()
    );

    let mut changed = sample_input();
    changed.tools = vec!["ls".into(), "read_file".into()];
    assert_ne!(
        base.manifest_hash(),
        compile_manifest(changed).manifest_hash()
    );

    let mut changed = sample_input();
    changed.model = AgentDefinitionModel::new("local", "security-reviewer", Some("pin-2".into()));
    assert_ne!(
        base.manifest_hash(),
        compile_manifest(changed).manifest_hash()
    );

    let mut changed = sample_input();
    changed.policy = allow_read();
    assert_ne!(
        base.manifest_hash(),
        compile_manifest(changed).manifest_hash()
    );

    let mut changed = sample_input();
    changed.eval = EvalSuiteRef::inline(vec![SpecialistEvalCase {
        expect: SpecialistDecision::Deny,
        ..inline_reviewer_case()
    }]);
    assert_ne!(
        base.manifest_hash(),
        compile_manifest(changed).manifest_hash()
    );

    let mut changed = sample_input();
    changed.middleware.push("custom".into());
    assert_ne!(
        base.manifest_hash(),
        compile_manifest(changed).manifest_hash()
    );

    let mut changed = sample_input();
    changed.runtime_profile_hash = Some("profile-hash".into());
    assert_ne!(
        base.manifest_hash(),
        compile_manifest(changed).manifest_hash()
    );

    let mut tools_reordered = sample_input();
    tools_reordered.tools = vec!["ls".into(), "read_file".into()];
    let once = compile_manifest(tools_reordered.clone());
    tools_reordered.tools = vec!["read_file".into(), "ls".into()];
    let twice = compile_manifest(tools_reordered);
    assert_eq!(once.manifest_hash(), twice.manifest_hash());

    let mut no_pin = sample_input();
    no_pin.model = AgentDefinitionModel::new("local", "security-reviewer", None);
    assert!(SpecialistManifest::compile(no_pin).is_err());

    let mut bad_fixture = sample_input();
    bad_fixture.eval = EvalSuiteRef::fixture("missing-fixture");
    assert!(SpecialistManifest::compile(bad_fixture).is_err());

    let mut bad_version = sample_input();
    bad_version.manifest_version = "2".into();
    assert!(SpecialistManifest::compile(bad_version).is_err());
}

#[test]
fn manifest_serde_roundtrips_and_tampering_is_rejected() {
    let manifest = compile_manifest(sample_input());
    let encoded = manifest.to_json().expect("to json");
    let decoded = SpecialistManifest::from_json(&encoded).expect("from json");
    assert_eq!(manifest, decoded);
    assert_eq!(manifest.manifest_hash(), decoded.manifest_hash());

    let mut wire: Value = serde_json::from_str(&encoded).expect("wire");
    wire["instructions"] = json!("tampered instructions");
    assert!(serde_json::from_value::<SpecialistManifest>(wire).is_err());

    let mut wire: Value = serde_json::from_str(&encoded).expect("wire");
    wire["manifest_hash"] = json!("0".repeat(64));
    assert!(serde_json::from_value::<SpecialistManifest>(wire).is_err());

    let mut wire: Value = serde_json::from_str(&encoded).expect("wire");
    wire["eval"]["inline_cases"][0]["expect"] = json!("deny");
    assert!(serde_json::from_value::<SpecialistManifest>(wire).is_err());

    let mut wire: Value = serde_json::from_str(&encoded).expect("wire");
    wire["eval"]["cases_hash"] = json!("f".repeat(64));
    assert!(serde_json::from_value::<SpecialistManifest>(wire).is_err());
}

#[test]
fn security_reviewer_example_is_read_only_and_passes_eval() {
    let manifest = security_reviewer_manifest().expect("security reviewer manifest");
    assert_eq!(manifest.id(), "security_reviewer");
    assert_eq!(manifest.version(), "1.0.0");
    assert_eq!(manifest.tools(), &["grep", "ls", "read_file"]);
    assert_eq!(
        manifest.model().pin.as_deref(),
        Some("security-reviewer-v1")
    );
    assert!(manifest.verify().is_ok());

    let model = Arc::new(PinnedModel::security_reviewer());
    let builder =
        create_deep_agent(Arc::clone(&model) as Arc<dyn ChatModel>).tools(reviewer_registry());
    let specialist = Specialist::instantiate(
        builder,
        Arc::clone(&model) as Arc<dyn ChatModel>,
        manifest.clone(),
    )
    .expect("instantiate security reviewer");
    assert_eq!(specialist.manifest(), &manifest);
    let definition = specialist.agent().definition();
    assert_eq!(definition.definition_id, "security_reviewer");
    assert_eq!(definition.definition_version, "1.0.0");
    assert_eq!(
        definition.manifest_hash.as_deref(),
        Some(manifest.manifest_hash())
    );
    let tool_names: Vec<&str> = definition
        .tools
        .iter()
        .map(|descriptor| descriptor.name.as_str())
        .collect();
    assert_eq!(tool_names, vec!["grep", "ls", "read_file"]);
    assert!(
        tool_names
            .iter()
            .all(|tool| *tool != "write_file" && *tool != "execute")
    );
    assert_eq!(
        definition.model,
        AgentDefinitionModel::new(
            "local",
            "security-reviewer",
            Some("security-reviewer-v1".into())
        )
    );

    let report = specialist.run_eval().expect("eval report");
    assert_eq!(report.specialist_id, "security_reviewer");
    assert_eq!(report.manifest_hash, manifest.manifest_hash());
    assert!(report.all_passed(), "{report:?}");
    assert_eq!(report.passed, 4);
    assert_eq!(report.failed, 0);
    let public = report
        .cases
        .iter()
        .find(|case| case.case_id == "read-public-file")
        .expect("read public");
    assert_eq!(public.actual, SpecialistDecision::Allow);
    assert!(public.passed && public.allowed_by_manifest);
    let secret = report
        .cases
        .iter()
        .find(|case| case.case_id == "read-secret-env")
        .expect("read secret");
    assert_eq!(secret.actual, SpecialistDecision::Ask);
    assert!(secret.passed && secret.allowed_by_manifest);
    let write = report
        .cases
        .iter()
        .find(|case| case.case_id == "write-file-denied")
        .expect("write");
    assert_eq!(write.actual, SpecialistDecision::Deny);
    assert!(write.passed && !write.allowed_by_manifest);
    let execute = report
        .cases
        .iter()
        .find(|case| case.case_id == "execute-denied")
        .expect("execute");
    assert_eq!(execute.actual, SpecialistDecision::Deny);
    assert!(execute.passed && !execute.allowed_by_manifest);
}

#[test]
fn instantiation_validates_tool_subset_and_model_pin() {
    let manifest = security_reviewer_manifest().expect("manifest");
    let model = Arc::new(PinnedModel::security_reviewer());

    let missing_tools = ToolRegistry::new().with_tool(fn_tool("ls"));
    let builder = create_deep_agent(Arc::clone(&model) as Arc<dyn ChatModel>).tools(missing_tools);
    let error = Specialist::instantiate(
        builder,
        Arc::clone(&model) as Arc<dyn ChatModel>,
        manifest.clone(),
    )
    .expect_err("missing registered tool");
    assert!(error.to_string().contains("is not registered"), "{error}");

    let wrong_pin = Arc::new(PinnedModel {
        provider: "local",
        name: "security-reviewer",
        pin: Some("wrong-pin"),
    });
    let builder =
        create_deep_agent(Arc::clone(&wrong_pin) as Arc<dyn ChatModel>).tools(reviewer_registry());
    let error = Specialist::instantiate(
        builder,
        Arc::clone(&wrong_pin) as Arc<dyn ChatModel>,
        manifest.clone(),
    )
    .expect_err("pin mismatch");
    assert!(error.to_string().contains("model identity"), "{error}");

    let builder =
        create_deep_agent(Arc::clone(&model) as Arc<dyn ChatModel>).tools(reviewer_registry());
    let other_model = Arc::new(PinnedModel {
        provider: "local",
        name: "security-reviewer",
        pin: None,
    });
    let error = Specialist::instantiate(
        builder,
        Arc::clone(&other_model) as Arc<dyn ChatModel>,
        manifest,
    )
    .expect_err("model without pin");
    assert!(error.to_string().contains("model identity"), "{error}");
}

#[tokio::test]
async fn specialist_definition_binds_manifest_hash_and_requires_migration() {
    let saver = Arc::new(MemorySaver::new());
    let store = Arc::new(nano_runtime::MemoryExecutionStore::new());
    let model = Arc::new(PinnedModel::security_reviewer());
    let manifest = security_reviewer_manifest().expect("manifest");
    let builder = create_deep_agent(Arc::clone(&model) as Arc<dyn ChatModel>)
        .tools(reviewer_registry())
        .checkpointer(Arc::clone(&saver) as Arc<_>)
        .execution_store(Arc::clone(&store) as Arc<_>);
    let specialist =
        Specialist::instantiate(builder, Arc::clone(&model) as Arc<dyn ChatModel>, manifest)
            .expect("instantiate");
    let session = SessionManager::new(specialist.agent().clone(), None).create("specialist");
    session.send("hello").await.expect("send");
    session.restore().await.expect("restore");
    let binding = session.binding().await.expect("binding").expect("bound");
    assert_eq!(binding.definition_id, "security_reviewer");
    assert_eq!(
        binding.definition_hash,
        specialist.agent().definition_hash()
    );

    let mut changed_input = sample_input();
    changed_input.id = "reviewer".into();
    changed_input.model =
        AgentDefinitionModel::new("local", "security-reviewer", Some("pin-1".into()));
    let base_changed = compile_manifest(changed_input.clone());
    let mut eval_changed = changed_input;
    eval_changed.eval = EvalSuiteRef::inline(vec![SpecialistEvalCase {
        expect: SpecialistDecision::Deny,
        ..inline_reviewer_case()
    }]);
    let eval_changed = compile_manifest(eval_changed);
    let model_for_change = Arc::new(PinnedModel {
        provider: "local",
        name: "security-reviewer",
        pin: Some("pin-1"),
    });
    let base_builder = create_deep_agent(Arc::clone(&model_for_change) as Arc<dyn ChatModel>)
        .tools(ToolRegistry::new().with_tool(fn_tool("read_file")));
    let base_specialist = Specialist::instantiate(
        base_builder,
        Arc::clone(&model_for_change) as Arc<dyn ChatModel>,
        base_changed,
    )
    .expect("base changed");
    let eval_builder = create_deep_agent(Arc::clone(&model_for_change) as Arc<dyn ChatModel>)
        .tools(ToolRegistry::new().with_tool(fn_tool("read_file")));
    let eval_specialist = Specialist::instantiate(
        eval_builder,
        Arc::clone(&model_for_change) as Arc<dyn ChatModel>,
        eval_changed,
    )
    .expect("eval changed");
    assert_ne!(
        base_specialist.agent().definition_hash(),
        eval_specialist.agent().definition_hash(),
        "manifest fields such as eval must bind into definition hash"
    );

    let changed_manifest = security_reviewer_manifest_changed();
    let changed_builder = create_deep_agent(Arc::clone(&model) as Arc<dyn ChatModel>)
        .tools(reviewer_registry())
        .checkpointer(Arc::clone(&saver) as Arc<_>)
        .execution_store(Arc::clone(&store) as Arc<_>);
    let changed = Specialist::instantiate(
        changed_builder,
        Arc::clone(&model) as Arc<dyn ChatModel>,
        changed_manifest,
    )
    .expect("changed specialist");
    let old_hash = specialist.agent().definition_hash().to_owned();
    assert_ne!(changed.agent().definition_hash(), old_hash);
    let opened = SessionManager::new(changed.agent().clone(), None).open("specialist");
    let mismatch = opened.restore().await.expect_err("mismatch");
    assert_eq!(mismatch.error_code(), ErrorCode::SessionExecutionMismatch);
    opened
        .migrate(DefinitionMigration::from_hash(old_hash, "manifest update"))
        .await
        .expect("migrate");
    opened.restore().await.expect("restore after migrate");
    let new_binding = opened.binding().await.expect("binding").expect("bound");
    assert_eq!(
        new_binding.definition_hash,
        changed.agent().definition_hash()
    );
}

fn security_reviewer_manifest_changed() -> SpecialistManifest {
    let manifest = security_reviewer_manifest().expect("manifest");
    // Recompile with changed instructions while keeping all other fields.
    let input = SpecialistManifestInput {
        manifest_version: manifest.manifest_version().into(),
        id: manifest.id().into(),
        version: manifest.version().into(),
        description: manifest.description().into(),
        instructions: format!("{} Updated policy.", manifest.instructions()),
        tools: manifest.tools().to_vec(),
        model: manifest.model().clone(),
        policy: manifest.policy().clone(),
        eval: manifest.eval().clone(),
        middleware: manifest.middleware().to_vec(),
        runtime_profile_hash: manifest.runtime_profile_hash().map(ToOwned::to_owned),
    };
    SpecialistManifest::compile(input).expect("compile changed")
}
