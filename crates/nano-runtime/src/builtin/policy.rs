//! Policy v2 evaluation, hard floors, and human approval interrupts.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nano_engine::NodeResult;
use nano_prebuilt::{Effect, ToolCall, ToolContext, ToolDescriptor, ToolOutput};
use nano_store::Store;
use nano_types::ErrorCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::backend::glob_match_for_policy;
use crate::builtin::descriptors::descriptor_for;
use crate::canonical::{CanonicalCall, canonicalize_arguments};
use crate::hard_floor::{
    canonicalize_hard_floor_path, command_hits_hard_floor, path_hits_hard_floor,
};
use crate::middleware::{Middleware, ToolGate};

/// Why a [`PolicyDecision`] was produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyOrigin {
    /// Hard floor denial.
    HardFloor,
    /// Explicit policy rule.
    Rule,
    /// Effect-based default.
    DefaultEffect,
    /// Grant match. Unused until grant persistence lands.
    Grant,
    /// One-shot approval.
    Approval,
    /// LLM reviewer. Disabled in this slice.
    Reviewer,
    /// Explicit bypass.
    Bypass,
    /// Unattended sessions convert `ask` into `deny`.
    Unattended,
}

/// Decision produced by [`PolicyEngine`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PolicyDecision {
    /// Allow the call.
    Allow {
        /// Why the call was allowed.
        origin: PolicyOrigin,
        /// Human-readable reason.
        reason: String,
    },
    /// Ask a human before continuing.
    Ask {
        /// Why approval is required.
        origin: PolicyOrigin,
        /// Why approval is required.
        reason: String,
    },
    /// Deny the call.
    Deny {
        /// Why the call is denied.
        origin: PolicyOrigin,
        /// Why the call is denied.
        reason: String,
    },
}

impl PolicyDecision {
    /// Allow with a rule origin.
    pub fn allow() -> Self {
        Self::Allow {
            origin: PolicyOrigin::Rule,
            reason: "allow".into(),
        }
    }

    /// Ask with a rule origin.
    pub fn ask(reason: impl Into<String>) -> Self {
        Self::Ask {
            origin: PolicyOrigin::Rule,
            reason: reason.into(),
        }
    }

    /// Deny with a rule origin.
    pub fn deny(reason: impl Into<String>) -> Self {
        Self::Deny {
            origin: PolicyOrigin::Rule,
            reason: reason.into(),
        }
    }

    /// Returns the decision origin.
    pub const fn origin(&self) -> PolicyOrigin {
        match self {
            Self::Allow { origin, .. } | Self::Ask { origin, .. } | Self::Deny { origin, .. } => {
                *origin
            }
        }
    }

    /// Returns the decision reason.
    pub fn reason(&self) -> &str {
        match self {
            Self::Allow { reason, .. } | Self::Ask { reason, .. } | Self::Deny { reason, .. } => {
                reason
            }
        }
    }

    /// Returns `true` for [`Self::Allow`].
    pub const fn is_allow(&self) -> bool {
        matches!(self, Self::Allow { .. })
    }

    /// Returns `true` for [`Self::Ask`].
    pub const fn is_ask(&self) -> bool {
        matches!(self, Self::Ask { .. })
    }

    /// Returns `true` for [`Self::Deny`].
    pub const fn is_deny(&self) -> bool {
        matches!(self, Self::Deny { .. })
    }
}

/// Rule decision without an origin; evaluation fills the origin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PolicyRuleDecision {
    /// Allow the call.
    Allow,
    /// Ask a human before continuing.
    Ask {
        /// Why approval is required.
        reason: String,
    },
    /// Deny the call.
    Deny {
        /// Why the call is denied.
        reason: String,
    },
}

/// One policy rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyRule {
    /// Tool name glob.
    pub tool: String,
    /// Optional effect that must be present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<Effect>,
    /// Optional path prefix matched against canonical path arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_prefix: Option<String>,
    /// Optional host matched against declared host arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Optional structured argv prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv_prefix: Option<Vec<String>>,
    /// Optional command prefix matched against `command` or argv.
    ///
    /// Shell-string prefixes cannot be the only basis for allowing `execute`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_prefix: Option<String>,
    /// Decision applied when the rule matches.
    pub decision: PolicyRuleDecision,
}

/// Caller identity recorded on policy input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Principal {
    /// Stable principal id.
    pub id: String,
    /// Principal kind.
    pub kind: PrincipalKind,
    /// Optional display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

impl Default for Principal {
    fn default() -> Self {
        Self {
            id: "anonymous".into(),
            kind: PrincipalKind::Application,
            display_name: None,
        }
    }
}

/// Kind of [`Principal`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    /// End user.
    User,
    /// Calling application.
    #[default]
    Application,
    /// Runtime or system actor.
    System,
}

/// Whether a human can answer `ask`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attendance {
    /// A human can approve.
    #[default]
    Attended,
    /// No human is available; `ask` becomes `deny`.
    Unattended,
}

/// Agent definition identity supplied to policy.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyDefinition {
    /// Definition id.
    #[serde(default)]
    pub definition_id: String,
    /// Definition version.
    #[serde(default)]
    pub definition_version: String,
    /// Definition hash.
    #[serde(default)]
    pub definition_hash: String,
}

/// Policy v2 evaluation input.
#[derive(Clone, Debug)]
pub struct PolicyInput {
    /// Caller principal.
    pub principal: Principal,
    /// Agent definition identity.
    pub definition: PolicyDefinition,
    /// Session identifier.
    pub session_id: String,
    /// Workspace roots used for path canonicalization.
    pub workspace_roots: Vec<String>,
    /// Whether a human can answer `ask`.
    pub attendance: Attendance,
    /// Tool descriptor.
    pub descriptor: ToolDescriptor,
    /// Tool name.
    pub tool_name: String,
    /// Canonical arguments.
    pub canonical_arguments: Value,
    /// Canonical argument hash.
    pub args_hash: String,
    /// Content sources. Empty in P0a.
    pub content_sources: Vec<String>,
    /// Explicit bypass. Still cannot cross a hard floor.
    pub bypass: bool,
}

/// Result of Policy v2 evaluation.
#[derive(Clone, Debug, PartialEq)]
pub struct PolicyEvaluation {
    /// Decision.
    pub decision: PolicyDecision,
    /// Stable error code when the call is denied.
    pub error_code: Option<ErrorCode>,
    /// Canonical arguments, when canonicalization succeeded.
    pub canonical_arguments: Option<Value>,
    /// Argument hash, when canonicalization succeeded.
    pub args_hash: Option<String>,
}

/// Grant matching hook reserved for the later grant slice.
pub trait GrantMatcher: Send + Sync {
    /// Returns a matching grant id when a valid grant covers `input`.
    fn matching_grant(&self, input: &PolicyInput) -> Option<String>;
}

/// Ordered Policy v2 evaluator.
#[derive(Clone, Default)]
pub struct PolicyEngine {
    rules: Vec<PolicyRule>,
    attendance: Attendance,
    bypass: bool,
    grant_matcher: Option<Arc<dyn GrantMatcher>>,
}

impl std::fmt::Debug for PolicyEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PolicyEngine")
            .field("rules", &self.rules)
            .field("attendance", &self.attendance)
            .field("bypass", &self.bypass)
            .finish()
    }
}

impl PolicyEngine {
    /// Creates an engine that uses effect-based defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a rule.
    pub fn with_rule(mut self, rule: PolicyRule) -> Self {
        self.rules.push(rule);
        self
    }

    /// Sets attendance.
    pub fn with_attendance(mut self, attendance: Attendance) -> Self {
        self.attendance = attendance;
        self
    }

    /// Enables explicit bypass. Hard floors still apply.
    pub fn with_bypass(mut self, bypass: bool) -> Self {
        self.bypass = bypass;
        self
    }

    /// Installs the grant matching hook.
    pub fn with_grant_matcher(mut self, matcher: Arc<dyn GrantMatcher>) -> Self {
        self.grant_matcher = Some(matcher);
        self
    }

    /// Returns the configured attendance.
    pub const fn attendance(&self) -> Attendance {
        self.attendance
    }

    /// Evaluates a tool call using the built-in or undeclared descriptor.
    pub fn evaluate(&self, call: &ToolCall) -> PolicyDecision {
        self.evaluate_call(call, &descriptor_for(&call.name), &PolicyContext::default())
            .decision
    }

    /// Evaluates `call` with `descriptor` and `ctx`.
    pub fn evaluate_call(
        &self,
        call: &ToolCall,
        descriptor: &ToolDescriptor,
        ctx: &PolicyContext,
    ) -> PolicyEvaluation {
        match canonicalize_arguments(&call.arguments, descriptor) {
            Ok(canonical) => self.evaluate_canonical(call, descriptor, ctx, canonical),
            Err(error) => {
                if hard_floor_hit_raw(call, descriptor, ctx) {
                    return deny_eval(
                        PolicyOrigin::HardFloor,
                        "hard floor cannot be bypassed",
                        ErrorCode::HardFloorDenied,
                        None,
                    );
                }
                deny_eval(
                    PolicyOrigin::Rule,
                    error.to_string(),
                    ErrorCode::InvalidToolArguments,
                    None,
                )
            }
        }
    }

    /// Evaluates a fully built [`PolicyInput`].
    pub fn evaluate_input(&self, input: &PolicyInput) -> PolicyEvaluation {
        let call = ToolCall::new(
            "policy",
            input.tool_name.clone(),
            input.canonical_arguments.clone(),
        );
        let ctx = PolicyContext {
            principal: input.principal.clone(),
            definition: input.definition.clone(),
            session_id: input.session_id.clone(),
            workspace_roots: input.workspace_roots.clone(),
            attendance: input.attendance,
            bypass: input.bypass,
            content_sources: input.content_sources.clone(),
        };
        let canonical = CanonicalCall {
            arguments: input.canonical_arguments.clone(),
            args_hash: input.args_hash.clone(),
            bytes: Vec::new(),
        };
        self.evaluate_canonical(&call, &input.descriptor, &ctx, canonical)
    }

    fn evaluate_canonical(
        &self,
        call: &ToolCall,
        descriptor: &ToolDescriptor,
        ctx: &PolicyContext,
        canonical: CanonicalCall,
    ) -> PolicyEvaluation {
        let input = PolicyInput {
            principal: ctx.principal.clone(),
            definition: ctx.definition.clone(),
            session_id: ctx.session_id.clone(),
            workspace_roots: ctx.workspace_roots.clone(),
            attendance: if ctx.attendance == Attendance::Unattended {
                Attendance::Unattended
            } else {
                self.attendance
            },
            descriptor: descriptor.clone(),
            tool_name: call.name.clone(),
            canonical_arguments: canonical.arguments.clone(),
            args_hash: canonical.args_hash.clone(),
            content_sources: ctx.content_sources.clone(),
            bypass: ctx.bypass || self.bypass,
        };

        if let Some(reason) = hard_floor_reason(&input) {
            return deny_eval(
                PolicyOrigin::HardFloor,
                reason,
                ErrorCode::HardFloorDenied,
                Some(&canonical),
            );
        }

        if let Some(reason) = first_rule_reason(self, &input, PolicyRuleKind::Deny) {
            return self.finish(
                PolicyDecision::Deny {
                    origin: PolicyOrigin::Rule,
                    reason,
                },
                Some(ErrorCode::PolicyDenied),
                &input,
                &canonical,
            );
        }

        if let Some(matcher) = &self.grant_matcher
            && matcher.matching_grant(&input).is_some()
        {
            return self.finish(
                PolicyDecision::Allow {
                    origin: PolicyOrigin::Grant,
                    reason: "grant".into(),
                },
                None,
                &input,
                &canonical,
            );
        }

        if let Some(reason) = first_rule_reason(self, &input, PolicyRuleKind::Ask) {
            return self.finish(
                PolicyDecision::Ask {
                    origin: PolicyOrigin::Rule,
                    reason,
                },
                None,
                &input,
                &canonical,
            );
        }
        if first_rule_reason(self, &input, PolicyRuleKind::Allow).is_some() {
            return self.finish(PolicyDecision::allow(), None, &input, &canonical);
        }

        let default = default_effect_decision(&input);
        self.finish(default.0, default.1, &input, &canonical)
    }

    fn finish(
        &self,
        mut decision: PolicyDecision,
        mut error_code: Option<ErrorCode>,
        input: &PolicyInput,
        canonical: &CanonicalCall,
    ) -> PolicyEvaluation {
        if decision.is_ask() && input.attendance == Attendance::Unattended {
            decision = PolicyDecision::Deny {
                origin: PolicyOrigin::Unattended,
                reason: "unattended sessions cannot wait for approval".into(),
            };
            error_code = Some(ErrorCode::UnattendedAskDenied);
        }
        // Reviewer is intentionally skipped: P0 keeps it off by default.
        if input.bypass && !decision.is_allow() && decision.origin() != PolicyOrigin::HardFloor {
            decision = PolicyDecision::Allow {
                origin: PolicyOrigin::Bypass,
                reason: "explicit bypass".into(),
            };
            error_code = None;
        }
        PolicyEvaluation {
            decision,
            error_code,
            canonical_arguments: Some(canonical.arguments.clone()),
            args_hash: Some(canonical.args_hash.clone()),
        }
    }
}

/// Extra evaluation context supplied by the runtime.
#[derive(Clone, Debug, Default)]
pub struct PolicyContext {
    /// Caller principal.
    pub principal: Principal,
    /// Agent definition identity.
    pub definition: PolicyDefinition,
    /// Session identifier.
    pub session_id: String,
    /// Workspace roots.
    pub workspace_roots: Vec<String>,
    /// Attendance override. Default follows the engine.
    pub attendance: Attendance,
    /// Explicit bypass.
    pub bypass: bool,
    /// Content sources.
    pub content_sources: Vec<String>,
}

#[derive(Clone, Copy)]
enum PolicyRuleKind {
    Allow,
    Ask,
    Deny,
}

fn first_rule_reason(
    engine: &PolicyEngine,
    input: &PolicyInput,
    kind: PolicyRuleKind,
) -> Option<String> {
    for rule in &engine.rules {
        if !rule_matches(rule, input) {
            continue;
        }
        match (&rule.decision, kind) {
            (PolicyRuleDecision::Deny { reason }, PolicyRuleKind::Deny) => {
                return Some(reason.clone());
            }
            (PolicyRuleDecision::Ask { reason }, PolicyRuleKind::Ask) => {
                return Some(reason.clone());
            }
            (PolicyRuleDecision::Allow, PolicyRuleKind::Allow) => {
                if execute_allow_depends_only_on_shell(rule, input) {
                    continue;
                }
                return Some("allow".into());
            }
            _ => {}
        }
    }
    None
}

fn execute_allow_depends_only_on_shell(rule: &PolicyRule, input: &PolicyInput) -> bool {
    let exec = input.descriptor.effective_effects().contains(&Effect::Exec);
    exec && rule.command_prefix.is_some()
        && rule.argv_prefix.is_none()
        && input
            .canonical_arguments
            .get("argv")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
}

fn rule_matches(rule: &PolicyRule, input: &PolicyInput) -> bool {
    if !glob_match_for_policy(&rule.tool, &input.tool_name) {
        return false;
    }
    if let Some(effect) = rule.effect
        && !input.descriptor.effective_effects().contains(&effect)
    {
        return false;
    }
    if let Some(prefix) = &rule.path_prefix {
        let path = first_path(input).unwrap_or_default();
        if !path.starts_with(prefix) {
            return false;
        }
    }
    if let Some(host) = &rule.host {
        let matched = input.descriptor.argument_hosts.iter().any(|key| {
            input
                .canonical_arguments
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(|value| value == host || value.ends_with(&format!(".{host}")))
        });
        if !matched {
            return false;
        }
    }
    if let Some(prefix) = &rule.argv_prefix {
        let argv = argv_of(&input.canonical_arguments);
        if argv.len() < prefix.len() || argv.iter().zip(prefix).any(|(left, right)| left != right) {
            return false;
        }
    }
    if let Some(prefix) = &rule.command_prefix {
        let command = command_of(&input.canonical_arguments);
        if !command.starts_with(prefix) {
            return false;
        }
    }
    true
}

fn default_effect_decision(input: &PolicyInput) -> (PolicyDecision, Option<ErrorCode>) {
    if secret_read(input) {
        return (
            PolicyDecision::Ask {
                origin: PolicyOrigin::DefaultEffect,
                reason: "reading secret or credential material requires approval".into(),
            },
            None,
        );
    }
    if input.descriptor.is_read_only() {
        return (
            PolicyDecision::Allow {
                origin: PolicyOrigin::DefaultEffect,
                reason: "read effect is allowed by default".into(),
            },
            None,
        );
    }
    let effects = input
        .descriptor
        .effective_effects()
        .iter()
        .map(|effect| effect.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let reason = if input.descriptor.effects_undeclared() {
        "undeclared effects default to ask".into()
    } else {
        format!("effect default requires approval for {effects}")
    };
    (
        PolicyDecision::Ask {
            origin: PolicyOrigin::DefaultEffect,
            reason,
        },
        None,
    )
}

fn secret_read(input: &PolicyInput) -> bool {
    if !input.descriptor.is_read_only() && !input.descriptor.effects_undeclared() {
        return false;
    }
    if input.descriptor.touches_secret() {
        return true;
    }
    first_path(input).is_some_and(|path| {
        let real = canonicalize_hard_floor_path(
            &path,
            input.workspace_roots.first().map(PathBuf::from).as_deref(),
        )
        .unwrap_or(path);
        path_hits_hard_floor(&real)
    })
}

fn hard_floor_reason(input: &PolicyInput) -> Option<String> {
    let mutating = input.descriptor.has_mutating_effect()
        || input
            .descriptor
            .effective_effects()
            .iter()
            .any(|effect| matches!(effect, Effect::WriteLocal | Effect::Exec));
    if !mutating {
        return None;
    }
    if let Some(path) = first_path(input) {
        let root = input.workspace_roots.first().map(PathBuf::from);
        let real = canonicalize_hard_floor_path(&path, root.as_deref()).unwrap_or(path.clone());
        if path_hits_hard_floor(&path) || path_hits_hard_floor(&real) {
            return Some(format!("hard floor protects `{real}`"));
        }
    }
    let argv = argv_of(&input.canonical_arguments);
    let command = input
        .canonical_arguments
        .get("command")
        .and_then(Value::as_str);
    if command_hits_hard_floor(&argv, command) {
        return Some("hard floor protects the command target".into());
    }
    None
}

fn hard_floor_hit_raw(call: &ToolCall, descriptor: &ToolDescriptor, ctx: &PolicyContext) -> bool {
    let input = PolicyInput {
        principal: ctx.principal.clone(),
        definition: ctx.definition.clone(),
        session_id: ctx.session_id.clone(),
        workspace_roots: ctx.workspace_roots.clone(),
        attendance: ctx.attendance,
        descriptor: descriptor.clone(),
        tool_name: call.name.clone(),
        canonical_arguments: call.arguments.clone(),
        args_hash: String::new(),
        content_sources: Vec::new(),
        bypass: ctx.bypass,
    };
    hard_floor_reason(&input).is_some()
}

fn first_path(input: &PolicyInput) -> Option<String> {
    let mut keys = input.descriptor.argument_paths.clone();
    for key in ["path", "cwd", "base"] {
        if !keys.iter().any(|existing| existing == key) {
            keys.push(key.to_owned());
        }
    }
    keys.into_iter().find_map(|key| {
        input
            .canonical_arguments
            .get(&key)
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    })
}

fn argv_of(arguments: &Value) -> Vec<String> {
    arguments
        .get("argv")
        .and_then(Value::as_array)
        .map(|argv| {
            argv.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn command_of(arguments: &Value) -> String {
    arguments
        .get("command")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| argv_of(arguments).first().cloned())
        .unwrap_or_default()
}

fn deny_eval(
    origin: PolicyOrigin,
    reason: impl Into<String>,
    error_code: ErrorCode,
    canonical: Option<&CanonicalCall>,
) -> PolicyEvaluation {
    PolicyEvaluation {
        decision: PolicyDecision::Deny {
            origin,
            reason: reason.into(),
        },
        error_code: Some(error_code),
        canonical_arguments: canonical.map(|item| item.arguments.clone()),
        args_hash: canonical.map(|item| item.args_hash.clone()),
    }
}

/// Middleware that enforces a [`PolicyEngine`].
#[derive(Clone)]
pub struct PolicyMiddleware {
    engine: PolicyEngine,
    audit_store: Option<Arc<dyn Store>>,
    descriptors: BTreeMap<String, ToolDescriptor>,
    context: PolicyContext,
    session_grants_key: String,
    session_grants: Arc<Mutex<BTreeSet<String>>>,
}

impl PolicyMiddleware {
    /// Creates policy middleware.
    pub fn new(engine: PolicyEngine) -> Self {
        Self {
            engine,
            audit_store: None,
            descriptors: BTreeMap::new(),
            context: PolicyContext::default(),
            session_grants_key: "session_grants".into(),
            session_grants: Arc::new(Mutex::new(BTreeSet::new())),
        }
    }

    /// Writes audit records to `store`.
    pub fn with_audit_store(mut self, store: Arc<dyn Store>) -> Self {
        self.audit_store = Some(store);
        self
    }

    /// Supplies descriptors for registered tools.
    pub fn with_descriptors(mut self, descriptors: BTreeMap<String, ToolDescriptor>) -> Self {
        self.descriptors = descriptors;
        self
    }

    /// Sets evaluation context.
    pub fn with_context(mut self, context: PolicyContext) -> Self {
        self.context = context;
        self
    }

    /// Overrides the extra-state key used for session grants.
    pub fn with_session_grants_key(mut self, key: impl Into<String>) -> Self {
        self.session_grants_key = key.into();
        self
    }

    fn descriptor_for_call(&self, name: &str) -> ToolDescriptor {
        self.descriptors
            .get(name)
            .cloned()
            .unwrap_or_else(|| descriptor_for(name))
    }

    async fn audit(&self, call: &ToolCall, decision: &PolicyDecision, reason: &str) {
        let Some(store) = &self.audit_store else {
            return;
        };
        let key = format!("{}-{}", call.id, crate::backend::now_ms_public());
        let _ = store
            .put(
                &["policy".into(), "audit".into()],
                &key,
                json!({
                    "tool": call.name,
                    "decision": decision,
                    "reason": reason,
                    "timestamp_ms": crate::backend::now_ms_public(),
                }),
                None,
            )
            .await;
    }
}

#[async_trait]
impl Middleware for PolicyMiddleware {
    fn name(&self) -> &str {
        "policy"
    }

    async fn before_tool(
        &self,
        ctx: &ToolContext<'_>,
        call: &mut ToolCall,
    ) -> NodeResult<ToolGate> {
        let mut context = self.context.clone();
        if context.session_id.is_empty() {
            context.session_id = ctx.node_ctx.config().thread_id.clone().unwrap_or_default();
        }
        let descriptor = self.descriptor_for_call(&call.name);
        let evaluation = self.engine.evaluate_call(call, &descriptor, &context);
        if let Some(arguments) = &evaluation.canonical_arguments {
            call.arguments = arguments.clone();
        }
        match &evaluation.decision {
            PolicyDecision::Allow { reason, .. } => {
                self.audit(call, &evaluation.decision, reason).await;
                Ok(ToolGate::Proceed)
            }
            PolicyDecision::Deny { reason, origin } => {
                self.audit(call, &evaluation.decision, reason).await;
                Ok(ToolGate::ShortCircuit(deny_output(
                    reason,
                    evaluation.error_code,
                    *origin,
                )))
            }
            PolicyDecision::Ask { reason, .. } => {
                self.audit(call, &evaluation.decision, reason).await;
                let answer = ctx.node_ctx.interrupt(json!({
                    "tool_name": call.name,
                    "arguments": call.arguments,
                    "reason": reason,
                    "args_hash": evaluation.args_hash,
                }))?;
                self.apply_resume(ctx, call, answer, &descriptor, &context)
            }
        }
    }
}

impl PolicyMiddleware {
    fn apply_resume(
        &self,
        ctx: &ToolContext<'_>,
        call: &mut ToolCall,
        answer: Value,
        descriptor: &ToolDescriptor,
        context: &PolicyContext,
    ) -> NodeResult<ToolGate> {
        let action = answer
            .get("action")
            .and_then(Value::as_str)
            .or_else(|| answer.as_str())
            .unwrap_or("reject");
        match action {
            "approve" | "allow" => Ok(ToolGate::Proceed),
            "edit" => {
                if let Some(arguments) = answer.get("arguments") {
                    call.arguments = arguments.clone();
                }
                // Minimum hook: edited arguments still cannot cross a hard floor.
                let evaluation = self.engine.evaluate_call(call, descriptor, context);
                if evaluation.decision.origin() == PolicyOrigin::HardFloor
                    || evaluation.error_code == Some(ErrorCode::InvalidToolArguments)
                {
                    return Ok(ToolGate::ShortCircuit(deny_output(
                        evaluation.decision.reason(),
                        evaluation.error_code,
                        evaluation.decision.origin(),
                    )));
                }
                if let Some(arguments) = evaluation.canonical_arguments {
                    call.arguments = arguments;
                }
                Ok(ToolGate::Proceed)
            }
            "allow_session" => {
                // Grant persistence is out of scope; treat this as approval of
                // the current call only. The in-memory name set is retained as
                // a hook for the later grant slice and is not consulted here.
                let _ = (ctx, &self.session_grants, &self.session_grants_key);
                Ok(ToolGate::Proceed)
            }
            _ => {
                let reason = answer
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("rejected");
                Ok(ToolGate::ShortCircuit(ToolOutput::error(reason)))
            }
        }
    }
}

fn deny_output(reason: &str, error_code: Option<ErrorCode>, origin: PolicyOrigin) -> ToolOutput {
    let code = error_code.unwrap_or(match origin {
        PolicyOrigin::HardFloor => ErrorCode::HardFloorDenied,
        PolicyOrigin::Unattended => ErrorCode::UnattendedAskDenied,
        _ => ErrorCode::PolicyDenied,
    });
    ToolOutput {
        content: json!({
            "error": reason,
            "error_code": code.as_str(),
        }),
        artifacts: Vec::new(),
        state_updates: Default::default(),
        is_error: true,
    }
}
