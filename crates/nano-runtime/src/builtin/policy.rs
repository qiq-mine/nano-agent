//! Tool policy evaluation and human approval interrupts.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nano_engine::NodeResult;
use nano_prebuilt::{ToolCall, ToolContext, ToolOutput};
use nano_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::backend::glob_match_for_policy;
use crate::middleware::{Middleware, ToolGate};

/// Decision produced by [`PolicyEngine`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PolicyDecision {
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
    /// Optional path prefix matched against argument `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_prefix: Option<String>,
    /// Optional command prefix matched against `command` or argv.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_prefix: Option<String>,
    /// Decision applied when the rule matches.
    pub decision: PolicyDecision,
}

/// Ordered policy evaluator. Deny beats Ask beats Allow.
#[derive(Clone, Debug)]
pub struct PolicyEngine {
    default: PolicyDecision,
    rules: Vec<PolicyRule>,
}

impl PolicyEngine {
    /// Creates an engine with a default decision.
    pub fn new(default: PolicyDecision) -> Self {
        Self {
            default,
            rules: Vec::new(),
        }
    }

    /// Adds a rule.
    pub fn with_rule(mut self, rule: PolicyRule) -> Self {
        self.rules.push(rule);
        self
    }

    /// Evaluates `call`.
    pub fn evaluate(&self, call: &ToolCall) -> PolicyDecision {
        let mut matched_allow = false;
        let mut ask = None;
        for rule in &self.rules {
            if !rule_matches(rule, call) {
                continue;
            }
            match &rule.decision {
                PolicyDecision::Deny { reason } => {
                    return PolicyDecision::Deny {
                        reason: reason.clone(),
                    };
                }
                PolicyDecision::Ask { reason } => {
                    ask = Some(reason.clone());
                }
                PolicyDecision::Allow => matched_allow = true,
            }
        }
        if let Some(reason) = ask {
            return PolicyDecision::Ask { reason };
        }
        if matched_allow {
            PolicyDecision::Allow
        } else {
            self.default.clone()
        }
    }
}

fn rule_matches(rule: &PolicyRule, call: &ToolCall) -> bool {
    if !glob_match_for_policy(&rule.tool, &call.name) {
        return false;
    }
    if let Some(prefix) = &rule.path_prefix {
        let path = call
            .arguments
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !path.starts_with(prefix) {
            return false;
        }
    }
    if let Some(prefix) = &rule.command_prefix {
        let command = call
            .arguments
            .get("command")
            .and_then(Value::as_str)
            .or_else(|| {
                call.arguments
                    .get("argv")
                    .and_then(Value::as_array)
                    .and_then(|argv| argv.first())
                    .and_then(Value::as_str)
            })
            .unwrap_or("");
        if !command.starts_with(prefix) {
            return false;
        }
    }
    true
}

/// Middleware that enforces a [`PolicyEngine`].
#[derive(Clone)]
pub struct PolicyMiddleware {
    engine: PolicyEngine,
    audit_store: Option<Arc<dyn Store>>,
    session_grants_key: String,
    session_grants: Arc<Mutex<BTreeSet<String>>>,
}

impl PolicyMiddleware {
    /// Creates policy middleware.
    pub fn new(engine: PolicyEngine) -> Self {
        Self {
            engine,
            audit_store: None,
            session_grants_key: "session_grants".into(),
            session_grants: Arc::new(Mutex::new(BTreeSet::new())),
        }
    }

    /// Writes audit records to `store`.
    pub fn with_audit_store(mut self, store: Arc<dyn Store>) -> Self {
        self.audit_store = Some(store);
        self
    }

    /// Overrides the extra-state key used for session grants.
    pub fn with_session_grants_key(mut self, key: impl Into<String>) -> Self {
        self.session_grants_key = key.into();
        self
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
        if self.session_allows(ctx, &call.name) {
            self.audit(call, &PolicyDecision::Allow, "session grant")
                .await;
            return Ok(ToolGate::Proceed);
        }
        let decision = self.engine.evaluate(call);
        match &decision {
            PolicyDecision::Allow => {
                self.audit(call, &decision, "allow").await;
                Ok(ToolGate::Proceed)
            }
            PolicyDecision::Deny { reason } => {
                self.audit(call, &decision, reason).await;
                Ok(ToolGate::ShortCircuit(ToolOutput::error(reason.clone())))
            }
            PolicyDecision::Ask { reason } => {
                self.audit(call, &decision, reason).await;
                let answer = ctx.node_ctx.interrupt(json!({
                    "tool_name": call.name,
                    "arguments": call.arguments,
                    "reason": reason,
                }))?;
                self.apply_resume(ctx, call, answer)
            }
        }
    }
}

impl PolicyMiddleware {
    fn session_allows(&self, ctx: &ToolContext<'_>, tool: &str) -> bool {
        if self
            .session_grants
            .lock()
            .map(|grants| grants.contains(tool))
            .unwrap_or(false)
        {
            return true;
        }
        ctx.node_ctx
            .get("extra")
            .and_then(|extra| extra.get(&self.session_grants_key))
            .and_then(Value::as_array)
            .is_some_and(|grants| grants.iter().any(|item| item.as_str() == Some(tool)))
    }

    fn apply_resume(
        &self,
        ctx: &ToolContext<'_>,
        call: &mut ToolCall,
        answer: Value,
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
                Ok(ToolGate::Proceed)
            }
            "allow_session" => {
                if let Ok(mut grants) = self.session_grants.lock() {
                    grants.insert(call.name.clone());
                }
                let _ = ctx;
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
