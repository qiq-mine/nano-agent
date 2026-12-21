//! Append-only audit ledger events, redaction, and keyed HMAC summaries.

use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};

use nano_types::{GraphError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::approval::redact_arguments;
use crate::builtin::policy::Principal;
use crate::canonical::sha256_hex;
use crate::grant::GrantScope;
use crate::journal::ToolExecutionState;

/// Default policy version label when the caller does not supply one.
pub const DEFAULT_POLICY_VERSION: &str = "policy-v2";

/// Independent audit configuration. Capture, retention, and export are separate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditConfig {
    /// When `false` (default), raw tool arguments and results are not stored.
    #[serde(default)]
    pub capture_content: bool,
    /// Optional retention window. `None` keeps events indefinitely.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_ms: Option<u64>,
    /// Whether [`crate::Session::export_audit`] may return ledger rows.
    #[serde(default = "default_export_enabled")]
    pub export_enabled: bool,
}

fn default_export_enabled() -> bool {
    true
}

impl Default for AuditConfig {
    fn default() -> Self {
        Self {
            capture_content: false,
            retention_ms: None,
            export_enabled: true,
        }
    }
}

/// Closed set of ledger event kinds required by the frozen design.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditEventKind {
    /// Policy allow / ask / deny.
    PolicyDecision,
    /// Approval interrupt persisted.
    ApprovalRequested,
    /// Approval CAS consumed.
    ApprovalConsumed,
    /// Pending question created.
    QuestionAsked,
    /// Pending question answered.
    QuestionAnswered,
    /// Grant written.
    GrantCreated,
    /// Grant revoked.
    GrantRevoked,
    /// Journal moved to `started`.
    ExecutionStarted,
    /// Journal reached `committed` or `failed`.
    ExecutionFinished,
    /// Journal moved to `unknown`.
    ExecutionUnknown,
    /// Unknown execution reconciled.
    Reconcile,
    /// Hard floor denial.
    HardFloorDenied,
    /// Post-execution ledger write failed.
    AuditDegraded,
    /// Session rebound to a new definition hash through an explicit migration.
    DefinitionMigrated,
    /// A trace append failed; the trace was degraded without blocking execution.
    TraceDegraded,
    /// A sub-agent creation grant was issued.
    SubAgentGrantIssued,
    /// A sub-agent session was created.
    SubAgentCreated,
    /// A sub-agent session was cancelled.
    SubAgentCancelled,
    /// A sub-agent session was closed.
    SubAgentClosed,
    /// A sub-agent operation exceeded a configured budget.
    SubAgentBudgetExceeded,
    /// A verified skill was installed after approval.
    SkillInstalled,
    /// An existing skill was updated to a new version/hash after approval.
    SkillUpdated,
    /// A skill install/update or verification request was rejected.
    SkillRejected,
}

impl AuditEventKind {
    /// Stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PolicyDecision => "policy_decision",
            Self::ApprovalRequested => "approval_requested",
            Self::ApprovalConsumed => "approval_consumed",
            Self::QuestionAsked => "question_asked",
            Self::QuestionAnswered => "question_answered",
            Self::GrantCreated => "grant_created",
            Self::GrantRevoked => "grant_revoked",
            Self::ExecutionStarted => "execution_started",
            Self::ExecutionFinished => "execution_finished",
            Self::ExecutionUnknown => "execution_unknown",
            Self::Reconcile => "reconcile",
            Self::HardFloorDenied => "hard_floor_denied",
            Self::AuditDegraded => "audit_degraded",
            Self::DefinitionMigrated => "definition_migrated",
            Self::TraceDegraded => "trace_degraded",
            Self::SubAgentGrantIssued => "subagent_grant_issued",
            Self::SubAgentCreated => "subagent_created",
            Self::SubAgentCancelled => "subagent_cancelled",
            Self::SubAgentClosed => "subagent_closed",
            Self::SubAgentBudgetExceeded => "subagent_budget_exceeded",
            Self::SkillInstalled => "skill_installed",
            Self::SkillUpdated => "skill_updated",
            Self::SkillRejected => "skill_rejected",
        }
    }
}

/// Identity fields copied onto every ledger event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditIdentity {
    /// Caller principal.
    pub actor: Principal,
    /// Definition id.
    pub definition_id: String,
    /// Definition hash.
    pub definition_hash: String,
    /// Policy version recorded on the event.
    pub policy_version: String,
}

impl Default for AuditIdentity {
    fn default() -> Self {
        Self {
            actor: Principal::default(),
            definition_id: "nano-agent".into(),
            definition_hash: String::new(),
            policy_version: DEFAULT_POLICY_VERSION.into(),
        }
    }
}

/// One append-only audit event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuditEvent {
    /// Event identifier.
    pub event_id: String,
    /// Event kind.
    pub kind: AuditEventKind,
    /// Monotonic sequence within `session_id`. Filled by the store.
    #[serde(default)]
    pub seq: u64,
    /// Unix timestamp in milliseconds.
    pub ts_ms: u64,
    /// Actor that caused the event.
    pub actor: Principal,
    /// Definition id.
    pub definition_id: String,
    /// Definition hash.
    pub definition_hash: String,
    /// Session identifier.
    pub session_id: String,
    /// Submission identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<String>,
    /// Model attempt identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    /// Internal execution identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    /// Model call identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// Tool name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Policy version.
    pub policy_version: String,
    /// Decision label (`allow`, `ask`, `deny`, `reconcile`, ...).
    pub decision: String,
    /// Decision origin.
    pub decision_origin: String,
    /// Canonical argument hash used for binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_hash: Option<String>,
    /// Redacted argument summary. Sensitive raw values are omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_summary: Option<Value>,
    /// Grant identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
    /// Approved grant scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_scope: Option<GrantScope>,
    /// Journal state at the time of the event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_state: Option<ToolExecutionState>,
    /// Redacted result summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<Value>,
    /// Duration in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Stable error code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// Hash of the previous event in this session, when chaining is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_event_hash: Option<String>,
}

impl AuditEvent {
    /// Builds an event with a fresh id. The store assigns `seq` and `prev_event_hash`.
    pub fn new(
        kind: AuditEventKind,
        identity: &AuditIdentity,
        session_id: impl Into<String>,
        ts_ms: u64,
        decision: impl Into<String>,
        decision_origin: impl Into<String>,
    ) -> Self {
        Self {
            event_id: new_event_id(),
            kind,
            seq: 0,
            ts_ms,
            actor: identity.actor.clone(),
            definition_id: identity.definition_id.clone(),
            definition_hash: identity.definition_hash.clone(),
            session_id: session_id.into(),
            submission_id: None,
            attempt_id: None,
            execution_id: None,
            call_id: None,
            tool_name: None,
            policy_version: identity.policy_version.clone(),
            decision: decision.into(),
            decision_origin: decision_origin.into(),
            args_hash: None,
            args_summary: None,
            grant_id: None,
            grant_scope: None,
            execution_state: None,
            result_summary: None,
            duration_ms: None,
            error_code: None,
            prev_event_hash: None,
        }
    }

    /// Canonical hash of this event, excluding `prev_event_hash`.
    pub fn content_hash(&self) -> Result<String> {
        let mut clone = self.clone();
        clone.prev_event_hash = None;
        let bytes = serde_json::to_vec(&clone)?;
        Ok(sha256_hex(&bytes))
    }
}

/// Builds a default-safe argument summary.
///
/// Sensitive keys are redacted. Low-entropy secret values are stored as keyed
/// HMAC hex when `hmac_key` is present, never as unsalted SHA-256 or raw text.
pub fn audit_args_summary(arguments: &Value, hmac_key: &[u8], capture_content: bool) -> Value {
    summarize_value(arguments, hmac_key, capture_content, false)
}

/// Builds a default-safe result summary.
pub fn audit_result_summary(result: &Value, hmac_key: &[u8], capture_content: bool) -> Value {
    summarize_value(&redact_arguments(result), hmac_key, capture_content, false)
}

/// HMAC-SHA256 hex digest using `key`.
pub fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    const BLOCK: usize = 64;
    let mut key_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        let digest = Sha256::digest(key);
        key_block[..digest.len()].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for index in 0..BLOCK {
        ipad[index] ^= key_block[index];
        opad[index] ^= key_block[index];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    hex_encode(&outer.finalize())
}

/// Generates a store-level HMAC key.
pub fn generate_hmac_key() -> Vec<u8> {
    let mut key = vec![0u8; 32];
    if File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut key))
        .is_ok()
    {
        return key;
    }
    sha256_hex(
        format!(
            "nano-agent-audit:{}:{}",
            std::process::id(),
            crate::backend::now_ms_public()
        )
        .as_bytes(),
    )
    .into_bytes()
}

/// Maps a store write error to [`GraphError::AuditWriteFailed`].
pub fn audit_write_failed(error: impl ToString) -> GraphError {
    GraphError::AuditWriteFailed(error.to_string())
}

fn summarize_value(
    value: &Value,
    hmac_key: &[u8],
    capture_content: bool,
    sensitive: bool,
) -> Value {
    match value {
        Value::Object(map) => {
            let mut summarized = Map::new();
            for (key, child) in map {
                let child_sensitive = sensitive || is_sensitive_key(key);
                summarized.insert(
                    key.clone(),
                    summarize_value(child, hmac_key, capture_content, child_sensitive),
                );
            }
            Value::Object(summarized)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| summarize_value(item, hmac_key, capture_content, sensitive))
                .collect(),
        ),
        Value::String(text) if sensitive => {
            if hmac_key.is_empty() {
                Value::String("***".into())
            } else {
                json!({ "hmac": hmac_sha256_hex(hmac_key, text.as_bytes()) })
            }
        }
        other if sensitive => {
            if hmac_key.is_empty() {
                Value::String("***".into())
            } else {
                json!({ "hmac": hmac_sha256_hex(hmac_key, other.to_string().as_bytes()) })
            }
        }
        other if !capture_content => other.clone(),
        other => other.clone(),
    }
}

fn is_sensitive_key(key: &str) -> bool {
    let lowered = key.to_ascii_lowercase();
    lowered.contains("password")
        || lowered.contains("secret")
        || lowered.contains("token")
        || lowered.contains("credential")
        || lowered.contains("api_key")
        || lowered.contains("apikey")
        || lowered.contains("pin")
        || lowered == "authorization"
}

fn new_event_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        "audit-{}",
        sha256_hex(format!("audit:{n}:{}", crate::backend::now_ms_public()).as_bytes())
    )
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sensitive_values_are_hmac_not_raw_or_unsalted_hash() {
        let key = b"store-level-key";
        let summary = audit_args_summary(
            &json!({
                "path": "/tmp/a.txt",
                "password": "1234",
                "token": "abcd"
            }),
            key,
            false,
        );
        let encoded = summary.to_string();
        assert!(!encoded.contains("1234"));
        assert!(!encoded.contains("abcd"));
        assert_eq!(summary["path"], json!("/tmp/a.txt"));
        assert_eq!(
            summary["password"]["hmac"],
            json!(hmac_sha256_hex(key, b"1234"))
        );
        assert_ne!(
            summary["password"]["hmac"],
            json!(sha256_hex(b"1234")),
            "low-entropy secrets must not use unsalted SHA-256"
        );
    }
}
