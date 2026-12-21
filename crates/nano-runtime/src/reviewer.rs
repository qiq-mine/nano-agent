//! LLM reviewer interface and fail-closed application.
//!
//! P0 leaves the trait, config slot, and fail-closed behavior. There is no
//! built-in reviewer model. The reviewer is off unless explicitly enabled.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nano_types::ErrorCode;

use crate::builtin::policy::{
    Attendance, PolicyDecision, PolicyEvaluation, PolicyInput, PolicyOrigin,
};

/// Consecutive reviewer `deny` decisions that trip the session circuit breaker.
pub const REVIEWER_DENY_CIRCUIT_THRESHOLD: u32 = 3;

/// Default timeout applied around [`Reviewer::review`].
pub const DEFAULT_REVIEWER_TIMEOUT_MS: u64 = 5_000;

/// Decision returned by a [`Reviewer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewerDecision {
    /// Allow the proposed `ask`.
    Allow {
        /// Why the reviewer allowed the call.
        reason: String,
    },
    /// Deny the proposed `ask`.
    Deny {
        /// Why the reviewer denied the call.
        reason: String,
    },
    /// The reviewer cannot decide. Fail-closed to human `ask` or unattended `deny`.
    Unsure,
}

/// Failure reported by a [`Reviewer`] or the runtime wrapper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewerError {
    /// The reviewer did not answer before the configured timeout.
    Timeout,
    /// The reviewer is rate limited.
    RateLimited,
    /// The reviewer returned output the runtime cannot use.
    BadOutput(String),
}

/// Reviews a proposed `ask`. P0 provides the interface only.
///
/// Implementations cannot change hard-floor or explicit deny decisions: the
/// runtime only calls this trait when policy still evaluates to `ask`.
#[async_trait]
pub trait Reviewer: Send + Sync {
    /// Reviews `input` for a proposed [`PolicyDecision::Ask`].
    async fn review(
        &self,
        input: &PolicyInput,
        proposed: &PolicyDecision,
    ) -> Result<ReviewerDecision, ReviewerError>;
}

/// Per-session consecutive-deny circuit breaker.
#[derive(Clone, Debug, Default)]
pub struct ReviewerCircuit {
    consecutive_denies: Arc<Mutex<BTreeMap<String, u32>>>,
}

impl ReviewerCircuit {
    /// Creates an empty circuit breaker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when this session has already tripped the breaker.
    pub fn is_open(&self, session_id: &str) -> bool {
        self.consecutive_denies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(session_id)
            .copied()
            .unwrap_or(0)
            >= REVIEWER_DENY_CIRCUIT_THRESHOLD
    }

    /// Records a reviewer `deny` and returns the updated consecutive count.
    pub fn record_deny(&self, session_id: &str) -> u32 {
        let mut counts = self
            .consecutive_denies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = counts.entry(session_id.to_owned()).or_insert(0);
        *entry = entry.saturating_add(1);
        *entry
    }

    /// Clears the consecutive-deny count after a non-deny reviewer outcome.
    pub fn record_non_deny(&self, session_id: &str) {
        self.consecutive_denies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(session_id);
    }
}

/// Applies the reviewer to a policy evaluation, fail-closed.
///
/// The reviewer runs only when it is explicitly enabled, the current decision
/// is still `ask`, and the session is attended. Timeout, rate limit, bad
/// output, and `unsure` keep the human `ask` when attended and `deny` when
/// unattended. Hard-floor and explicit deny decisions are left unchanged.
pub async fn apply_reviewer(
    evaluation: PolicyEvaluation,
    input: &PolicyInput,
    enabled: bool,
    reviewer: Option<&Arc<dyn Reviewer>>,
    timeout_ms: u64,
    circuit: &ReviewerCircuit,
) -> PolicyEvaluation {
    if !enabled || !evaluation.decision.is_ask() {
        return evaluation;
    }
    if evaluation.decision.origin() == PolicyOrigin::HardFloor {
        return evaluation;
    }
    if input.attendance != Attendance::Attended {
        return deny_unattended(evaluation);
    }
    if circuit.is_open(&input.session_id) {
        return evaluation;
    }
    let Some(reviewer) = reviewer else {
        return fail_closed(evaluation, input.attendance);
    };

    let timeout = Duration::from_millis(timeout_ms.max(1));
    let outcome =
        match tokio::time::timeout(timeout, reviewer.review(input, &evaluation.decision)).await {
            Ok(result) => result,
            Err(_) => Err(ReviewerError::Timeout),
        };

    match outcome {
        Ok(ReviewerDecision::Allow { reason }) => {
            circuit.record_non_deny(&input.session_id);
            PolicyEvaluation {
                decision: PolicyDecision::Allow {
                    origin: PolicyOrigin::Reviewer,
                    reason,
                },
                error_code: None,
                canonical_arguments: evaluation.canonical_arguments,
                args_hash: evaluation.args_hash,
            }
        }
        Ok(ReviewerDecision::Deny { reason }) => {
            circuit.record_deny(&input.session_id);
            PolicyEvaluation {
                decision: PolicyDecision::Deny {
                    origin: PolicyOrigin::Reviewer,
                    reason,
                },
                error_code: Some(ErrorCode::PolicyDenied),
                canonical_arguments: evaluation.canonical_arguments,
                args_hash: evaluation.args_hash,
            }
        }
        Ok(ReviewerDecision::Unsure) => {
            circuit.record_non_deny(&input.session_id);
            fail_closed(evaluation, input.attendance)
        }
        Err(_) => fail_closed(evaluation, input.attendance),
    }
}

fn fail_closed(evaluation: PolicyEvaluation, attendance: Attendance) -> PolicyEvaluation {
    if attendance == Attendance::Unattended {
        deny_unattended(evaluation)
    } else {
        evaluation
    }
}

fn deny_unattended(evaluation: PolicyEvaluation) -> PolicyEvaluation {
    PolicyEvaluation {
        decision: PolicyDecision::Deny {
            origin: PolicyOrigin::Unattended,
            reason: "unattended sessions cannot wait for approval".into(),
        },
        error_code: Some(ErrorCode::UnattendedAskDenied),
        canonical_arguments: evaluation.canonical_arguments,
        args_hash: evaluation.args_hash,
    }
}
