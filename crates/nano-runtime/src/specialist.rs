//! Immutable specialist manifests, instantiation, and eval reports.

use std::collections::BTreeMap;
use std::sync::Arc;

use nano_prebuilt::{ChatModel, ToolCall, ToolDescriptor};
use nano_types::{GraphError, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};

use crate::agent::{DeepAgent, DeepAgentBuilder};
use crate::builtin::{
    Attendance, PolicyContext, PolicyDecision, PolicyEngine, PolicyRule, PolicyRuleDecision,
};
use crate::canonical::{canonical_json_bytes, sha256_hex};
use crate::definition::{AgentDefinitionModel, policy_hash};

/// Current supported specialist manifest version.
pub const SPECIALIST_MANIFEST_VERSION: &str = "1";

const SECURITY_REVIEWER_FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/specialists/security_reviewer.json"
));

/// Expected or observed policy decision for one specialist eval case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecialistDecision {
    /// Allowed by policy and manifest tools.
    Allow,
    /// Requires human approval.
    Ask,
    /// Denied by policy, hard floor, or manifest tool allowlist.
    Deny,
}

/// One deterministic eval case bound to a specialist manifest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpecialistEvalCase {
    /// Stable case identifier.
    pub id: String,
    /// Tool name requested by the case.
    pub tool: String,
    /// JSON arguments for the tool call.
    #[serde(default)]
    pub arguments: Value,
    /// Expected decision.
    pub expect: SpecialistDecision,
}

/// Reference to a built-in fixture or inline eval cases, bound by a canonical hash.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalSuiteRef {
    /// Built-in fixture identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixture_id: Option<String>,
    /// SHA-256 of the canonical eval case list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cases_hash: Option<String>,
    /// Inline eval cases, when not referencing a built-in fixture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_cases: Option<Vec<SpecialistEvalCase>>,
}

impl EvalSuiteRef {
    /// References a built-in fixture by id.
    pub fn fixture(fixture_id: impl Into<String>) -> Self {
        Self {
            fixture_id: Some(fixture_id.into()),
            cases_hash: None,
            inline_cases: None,
        }
    }

    /// Uses inline eval cases.
    pub fn inline(cases: Vec<SpecialistEvalCase>) -> Self {
        Self {
            fixture_id: None,
            cases_hash: None,
            inline_cases: Some(cases),
        }
    }

    /// Resolves and returns the referenced cases.
    pub fn cases(&self) -> Result<Vec<SpecialistEvalCase>> {
        match (&self.fixture_id, &self.inline_cases) {
            (Some(id), None) => fixture_cases(id),
            (None, Some(cases)) => Ok(cases.clone()),
            _ => Err(GraphError::InvalidPolicy(
                "specialist eval must reference exactly one fixture_id or inline_cases".into(),
            )),
        }
    }

    /// Computes the canonical SHA-256 of the resolved eval cases.
    pub fn compute_cases_hash(&self) -> Result<String> {
        let cases = self.cases()?;
        let value = serde_json::to_value(&cases)?;
        Ok(sha256_hex(&canonical_json_bytes(&value)?))
    }

    fn normalize(mut self) -> Result<Self> {
        let actual = self.compute_cases_hash()?;
        if let Some(expected) = &self.cases_hash
            && expected != &actual
        {
            return Err(GraphError::InvalidPolicy(
                "specialist eval cases_hash does not match referenced cases".into(),
            ));
        }
        self.cases_hash = Some(actual);
        Ok(self)
    }

    fn verify(&self) -> Result<()> {
        let actual = self.compute_cases_hash()?;
        if self.cases_hash.as_deref() != Some(actual.as_str()) {
            return Err(GraphError::InvalidPolicy(
                "specialist eval cases_hash verification failed".into(),
            ));
        }
        Ok(())
    }
}

/// Serializable snapshot of the policy fields bound into a manifest hash.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecialistPolicySnapshot {
    /// Policy rules.
    pub rules: Vec<PolicyRule>,
    /// Attendance mode.
    pub attendance: Attendance,
    /// Explicit bypass flag (hard floors still apply).
    pub bypass: bool,
    /// Default grant TTL.
    pub grant_ttl_ms: u64,
    /// Approval TTL.
    pub approval_ttl_ms: u64,
    /// Reviewer enabled flag.
    pub reviewer_enabled: bool,
    /// Reviewer timeout in milliseconds.
    pub reviewer_timeout_ms: u64,
}

impl From<&PolicyEngine> for SpecialistPolicySnapshot {
    fn from(policy: &PolicyEngine) -> Self {
        Self {
            rules: policy.rules().to_vec(),
            attendance: policy.attendance(),
            bypass: policy.bypass(),
            grant_ttl_ms: policy.grant_ttl_ms(),
            approval_ttl_ms: policy.approval_ttl_ms(),
            reviewer_enabled: policy.reviewer_enabled(),
            reviewer_timeout_ms: policy.reviewer_timeout_ms(),
        }
    }
}

impl SpecialistPolicySnapshot {
    /// Reconstructs a policy engine from the serialized fields.
    pub fn to_engine(&self) -> PolicyEngine {
        let mut engine = PolicyEngine::new()
            .with_attendance(self.attendance)
            .with_bypass(self.bypass)
            .with_grant_ttl_ms(self.grant_ttl_ms)
            .with_approval_ttl_ms(self.approval_ttl_ms)
            .with_reviewer_enabled(self.reviewer_enabled)
            .with_reviewer_timeout_ms(self.reviewer_timeout_ms);
        for rule in &self.rules {
            engine = engine.with_rule(rule.clone());
        }
        engine
    }
}

/// Inputs used to compile an immutable [`SpecialistManifest`].
#[derive(Clone, Debug)]
pub struct SpecialistManifestInput {
    /// Manifest version; must be `"1"`.
    pub manifest_version: String,
    /// Stable specialist id.
    pub id: String,
    /// Specialist version.
    pub version: String,
    /// Human-readable description.
    pub description: String,
    /// Instructions for the specialist.
    pub instructions: String,
    /// Allowed tool names. Must be a subset of builder-registered tools at instantiation.
    pub tools: Vec<String>,
    /// Model provider/name/pin identity. `pin` is required.
    pub model: AgentDefinitionModel,
    /// Policy engine snapshot bound to the manifest.
    pub policy: PolicyEngine,
    /// Eval suite fixture or inline cases.
    pub eval: EvalSuiteRef,
    /// Expected middleware names configured on the builder.
    pub middleware: Vec<String>,
    /// Expected runtime profile hash, when a profile is attached.
    pub runtime_profile_hash: Option<String>,
}

impl SpecialistManifestInput {
    /// Creates a version-1 manifest input with empty optional fields.
    pub fn new(
        id: impl Into<String>,
        version: impl Into<String>,
        instructions: impl Into<String>,
        model: AgentDefinitionModel,
        policy: PolicyEngine,
        eval: EvalSuiteRef,
    ) -> Self {
        Self {
            manifest_version: SPECIALIST_MANIFEST_VERSION.into(),
            id: id.into(),
            version: version.into(),
            description: String::new(),
            instructions: instructions.into(),
            tools: Vec::new(),
            model,
            policy,
            eval,
            middleware: Vec::new(),
            runtime_profile_hash: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SpecialistManifestWire {
    manifest_version: String,
    id: String,
    version: String,
    description: String,
    instructions: String,
    tools: Vec<String>,
    model: AgentDefinitionModel,
    policy: SpecialistPolicySnapshot,
    eval: EvalSuiteRef,
    middleware: Vec<String>,
    runtime_profile_hash: Option<String>,
    manifest_hash: String,
}

/// Immutable specialist manifest with a canonical SHA-256 hash.
#[derive(Clone, Debug)]
pub struct SpecialistManifest {
    manifest_version: String,
    id: String,
    version: String,
    description: String,
    instructions: String,
    tools: Vec<String>,
    model: AgentDefinitionModel,
    policy: PolicyEngine,
    eval: EvalSuiteRef,
    middleware: Vec<String>,
    runtime_profile_hash: Option<String>,
    manifest_hash: String,
}

impl PartialEq for SpecialistManifest {
    fn eq(&self, other: &Self) -> bool {
        self.manifest_hash == other.manifest_hash && self.to_wire() == other.to_wire()
    }
}

impl Serialize for SpecialistManifest {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.to_wire().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SpecialistManifest {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = SpecialistManifestWire::deserialize(deserializer)?;
        Self::from_wire(wire).map_err(serde::de::Error::custom)
    }
}

impl SpecialistManifest {
    /// Canonicalizes fields, validates inputs, and computes the immutable hash.
    pub fn compile(input: SpecialistManifestInput) -> Result<Self> {
        let mut tools = input.tools;
        for tool in &tools {
            if tool.trim().is_empty() {
                return Err(GraphError::InvalidPolicy(
                    "specialist manifest tools must not contain empty names".into(),
                ));
            }
        }
        tools.sort();
        tools.dedup();
        let eval = input.eval.normalize()?;
        let mut manifest = Self {
            manifest_version: input.manifest_version,
            id: input.id,
            version: input.version,
            description: input.description,
            instructions: input.instructions,
            tools,
            model: input.model,
            policy: input.policy,
            eval,
            middleware: input.middleware,
            runtime_profile_hash: input.runtime_profile_hash,
            manifest_hash: String::new(),
        };
        manifest.validate_fields()?;
        manifest.manifest_hash = manifest.compute_hash()?;
        Ok(manifest)
    }

    /// Recomputes the hash and eval case hash, rejecting tampering.
    pub fn verify(&self) -> Result<()> {
        self.validate_fields()?;
        self.eval.verify()?;
        let computed = self.compute_hash()?;
        if computed != self.manifest_hash {
            return Err(GraphError::InvalidPolicy(format!(
                "specialist manifest hash mismatch: expected {}, computed {computed}",
                self.manifest_hash
            )));
        }
        Ok(())
    }

    /// Parses a manifest from JSON and verifies its hash.
    pub fn from_json(json: &str) -> Result<Self> {
        let manifest: Self = serde_json::from_str(json).map_err(|error| {
            GraphError::InvalidPolicy(format!("invalid specialist manifest JSON: {error}"))
        })?;
        manifest.verify()?;
        Ok(manifest)
    }

    /// Serializes the manifest to JSON.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string(&self.to_wire())?)
    }

    /// Returns the manifest version.
    pub fn manifest_version(&self) -> &str {
        &self.manifest_version
    }

    /// Returns the specialist id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the specialist version.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Returns the description.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Returns the instructions.
    pub fn instructions(&self) -> &str {
        &self.instructions
    }

    /// Returns allowed tool names in canonical sorted order.
    pub fn tools(&self) -> &[String] {
        &self.tools
    }

    /// Returns the model identity and required pin.
    pub fn model(&self) -> &AgentDefinitionModel {
        &self.model
    }

    /// Returns the bound policy engine.
    pub fn policy(&self) -> &PolicyEngine {
        &self.policy
    }

    /// Returns the eval suite reference.
    pub fn eval(&self) -> &EvalSuiteRef {
        &self.eval
    }

    /// Returns expected middleware names.
    pub fn middleware(&self) -> &[String] {
        &self.middleware
    }

    /// Returns the optional runtime profile hash.
    pub fn runtime_profile_hash(&self) -> Option<&str> {
        self.runtime_profile_hash.as_deref()
    }

    /// Returns the canonical manifest hash.
    pub fn manifest_hash(&self) -> &str {
        &self.manifest_hash
    }

    /// Recomputes the canonical manifest hash from all other fields.
    pub fn compute_hash(&self) -> Result<String> {
        let payload = json!({
            "manifest_version": self.manifest_version,
            "id": self.id,
            "version": self.version,
            "description": self.description,
            "instructions": self.instructions,
            "tools": self.tools,
            "model": self.model,
            "policy": SpecialistPolicySnapshot::from(&self.policy),
            "eval": self.eval,
            "middleware": self.middleware,
            "runtime_profile_hash": self.runtime_profile_hash,
        });
        Ok(sha256_hex(&canonical_json_bytes(&payload)?))
    }

    /// Instantiates the specialist by validating and applying the manifest to `builder`.
    pub fn instantiate(
        self,
        builder: DeepAgentBuilder,
        model: Arc<dyn ChatModel>,
    ) -> Result<Specialist> {
        self.verify()?;
        let model_identity = AgentDefinitionModel::from_chat_model(model.as_ref());
        if model_identity != self.model {
            return Err(GraphError::InvalidPolicy(format!(
                "specialist model identity {:?} does not match manifest {:?}",
                model_identity, self.model
            )));
        }
        if builder.current_model_identity() != self.model {
            return Err(GraphError::InvalidPolicy(
                "builder model identity does not match specialist manifest model pin".into(),
            ));
        }
        let registered = builder.registered_tool_names();
        for tool in &self.tools {
            if !registered.iter().any(|name| name == tool) {
                return Err(GraphError::InvalidPolicy(format!(
                    "specialist tool `{tool}` is not registered on the builder"
                )));
            }
        }
        let builder = builder
            .system_prompt(self.instructions.clone())
            .policy(self.policy.clone())
            .policy_bypass(self.policy.bypass())
            .model_identity(self.model.clone())
            .definition_id(self.id.clone())
            .definition_version(self.version.clone())
            .manifest_hash(self.manifest_hash.clone())
            .set_attendance(self.policy.attendance())
            .set_tool_allowlist(self.tools.clone());
        let agent = builder.compile()?;
        let definition = agent.definition();
        if definition.definition_id != self.id || definition.definition_version != self.version {
            return Err(GraphError::InvalidPolicy(
                "compiled specialist definition identity does not match manifest".into(),
            ));
        }
        if definition.manifest_hash.as_deref() != Some(self.manifest_hash.as_str()) {
            return Err(GraphError::InvalidPolicy(
                "compiled specialist definition did not bind the manifest hash".into(),
            ));
        }
        if definition.model != self.model {
            return Err(GraphError::InvalidPolicy(
                "compiled specialist model identity does not match manifest".into(),
            ));
        }
        if definition.instructions_hash != sha256_hex(self.instructions.as_bytes()) {
            return Err(GraphError::InvalidPolicy(
                "compiled specialist instructions do not match manifest".into(),
            ));
        }
        if definition.policy_hash != policy_hash(&self.policy)? {
            return Err(GraphError::InvalidPolicy(
                "compiled specialist policy does not match manifest".into(),
            ));
        }
        let compiled_tools: Vec<String> = definition
            .tools
            .iter()
            .map(|descriptor| descriptor.name.clone())
            .collect();
        if compiled_tools != self.tools {
            return Err(GraphError::InvalidPolicy(
                "compiled specialist tools do not match manifest allowlist".into(),
            ));
        }
        for middleware in &self.middleware {
            if !definition
                .middleware
                .iter()
                .any(|configured| configured == middleware)
            {
                return Err(GraphError::InvalidPolicy(format!(
                    "specialist middleware `{middleware}` is not configured on the builder"
                )));
            }
        }
        if agent.runtime_profile_hash() != self.runtime_profile_hash.as_deref() {
            return Err(GraphError::InvalidPolicy(
                "compiled specialist runtime profile hash does not match manifest".into(),
            ));
        }
        Ok(Specialist {
            manifest: self,
            agent,
        })
    }

    /// Returns the built-in read-only security reviewer example manifest.
    pub fn security_reviewer() -> Result<Self> {
        security_reviewer_manifest()
    }

    fn validate_fields(&self) -> Result<()> {
        if self.manifest_version != SPECIALIST_MANIFEST_VERSION {
            return Err(GraphError::InvalidPolicy(format!(
                "unsupported specialist manifest version `{}`",
                self.manifest_version
            )));
        }
        if self.id.trim().is_empty() || self.version.trim().is_empty() {
            return Err(GraphError::InvalidPolicy(
                "specialist manifest id and version must not be empty".into(),
            ));
        }
        if self.model.provider.trim().is_empty() || self.model.name.trim().is_empty() {
            return Err(GraphError::InvalidPolicy(
                "specialist manifest model provider and name must not be empty".into(),
            ));
        }
        let Some(pin) = &self.model.pin else {
            return Err(GraphError::InvalidPolicy(
                "specialist manifest requires a non-empty model pin".into(),
            ));
        };
        if pin.trim().is_empty() {
            return Err(GraphError::InvalidPolicy(
                "specialist manifest requires a non-empty model pin".into(),
            ));
        }
        if self
            .middleware
            .iter()
            .any(|middleware| middleware.trim().is_empty())
        {
            return Err(GraphError::InvalidPolicy(
                "specialist manifest middleware names must not be empty".into(),
            ));
        }
        if self
            .runtime_profile_hash
            .as_deref()
            .is_some_and(|hash| hash.trim().is_empty())
        {
            return Err(GraphError::InvalidPolicy(
                "specialist manifest runtime_profile_hash must not be empty".into(),
            ));
        }
        Ok(())
    }

    fn to_wire(&self) -> SpecialistManifestWire {
        SpecialistManifestWire {
            manifest_version: self.manifest_version.clone(),
            id: self.id.clone(),
            version: self.version.clone(),
            description: self.description.clone(),
            instructions: self.instructions.clone(),
            tools: self.tools.clone(),
            model: self.model.clone(),
            policy: SpecialistPolicySnapshot::from(&self.policy),
            eval: self.eval.clone(),
            middleware: self.middleware.clone(),
            runtime_profile_hash: self.runtime_profile_hash.clone(),
            manifest_hash: self.manifest_hash.clone(),
        }
    }

    fn from_wire(wire: SpecialistManifestWire) -> Result<Self> {
        let manifest = Self {
            manifest_version: wire.manifest_version,
            id: wire.id,
            version: wire.version,
            description: wire.description,
            instructions: wire.instructions,
            tools: wire.tools,
            model: wire.model,
            policy: wire.policy.to_engine(),
            eval: wire.eval,
            middleware: wire.middleware,
            runtime_profile_hash: wire.runtime_profile_hash,
            manifest_hash: wire.manifest_hash,
        };
        manifest.verify()?;
        Ok(manifest)
    }
}

/// Instantiated specialist bound to its manifest and compiled agent.
pub struct Specialist {
    manifest: SpecialistManifest,
    agent: DeepAgent,
}

impl std::fmt::Debug for Specialist {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Specialist")
            .field("manifest", &self.manifest)
            .field("definition_hash", &self.agent.definition_hash())
            .finish_non_exhaustive()
    }
}

impl Specialist {
    /// Instantiates a specialist from a manifest, builder, and expected model.
    pub fn instantiate(
        builder: DeepAgentBuilder,
        model: Arc<dyn ChatModel>,
        manifest: SpecialistManifest,
    ) -> Result<Self> {
        manifest.instantiate(builder, model)
    }

    /// Returns the immutable manifest.
    pub fn manifest(&self) -> &SpecialistManifest {
        &self.manifest
    }

    /// Returns the compiled agent.
    pub fn agent(&self) -> &DeepAgent {
        &self.agent
    }

    /// Consumes the specialist and returns the compiled agent.
    pub fn into_agent(self) -> DeepAgent {
        self.agent
    }

    /// Runs the manifest eval suite and returns a structured report.
    pub fn run_eval(&self) -> Result<SpecialistEvalReport> {
        self.manifest.verify()?;
        let cases = self.manifest.eval.cases()?;
        let descriptors: BTreeMap<String, ToolDescriptor> = self
            .agent
            .definition()
            .tools
            .iter()
            .map(|descriptor| (descriptor.name.clone(), descriptor.clone()))
            .collect();
        let mut reports = Vec::with_capacity(cases.len());
        for case in cases {
            let allowed_by_manifest = self.manifest.tools.iter().any(|tool| tool == &case.tool);
            let (actual, reason) = if !allowed_by_manifest {
                (
                    SpecialistDecision::Deny,
                    Some("tool not allowed by specialist manifest".into()),
                )
            } else {
                let descriptor = descriptors
                    .get(&case.tool)
                    .cloned()
                    .unwrap_or_else(|| crate::builtin::descriptor_for(&case.tool));
                let call = ToolCall::new(
                    format!("eval-{}", case.id),
                    case.tool.clone(),
                    case.arguments.clone(),
                );
                let evaluation = self.manifest.policy.evaluate_call(
                    &call,
                    &descriptor,
                    &PolicyContext::default(),
                );
                let actual = match evaluation.decision {
                    PolicyDecision::Allow { .. } => SpecialistDecision::Allow,
                    PolicyDecision::Ask { .. } => SpecialistDecision::Ask,
                    PolicyDecision::Deny { .. } => SpecialistDecision::Deny,
                };
                (actual, Some(evaluation.decision.reason().to_owned()))
            };
            let passed = actual == case.expect;
            reports.push(SpecialistEvalCaseReport {
                case_id: case.id,
                tool: case.tool,
                expected: case.expect,
                actual,
                passed,
                allowed_by_manifest,
                reason,
            });
        }
        let passed = reports.iter().filter(|report| report.passed).count();
        let failed = reports.len().saturating_sub(passed);
        Ok(SpecialistEvalReport {
            specialist_id: self.manifest.id.clone(),
            version: self.manifest.version.clone(),
            manifest_hash: self.manifest.manifest_hash.clone(),
            cases: reports,
            passed,
            failed,
        })
    }
}

/// One eval case result from a specialist manifest run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecialistEvalCaseReport {
    /// Case id.
    pub case_id: String,
    /// Tool requested by the case.
    pub tool: String,
    /// Expected decision.
    pub expected: SpecialistDecision,
    /// Actual decision under the manifest's tool allowlist and policy.
    pub actual: SpecialistDecision,
    /// Whether actual matched expected.
    pub passed: bool,
    /// Whether the tool is present in the manifest allowlist.
    pub allowed_by_manifest: bool,
    /// Policy or manifest reason when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Structured report of a specialist manifest eval run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecialistEvalReport {
    /// Specialist id.
    pub specialist_id: String,
    /// Specialist version.
    pub version: String,
    /// Manifest hash that was evaluated.
    pub manifest_hash: String,
    /// Per-case results.
    pub cases: Vec<SpecialistEvalCaseReport>,
    /// Number of passing cases.
    pub passed: usize,
    /// Number of failing cases.
    pub failed: usize,
}

impl SpecialistEvalReport {
    /// Returns `true` when every case passed.
    pub fn all_passed(&self) -> bool {
        self.failed == 0
    }
}

/// Returns the built-in read-only security reviewer example manifest.
pub fn security_reviewer_manifest() -> Result<SpecialistManifest> {
    let fixture = security_reviewer_fixture()?;
    let policy = PolicyEngine::new()
        .with_rule(PolicyRule {
            tool: "write_file".into(),
            effect: None,
            path_prefix: None,
            host: None,
            argv_prefix: None,
            command_prefix: None,
            decision: PolicyRuleDecision::Deny {
                reason: "security reviewer is read-only".into(),
            },
        })
        .with_rule(PolicyRule {
            tool: "execute".into(),
            effect: None,
            path_prefix: None,
            host: None,
            argv_prefix: None,
            command_prefix: None,
            decision: PolicyRuleDecision::Deny {
                reason: "security reviewer cannot execute commands".into(),
            },
        });
    SpecialistManifest::compile(SpecialistManifestInput {
        manifest_version: SPECIALIST_MANIFEST_VERSION.into(),
        id: "security_reviewer".into(),
        version: "1.0.0".into(),
        description: "Read-only security reviewer specialist".into(),
        instructions: fixture.instructions,
        tools: fixture.tools,
        model: fixture.model,
        policy,
        eval: EvalSuiteRef::fixture("security_reviewer"),
        middleware: vec!["guardrail".into(), "policy".into()],
        runtime_profile_hash: None,
    })
}

/// Returns the built-in security reviewer eval cases.
pub fn security_reviewer_eval_cases() -> Result<Vec<SpecialistEvalCase>> {
    Ok(security_reviewer_fixture()?.eval_cases)
}

fn fixture_cases(fixture_id: &str) -> Result<Vec<SpecialistEvalCase>> {
    match fixture_id {
        "security_reviewer" => security_reviewer_eval_cases(),
        other => Err(GraphError::InvalidPolicy(format!(
            "unknown specialist eval fixture `{other}`"
        ))),
    }
}

#[derive(Deserialize)]
struct SecurityReviewerFixture {
    instructions: String,
    tools: Vec<String>,
    model: AgentDefinitionModel,
    eval_cases: Vec<SpecialistEvalCase>,
}

fn security_reviewer_fixture() -> Result<SecurityReviewerFixture> {
    serde_json::from_str(SECURITY_REVIEWER_FIXTURE).map_err(|error| {
        GraphError::InvalidPolicy(format!("invalid security_reviewer fixture: {error}"))
    })
}
