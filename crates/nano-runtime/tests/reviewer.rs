use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use nano_checkpoint::MemorySaver;
use nano_prebuilt::{ToolCall, ToolContext};
use nano_runtime::builtin::descriptor_for;
use nano_runtime::{
    Attendance, HarnessState, Middleware, PolicyContext, PolicyDecision, PolicyEngine,
    PolicyEvaluation, PolicyInput, PolicyMiddleware, PolicyOrigin, PolicyRule, PolicyRuleDecision,
    Reviewer, ReviewerCircuit, ReviewerDecision, ReviewerError, ToolGate,
};
use nano_types::RunnableConfig;
use serde_json::json;

struct ScriptedReviewer {
    calls: Arc<AtomicUsize>,
    script: ReviewerScript,
}

#[derive(Clone)]
enum ReviewerScript {
    Allow,
    Deny,
    Unsure,
    Timeout,
    RateLimited,
    BadOutput,
    SleepThenAllow(u64),
}

#[async_trait]
impl Reviewer for ScriptedReviewer {
    async fn review(
        &self,
        _input: &PolicyInput,
        proposed: &PolicyDecision,
    ) -> Result<ReviewerDecision, ReviewerError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(proposed.is_ask(), "reviewer must only see ask");
        match self.script {
            ReviewerScript::Allow => Ok(ReviewerDecision::Allow {
                reason: "reviewer allow".into(),
            }),
            ReviewerScript::Deny => Ok(ReviewerDecision::Deny {
                reason: "reviewer deny".into(),
            }),
            ReviewerScript::Unsure => Ok(ReviewerDecision::Unsure),
            ReviewerScript::Timeout => Err(ReviewerError::Timeout),
            ReviewerScript::RateLimited => Err(ReviewerError::RateLimited),
            ReviewerScript::BadOutput => Err(ReviewerError::BadOutput("not a decision".into())),
            ReviewerScript::SleepThenAllow(ms) => {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                Ok(ReviewerDecision::Allow {
                    reason: "late allow".into(),
                })
            }
        }
    }
}

fn counting(script: ReviewerScript) -> (Arc<AtomicUsize>, Arc<dyn Reviewer>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let reviewer = Arc::new(ScriptedReviewer {
        calls: Arc::clone(&calls),
        script,
    });
    (calls, reviewer)
}

fn write_call() -> ToolCall {
    ToolCall::new(
        "c1",
        "write_file",
        json!({ "path": "/note.txt", "content": "x" }),
    )
}

fn attended_ctx(session_id: &str) -> PolicyContext {
    PolicyContext {
        session_id: session_id.into(),
        attendance: Attendance::Attended,
        ..PolicyContext::default()
    }
}

fn unattended_ctx(session_id: &str) -> PolicyContext {
    PolicyContext {
        session_id: session_id.into(),
        attendance: Attendance::Unattended,
        ..PolicyContext::default()
    }
}

async fn eval(
    engine: &PolicyEngine,
    call: &ToolCall,
    ctx: &PolicyContext,
) -> nano_runtime::PolicyEvaluation {
    engine
        .evaluate_call_async(call, &descriptor_for(&call.name), ctx)
        .await
}

#[tokio::test]
async fn default_config_does_not_call_reviewer() {
    let (calls, reviewer) = counting(ReviewerScript::Allow);
    let engine = PolicyEngine::new().with_reviewer(reviewer);
    assert!(!engine.reviewer_enabled());
    let evaluation = eval(&engine, &write_call(), &attended_ctx("default-off")).await;
    assert!(evaluation.decision.is_ask());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn enabled_reviewer_can_allow_ask() {
    let (calls, reviewer) = counting(ReviewerScript::Allow);
    let engine = PolicyEngine::new()
        .with_reviewer(reviewer)
        .enable_reviewer();
    let evaluation = eval(&engine, &write_call(), &attended_ctx("allow")).await;
    assert!(evaluation.decision.is_allow());
    assert_eq!(evaluation.decision.origin(), PolicyOrigin::Reviewer);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn enabled_reviewer_can_deny_ask() {
    let (calls, reviewer) = counting(ReviewerScript::Deny);
    let engine = PolicyEngine::new()
        .with_reviewer(reviewer)
        .enable_reviewer();
    let evaluation = eval(&engine, &write_call(), &attended_ctx("deny")).await;
    assert!(evaluation.decision.is_deny());
    assert_eq!(evaluation.decision.origin(), PolicyOrigin::Reviewer);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn fail_closed_attended_falls_back_to_ask() {
    for script in [
        ReviewerScript::Timeout,
        ReviewerScript::RateLimited,
        ReviewerScript::BadOutput,
        ReviewerScript::Unsure,
        ReviewerScript::SleepThenAllow(80),
    ] {
        let (calls, reviewer) = counting(script);
        let engine = PolicyEngine::new()
            .with_reviewer(reviewer)
            .enable_reviewer()
            .with_reviewer_timeout_ms(20);
        let evaluation = eval(&engine, &write_call(), &attended_ctx("fail-closed")).await;
        assert!(
            evaluation.decision.is_ask(),
            "attended fail-closed must return to human ask"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn fail_closed_unattended_denies_without_calling_reviewer() {
    let (calls, reviewer) = counting(ReviewerScript::Allow);
    let engine = PolicyEngine::new()
        .with_attendance(Attendance::Unattended)
        .with_reviewer(reviewer)
        .enable_reviewer();
    let evaluation = eval(&engine, &write_call(), &unattended_ctx("unattended")).await;
    assert!(evaluation.decision.is_deny());
    assert_eq!(evaluation.decision.origin(), PolicyOrigin::Unattended);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn apply_reviewer_unattended_fail_closed_denies() {
    let (_calls, reviewer) = counting(ReviewerScript::Timeout);
    let engine = PolicyEngine::new();
    let call = write_call();
    let descriptor = descriptor_for("write_file");
    let evaluation = engine.evaluate_call(&call, &descriptor, &attended_ctx("direct"));
    assert!(evaluation.decision.is_ask());
    let input = PolicyInput {
        principal: Default::default(),
        definition: Default::default(),
        session_id: "direct".into(),
        workspace_roots: Vec::new(),
        attendance: Attendance::Unattended,
        descriptor,
        tool_name: call.name.clone(),
        canonical_arguments: evaluation
            .canonical_arguments
            .clone()
            .expect("canonical arguments"),
        args_hash: evaluation.args_hash.clone().expect("args hash"),
        content_sources: Vec::new(),
        untrusted_content: Vec::new(),
        trusted_content: Vec::new(),
        bypass: false,
    };
    let closed = nano_runtime::reviewer::apply_reviewer(
        evaluation,
        &input,
        true,
        Some(&reviewer),
        20,
        &ReviewerCircuit::new(),
    )
    .await;
    assert!(closed.decision.is_deny());
    assert_eq!(closed.decision.origin(), PolicyOrigin::Unattended);
}

#[tokio::test]
async fn reviewer_cannot_bypass_hard_floor() {
    let (calls, reviewer) = counting(ReviewerScript::Allow);
    let engine = PolicyEngine::new()
        .with_reviewer(reviewer)
        .enable_reviewer();
    let denied = eval(
        &engine,
        &ToolCall::new(
            "c1",
            "write_file",
            json!({ "path": "/.env", "content": "SECRET=1" }),
        ),
        &attended_ctx("hard-floor"),
    )
    .await;
    assert!(denied.decision.is_deny());
    assert_eq!(denied.decision.origin(), PolicyOrigin::HardFloor);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn reviewer_does_not_run_on_explicit_deny() {
    let (calls, reviewer) = counting(ReviewerScript::Allow);
    let engine = PolicyEngine::new()
        .with_rule(PolicyRule {
            tool: "write_file".into(),
            effect: None,
            path_prefix: None,
            host: None,
            argv_prefix: None,
            command_prefix: None,
            decision: PolicyRuleDecision::Deny {
                reason: "no writes".into(),
            },
        })
        .with_reviewer(reviewer)
        .enable_reviewer();
    let denied = eval(&engine, &write_call(), &attended_ctx("explicit-deny")).await;
    assert!(denied.decision.is_deny());
    assert_eq!(denied.decision.origin(), PolicyOrigin::Rule);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn three_consecutive_denies_open_session_circuit() {
    let (calls, reviewer) = counting(ReviewerScript::Deny);
    let engine = PolicyEngine::new()
        .with_reviewer(reviewer)
        .enable_reviewer();
    let ctx = attended_ctx("circuit");
    for _ in 0..3 {
        let denied = eval(&engine, &write_call(), &ctx).await;
        assert!(denied.decision.is_deny());
        assert_eq!(denied.decision.origin(), PolicyOrigin::Reviewer);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    let fallback = eval(&engine, &write_call(), &ctx).await;
    assert!(fallback.decision.is_ask());
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    let other = eval(&engine, &write_call(), &attended_ctx("other-session")).await;
    assert!(other.decision.is_deny());
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn apply_reviewer_ignores_non_ask_even_if_enabled() {
    let (calls, reviewer) = counting(ReviewerScript::Allow);
    let evaluation = PolicyEvaluation {
        decision: PolicyDecision::Deny {
            origin: PolicyOrigin::HardFloor,
            reason: "hard floor cannot be bypassed".into(),
        },
        error_code: Some(nano_types::ErrorCode::HardFloorDenied),
        canonical_arguments: None,
        args_hash: None,
    };
    let input = PolicyInput {
        principal: Default::default(),
        definition: Default::default(),
        session_id: "guard".into(),
        workspace_roots: Vec::new(),
        attendance: Attendance::Attended,
        descriptor: descriptor_for("write_file"),
        tool_name: "write_file".into(),
        canonical_arguments: json!({ "path": "/.env", "content": "x" }),
        args_hash: "00".into(),
        content_sources: Vec::new(),
        untrusted_content: Vec::new(),
        trusted_content: Vec::new(),
        bypass: false,
    };
    let kept = nano_runtime::reviewer::apply_reviewer(
        evaluation,
        &input,
        true,
        Some(&reviewer),
        20,
        &ReviewerCircuit::new(),
    )
    .await;
    assert!(kept.decision.is_deny());
    assert_eq!(kept.decision.origin(), PolicyOrigin::HardFloor);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

async fn run_policy_node(
    middleware: PolicyMiddleware,
    thread_id: &str,
    call: ToolCall,
) -> serde_json::Value {
    let saver = Arc::new(MemorySaver::new());
    let compiled = nano_graph::StateGraph::<HarnessState>::new()
        .add_async_node("run", move |ctx, _state| {
            let ctx = ctx.clone();
            let middleware = middleware.clone();
            let call = call.clone();
            async move {
                let tool_ctx = ToolContext {
                    tool_call_id: "c1",
                    node: ctx.node(),
                    node_ctx: &ctx,
                    remaining_timeout: None,
                    tool_call_index: 0,
                };
                let mut call = call;
                match middleware.before_tool(&tool_ctx, &mut call).await {
                    Ok(ToolGate::Proceed) => Ok(nano_engine::NodeOutput::update(
                        "extra",
                        json!({ "proceed": true }),
                    )),
                    Ok(ToolGate::ShortCircuit(output)) => Ok(nano_engine::NodeOutput::update(
                        "extra",
                        json!({ "rejected": output.content }),
                    )),
                    Err(error) => Err(error),
                }
            }
        })
        .add_edge(nano_types::START, "run")
        .add_edge("run", nano_types::END)
        .compile(nano_graph::CompileOptions::new().with_checkpointer(saver))
        .expect("compile");
    compiled
        .invoke(json!({}), &RunnableConfig::new().with_thread_id(thread_id))
        .await
        .expect("run")
}

#[tokio::test]
async fn middleware_default_off_does_not_call_reviewer() {
    let (calls, reviewer) = counting(ReviewerScript::Allow);
    let middleware = PolicyMiddleware::new(PolicyEngine::new().with_reviewer(reviewer));
    let paused = run_policy_node(middleware, "mw-default", write_call()).await;
    assert!(paused.get("__interrupt__").is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn middleware_enabled_allow_proceeds() {
    let (calls, reviewer) = counting(ReviewerScript::Allow);
    let middleware = PolicyMiddleware::new(
        PolicyEngine::new()
            .with_reviewer(reviewer)
            .enable_reviewer(),
    );
    let finished = run_policy_node(middleware, "mw-allow", write_call()).await;
    assert_eq!(finished["extra"]["proceed"], json!(true));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn middleware_timeout_falls_back_to_human_ask() {
    let (calls, reviewer) = counting(ReviewerScript::SleepThenAllow(80));
    let middleware = PolicyMiddleware::new(
        PolicyEngine::new()
            .with_reviewer(reviewer)
            .enable_reviewer()
            .with_reviewer_timeout_ms(20),
    );
    let paused = run_policy_node(middleware, "mw-timeout", write_call()).await;
    assert!(paused.get("__interrupt__").is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
