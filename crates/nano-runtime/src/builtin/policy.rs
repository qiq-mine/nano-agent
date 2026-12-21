//! Policy v2 evaluation, hard floors, and human approval interrupts.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use nano_engine::{NodeError, NodeResult};
use nano_graph::GraphState;
use nano_prebuilt::{Effect, ToolCall, ToolContext, ToolDescriptor, ToolOutput};
use nano_types::{ErrorCode, GraphError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::approval::{
    ApprovalAction, ApprovalRequest, ApprovalResponse, DEFAULT_APPROVAL_TTL_MS, MAX_EDIT_ROUNDS,
    PendingApproval, PendingStatus, redact_arguments,
};
use crate::audit::{
    AuditConfig, AuditEvent, AuditEventKind, AuditIdentity, audit_args_summary, audit_write_failed,
};
use crate::backend::glob_match_for_policy;
use crate::builtin::descriptors::descriptor_for;
use crate::canonical::{CanonicalCall, canonicalize_arguments, sha256_hex};
use crate::clock::{Clock, SystemClock};
use crate::execution_batch::{ExecutionBatch, PendingConsume};
use crate::execution_store::{ExecutionStore, MemoryExecutionStore};
use crate::grant::{
    DEFAULT_GRANT_TTL_MS, Grant, GrantScope, clamp_grant_ttl, grant_matches, grant_scope_offer,
};
use crate::hard_floor::{
    canonicalize_hard_floor_path, command_hits_hard_floor, path_hits_hard_floor,
};
use crate::middleware::{Middleware, ToolGate};
use crate::provenance::{ContentSource, ProvenanceSnapshot, args_clearly_from_untrusted};
use crate::reviewer::{DEFAULT_REVIEWER_TIMEOUT_MS, Reviewer, ReviewerCircuit, apply_reviewer};
use crate::state::HarnessState;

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
    /// Grant match.
    Grant,
    /// One-shot approval.
    Approval,
    /// LLM reviewer.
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
    /// Content sources. Mandatory from P0b.
    pub content_sources: Vec<ContentSource>,
    /// Untrusted text used to decide whether arguments clearly come from taint.
    pub untrusted_content: Vec<String>,
    /// Trusted text used to avoid tainting arguments the user already supplied.
    pub trusted_content: Vec<String>,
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

/// Grant matching hook used by [`PolicyEngine`].
pub trait GrantMatcher: Send + Sync {
    /// Returns a matching grant id when a valid grant covers `input`.
    fn matching_grant(&self, input: &PolicyInput) -> Option<String>;
}

/// Ordered Policy v2 evaluator.
#[derive(Clone)]
pub struct PolicyEngine {
    rules: Vec<PolicyRule>,
    attendance: Attendance,
    bypass: bool,
    grant_matcher: Option<Arc<dyn GrantMatcher>>,
    grant_ttl_ms: u64,
    approval_ttl_ms: u64,
    reviewer: Option<Arc<dyn Reviewer>>,
    reviewer_enabled: bool,
    reviewer_timeout_ms: u64,
    reviewer_circuit: ReviewerCircuit,
}

impl Default for PolicyEngine {
    fn default() -> Self {
        Self {
            rules: Vec::new(),
            attendance: Attendance::Attended,
            bypass: false,
            grant_matcher: None,
            grant_ttl_ms: DEFAULT_GRANT_TTL_MS,
            approval_ttl_ms: DEFAULT_APPROVAL_TTL_MS,
            reviewer: None,
            reviewer_enabled: false,
            reviewer_timeout_ms: DEFAULT_REVIEWER_TIMEOUT_MS,
            reviewer_circuit: ReviewerCircuit::new(),
        }
    }
}

impl std::fmt::Debug for PolicyEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PolicyEngine")
            .field("rules", &self.rules)
            .field("attendance", &self.attendance)
            .field("bypass", &self.bypass)
            .field("grant_ttl_ms", &self.grant_ttl_ms)
            .field("approval_ttl_ms", &self.approval_ttl_ms)
            .field("reviewer_enabled", &self.reviewer_enabled)
            .field("reviewer_timeout_ms", &self.reviewer_timeout_ms)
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

    /// Sets the default grant TTL. Values above 24 hours are rejected at grant creation.
    pub fn with_grant_ttl_ms(mut self, grant_ttl_ms: u64) -> Self {
        self.grant_ttl_ms = grant_ttl_ms;
        self
    }

    /// Sets the approval TTL.
    pub fn with_approval_ttl_ms(mut self, approval_ttl_ms: u64) -> Self {
        self.approval_ttl_ms = approval_ttl_ms;
        self
    }

    /// Attaches a reviewer implementation. The reviewer stays off until
    /// [`Self::enable_reviewer`] is called.
    pub fn with_reviewer(mut self, reviewer: Arc<dyn Reviewer>) -> Self {
        self.reviewer = Some(reviewer);
        self
    }

    /// Explicitly enables the reviewer. Default is off; a disabled reviewer is
    /// never called.
    pub fn enable_reviewer(mut self) -> Self {
        self.reviewer_enabled = true;
        self
    }

    /// Sets whether the reviewer is enabled.
    pub fn with_reviewer_enabled(mut self, enabled: bool) -> Self {
        self.reviewer_enabled = enabled;
        self
    }

    /// Sets the reviewer timeout. Values below 1 ms are treated as 1 ms.
    pub fn with_reviewer_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.reviewer_timeout_ms = timeout_ms.max(1);
        self
    }

    /// Returns whether the reviewer is enabled.
    pub const fn reviewer_enabled(&self) -> bool {
        self.reviewer_enabled
    }

    /// Stable policy version recorded on audit events.
    pub fn version(&self) -> String {
        let payload = serde_json::json!({
            "rules": self.rules,
            "attendance": self.attendance,
            "bypass": self.bypass,
            "grant_ttl_ms": self.grant_ttl_ms,
            "approval_ttl_ms": self.approval_ttl_ms,
            "reviewer_enabled": self.reviewer_enabled,
            "reviewer_timeout_ms": self.reviewer_timeout_ms,
        });
        format!(
            "policy-v2-{}",
            crate::canonical::sha256_hex(payload.to_string().as_bytes())
        )
    }

    /// Returns the configured attendance.
    pub const fn attendance(&self) -> Attendance {
        self.attendance
    }

    /// Returns the default grant TTL.
    pub const fn grant_ttl_ms(&self) -> u64 {
        self.grant_ttl_ms
    }

    /// Returns the approval TTL.
    pub const fn approval_ttl_ms(&self) -> u64 {
        self.approval_ttl_ms
    }

    /// Returns configured policy rules.
    pub fn rules(&self) -> &[PolicyRule] {
        &self.rules
    }

    /// Returns whether explicit bypass is enabled.
    pub const fn bypass(&self) -> bool {
        self.bypass
    }

    /// Returns the reviewer timeout in milliseconds.
    pub const fn reviewer_timeout_ms(&self) -> u64 {
        self.reviewer_timeout_ms
    }

    /// Evaluates a tool call using the built-in or undeclared descriptor.
    pub fn evaluate(&self, call: &ToolCall) -> PolicyDecision {
        self.evaluate_call(call, &descriptor_for(&call.name), &PolicyContext::default())
            .decision
    }

    /// Evaluates `call` with `descriptor` and `ctx`.
    ///
    /// This synchronous path does not invoke the reviewer. Runtime middleware
    /// uses [`Self::evaluate_call_async`].
    pub fn evaluate_call(
        &self,
        call: &ToolCall,
        descriptor: &ToolDescriptor,
        ctx: &PolicyContext,
    ) -> PolicyEvaluation {
        let (evaluation, input) = self.evaluate_without_reviewer(call, descriptor, ctx);
        let evaluation = self.apply_bypass(evaluation, input.as_ref());
        match input.as_ref() {
            Some(input) => self.apply_taint(evaluation, input),
            None => evaluation,
        }
    }

    /// Evaluates `call` and, when enabled, consults the reviewer.
    pub async fn evaluate_call_async(
        &self,
        call: &ToolCall,
        descriptor: &ToolDescriptor,
        ctx: &PolicyContext,
    ) -> PolicyEvaluation {
        let (evaluation, input) = self.evaluate_without_reviewer(call, descriptor, ctx);
        let evaluation = match &input {
            Some(input) => {
                apply_reviewer(
                    evaluation,
                    input,
                    self.reviewer_enabled,
                    self.reviewer.as_ref(),
                    self.reviewer_timeout_ms,
                    &self.reviewer_circuit,
                )
                .await
            }
            None => evaluation,
        };
        let evaluation = self.apply_bypass(evaluation, input.as_ref());
        match input.as_ref() {
            Some(input) => self.apply_taint(evaluation, input),
            None => evaluation,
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
            untrusted_content: input.untrusted_content.clone(),
            trusted_content: input.trusted_content.clone(),
        };
        let canonical = CanonicalCall {
            arguments: input.canonical_arguments.clone(),
            args_hash: input.args_hash.clone(),
            bytes: Vec::new(),
        };
        let evaluation = self.evaluate_canonical(&call, &input.descriptor, &ctx, canonical);
        let evaluation = self.apply_bypass(evaluation, Some(input));
        self.apply_taint(evaluation, input)
    }

    /// Evaluates a fully built [`PolicyInput`] and consults the reviewer when enabled.
    pub async fn evaluate_input_async(&self, input: &PolicyInput) -> PolicyEvaluation {
        let evaluation = self.evaluate_input_without_bypass(input);
        let evaluation = apply_reviewer(
            evaluation,
            input,
            self.reviewer_enabled,
            self.reviewer.as_ref(),
            self.reviewer_timeout_ms,
            &self.reviewer_circuit,
        )
        .await;
        let evaluation = self.apply_bypass(evaluation, Some(input));
        self.apply_taint(evaluation, input)
    }

    fn evaluate_input_without_bypass(&self, input: &PolicyInput) -> PolicyEvaluation {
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
            untrusted_content: input.untrusted_content.clone(),
            trusted_content: input.trusted_content.clone(),
        };
        let canonical = CanonicalCall {
            arguments: input.canonical_arguments.clone(),
            args_hash: input.args_hash.clone(),
            bytes: Vec::new(),
        };
        self.evaluate_canonical(&call, &input.descriptor, &ctx, canonical)
    }

    fn evaluate_without_reviewer(
        &self,
        call: &ToolCall,
        descriptor: &ToolDescriptor,
        ctx: &PolicyContext,
    ) -> (PolicyEvaluation, Option<PolicyInput>) {
        match canonicalize_arguments(&call.arguments, descriptor) {
            Ok(canonical) => {
                let input = self.policy_input(call, descriptor, ctx, &canonical);
                let evaluation = self.evaluate_canonical(call, descriptor, ctx, canonical);
                (evaluation, Some(input))
            }
            Err(error) => {
                if hard_floor_hit_raw(call, descriptor, ctx) {
                    return (
                        deny_eval(
                            PolicyOrigin::HardFloor,
                            "hard floor cannot be bypassed",
                            ErrorCode::HardFloorDenied,
                            None,
                        ),
                        None,
                    );
                }
                (
                    deny_eval(
                        PolicyOrigin::Rule,
                        error.to_string(),
                        ErrorCode::InvalidToolArguments,
                        None,
                    ),
                    None,
                )
            }
        }
    }

    fn policy_input(
        &self,
        call: &ToolCall,
        descriptor: &ToolDescriptor,
        ctx: &PolicyContext,
        canonical: &CanonicalCall,
    ) -> PolicyInput {
        PolicyInput {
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
            untrusted_content: ctx.untrusted_content.clone(),
            trusted_content: ctx.trusted_content.clone(),
            bypass: ctx.bypass || self.bypass,
        }
    }

    fn evaluate_canonical(
        &self,
        call: &ToolCall,
        descriptor: &ToolDescriptor,
        ctx: &PolicyContext,
        canonical: CanonicalCall,
    ) -> PolicyEvaluation {
        let input = self.policy_input(call, descriptor, ctx, &canonical);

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
        PolicyEvaluation {
            decision,
            error_code,
            canonical_arguments: Some(canonical.arguments.clone()),
            args_hash: Some(canonical.args_hash.clone()),
        }
    }

    fn apply_bypass(
        &self,
        mut evaluation: PolicyEvaluation,
        input: Option<&PolicyInput>,
    ) -> PolicyEvaluation {
        let bypass = input.is_some_and(|item| item.bypass) || self.bypass;
        if bypass
            && !evaluation.decision.is_allow()
            && evaluation.decision.origin() != PolicyOrigin::HardFloor
        {
            evaluation.decision = PolicyDecision::Allow {
                origin: PolicyOrigin::Bypass,
                reason: "explicit bypass".into(),
            };
            evaluation.error_code = None;
        }
        evaluation
    }

    fn apply_taint(&self, evaluation: PolicyEvaluation, input: &PolicyInput) -> PolicyEvaluation {
        if !evaluation.decision.is_allow() {
            return evaluation;
        }
        if input.descriptor.is_read_only() {
            return evaluation;
        }
        if !args_clearly_from_untrusted(
            &input.canonical_arguments,
            &input.untrusted_content,
            &input.trusted_content,
        ) {
            return evaluation;
        }
        let canonical = CanonicalCall {
            arguments: input.canonical_arguments.clone(),
            args_hash: input.args_hash.clone(),
            bytes: Vec::new(),
        };
        self.finish(
            PolicyDecision::Ask {
                origin: PolicyOrigin::DefaultEffect,
                reason: "untrusted content cannot drive a non-read tool without review".into(),
            },
            None,
            input,
            &canonical,
        )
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
    pub content_sources: Vec<ContentSource>,
    /// Untrusted text collected from tool, memory, and sub-agent sources.
    pub untrusted_content: Vec<String>,
    /// Trusted text collected from user, application, and system sources.
    pub trusted_content: Vec<String>,
}

impl PolicyContext {
    /// Fills content sources and taint corpora from harness state.
    pub fn apply_provenance(&mut self, snapshot: &ProvenanceSnapshot) {
        self.content_sources = snapshot.content_sources.clone();
        self.untrusted_content = snapshot.untrusted_content.clone();
        self.trusted_content = snapshot.trusted_content.clone();
    }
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
        content_sources: ctx.content_sources.clone(),
        untrusted_content: ctx.untrusted_content.clone(),
        trusted_content: ctx.trusted_content.clone(),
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
    descriptors: BTreeMap<String, ToolDescriptor>,
    context: PolicyContext,
    execution_store: Arc<dyn ExecutionStore>,
    clock: Arc<dyn Clock>,
    audit_identity: AuditIdentity,
    audit_config: AuditConfig,
}

impl PolicyMiddleware {
    /// Creates policy middleware with an in-memory execution store.
    pub fn new(engine: PolicyEngine) -> Self {
        Self {
            engine,
            descriptors: BTreeMap::new(),
            context: PolicyContext::default(),
            execution_store: Arc::new(MemoryExecutionStore::new()),
            clock: Arc::new(SystemClock),
            audit_identity: AuditIdentity::default(),
            audit_config: AuditConfig::default(),
        }
    }

    /// Sets the identity recorded on ledger events.
    pub fn with_audit_identity(mut self, identity: AuditIdentity) -> Self {
        self.audit_identity = identity;
        self
    }

    /// Sets audit capture, retention, and export configuration.
    pub fn with_audit_config(mut self, config: AuditConfig) -> Self {
        self.audit_config = config;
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

    /// Persists grants and pending approvals in `store`.
    pub fn with_execution_store(mut self, store: Arc<dyn ExecutionStore>) -> Self {
        self.execution_store = store;
        self
    }

    /// Overrides the clock used for expiry.
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Returns the execution store.
    pub fn execution_store(&self) -> &Arc<dyn ExecutionStore> {
        &self.execution_store
    }

    fn descriptor_for_call(&self, name: &str) -> ToolDescriptor {
        self.descriptors
            .get(name)
            .cloned()
            .unwrap_or_else(|| descriptor_for(name))
    }

    async fn engine_for_session(&self, session_id: &str) -> NodeResult<PolicyEngine> {
        let now_ms = self.clock.now_ms();
        let grants = self
            .execution_store
            .list_grants(session_id)
            .await
            .map_err(node_error)?;
        Ok(self
            .engine
            .clone()
            .with_grant_matcher(Arc::new(SnapshotGrantMatcher { grants, now_ms })))
    }

    async fn audit_policy(
        &self,
        ctx: &ToolContext<'_>,
        call: &ToolCall,
        evaluation: &PolicyEvaluation,
        context: &PolicyContext,
    ) -> NodeResult<()> {
        let decision = match &evaluation.decision {
            PolicyDecision::Allow { .. } => "allow",
            PolicyDecision::Ask { .. } => "ask",
            PolicyDecision::Deny { .. } => "deny",
        };
        let kind = if evaluation.decision.origin() == PolicyOrigin::HardFloor {
            AuditEventKind::HardFloorDenied
        } else {
            AuditEventKind::PolicyDecision
        };
        let hmac_key = self
            .execution_store
            .hmac_key()
            .await
            .map_err(|error| NodeError::failed(audit_write_failed(error).to_string()))?;
        let mut event = AuditEvent::new(
            kind,
            &self.audit_identity,
            context.session_id.clone(),
            self.clock.now_ms(),
            decision,
            origin_str(evaluation.decision.origin()),
        );
        event.actor = context.principal.clone();
        event.submission_id = Some(submission_id_for(ctx, &context.session_id));
        event.attempt_id = Some(attempt_id_for(ctx));
        event.execution_id = Some(execution_id_for(ctx, &context.session_id, call));
        event.call_id = Some(call.id.clone());
        event.tool_name = Some(call.name.clone());
        event.args_hash = evaluation.args_hash.clone();
        event.args_summary = Some(audit_args_summary(
            &call.arguments,
            &hmac_key,
            self.audit_config.capture_content,
        ));
        event.error_code = evaluation.error_code.map(|code| code.as_str().to_owned());
        self.execution_store
            .append_audit(event)
            .await
            .map_err(|error| NodeError::failed(audit_write_failed(error).to_string()))?;
        Ok(())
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
        if let Ok(state) = HarnessState::from_state(ctx.node_ctx.state()) {
            context.apply_provenance(&ProvenanceSnapshot::from_state(&state));
        }
        Box::pin(self.evaluate_with_approval(ctx, call, &context, 0, None)).await
    }
}

impl PolicyMiddleware {
    async fn evaluate_with_approval(
        &self,
        ctx: &ToolContext<'_>,
        call: &mut ToolCall,
        context: &PolicyContext,
        edit_rounds: u32,
        previous_arguments: Option<Value>,
    ) -> NodeResult<ToolGate> {
        let descriptor = self.descriptor_for_call(&call.name);
        let engine = self.engine_for_session(&context.session_id).await?;
        let evaluation = engine.evaluate_call_async(call, &descriptor, context).await;
        if let Some(arguments) = &evaluation.canonical_arguments {
            call.arguments = arguments.clone();
        }
        match &evaluation.decision {
            PolicyDecision::Allow { .. } => {
                self.audit_policy(ctx, call, &evaluation, context).await?;
                Ok(ToolGate::Proceed)
            }
            PolicyDecision::Deny { reason, origin } => {
                self.audit_policy(ctx, call, &evaluation, context).await?;
                Ok(ToolGate::ShortCircuit(deny_output(
                    reason,
                    evaluation.error_code,
                    *origin,
                )))
            }
            PolicyDecision::Ask { reason, .. } => {
                self.audit_policy(ctx, call, &evaluation, context).await?;
                if context.attendance == Attendance::Unattended
                    || engine.attendance() == Attendance::Unattended
                {
                    return Ok(ToolGate::ShortCircuit(deny_output(
                        "unattended sessions cannot wait for approval",
                        Some(ErrorCode::UnattendedAskDenied),
                        PolicyOrigin::Unattended,
                    )));
                }
                let turn = ApprovalTurn {
                    ctx,
                    context,
                    descriptor: &descriptor,
                    edit_rounds,
                };
                Box::pin(self.request_approval(
                    turn,
                    call,
                    &evaluation,
                    reason,
                    previous_arguments.as_ref(),
                ))
                .await
            }
        }
    }

    async fn request_approval(
        &self,
        turn: ApprovalTurn<'_>,
        call: &mut ToolCall,
        evaluation: &crate::builtin::policy::PolicyEvaluation,
        reason: &str,
        previous_arguments: Option<&Value>,
    ) -> NodeResult<ToolGate> {
        let args_hash = evaluation
            .args_hash
            .clone()
            .ok_or_else(|| NodeError::failed("approval requires a canonical argument hash"))?;
        let execution_id = execution_id_for(turn.ctx, &turn.context.session_id, call);
        let pending = self
            .load_or_create_pending(turn, call, &execution_id, &args_hash, reason)
            .await?;
        if pending.status == PendingStatus::Expired
            || (pending.status == PendingStatus::Pending
                && self.clock.now_ms() >= pending.expires_at_ms)
        {
            self.execution_store
                .expire_pending(&pending.interaction_id)
                .await
                .map_err(node_error)?;
            return Ok(ToolGate::ShortCircuit(deny_output(
                "approval expired",
                Some(ErrorCode::ApprovalExpired),
                PolicyOrigin::Approval,
            )));
        }
        let interrupt_index = turn.ctx.node_ctx.interrupt_call_index();
        let already_answered = turn
            .ctx
            .node_ctx
            .resume_values()
            .get(interrupt_index)
            .is_some();
        let display = tool_approval_display(&pending.payload, &call.arguments, previous_arguments);
        if !already_answered {
            emit_tool_approval_surface(turn.ctx.node_ctx, &display)?;
        }
        let payload = tool_approval_interrupt_payload(&pending.payload, &display)?;
        let answer = turn
            .ctx
            .node_ctx
            .interrupt_with_response_schema(payload, nano_a2ui::tool_approval_response_schema())?;
        let replay = turn.ctx.node_ctx.resume_values().len() > interrupt_index + 1;
        Box::pin(self.apply_resume(turn, call, answer, replay)).await
    }

    async fn load_or_create_pending(
        &self,
        turn: ApprovalTurn<'_>,
        call: &ToolCall,
        execution_id: &str,
        args_hash: &str,
        reason: &str,
    ) -> NodeResult<PendingApproval> {
        if let Some(existing) = self
            .execution_store
            .pending_for_args(&turn.context.session_id, execution_id, args_hash)
            .await
            .map_err(node_error)?
        {
            if existing.status == PendingStatus::Pending
                && self.clock.now_ms() < existing.expires_at_ms
            {
                return Ok(existing);
            }
            if existing.status == PendingStatus::Consumed {
                return Ok(existing);
            }
        }
        let now_ms = self.clock.now_ms();
        let approval_id = new_id("approval");
        let nonce = new_id("nonce");
        let offer = grant_scope_offer(&call.arguments, turn.descriptor);
        let request = ApprovalRequest {
            kind: "tool_approval".into(),
            approval_id: approval_id.clone(),
            execution_id: execution_id.to_owned(),
            session_id: turn.context.session_id.clone(),
            submission_id: submission_id_for(turn.ctx, &turn.context.session_id),
            attempt_id: attempt_id_for(turn.ctx),
            call_id: call.id.clone(),
            tool_call_index: turn.ctx.tool_call_index,
            tool_name: call.name.clone(),
            args_hash: args_hash.to_owned(),
            arguments_preview: redact_arguments(&call.arguments),
            effects: turn.descriptor.effective_effects(),
            reason: reason.to_owned(),
            risk: risk_label(turn.descriptor),
            grant_scope_offer: if offer.is_empty() { None } else { Some(offer) },
            expires_at_ms: now_ms.saturating_add(self.engine.approval_ttl_ms()),
            nonce: nonce.clone(),
        };
        let pending = PendingApproval {
            interaction_id: approval_id,
            kind: "tool_approval".into(),
            session_id: turn.context.session_id.clone(),
            execution_id: execution_id.to_owned(),
            status: PendingStatus::Pending,
            payload: request,
            expires_at_ms: now_ms.saturating_add(self.engine.approval_ttl_ms()),
            nonce,
            args_hash: args_hash.to_owned(),
            edit_rounds: turn.edit_rounds,
            consumed_response: None,
        };
        let hmac_key = self
            .execution_store
            .hmac_key()
            .await
            .map_err(|error| NodeError::failed(audit_write_failed(error).to_string()))?;
        let mut event = AuditEvent::new(
            AuditEventKind::ApprovalRequested,
            &self.audit_identity,
            turn.context.session_id.clone(),
            now_ms,
            "ask",
            "approval",
        );
        event.actor = turn.context.principal.clone();
        event.submission_id = Some(pending.payload.submission_id.clone());
        event.attempt_id = Some(pending.payload.attempt_id.clone());
        event.execution_id = Some(pending.execution_id.clone());
        event.call_id = Some(pending.payload.call_id.clone());
        event.tool_name = Some(pending.payload.tool_name.clone());
        event.args_hash = Some(pending.args_hash.clone());
        event.args_summary = Some(audit_args_summary(
            &call.arguments,
            &hmac_key,
            self.audit_config.capture_content,
        ));
        event.grant_scope = pending.payload.grant_scope_offer.clone();
        let mut batch = ExecutionBatch::new();
        batch.put_pending.push(pending.clone());
        batch.audit_events.push(event);
        self.execution_store
            .commit_batch(batch)
            .await
            .map_err(|error| NodeError::failed(audit_write_failed(error).to_string()))?;
        Ok(pending)
    }

    async fn apply_resume(
        &self,
        turn: ApprovalTurn<'_>,
        call: &mut ToolCall,
        answer: Value,
        replay: bool,
    ) -> NodeResult<ToolGate> {
        let response = match ApprovalResponse::parse(&answer) {
            Ok(response) => response,
            Err(error) => {
                return Ok(ToolGate::ShortCircuit(deny_graph_error(&error)));
            }
        };
        let pending = match self
            .execution_store
            .get_pending(&response.approval_id)
            .await
            .map_err(node_error)?
        {
            Some(pending) => pending,
            None => {
                return Ok(ToolGate::ShortCircuit(deny_graph_error(
                    &GraphError::ApprovalMismatch(format!(
                        "unknown approval `{}`",
                        response.approval_id
                    )),
                )));
            }
        };
        if let Err(error) = response.binds_to(&pending) {
            return Ok(ToolGate::ShortCircuit(deny_graph_error(&error)));
        }
        let consumed = if replay && pending.status == PendingStatus::Consumed {
            pending
        } else {
            match self
                .consume_pending_with_audit(turn, call, &pending, response.clone())
                .await
            {
                Ok(consumed) => consumed,
                Err(error) if error.error_code() == ErrorCode::AuditWriteFailed => {
                    return Err(NodeError::failed(error.to_string()));
                }
                Err(error) => return Ok(ToolGate::ShortCircuit(deny_graph_error(&error))),
            }
        };
        match response.action {
            ApprovalAction::Approve => Ok(ToolGate::Proceed),
            ApprovalAction::Reject => {
                let reason = response.reason.as_deref().unwrap_or("rejected");
                Ok(ToolGate::ShortCircuit(deny_output(
                    reason,
                    Some(ErrorCode::PolicyDenied),
                    PolicyOrigin::Approval,
                )))
            }
            ApprovalAction::Edit => {
                Box::pin(self.apply_edit(
                    turn,
                    call,
                    &response,
                    consumed.edit_rounds.max(turn.edit_rounds),
                    replay,
                ))
                .await
            }
            ApprovalAction::AllowSession => {
                if let Err(error) = self
                    .persist_session_grant(
                        call,
                        turn.descriptor,
                        turn.context,
                        &consumed,
                        &response,
                    )
                    .await
                {
                    return Ok(ToolGate::ShortCircuit(deny_graph_error(&error)));
                }
                Ok(ToolGate::Proceed)
            }
        }
    }

    async fn apply_edit(
        &self,
        turn: ApprovalTurn<'_>,
        call: &mut ToolCall,
        response: &ApprovalResponse,
        edit_rounds: u32,
        replay: bool,
    ) -> NodeResult<ToolGate> {
        let next_rounds = if replay {
            edit_rounds
        } else {
            edit_rounds.saturating_add(1)
        };
        if next_rounds > MAX_EDIT_ROUNDS {
            return Ok(ToolGate::ShortCircuit(deny_output(
                "edit round-trips exceeded",
                Some(ErrorCode::PolicyDenied),
                PolicyOrigin::Approval,
            )));
        }
        let Some(arguments) = &response.arguments else {
            return Ok(ToolGate::ShortCircuit(deny_output(
                "edit requires replacement arguments",
                Some(ErrorCode::ApprovalMismatch),
                PolicyOrigin::Approval,
            )));
        };
        let previous_arguments = call.arguments.clone();
        call.arguments = arguments.clone();
        // Re-run Policy v2 and taint guardrails after an edit.
        Box::pin(self.evaluate_with_approval(
            turn.ctx,
            call,
            turn.context,
            next_rounds,
            Some(previous_arguments),
        ))
        .await
    }

    async fn persist_session_grant(
        &self,
        call: &ToolCall,
        descriptor: &ToolDescriptor,
        context: &PolicyContext,
        pending: &PendingApproval,
        response: &ApprovalResponse,
    ) -> nano_types::Result<()> {
        let offer = pending
            .payload
            .grant_scope_offer
            .clone()
            .unwrap_or_else(|| grant_scope_offer(&call.arguments, descriptor));
        let (args_hash, scope) = if let Some(requested) = &response.grant_scope {
            let requested = requested.clone().canonicalize()?;
            if !requested.is_within(&offer) {
                return Err(GraphError::GrantInvalid(
                    "grant_scope cannot be wider than the offered scope".into(),
                ));
            }
            (None, requested)
        } else {
            (Some(pending.args_hash.clone()), GrantScope::default())
        };
        let now_ms = self.clock.now_ms();
        let ttl = clamp_grant_ttl(response.grant_ttl_ms, self.engine.grant_ttl_ms())?;
        let grant = Grant {
            grant_id: new_id("grant"),
            session_id: context.session_id.clone(),
            tool_name: call.name.clone(),
            args_hash,
            scope: scope.canonicalize()?,
            created_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(ttl),
            revoked_at_ms: None,
            created_by: context.principal.clone(),
            source_approval_id: Some(pending.interaction_id.clone()),
            source_execution_id: Some(pending.execution_id.clone()),
        };
        grant.validate(descriptor)?;
        let mut event = AuditEvent::new(
            AuditEventKind::GrantCreated,
            &self.audit_identity,
            context.session_id.clone(),
            now_ms,
            "grant",
            "approval",
        );
        event.actor = context.principal.clone();
        event.execution_id = Some(pending.execution_id.clone());
        event.tool_name = Some(call.name.clone());
        event.args_hash = grant.args_hash.clone();
        event.grant_id = Some(grant.grant_id.clone());
        event.grant_scope = Some(grant.scope.clone());
        let mut batch = ExecutionBatch::new();
        batch.put_grants.push(grant);
        batch.audit_events.push(event);
        self.execution_store
            .commit_batch(batch)
            .await
            .map_err(audit_write_failed)
    }

    async fn consume_pending_with_audit(
        &self,
        turn: ApprovalTurn<'_>,
        call: &ToolCall,
        pending: &PendingApproval,
        response: ApprovalResponse,
    ) -> nano_types::Result<PendingApproval> {
        let now_ms = self.clock.now_ms();
        let mut preview = pending.clone();
        let consumed = crate::execution_store::consume_locked(
            Some(&mut preview),
            &response.approval_id,
            &response.nonce,
            &response.args_hash,
            now_ms,
            response.clone(),
        )?;
        let mut event = AuditEvent::new(
            AuditEventKind::ApprovalConsumed,
            &self.audit_identity,
            turn.context.session_id.clone(),
            now_ms,
            match response.action {
                ApprovalAction::Approve => "allow",
                ApprovalAction::Reject => "deny",
                ApprovalAction::Edit => "edit",
                ApprovalAction::AllowSession => "allow",
            },
            "approval",
        );
        event.actor = turn.context.principal.clone();
        event.execution_id = Some(pending.execution_id.clone());
        event.call_id = Some(call.id.clone());
        event.tool_name = Some(call.name.clone());
        event.args_hash = Some(pending.args_hash.clone());
        event.grant_scope = response.grant_scope.clone();
        let mut batch = ExecutionBatch::new();
        batch.consume_pending.push(PendingConsume {
            approval_id: response.approval_id.clone(),
            nonce: response.nonce.clone(),
            args_hash: response.args_hash.clone(),
            now_ms,
            response,
        });
        batch.audit_events.push(event);
        self.execution_store
            .commit_batch(batch)
            .await
            .map_err(audit_write_failed)?;
        Ok(consumed)
    }
}

fn origin_str(origin: PolicyOrigin) -> &'static str {
    match origin {
        PolicyOrigin::HardFloor => "hard_floor",
        PolicyOrigin::Rule => "rule",
        PolicyOrigin::DefaultEffect => "default_effect",
        PolicyOrigin::Grant => "grant",
        PolicyOrigin::Approval => "approval",
        PolicyOrigin::Reviewer => "reviewer",
        PolicyOrigin::Bypass => "bypass",
        PolicyOrigin::Unattended => "unattended",
    }
}

#[derive(Clone, Copy)]
struct ApprovalTurn<'a> {
    ctx: &'a ToolContext<'a>,
    context: &'a PolicyContext,
    descriptor: &'a ToolDescriptor,
    edit_rounds: u32,
}

struct SnapshotGrantMatcher {
    grants: Vec<Grant>,
    now_ms: u64,
}

impl GrantMatcher for SnapshotGrantMatcher {
    fn matching_grant(&self, input: &PolicyInput) -> Option<String> {
        self.grants.iter().find_map(|grant| {
            grant_matches(
                grant,
                &input.session_id,
                &input.tool_name,
                &input.args_hash,
                &input.canonical_arguments,
                &input.descriptor,
                self.now_ms,
            )
            .then(|| grant.grant_id.clone())
        })
    }
}

fn execution_id_for(ctx: &ToolContext<'_>, session_id: &str, call: &ToolCall) -> String {
    let _ = session_id;
    crate::journal_gate::execution_id_for_call(ctx.node_ctx, call, ctx.tool_call_index)
}

fn submission_id_for(ctx: &ToolContext<'_>, session_id: &str) -> String {
    ctx.node_ctx
        .get("submission_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(session_id)
        .to_owned()
}

fn attempt_id_for(ctx: &ToolContext<'_>) -> String {
    ctx.node_ctx
        .get("attempt_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| ctx.node_ctx.task_id().to_owned())
}

fn new_id(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        "{prefix}-{}",
        sha256_hex(format!("{prefix}:{n}:{}", crate::backend::now_ms_public()).as_bytes())
    )
}

fn risk_label(descriptor: &ToolDescriptor) -> String {
    descriptor
        .effective_effects()
        .iter()
        .map(|effect| effect.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

fn node_error(error: GraphError) -> NodeError {
    NodeError::failed(error.to_string())
}

fn deny_graph_error(error: &GraphError) -> ToolOutput {
    ToolOutput {
        content: json!({
            "error": error.to_string(),
            "error_code": error.error_code().as_str(),
        }),
        artifacts: Vec::new(),
        state_updates: Default::default(),
        is_error: true,
    }
}

fn tool_approval_display(
    request: &ApprovalRequest,
    arguments: &Value,
    previous_arguments: Option<&Value>,
) -> nano_a2ui::ToolApprovalDisplay {
    let arguments = redact_arguments(arguments);
    let previous = previous_arguments.map(redact_arguments);
    nano_a2ui::ToolApprovalDisplay {
        approval_id: request.approval_id.clone(),
        args_hash: request.args_hash.clone(),
        nonce: request.nonce.clone(),
        expires_at_ms: request.expires_at_ms,
        tool_name: request.tool_name.clone(),
        arguments: arguments.clone(),
        reason: request.reason.clone(),
        risk: request.risk.clone(),
        diff: nano_a2ui::argument_diff(&request.tool_name, &arguments, previous.as_ref()),
        grant_scope: request
            .grant_scope_offer
            .as_ref()
            .map(|scope| serde_json::to_value(scope).unwrap_or(Value::Null)),
    }
}

fn emit_tool_approval_surface(
    ctx: &nano_engine::NodeContext,
    display: &nano_a2ui::ToolApprovalDisplay,
) -> NodeResult<()> {
    let modes = ctx.writer().modes();
    if modes.contains(nano_stream::StreamMode::A2ui)
        || modes.contains(nano_stream::StreamMode::Custom)
    {
        nano_a2ui::try_send_all(ctx, &nano_a2ui::tool_approval_messages(display))?;
    }
    Ok(())
}

fn tool_approval_interrupt_payload(
    request: &ApprovalRequest,
    display: &nano_a2ui::ToolApprovalDisplay,
) -> NodeResult<Value> {
    let mut payload = serde_json::to_value(request).map_err(|error| {
        NodeError::failed(format!("failed to encode approval request: {error}"))
    })?;
    if let Value::Object(map) = &mut payload {
        map.extend(nano_a2ui::tool_approval_interrupt_fields(display));
        map.insert("arguments_preview".into(), display.arguments.clone());
    }
    Ok(payload)
}

fn deny_output(reason: &str, error_code: Option<ErrorCode>, origin: PolicyOrigin) -> ToolOutput {
    let code = error_code.unwrap_or(match origin {
        PolicyOrigin::HardFloor => ErrorCode::HardFloorDenied,
        PolicyOrigin::Unattended => ErrorCode::UnattendedAskDenied,
        PolicyOrigin::Approval => ErrorCode::PolicyDenied,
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
