//! One-shot tool approval requests and responses.

use nano_prebuilt::Effect;
use nano_types::{GraphError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::builtin::policy::Principal;
use crate::grant::GrantScope;

/// Default approval lifetime: fifteen minutes.
pub const DEFAULT_APPROVAL_TTL_MS: u64 = 15 * 60 * 1000;
/// Default pending question lifetime: fifteen minutes.
pub const DEFAULT_QUESTION_TTL_MS: u64 = 15 * 60 * 1000;
/// Maximum edit round-trips for one execution.
pub const MAX_EDIT_ROUNDS: u32 = 3;

/// Pending approval interrupt payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// Always `tool_approval`.
    pub kind: String,
    /// Approval identifier.
    pub approval_id: String,
    /// Internal execution identifier.
    pub execution_id: String,
    /// Session identifier.
    pub session_id: String,
    /// Submission identifier.
    pub submission_id: String,
    /// Model attempt identifier.
    pub attempt_id: String,
    /// Model call identifier.
    pub call_id: String,
    /// Tool call index within the attempt.
    pub tool_call_index: u32,
    /// Tool name.
    pub tool_name: String,
    /// Canonical argument hash.
    pub args_hash: String,
    /// Redacted argument preview.
    pub arguments_preview: Value,
    /// Declared or effective effects.
    pub effects: Vec<Effect>,
    /// Why approval is required.
    pub reason: String,
    /// Short risk label.
    pub risk: String,
    /// Optional grant scope offered with `allow_session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_scope_offer: Option<GrantScope>,
    /// Expiry timestamp.
    pub expires_at_ms: u64,
    /// One-time nonce.
    pub nonce: String,
}

/// Human or application response to [`ApprovalRequest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApprovalResponse {
    /// Approval identifier.
    pub approval_id: String,
    /// Nonce from the pending request.
    pub nonce: String,
    /// Argument hash from the pending request.
    pub args_hash: String,
    /// Requested action.
    pub action: ApprovalAction,
    /// Replacement arguments for `edit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Value>,
    /// Requested grant scope for `allow_session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_scope: Option<GrantScope>,
    /// Optional grant TTL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_ttl_ms: Option<u64>,
    /// Optional rejection or edit reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Approval action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalAction {
    /// Approve this call once.
    Approve,
    /// Reject this call.
    Reject,
    /// Replace arguments and re-evaluate.
    Edit,
    /// Approve this call and persist a grant.
    AllowSession,
}

/// Status of a persisted pending interaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingStatus {
    /// Waiting for a response.
    Pending,
    /// Consumed by a matching response.
    Consumed,
    /// Expired before consumption.
    Expired,
    /// Cancelled by the caller.
    Cancelled,
}

/// Persisted approval pending interaction.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingApproval {
    /// Interaction identifier; equal to `approval_id`.
    pub interaction_id: String,
    /// Always `tool_approval`.
    pub kind: String,
    /// Session identifier.
    pub session_id: String,
    /// Execution identifier.
    pub execution_id: String,
    /// Current status.
    pub status: PendingStatus,
    /// Original request payload.
    pub payload: ApprovalRequest,
    /// Expiry timestamp.
    pub expires_at_ms: u64,
    /// Nonce.
    pub nonce: String,
    /// Argument hash at request time.
    pub args_hash: String,
    /// Edit rounds already applied to this execution.
    #[serde(default)]
    pub edit_rounds: u32,
    /// Stored response after consumption, used when the node is replayed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_response: Option<ApprovalResponse>,
}

impl ApprovalResponse {
    /// Parses a resume value. Bare `"approve"` / `"edit"` strings are rejected.
    pub fn parse(value: &Value) -> Result<Self> {
        let value = unwrap_resume_value(value);
        if value.as_str().is_some() || value.get("approval_id").is_none() {
            return Err(GraphError::ApprovalMismatch(
                "resume must include approval_id, nonce, and args_hash".into(),
            ));
        }
        let parsed: Self = serde_json::from_value(value.clone()).map_err(|error| {
            GraphError::ApprovalMismatch(format!("approval response is invalid: {error}"))
        })?;
        if parsed.approval_id.is_empty() || parsed.nonce.is_empty() || parsed.args_hash.is_empty() {
            return Err(GraphError::ApprovalMismatch(
                "resume must include approval_id, nonce, and args_hash".into(),
            ));
        }
        Ok(parsed)
    }

    /// Checks that this response binds to `pending`.
    pub fn binds_to(&self, pending: &PendingApproval) -> Result<()> {
        if self.approval_id != pending.interaction_id
            || self.nonce != pending.nonce
            || self.args_hash != pending.args_hash
        {
            return Err(GraphError::ApprovalMismatch(
                "approval_id, nonce, or args_hash does not match pending approval".into(),
            ));
        }
        Ok(())
    }
}

/// Request to ask the user/application a pending question.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuestionRequest {
    /// Question text.
    pub question: String,
    /// Optional allowed answers.
    #[serde(default)]
    pub options: Vec<String>,
    /// Whether free-text answers are allowed when options are present.
    #[serde(default)]
    pub allow_free_text: bool,
    /// Optional redacted context shown with the question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Value>,
    /// Optional lifetime override in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<u64>,
}

impl QuestionRequest {
    /// Creates a free-text question.
    pub fn new(question: impl Into<String>) -> Self {
        Self {
            question: question.into(),
            options: Vec::new(),
            allow_free_text: true,
            context: None,
            ttl_ms: None,
        }
    }

    /// Sets allowed options.
    pub fn with_options(mut self, options: Vec<String>) -> Self {
        self.options = options;
        self
    }

    /// Allows or disallows free-text answers.
    pub fn allow_free_text(mut self, allow: bool) -> Self {
        self.allow_free_text = allow;
        self
    }

    /// Attaches redacted context.
    pub fn with_context(mut self, context: Value) -> Self {
        self.context = Some(context);
        self
    }
}

/// Status of a persisted pending question interaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionStatus {
    /// Waiting for an answer.
    Pending,
    /// Answered by a principal.
    Answered,
    /// Expired before an answer arrived.
    Expired,
    /// Cancelled by the caller.
    Cancelled,
}

/// Persisted pending question.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingQuestion {
    /// Interaction identifier.
    pub interaction_id: String,
    /// Always `question`.
    pub kind: String,
    /// Session identifier.
    pub session_id: String,
    /// Turn / submission identifier at creation time.
    pub submission_id: String,
    /// Question text.
    pub question: String,
    /// Allowed answers.
    #[serde(default)]
    pub options: Vec<String>,
    /// Whether free-text answers are allowed.
    #[serde(default)]
    pub allow_free_text: bool,
    /// Redacted context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Value>,
    /// Creation timestamp.
    pub created_at_ms: u64,
    /// Expiry timestamp.
    pub expires_at_ms: u64,
    /// Status.
    pub status: QuestionStatus,
    /// Answer after being answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// Principal that answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<Principal>,
    /// When the answer was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at_ms: Option<u64>,
}

impl PendingQuestion {
    /// Builds a pending question record.
    pub fn new(
        interaction_id: impl Into<String>,
        session_id: impl Into<String>,
        submission_id: impl Into<String>,
        request: QuestionRequest,
        now_ms: u64,
    ) -> Self {
        let ttl_ms = request.ttl_ms.unwrap_or(DEFAULT_QUESTION_TTL_MS);
        Self {
            interaction_id: interaction_id.into(),
            kind: "question".into(),
            session_id: session_id.into(),
            submission_id: submission_id.into(),
            question: request.question,
            options: request.options,
            allow_free_text: request.allow_free_text,
            context: request.context,
            created_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(ttl_ms),
            status: QuestionStatus::Pending,
            answer: None,
            answered_by: None,
            answered_at_ms: None,
        }
    }
}

/// Answer to a pending question.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionResponse {
    /// Question interaction identifier.
    pub question_id: String,
    /// Answer text.
    pub answer: String,
}

/// Unified pending interaction in a session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PendingInteraction {
    /// Tool approval.
    ToolApproval(Box<PendingApproval>),
    /// Pending question.
    Question(Box<PendingQuestion>),
}

impl PendingInteraction {
    /// Returns the interaction identifier.
    pub fn id(&self) -> &str {
        match self {
            Self::ToolApproval(approval) => &approval.interaction_id,
            Self::Question(question) => &question.interaction_id,
        }
    }

    /// Returns the expiry timestamp.
    pub fn expires_at_ms(&self) -> u64 {
        match self {
            Self::ToolApproval(approval) => approval.expires_at_ms,
            Self::Question(question) => question.expires_at_ms,
        }
    }
}

fn unwrap_resume_value(value: &Value) -> &Value {
    if value.get("approval_id").is_some() {
        return value;
    }
    if let Some(context) = value.get("context")
        && context.get("approval_id").is_some()
    {
        return context;
    }
    value
}

/// Redacts likely secret fields from an argument preview.
pub fn redact_arguments(arguments: &Value) -> Value {
    match arguments {
        Value::Object(map) => {
            let mut redacted = Map::new();
            for (key, value) in map {
                if is_sensitive_key(key) {
                    redacted.insert(key.clone(), Value::String("***".into()));
                } else {
                    redacted.insert(key.clone(), redact_arguments(value));
                }
            }
            Value::Object(redacted)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_arguments).collect()),
        other => other.clone(),
    }
}

/// Consumes a pending question with CAS-like semantics within one store lock.
pub(crate) fn consume_question_locked(
    question: Option<&mut PendingQuestion>,
    question_id: &str,
    answer: &str,
    actor: &Principal,
    now_ms: u64,
) -> Result<PendingQuestion> {
    let question = question
        .ok_or_else(|| GraphError::QuestionInvalid(format!("unknown question `{question_id}`")))?;
    match question.status {
        QuestionStatus::Answered => Err(GraphError::QuestionInvalid(format!(
            "question `{question_id}` was already answered"
        ))),
        QuestionStatus::Expired => Err(GraphError::QuestionInvalid(format!(
            "question `{question_id}` expired"
        ))),
        QuestionStatus::Cancelled => Err(GraphError::QuestionInvalid(format!(
            "question `{question_id}` was cancelled"
        ))),
        QuestionStatus::Pending => {
            if now_ms >= question.expires_at_ms {
                question.status = QuestionStatus::Expired;
                return Err(GraphError::QuestionInvalid(format!(
                    "question `{question_id}` expired"
                )));
            }
            if answer.trim().is_empty() {
                return Err(GraphError::QuestionInvalid(
                    "question answer must not be empty".into(),
                ));
            }
            if !question.options.is_empty()
                && !question.allow_free_text
                && !question.options.iter().any(|option| option == answer)
            {
                return Err(GraphError::QuestionInvalid(
                    "question answer is not one of the allowed options".into(),
                ));
            }
            question.status = QuestionStatus::Answered;
            question.answer = Some(answer.to_owned());
            question.answered_by = Some(actor.clone());
            question.answered_at_ms = Some(now_ms);
            Ok(question.clone())
        }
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
}
