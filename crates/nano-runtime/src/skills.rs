//! Governed skill manifests, registry, evaluation, installation, and middleware.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use nano_prebuilt::Effect;
use nano_types::{GraphError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::approval::{
    ApprovalAction, ApprovalRequest, ApprovalResponse, DEFAULT_APPROVAL_TTL_MS, PendingApproval,
    PendingStatus,
};
use crate::audit::{AuditEvent, AuditEventKind, AuditIdentity, DEFAULT_POLICY_VERSION};
use crate::backend::Backend;
use crate::canonical::sha256_hex;
use crate::clock::Clock;
use crate::execution_store::ExecutionStore;
use crate::hard_floor::{canonicalize_hard_floor_path, path_hits_hard_floor};
use crate::middleware::{HarnessContext, Middleware, ModelCallRequest};

static SKILL_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

fn new_skill_id(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let counter = SKILL_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        "{prefix}-{}",
        &sha256_hex(format!("{prefix}:{nanos}:{counter}").as_bytes())[..16]
    )
}

/// Skill metadata extracted from verified `SKILL.md` files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillMeta {
    /// Skill name.
    pub name: String,
    /// Skill description.
    pub description: String,
    /// Path to the skill file.
    pub path: String,
}

/// Declared permissions for a skill.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillPermissions {
    /// Tool names the skill may use.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Filesystem paths the skill may access.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Network hosts the skill may contact.
    #[serde(default)]
    pub network_hosts: Vec<String>,
}

/// Verified skill manifest declared in `SKILL.md` frontmatter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillManifest {
    /// Skill name.
    pub name: String,
    /// Skill description.
    pub description: String,
    /// Skill version.
    pub version: String,
    /// Source identifier (path/git/registry label).
    pub source: String,
    /// SHA-256 of the skill body after frontmatter.
    pub content_hash: String,
    /// Declared permissions.
    pub permissions: SkillPermissions,
}

impl SkillManifest {
    /// Parses and verifies a `SKILL.md` document.
    pub fn parse(content: &str) -> Result<Self> {
        let (frontmatter, body) = split_frontmatter(content)?;
        let mut name = None;
        let mut description = String::new();
        let mut version = None;
        let mut source = "local".to_owned();
        let mut content_hash = None;
        let mut permissions: Option<SkillPermissions> = None;
        let mut lines = frontmatter.lines().peekable();
        while let Some(raw_line) = lines.next() {
            let line = raw_line.trim_end();
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                continue;
            }
            if line.chars().next().is_some_and(char::is_whitespace) {
                return Err(GraphError::InvalidPolicy(format!(
                    "malformed skill frontmatter line `{line}`"
                )));
            }
            let Some((key, value)) = line.split_once(':') else {
                return Err(GraphError::InvalidPolicy(format!(
                    "malformed skill frontmatter line `{line}`"
                )));
            };
            let key = key.trim();
            let value = value.trim();
            match key {
                "name" => name = Some(parse_scalar(key, value)?),
                "description" => description = parse_scalar(key, value)?,
                "version" => version = Some(parse_scalar(key, value)?),
                "source" => source = parse_scalar(key, value)?,
                "content_hash" => content_hash = Some(parse_scalar(key, value)?),
                "permissions" => {
                    if !value.is_empty() {
                        return Err(GraphError::InvalidPolicy(
                            "skill permissions must be a mapping block".into(),
                        ));
                    }
                    permissions = Some(parse_permissions(&mut lines)?);
                }
                other => {
                    return Err(GraphError::InvalidPolicy(format!(
                        "unknown skill frontmatter field `{other}`"
                    )));
                }
            }
        }
        let name = name.filter(|value| !value.is_empty()).ok_or_else(|| {
            GraphError::InvalidPolicy("skill frontmatter is missing `name`".into())
        })?;
        validate_skill_name(&name)?;
        let version = version.filter(|value| !value.is_empty()).ok_or_else(|| {
            GraphError::InvalidPolicy("skill frontmatter is missing `version`".into())
        })?;
        let permissions = permissions.ok_or_else(|| {
            GraphError::InvalidPolicy("skill frontmatter is missing `permissions`".into())
        })?;
        validate_permissions_syntax(&permissions)?;
        let content_hash = content_hash.ok_or_else(|| {
            GraphError::InvalidPolicy("skill frontmatter is missing `content_hash`".into())
        })?;
        let actual_hash = sha256_hex(body.trim().as_bytes());
        if content_hash != actual_hash {
            return Err(GraphError::InvalidPolicy(format!(
                "skill `{name}` content_hash mismatch: declared {content_hash}, computed {actual_hash}"
            )));
        }
        if !is_sha256_hex(&content_hash) {
            return Err(GraphError::InvalidPolicy(
                "skill content_hash must be a 64-character hex SHA-256".into(),
            ));
        }
        if body.trim().is_empty() {
            return Err(GraphError::InvalidPolicy(
                "skill body must not be empty".into(),
            ));
        }
        Ok(Self {
            name,
            description,
            version,
            source: if source.is_empty() {
                "local".into()
            } else {
                source
            },
            content_hash,
            permissions,
        })
    }

    /// Computes the SHA-256 content hash for a `SKILL.md` document.
    pub fn compute_content_hash(content: &str) -> Result<String> {
        let (_, body) = split_frontmatter(content)?;
        Ok(sha256_hex(body.trim().as_bytes()))
    }
}

/// Persisted verified skill registry record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRecord {
    /// Skill name.
    pub name: String,
    /// Skill description.
    pub description: String,
    /// Skill version.
    pub version: String,
    /// Source identifier.
    pub source: String,
    /// SHA-256 of the skill body.
    pub content_hash: String,
    /// Declared permissions.
    pub permissions: SkillPermissions,
    /// Installed `SKILL.md` path.
    pub path: String,
    /// Verification/install timestamp.
    pub verified_at_ms: u64,
}

impl SkillRecord {
    /// Builds a record from a verified manifest.
    pub fn from_manifest(manifest: &SkillManifest, path: &str, verified_at_ms: u64) -> Self {
        Self {
            name: manifest.name.clone(),
            description: manifest.description.clone(),
            version: manifest.version.clone(),
            source: manifest.source.clone(),
            content_hash: manifest.content_hash.clone(),
            permissions: manifest.permissions.clone(),
            path: path.to_owned(),
            verified_at_ms,
        }
    }
}

/// Persistent registry of verified skills stored in the execution store.
#[derive(Clone)]
pub struct SkillRegistry {
    store: Arc<dyn ExecutionStore>,
}

impl SkillRegistry {
    /// Creates a registry backed by `store`.
    pub fn new(store: Arc<dyn ExecutionStore>) -> Self {
        Self { store }
    }

    /// Inserts or replaces a verified skill record.
    pub async fn register(&self, record: SkillRecord) -> Result<SkillRecord> {
        validate_skill_name(&record.name)?;
        if record.version.trim().is_empty() || !is_sha256_hex(&record.content_hash) {
            return Err(GraphError::InvalidPolicy(
                "skill registry record requires version and SHA-256 content_hash".into(),
            ));
        }
        self.store.put_skill_record(record.clone()).await?;
        Ok(record)
    }

    /// Returns a verified skill record by name.
    pub async fn get(&self, name: &str) -> Result<Option<SkillRecord>> {
        self.store.get_skill_record(name).await
    }

    /// Lists verified skill records ordered by name.
    pub async fn list(&self) -> Result<Vec<SkillRecord>> {
        self.store.list_skill_records().await
    }

    /// Removes a verified skill record.
    pub async fn remove(&self, name: &str) -> Result<()> {
        self.store.remove_skill_record(name).await
    }
}

/// One check in a [`SkillEvaluationReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillEvaluationCheck {
    /// Check identifier.
    pub id: String,
    /// Whether the check passed.
    pub passed: bool,
    /// Human-readable detail.
    pub message: String,
}

/// Structured report produced by [`SkillEvaluator`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillEvaluationReport {
    /// Parsed skill name when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Parsed skill version when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Parsed content hash when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    /// Manifest/frontmatter structure and fields are valid.
    pub manifest_valid: bool,
    /// Body hash matches the declared content_hash.
    pub content_hash_valid: bool,
    /// Permission declarations are syntactically valid.
    pub permissions_valid: bool,
    /// Declared paths do not touch hard-floor objects.
    pub hard_floor_clear: bool,
    /// Declared paths stay within configured allowed paths.
    pub path_scope_ok: bool,
    /// Declared network hosts stay within configured allowed hosts.
    pub network_scope_ok: bool,
    /// Declared tools stay within configured allowed tools.
    pub tool_scope_ok: bool,
    /// Deterministic eval fixture check passed.
    pub eval_passed: bool,
    /// Whether every check passed.
    pub passed: bool,
    /// Per-check details.
    pub checks: Vec<SkillEvaluationCheck>,
    /// Failure messages.
    #[serde(default)]
    pub issues: Vec<String>,
}

/// Deterministic skill evaluator for manifests, hashes, permissions, and scope.
#[derive(Clone, Debug)]
pub struct SkillEvaluator {
    allowed_paths: Vec<String>,
    allowed_network_hosts: Vec<String>,
    allowed_tools: Option<Vec<String>>,
}

impl Default for SkillEvaluator {
    fn default() -> Self {
        Self {
            allowed_paths: vec!["/".into()],
            allowed_network_hosts: Vec::new(),
            allowed_tools: None,
        }
    }
}

impl SkillEvaluator {
    /// Creates an evaluator that allows non-hard-floor paths under `/` and no network hosts.
    pub fn new() -> Self {
        Self::default()
    }

    /// Restricts declared paths to these prefixes.
    pub fn with_allowed_paths(mut self, paths: Vec<String>) -> Self {
        self.allowed_paths = paths;
        self
    }

    /// Restricts declared network hosts to this allowlist.
    pub fn with_allowed_network_hosts(mut self, hosts: Vec<String>) -> Self {
        self.allowed_network_hosts = hosts;
        self
    }

    /// Restricts declared tools to this allowlist.
    pub fn with_allowed_tools(mut self, tools: Vec<String>) -> Self {
        self.allowed_tools = Some(tools);
        self
    }

    /// Evaluates a `SKILL.md` document and returns a structured report.
    pub fn evaluate(&self, content: &str) -> SkillEvaluationReport {
        let mut checks = Vec::new();
        let mut issues = Vec::new();
        let parsed = SkillManifest::parse(content);
        let (manifest, body) = match split_frontmatter(content) {
            Ok((_, body)) => (parsed, body),
            Err(error) => {
                issues.push(error.to_string());
                let mut report = Self::empty_report();
                report.checks.push(SkillEvaluationCheck {
                    id: "manifest".into(),
                    passed: false,
                    message: error.to_string(),
                });
                report.issues = issues;
                return report;
            }
        };
        let manifest_valid = manifest.is_ok();
        if let Err(error) = &manifest {
            issues.push(error.to_string());
        }
        checks.push(SkillEvaluationCheck {
            id: "manifest".into(),
            passed: manifest_valid,
            message: if manifest_valid {
                "frontmatter fields and permissions parsed".into()
            } else {
                issues.last().cloned().unwrap_or_default()
            },
        });
        let Some(manifest) = manifest.ok() else {
            let mut report = Self::empty_report();
            report.checks = checks;
            report.issues = issues;
            return report;
        };
        let computed_hash = SkillManifest::compute_content_hash(content).ok();
        let content_hash_valid = computed_hash.as_deref() == Some(manifest.content_hash.as_str());
        checks.push(SkillEvaluationCheck {
            id: "content_hash".into(),
            passed: content_hash_valid,
            message: if content_hash_valid {
                "body hash matches content_hash".into()
            } else {
                "content_hash does not match the skill body".into()
            },
        });
        if !content_hash_valid {
            issues.push("content_hash does not match the skill body".into());
        }

        let permissions_valid = validate_permissions_syntax(&manifest.permissions).is_ok();
        checks.push(SkillEvaluationCheck {
            id: "permissions".into(),
            passed: permissions_valid,
            message: if permissions_valid {
                "permission declarations are valid".into()
            } else {
                "permission declarations are malformed".into()
            },
        });

        let mut hard_floor_clear = true;
        for path in &manifest.permissions.paths {
            let normalized = normalize_declared_path(path);
            let canonical =
                canonicalize_hard_floor_path(path, None).unwrap_or_else(|_| normalized.clone());
            if path_hits_hard_floor(path) || path_hits_hard_floor(&canonical) {
                hard_floor_clear = false;
                issues.push(format!(
                    "permission path `{path}` touches a hard-floor object"
                ));
            }
        }
        checks.push(SkillEvaluationCheck {
            id: "hard_floor".into(),
            passed: hard_floor_clear,
            message: if hard_floor_clear {
                "declared paths do not touch hard-floor objects".into()
            } else {
                "declared paths touch hard-floor objects".into()
            },
        });

        let path_scope_ok = manifest.permissions.paths.iter().all(|path| {
            let normalized = normalize_declared_path(path);
            self.allowed_paths
                .iter()
                .any(|allowed| path_covered_by(&normalized, &normalize_declared_path(allowed)))
        });
        if !path_scope_ok {
            issues.push("declared paths exceed allowed path scope".into());
        }
        checks.push(SkillEvaluationCheck {
            id: "path_scope".into(),
            passed: path_scope_ok,
            message: if path_scope_ok {
                "declared paths are within allowed scope".into()
            } else {
                "declared paths exceed allowed path scope".into()
            },
        });

        let network_scope_ok = manifest
            .permissions
            .network_hosts
            .iter()
            .all(|host| host_allowed(host, &self.allowed_network_hosts));
        if !network_scope_ok {
            issues.push("declared network hosts exceed allowed scope".into());
        }
        checks.push(SkillEvaluationCheck {
            id: "network_scope".into(),
            passed: network_scope_ok,
            message: if network_scope_ok {
                "declared network hosts are within allowed scope".into()
            } else {
                "declared network hosts exceed allowed scope".into()
            },
        });

        let tool_scope_ok = self.allowed_tools.as_ref().is_none_or(|allowed| {
            manifest
                .permissions
                .tools
                .iter()
                .all(|tool| allowed.iter().any(|item| item == tool))
        });
        if !tool_scope_ok {
            issues.push("declared tools exceed allowed scope".into());
        }
        checks.push(SkillEvaluationCheck {
            id: "tool_scope".into(),
            passed: tool_scope_ok,
            message: if tool_scope_ok {
                "declared tools are within allowed scope".into()
            } else {
                "declared tools exceed allowed scope".into()
            },
        });

        let eval_passed = manifest_valid
            && content_hash_valid
            && permissions_valid
            && hard_floor_clear
            && path_scope_ok
            && network_scope_ok
            && tool_scope_ok
            && !body.trim().is_empty();
        if !eval_passed && body.trim().is_empty() {
            issues.push("skill body is empty".into());
        }
        checks.push(SkillEvaluationCheck {
            id: "eval".into(),
            passed: eval_passed,
            message: if eval_passed {
                "deterministic skill eval fixture passed".into()
            } else {
                "deterministic skill eval fixture failed".into()
            },
        });
        let passed = eval_passed;
        SkillEvaluationReport {
            name: Some(manifest.name),
            version: Some(manifest.version),
            content_hash: Some(manifest.content_hash),
            manifest_valid,
            content_hash_valid,
            permissions_valid,
            hard_floor_clear,
            path_scope_ok,
            network_scope_ok,
            tool_scope_ok,
            eval_passed,
            passed,
            checks,
            issues,
        }
    }

    fn empty_report() -> SkillEvaluationReport {
        SkillEvaluationReport {
            name: None,
            version: None,
            content_hash: None,
            manifest_valid: false,
            content_hash_valid: false,
            permissions_valid: false,
            hard_floor_clear: false,
            path_scope_ok: false,
            network_scope_ok: false,
            tool_scope_ok: false,
            eval_passed: false,
            passed: false,
            checks: Vec::new(),
            issues: Vec::new(),
        }
    }
}

/// Kind of skill installation request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillChangeKind {
    /// First installation of a skill.
    Install,
    /// Update replacing an installed skill version/hash.
    Update,
}

impl SkillChangeKind {
    /// Returns the stable snake_case label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update => "update",
        }
    }

    /// Returns the synthetic tool name used in pending approval records.
    pub const fn tool_name(self) -> &'static str {
        match self {
            Self::Install => "skill_install",
            Self::Update => "skill_update",
        }
    }
}

/// Pending skill install/update request returned to the caller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInstallRequest {
    /// Install or update.
    pub kind: SkillChangeKind,
    /// Approval identifier.
    pub approval_id: String,
    /// One-time nonce.
    pub nonce: String,
    /// Bound argument/content hash.
    pub args_hash: String,
    /// Verified manifest being installed.
    pub manifest: SkillManifest,
    /// Destination `SKILL.md` path.
    pub target_path: String,
    /// Approval expiry timestamp.
    pub expires_at_ms: u64,
}

/// Governed skill installer that writes only after explicit approval.
pub struct SkillInstaller {
    store: Arc<dyn ExecutionStore>,
    clock: Arc<dyn Clock>,
    target_dir: PathBuf,
    evaluator: SkillEvaluator,
    audit_identity: AuditIdentity,
    ttl_ms: u64,
}

impl SkillInstaller {
    /// Creates an installer targeting `target_dir` with a default evaluator.
    pub fn new(
        store: Arc<dyn ExecutionStore>,
        clock: Arc<dyn Clock>,
        target_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            store,
            clock,
            target_dir: target_dir.into(),
            evaluator: SkillEvaluator::default(),
            audit_identity: AuditIdentity::default(),
            ttl_ms: DEFAULT_APPROVAL_TTL_MS,
        }
    }

    /// Creates an installer using a compiled runtime's store, clock, and identity.
    pub fn for_agent(agent: &crate::agent::DeepAgent, target_dir: impl Into<PathBuf>) -> Self {
        Self {
            store: Arc::clone(agent.execution_store()),
            clock: Arc::clone(agent.clock()),
            target_dir: target_dir.into(),
            evaluator: SkillEvaluator::default(),
            audit_identity: AuditIdentity {
                actor: agent.principal().clone(),
                definition_id: agent.definition_id().to_owned(),
                definition_hash: agent.definition_hash().to_owned(),
                policy_version: DEFAULT_POLICY_VERSION.into(),
            },
            ttl_ms: DEFAULT_APPROVAL_TTL_MS,
        }
    }

    /// Replaces the evaluator used for request and approval-time checks.
    pub fn with_evaluator(mut self, evaluator: SkillEvaluator) -> Self {
        self.evaluator = evaluator;
        self
    }

    /// Sets audit identity fields.
    pub fn with_audit_identity(mut self, identity: AuditIdentity) -> Self {
        self.audit_identity = identity;
        self
    }

    /// Sets approval TTL in milliseconds.
    pub fn with_ttl_ms(mut self, ttl_ms: u64) -> Self {
        self.ttl_ms = ttl_ms.max(1);
        self
    }

    /// Returns the target skills directory.
    pub fn target_dir(&self) -> &Path {
        &self.target_dir
    }

    /// Creates a pending install/update request after validating and evaluating `content`.
    pub async fn request(&self, session_id: &str, content: &str) -> Result<SkillInstallRequest> {
        let report = self.evaluator.evaluate(content);
        if !report.passed {
            let manifest_hint = SkillManifest::parse(content).ok();
            let error = GraphError::InvalidPolicy(format!(
                "skill evaluation failed: {}",
                report.issues.join("; ")
            ));
            self.audit_rejected(session_id, manifest_hint.as_ref(), &error)
                .await?;
            return Err(error);
        }
        let manifest = SkillManifest::parse(content)?;
        let target_path = self.target_path(&manifest.name);
        let existing = if target_path.exists() {
            let installed = std::fs::read_to_string(&target_path).map_err(|error| {
                GraphError::Internal(format!(
                    "failed to read installed skill `{}`: {error}",
                    target_path.display()
                ))
            })?;
            Some(SkillManifest::parse(&installed)?)
        } else {
            None
        };
        let kind = match existing {
            Some(existing) => {
                if existing.version == manifest.version
                    && existing.content_hash == manifest.content_hash
                {
                    let error = GraphError::InvalidPolicy(format!(
                        "skill `{}` version {} is already installed with the same content_hash",
                        manifest.name, manifest.version
                    ));
                    self.audit_rejected(session_id, Some(&manifest), &error)
                        .await?;
                    return Err(error);
                }
                SkillChangeKind::Update
            }
            None => SkillChangeKind::Install,
        };
        let now_ms = self.clock.now_ms();
        let expires_at_ms = now_ms.saturating_add(self.ttl_ms);
        let approval_id = new_skill_id("skill-approval");
        let nonce = new_skill_id("nonce");
        let args_hash = manifest.content_hash.clone();
        let payload = ApprovalRequest {
            kind: "skill_approval".into(),
            approval_id: approval_id.clone(),
            execution_id: format!("skill:{}:{}", kind.as_str(), manifest.name),
            session_id: session_id.to_owned(),
            submission_id: String::new(),
            attempt_id: String::new(),
            call_id: approval_id.clone(),
            tool_call_index: 0,
            tool_name: kind.tool_name().into(),
            args_hash: args_hash.clone(),
            arguments_preview: json!({
                "name": manifest.name,
                "version": manifest.version,
                "source": manifest.source,
                "content_hash": manifest.content_hash,
                "permissions": manifest.permissions,
                "target_path": target_path.to_string_lossy(),
                "content": content,
            }),
            effects: vec![Effect::WriteLocal],
            reason: "skill installation/update requires explicit approval".into(),
            risk: "high".into(),
            grant_scope_offer: None,
            expires_at_ms,
            nonce: nonce.clone(),
        };
        let pending = PendingApproval {
            interaction_id: approval_id.clone(),
            kind: "skill_approval".into(),
            session_id: session_id.to_owned(),
            execution_id: payload.execution_id.clone(),
            status: PendingStatus::Pending,
            payload,
            expires_at_ms,
            nonce: nonce.clone(),
            args_hash: args_hash.clone(),
            edit_rounds: 0,
            consumed_response: None,
        };
        self.store.put_pending(pending).await?;
        let mut event = self.audit_event(
            AuditEventKind::ApprovalRequested,
            session_id,
            now_ms,
            "ask",
            "skill_installer",
        );
        event.tool_name = Some(kind.tool_name().into());
        event.args_hash = Some(args_hash.clone());
        event.result_summary = Some(json!({
            "kind": kind.as_str(),
            "name": manifest.name,
            "version": manifest.version,
            "source": manifest.source,
            "content_hash": manifest.content_hash,
            "permissions": manifest.permissions,
            "target_path": target_path.to_string_lossy(),
            "expires_at_ms": expires_at_ms,
        }));
        self.store.append_audit(event).await?;
        Ok(SkillInstallRequest {
            kind,
            approval_id,
            nonce,
            args_hash,
            manifest,
            target_path: target_path.to_string_lossy().into_owned(),
            expires_at_ms,
        })
    }

    /// Requests installation; fails closed if evaluation or pending creation fails.
    pub async fn request_install(
        &self,
        session_id: &str,
        content: &str,
    ) -> Result<SkillInstallRequest> {
        self.request(session_id, content).await
    }

    /// Requests an update; fails if no existing skill is installed.
    pub async fn request_update(
        &self,
        session_id: &str,
        content: &str,
    ) -> Result<SkillInstallRequest> {
        let manifest = SkillManifest::parse(content)?;
        let target = self.target_path(&manifest.name);
        if !target.exists() {
            let error = GraphError::InvalidPolicy(format!(
                "skill `{}` is not installed; request an install first",
                manifest.name
            ));
            self.audit_rejected(session_id, Some(&manifest), &error)
                .await?;
            return Err(error);
        }
        self.request(session_id, content).await
    }

    /// Explicitly approves a pending install/update and writes the skill.
    pub async fn approve(
        &self,
        approval_id: &str,
        nonce: &str,
        args_hash: &str,
    ) -> Result<SkillRecord> {
        let response = ApprovalResponse {
            approval_id: approval_id.into(),
            nonce: nonce.into(),
            args_hash: args_hash.into(),
            action: ApprovalAction::Approve,
            arguments: None,
            grant_scope: None,
            grant_ttl_ms: None,
            reason: None,
        };
        let pending = self.consume_skill_approval(response).await?;
        self.materialize(&pending).await
    }

    /// Approves a pending request returned by [`Self::request`].
    pub async fn approve_request(&self, request: &SkillInstallRequest) -> Result<SkillRecord> {
        self.approve(&request.approval_id, &request.nonce, &request.args_hash)
            .await
    }

    /// Consumes an explicit approval response for a pending skill change.
    pub async fn approve_response(&self, response: ApprovalResponse) -> Result<SkillRecord> {
        if response.action != ApprovalAction::Approve {
            return Err(GraphError::ApprovalMismatch(
                "skill approval response must use action approve".into(),
            ));
        }
        let pending = self.consume_skill_approval(response).await?;
        self.materialize(&pending).await
    }

    /// Explicitly rejects a pending install/update without writing anything.
    pub async fn reject(
        &self,
        approval_id: &str,
        nonce: &str,
        args_hash: &str,
        reason: Option<&str>,
    ) -> Result<()> {
        let response = ApprovalResponse {
            approval_id: approval_id.into(),
            nonce: nonce.into(),
            args_hash: args_hash.into(),
            action: ApprovalAction::Reject,
            arguments: None,
            grant_scope: None,
            grant_ttl_ms: None,
            reason: reason.map(ToOwned::to_owned),
        };
        let pending = self.consume_skill_approval(response).await?;
        let mut event = self.audit_event(
            AuditEventKind::SkillRejected,
            &pending.session_id,
            self.clock.now_ms(),
            "rejected",
            "skill_installer",
        );
        event.tool_name = Some(pending.payload.tool_name.clone());
        event.args_hash = Some(pending.args_hash.clone());
        event.result_summary = Some(json!({
            "approval_id": pending.interaction_id,
            "reason": reason,
        }));
        self.store.append_audit(event).await?;
        Ok(())
    }

    /// Consumes an approval response returned through a generic pending API.
    pub async fn complete(&self, response: ApprovalResponse) -> Result<Option<SkillRecord>> {
        let action = response.action;
        let pending = self.consume_skill_approval(response).await?;
        match action {
            ApprovalAction::Approve => Ok(Some(self.materialize(&pending).await?)),
            ApprovalAction::Reject => {
                let mut event = self.audit_event(
                    AuditEventKind::SkillRejected,
                    &pending.session_id,
                    self.clock.now_ms(),
                    "rejected",
                    "skill_installer",
                );
                event.tool_name = Some(pending.payload.tool_name.clone());
                event.args_hash = Some(pending.args_hash.clone());
                event.result_summary = Some(json!({"approval_id": pending.interaction_id}));
                self.store.append_audit(event).await?;
                Ok(None)
            }
            ApprovalAction::Edit | ApprovalAction::AllowSession => Err(
                GraphError::ApprovalMismatch("skill approvals support approve or reject".into()),
            ),
        }
    }

    async fn consume_skill_approval(&self, response: ApprovalResponse) -> Result<PendingApproval> {
        let approval_id = response.approval_id.clone();
        let nonce = response.nonce.clone();
        let args_hash = response.args_hash.clone();
        let pending = self.store.get_pending(&approval_id).await?.ok_or_else(|| {
            GraphError::ApprovalMismatch(format!("unknown skill approval `{approval_id}`"))
        })?;
        if !pending.payload.tool_name.starts_with("skill_") {
            return Err(GraphError::ApprovalMismatch(
                "pending approval is not a skill install/update request".into(),
            ));
        }
        let action = response.action;
        let consumed = self
            .store
            .consume_pending(
                &approval_id,
                &nonce,
                &args_hash,
                self.clock.now_ms(),
                response,
            )
            .await?;
        let mut event = self.audit_event(
            AuditEventKind::ApprovalConsumed,
            &consumed.session_id,
            self.clock.now_ms(),
            match action {
                ApprovalAction::Approve => "approved",
                ApprovalAction::Reject => "rejected",
                _ => "invalid",
            },
            "skill_installer",
        );
        event.tool_name = Some(consumed.payload.tool_name.clone());
        event.args_hash = Some(consumed.args_hash.clone());
        event.result_summary = Some(json!({
            "approval_id": consumed.interaction_id,
            "name": consumed.payload.arguments_preview.get("name"),
            "version": consumed.payload.arguments_preview.get("version"),
        }));
        self.store.append_audit(event).await?;
        Ok(consumed)
    }

    async fn materialize(&self, pending: &PendingApproval) -> Result<SkillRecord> {
        let content = pending
            .payload
            .arguments_preview
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                GraphError::InvalidPolicy("pending skill approval is missing content".into())
            })?;
        let report = self.evaluator.evaluate(content);
        if !report.passed {
            let error = GraphError::InvalidPolicy(format!(
                "skill revalidation failed: {}",
                report.issues.join("; ")
            ));
            self.audit_rejected(&pending.session_id, None, &error)
                .await?;
            return Err(error);
        }
        let manifest = SkillManifest::parse(content)?;
        if manifest.content_hash != pending.args_hash {
            let error = GraphError::ApprovalMismatch(
                "approved skill content_hash no longer matches the pending request".into(),
            );
            self.audit_rejected(&pending.session_id, Some(&manifest), &error)
                .await?;
            return Err(error);
        }
        let target_path = self.target_path(&manifest.name);
        if let Some(parent) = target_path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                GraphError::Internal(format!(
                    "failed to create skill directory `{}`: {error}",
                    parent.display()
                ))
            })?;
        }
        let temp_path =
            target_path.with_file_name(format!(".SKILL.md.tmp-{}", pending.interaction_id));
        if let Err(error) = std::fs::write(&temp_path, content) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(GraphError::Internal(format!(
                "failed to stage skill `{}`: {error}",
                target_path.display()
            )));
        }
        if let Err(error) = std::fs::rename(&temp_path, &target_path) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(GraphError::Internal(format!(
                "failed to install skill `{}`: {error}",
                target_path.display()
            )));
        }
        let now_ms = self.clock.now_ms();
        let record = SkillRecord::from_manifest(&manifest, &target_path.to_string_lossy(), now_ms);
        self.store.put_skill_record(record.clone()).await?;
        let kind = if pending.payload.tool_name == "skill_update" {
            AuditEventKind::SkillUpdated
        } else {
            AuditEventKind::SkillInstalled
        };
        let mut event = self.audit_event(
            kind,
            &pending.session_id,
            now_ms,
            if pending.payload.tool_name == "skill_update" {
                "updated"
            } else {
                "installed"
            },
            "skill_installer",
        );
        event.tool_name = Some(pending.payload.tool_name.clone());
        event.args_hash = Some(manifest.content_hash.clone());
        event.result_summary = Some(json!({
            "name": manifest.name,
            "version": manifest.version,
            "source": manifest.source,
            "content_hash": manifest.content_hash,
            "permissions": manifest.permissions,
            "path": record.path,
        }));
        self.store.append_audit(event).await?;
        Ok(record)
    }

    fn target_path(&self, name: &str) -> PathBuf {
        self.target_dir.join(name).join("SKILL.md")
    }

    fn audit_event(
        &self,
        kind: AuditEventKind,
        session_id: &str,
        ts_ms: u64,
        decision: &str,
        decision_origin: &str,
    ) -> AuditEvent {
        let mut event = AuditEvent::new(
            kind,
            &self.audit_identity,
            session_id.to_owned(),
            ts_ms,
            decision,
            decision_origin,
        );
        event.actor = self.audit_identity.actor.clone();
        event
    }

    async fn audit_rejected(
        &self,
        session_id: &str,
        manifest: Option<&SkillManifest>,
        error: &GraphError,
    ) -> Result<()> {
        let mut event = self.audit_event(
            AuditEventKind::SkillRejected,
            session_id,
            self.clock.now_ms(),
            "deny",
            "skill_installer",
        );
        event.error_code = Some(error.error_code().as_str().into());
        event.result_summary = Some(json!({
            "name": manifest.map(|manifest| manifest.name.clone()),
            "version": manifest.map(|manifest| manifest.version.clone()),
            "content_hash": manifest.map(|manifest| manifest.content_hash.clone()),
            "permissions": manifest.map(|manifest| manifest.permissions.clone()),
            "message": error.to_string(),
        }));
        self.store.append_audit(event).await?;
        Ok(())
    }
}

/// Injects verified skill metadata without full bodies.
#[derive(Clone)]
pub struct SkillsMiddleware {
    backend: Arc<dyn Backend>,
    dirs: Vec<String>,
    registry: Option<SkillRegistry>,
}

impl SkillsMiddleware {
    /// Creates middleware that scans `dirs` and only injects skills that verify.
    pub fn new(backend: Arc<dyn Backend>, dirs: Vec<String>) -> Self {
        Self {
            backend,
            dirs,
            registry: None,
        }
    }

    /// Creates middleware backed by a verified registry and content recheck.
    pub fn governed(backend: Arc<dyn Backend>, dirs: Vec<String>, registry: SkillRegistry) -> Self {
        Self {
            backend,
            dirs,
            registry: Some(registry),
        }
    }

    /// Attaches a verified skill registry.
    pub fn with_registry(mut self, registry: SkillRegistry) -> Self {
        self.registry = Some(registry);
        self
    }

    fn path_in_dirs(&self, path: &str) -> bool {
        if self.dirs.is_empty() {
            return true;
        }
        self.dirs.iter().any(|dir| {
            let dir = dir.trim_end_matches('/');
            path == dir || path.starts_with(&format!("{dir}/"))
        })
    }

    async fn verified_skills(&self) -> Vec<(SkillManifest, String)> {
        if let Some(registry) = &self.registry {
            let Ok(records) = registry.list().await else {
                return Vec::new();
            };
            let mut verified = Vec::new();
            for record in records {
                if !self.path_in_dirs(&record.path) {
                    continue;
                }
                let Ok(result) = self.backend.read(&record.path, 0, 0).await else {
                    continue;
                };
                let Ok(manifest) = SkillManifest::parse(&result.content) else {
                    continue;
                };
                if manifest.name != record.name
                    || manifest.version != record.version
                    || manifest.content_hash != record.content_hash
                    || manifest.permissions != record.permissions
                {
                    continue;
                }
                verified.push((manifest, record.path));
            }
            return verified;
        }
        let mut by_name: BTreeMap<String, (SkillManifest, String)> = BTreeMap::new();
        for dir in &self.dirs {
            if !self.path_in_dirs(dir) {
                continue;
            }
            let pattern = format!("{}/*/SKILL.md", dir.trim_end_matches('/'));
            let paths = self.backend.glob(&pattern, dir).await.unwrap_or_default();
            for path in paths {
                if let Ok(result) = self.backend.read(&path, 0, 0).await
                    && let Ok(manifest) = SkillManifest::parse(&result.content)
                {
                    by_name.insert(manifest.name.clone(), (manifest, path));
                }
            }
        }
        by_name.into_values().collect()
    }
}

#[async_trait]
impl Middleware for SkillsMiddleware {
    fn name(&self) -> &str {
        "skills"
    }

    async fn before_model(
        &self,
        _ctx: &HarnessContext<'_>,
        req: &mut ModelCallRequest,
    ) -> Result<()> {
        let skills = self.verified_skills().await;
        if !skills.is_empty() {
            let listing = skills
                .iter()
                .map(|(skill, path)| format!("- {} — {} ({})", skill.name, skill.description, path))
                .collect::<Vec<_>>()
                .join("\n");
            req.system_prompts.push(format!(
                "Available skills (read the SKILL.md path for full instructions):\n{listing}"
            ));
        }
        Ok(())
    }
}

fn split_frontmatter(content: &str) -> Result<(&str, &str)> {
    let mut lines = content.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return Err(GraphError::InvalidPolicy(
            "skill file is missing frontmatter".into(),
        ));
    };
    if first.trim() != "---" {
        return Err(GraphError::InvalidPolicy(
            "skill file must start with a `---` frontmatter delimiter".into(),
        ));
    }
    let frontmatter_start = first.len();
    let mut offset = frontmatter_start;
    for line in lines {
        if line.trim() == "---" {
            let frontmatter = &content[frontmatter_start..offset];
            let body_start = offset + line.len();
            return Ok((frontmatter, &content[body_start..]));
        }
        offset += line.len();
    }
    Err(GraphError::InvalidPolicy(
        "skill frontmatter is missing a closing `---` delimiter".into(),
    ))
}

fn parse_scalar(key: &str, value: &str) -> Result<String> {
    if value.starts_with('[') || value.starts_with('{') {
        return Err(GraphError::InvalidPolicy(format!(
            "skill frontmatter field `{key}` must be a scalar value"
        )));
    }
    let trimmed = value.trim();
    if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
        || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
    {
        Ok(trimmed[1..trimmed.len() - 1].to_owned())
    } else {
        Ok(trimmed.to_owned())
    }
}

fn parse_permissions<'a>(
    lines: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>,
) -> Result<SkillPermissions> {
    let mut permissions = SkillPermissions::default();
    let mut seen: BTreeMap<String, bool> = BTreeMap::new();
    let mut current: Option<String> = None;
    while let Some(&raw_line) = lines.peek() {
        let line = raw_line.trim_end();
        if line.trim().is_empty() {
            lines.next();
            continue;
        }
        let indented = line.chars().next().is_some_and(char::is_whitespace);
        if !indented {
            break;
        }
        lines.next();
        let trimmed = line.trim();
        if let Some(item) = trimmed.strip_prefix('-') {
            let item = parse_list_item(item.trim())?;
            let Some(key) = current.as_deref() else {
                return Err(GraphError::InvalidPolicy(
                    "skill permission list item has no parent key".into(),
                ));
            };
            push_permission_item(&mut permissions, key, item)?;
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            return Err(GraphError::InvalidPolicy(format!(
                "malformed skill permission line `{trimmed}`"
            )));
        };
        let key = key.trim();
        let value = value.trim();
        if !matches!(key, "tools" | "paths" | "network_hosts") {
            return Err(GraphError::InvalidPolicy(format!(
                "unknown skill permission key `{key}`"
            )));
        }
        if seen.insert(key.to_owned(), true).is_some() {
            return Err(GraphError::InvalidPolicy(format!(
                "duplicate skill permission key `{key}`"
            )));
        }
        if value.is_empty() {
            current = Some(key.to_owned());
        } else {
            current = None;
            for item in parse_inline_list(key, value)? {
                push_permission_item(&mut permissions, key, item)?;
            }
        }
    }
    Ok(permissions)
}

fn parse_inline_list(key: &str, value: &str) -> Result<Vec<String>> {
    let trimmed = value.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return Err(GraphError::InvalidPolicy(format!(
            "skill permission `{key}` must be an inline list"
        )));
    }
    let inner = trimmed[1..trimmed.len() - 1].trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    for part in inner.split(',') {
        let item = parse_list_item(part.trim())?;
        if item.is_empty() {
            return Err(GraphError::InvalidPolicy(format!(
                "skill permission `{key}` contains an empty item"
            )));
        }
        items.push(item);
    }
    Ok(items)
}

fn parse_list_item(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        if trimmed.len() < 2
            || !trimmed.ends_with(if trimmed.starts_with('"') { '"' } else { '\'' })
        {
            return Err(GraphError::InvalidPolicy(
                "unterminated quoted skill permission item".into(),
            ));
        }
        return Ok(trimmed[1..trimmed.len() - 1].to_owned());
    }
    Ok(trimmed.to_owned())
}

fn push_permission_item(permissions: &mut SkillPermissions, key: &str, item: String) -> Result<()> {
    if item.contains('\0') || item.trim().is_empty() {
        return Err(GraphError::InvalidPolicy(
            "skill permission item must not be empty".into(),
        ));
    }
    match key {
        "tools" => permissions.tools.push(item),
        "paths" => permissions.paths.push(item),
        "network_hosts" => permissions.network_hosts.push(item),
        _ => {
            return Err(GraphError::InvalidPolicy(format!(
                "unknown skill permission key `{key}`"
            )));
        }
    }
    Ok(())
}

fn validate_permissions_syntax(permissions: &SkillPermissions) -> Result<()> {
    for path in &permissions.paths {
        if path.trim().is_empty() || path.contains('\0') {
            return Err(GraphError::InvalidPolicy(
                "skill permission path must not be empty".into(),
            ));
        }
        if path
            .replace('\\', "/")
            .split('/')
            .any(|component| component == "..")
        {
            return Err(GraphError::InvalidPolicy(format!(
                "skill permission path `{path}` must not contain `..`"
            )));
        }
    }
    for tool in &permissions.tools {
        if tool.trim().is_empty() || tool.contains('\0') {
            return Err(GraphError::InvalidPolicy(
                "skill permission tool must not be empty".into(),
            ));
        }
    }
    for host in &permissions.network_hosts {
        let trimmed = host.trim();
        if trimmed.is_empty()
            || trimmed.contains('\0')
            || trimmed.contains('/')
            || trimmed.contains(':')
            || trimmed == "*"
            || trimmed.starts_with('.')
            || trimmed.ends_with('.')
        {
            return Err(GraphError::InvalidPolicy(format!(
                "skill permission network host `{host}` is invalid"
            )));
        }
    }
    Ok(())
}

fn validate_skill_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return Err(GraphError::InvalidPolicy(format!(
            "skill name `{name}` must match [a-zA-Z0-9_.-]+ and must not be a path"
        )));
    }
    Ok(())
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn normalize_declared_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    if normalized.starts_with('/') {
        normalized
    } else {
        format!("/{normalized}")
    }
}

fn path_covered_by(path: &str, allowed: &str) -> bool {
    let allowed = allowed.trim_end_matches('/');
    if allowed.is_empty() {
        return true;
    }
    path == allowed || path.starts_with(&format!("{allowed}/"))
}

fn host_allowed(host: &str, allowed: &[String]) -> bool {
    let host = host.trim().to_ascii_lowercase();
    allowed.iter().any(|entry| {
        let entry = entry.trim().trim_start_matches('.').to_ascii_lowercase();
        !entry.is_empty() && (host == entry || host.ends_with(&format!(".{entry}")))
    })
}
