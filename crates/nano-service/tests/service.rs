//! Service API/worker separation, leased jobs with fencing, ownership, and environments.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use nano_checkpoint::MemorySaver;
use nano_prebuilt::{FnModel, FnTool, Message, ToolCall, ToolRegistry};
use nano_runtime::{
    ApprovalAction, ApprovalResponse, Clock, Environment, EnvironmentProvisioner, EnvironmentState,
    ExecutionIdentity, ExecutionStore, IsolationBoundary, ManualClock, MemoryExecutionStore,
    PolicyEngine, PolicyRule, PolicyRuleDecision, Principal, PrincipalKind, QuestionRequest,
    ReconcileOutcome, ReconcileRequest, RuntimeProfile, SessionManager, ToolExecution,
    ToolExecutionState, create_deep_agent,
};
use nano_service::{
    EnvironmentManager, JobKind, JobRequest, JobStatus, MemoryServiceStore, PostgresServiceStore,
    ServiceApi, ServiceError, ServiceStore, ServiceWorker,
};
use serde_json::{Value, json};

fn alice() -> Principal {
    Principal {
        id: "alice".into(),
        kind: PrincipalKind::User,
        display_name: Some("Alice".into()),
    }
}

fn bob() -> Principal {
    Principal {
        id: "bob".into(),
        kind: PrincipalKind::User,
        display_name: Some("Bob".into()),
    }
}

fn unique_suffix() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .expect("time")
        .as_nanos()
}

async fn lease_fencing_and_retry_scenario(store: Arc<dyn ServiceStore>, clock: Arc<ManualClock>) {
    let suffix = unique_suffix();
    let session_id = format!("lease-session-{suffix}");
    let api = ServiceApi::new(Arc::clone(&store), clock);
    api.assign_session_owner(&session_id, alice())
        .await
        .expect("owner");
    let job = api
        .submit_turn(&alice(), &session_id, "hello")
        .await
        .expect("enqueue");
    assert_eq!(job.status, JobStatus::Queued);
    assert_eq!(job.kind, JobKind::Turn);
    assert_eq!(job.owner.id, "alice");
    assert_eq!(job.session_id.as_deref(), Some(session_id.as_str()));

    let claimed_a = store
        .claim_job("worker-a", 100, 1_000)
        .await
        .expect("claim a")
        .expect("job available");
    assert_eq!(claimed_a.job_id, job.job_id);
    assert_eq!(claimed_a.fencing_token, 1);
    assert_eq!(claimed_a.attempts, 1);
    assert_eq!(claimed_a.status, JobStatus::Leased);
    assert_eq!(claimed_a.lease_owner.as_deref(), Some("worker-a"));
    assert_eq!(claimed_a.lease_expires_at_ms, Some(1_100));

    let none = store
        .claim_job("worker-b", 100, 1_050)
        .await
        .expect("claim while active");
    assert!(none.is_none(), "active lease must not be stolen");

    let claimed_b = store
        .claim_job("worker-b", 100, 1_100)
        .await
        .expect("claim after expiry")
        .expect("expired lease reclaimed");
    assert_eq!(claimed_b.job_id, job.job_id);
    assert_eq!(claimed_b.fencing_token, 2);
    assert_eq!(claimed_b.attempts, 2);
    assert_eq!(claimed_b.lease_owner.as_deref(), Some("worker-b"));

    let stale = store
        .complete_job(&job.job_id, 1, json!({"stale": true}), 1_150)
        .await
        .expect_err("stale fence must be rejected");
    assert!(matches!(
        stale,
        ServiceError::StaleLease {
            presented: 1,
            current: 2,
            ..
        }
    ));
    let still_leased = store.get_job(&job.job_id).await.expect("get").expect("job");
    assert_eq!(still_leased.status, JobStatus::Leased);
    assert_eq!(still_leased.fencing_token, 2);
    assert!(still_leased.result.is_none());

    let completed = store
        .complete_job(&job.job_id, 2, json!({"ok": true}), 1_150)
        .await
        .expect("fenced completion");
    assert_eq!(completed.status, JobStatus::Completed);
    assert_eq!(completed.result, Some(json!({"ok": true})));

    let retry_job = api
        .submit_turn(&alice(), &session_id, "retry")
        .await
        .expect("enqueue retry");
    let first = store
        .claim_job("worker-a", 100, 1_200)
        .await
        .expect("claim retry")
        .expect("job");
    assert_eq!(first.job_id, retry_job.job_id);
    assert_eq!(first.fencing_token, 1);
    let requeued = store
        .fail_job(&retry_job.job_id, 1, "transient".into(), true, 1_210)
        .await
        .expect("retryable failure");
    assert_eq!(requeued.status, JobStatus::Queued);
    assert!(requeued.lease_owner.is_none());
    let second = store
        .claim_job("worker-b", 100, 1_220)
        .await
        .expect("reclaim retry")
        .expect("job");
    assert_eq!(second.fencing_token, 2);
    assert_eq!(second.attempts, 2);
    let stale_fail = store
        .fail_job(&retry_job.job_id, 1, "old".into(), false, 1_230)
        .await
        .expect_err("old fence cannot fail job");
    assert!(matches!(stale_fail, ServiceError::StaleLease { .. }));
    let renewed = store
        .renew_job_lease(&retry_job.job_id, 2, 500, 1_230)
        .await
        .expect("renew");
    assert_eq!(renewed.lease_expires_at_ms, Some(1_730));
    let done = store
        .complete_job(&retry_job.job_id, 2, json!({"ok": 2}), 1_240)
        .await
        .expect("complete retry");
    assert_eq!(done.status, JobStatus::Completed);
}

#[tokio::test]
async fn memory_job_queue_enforces_leases_fences_and_reclaims_expired_leases() {
    let store = Arc::new(MemoryServiceStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    lease_fencing_and_retry_scenario(store, clock).await;
}

#[tokio::test]
async fn postgres_job_queue_enforces_leases_fences_and_reclaims_expired_leases() {
    let Some(url) = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok() else {
        return;
    };
    let store = Arc::new(PostgresServiceStore::connect(&url).await.expect("postgres"));
    let clock = Arc::new(ManualClock::new(1_000));
    lease_fencing_and_retry_scenario(store, clock).await;
}

fn turn_sessions(clock: Arc<ManualClock>) -> (SessionManager, Arc<MemoryExecutionStore>) {
    let store = Arc::new(MemoryExecutionStore::new());
    let model = FnModel::new(|_messages: &[Message]| Ok(Message::assistant("pong")));
    let agent = create_deep_agent(Arc::new(model))
        .checkpointer(Arc::new(MemorySaver::new()))
        .execution_store(Arc::clone(&store) as Arc<dyn ExecutionStore>)
        .clock(clock)
        .compile()
        .expect("compile");
    (SessionManager::new(agent, None), store)
}

#[tokio::test]
async fn api_enforces_ownership_and_worker_executes_turn_job() {
    let clock = Arc::new(ManualClock::new(1_000));
    let service_store = Arc::new(MemoryServiceStore::new());
    let (sessions, _) = turn_sessions(clock.clone());
    let api = ServiceApi::new(
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
    );
    api.assign_session_owner("turn-session", alice())
        .await
        .expect("assign owner");
    api.register_session_owner("turn-session", alice())
        .await
        .expect("idempotent owner");
    let conflict = api
        .register_session_owner("turn-session", bob())
        .await
        .expect_err("owner conflict");
    assert!(matches!(conflict, ServiceError::OwnershipDenied(_)));

    let job = api
        .submit_turn(&alice(), "turn-session", "ping")
        .await
        .expect("alice turn");
    assert_eq!(job.kind, JobKind::Turn);
    assert_eq!(job.status, JobStatus::Queued);
    let denied = api
        .submit_turn(&bob(), "turn-session", "hijack")
        .await
        .expect_err("bob cannot submit");
    assert!(matches!(denied, ServiceError::OwnershipDenied(_)));
    let unowned = api
        .submit_turn(&alice(), "unowned-session", "hello")
        .await
        .expect_err("unowned session");
    assert!(matches!(unowned, ServiceError::OwnershipDenied(_)));
    assert!(api.list_session_jobs(&bob(), "turn-session").await.is_err());
    assert_eq!(
        api.list_session_jobs(&alice(), "turn-session")
            .await
            .expect("jobs")
            .len(),
        1
    );
    assert!(matches!(
        api.job(&bob(), &job.job_id).await,
        Err(ServiceError::OwnershipDenied(_))
    ));

    let worker = ServiceWorker::new(
        "worker-1",
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
        sessions.clone(),
    );
    let completed = worker
        .process_next_job()
        .await
        .expect("process")
        .expect("completed job");
    assert_eq!(completed.job_id, job.job_id);
    assert_eq!(completed.status, JobStatus::Completed);
    assert_eq!(completed.attempts, 1);
    assert_eq!(completed.fencing_token, 1);
    let result = completed.result.expect("result");
    assert!(result.get("messages").is_some(), "{result}");
    assert!(worker.process_next_job().await.expect("idle").is_none());
    let state = sessions
        .open("turn-session")
        .state()
        .await
        .expect("session state");
    assert!(state.messages.iter().any(|record| {
        matches!(&record.message, Message::Assistant { content, .. } if content == "pong")
    }));
}

#[tokio::test]
async fn worker_executes_approval_cancel_and_reconcile_jobs() {
    let clock = Arc::new(ManualClock::new(1_000));
    let runtime_store = Arc::new(MemoryExecutionStore::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let write_calls = Arc::clone(&calls);
    let tool = FnTool::new("write_file", "write", move |_args| {
        write_calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!("written"))
    })
    .with_descriptor(nano_runtime::builtin::descriptor_for("write_file"));
    let model = FnModel::new(|messages: &[Message]| {
        let tool_results = messages
            .iter()
            .filter(|message| matches!(message, Message::Tool { .. }))
            .count();
        Ok(if tool_results == 0 {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new(
                    "write-call",
                    "write_file",
                    json!({ "path": "/workspace/out.txt", "content": "hi" }),
                )],
            )
        } else {
            Message::assistant("done")
        })
    });
    let policy = PolicyEngine::new().with_rule(PolicyRule {
        tool: "write_file".into(),
        effect: None,
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Ask {
            reason: "confirm write".into(),
        },
    });
    let agent = create_deep_agent(Arc::new(model))
        .tools(ToolRegistry::new().with_tool(tool))
        .policy(policy)
        .checkpointer(Arc::new(MemorySaver::new()))
        .execution_store(Arc::clone(&runtime_store) as Arc<dyn ExecutionStore>)
        .clock(clock.clone())
        .compile()
        .expect("compile");
    let sessions = SessionManager::new(agent, None);
    let service_store = Arc::new(MemoryServiceStore::new());
    let api = ServiceApi::new(
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
    );
    api.assign_session_owner("approval-session", alice())
        .await
        .expect("owner");
    let session = sessions.open("approval-session");
    let _ = session.send("please write").await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let pending = session.pending().await.expect("pending");
    assert_eq!(
        pending.len(),
        1,
        "paused turn should persist pending approval"
    );
    let pending = pending[0].clone();
    let response = ApprovalResponse {
        approval_id: pending.interaction_id.clone(),
        nonce: pending.nonce.clone(),
        args_hash: pending.args_hash.clone(),
        action: ApprovalAction::Approve,
        arguments: None,
        grant_scope: None,
        grant_ttl_ms: None,
        reason: None,
    };
    let approval_job = api
        .submit_approval_response(
            &alice(),
            "approval-session",
            &pending.interaction_id,
            response,
        )
        .await
        .expect("approval job");
    assert_eq!(approval_job.kind, JobKind::ApprovalResponse);
    assert!(matches!(
        api.submit_approval_response(
            &bob(),
            "approval-session",
            &pending.interaction_id,
            ApprovalResponse {
                approval_id: pending.interaction_id.clone(),
                nonce: pending.nonce.clone(),
                args_hash: pending.args_hash.clone(),
                action: ApprovalAction::Approve,
                arguments: None,
                grant_scope: None,
                grant_ttl_ms: None,
                reason: None,
            },
        )
        .await,
        Err(ServiceError::OwnershipDenied(_))
    ));

    let question = session
        .ask_question(QuestionRequest::new("Which environment?"))
        .await
        .expect("question");
    let cancel_job = api
        .submit_cancel(&alice(), "approval-session", &question.interaction_id)
        .await
        .expect("cancel job");
    assert_eq!(cancel_job.kind, JobKind::Cancel);

    let identity = ExecutionIdentity {
        session_id: "approval-session".into(),
        submission_id: "sub-unknown".into(),
        attempt_id: "attempt-unknown".into(),
        tool_call_index: 0,
        call_id: "old-call".into(),
    };
    let mut unknown = ToolExecution::proposed(&identity, "write_file", "args-hash", 1_000);
    unknown.state = ToolExecutionState::Started;
    unknown.started_at_ms = Some(1_000);
    unknown.updated_at_ms = 1_000;
    runtime_store
        .insert_execution(unknown.clone())
        .await
        .expect("insert started execution");
    let reconcile_request = ReconcileRequest {
        execution_id: unknown.execution_id.clone(),
        outcome: ReconcileOutcome::Committed,
        result_summary: Some(json!({"content": "reconciled"})),
        reason: "manual verification".into(),
        actor: Principal::default(),
    };
    assert!(matches!(
        api.submit_reconcile(&bob(), "approval-session", reconcile_request.clone())
            .await,
        Err(ServiceError::OwnershipDenied(_))
    ));
    let reconcile_job = api
        .submit_reconcile(&alice(), "approval-session", reconcile_request)
        .await
        .expect("reconcile job");
    assert_eq!(reconcile_job.kind, JobKind::Reconcile);

    let worker = ServiceWorker::new(
        "worker-1",
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock,
        sessions.clone(),
    );
    let processed = worker.process_available(10).await.expect("process jobs");
    assert_eq!(processed.len(), 3);
    assert!(
        processed
            .iter()
            .all(|job| job.status == JobStatus::Completed)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1, "approved tool runs once");
    assert!(session.pending().await.expect("pending").is_empty());
    let cancelled = runtime_store
        .get_question(&question.interaction_id)
        .await
        .expect("get question")
        .expect("question");
    assert_eq!(cancelled.status, nano_runtime::QuestionStatus::Cancelled);
    let reconciled = runtime_store
        .get_execution(&unknown.execution_id)
        .await
        .expect("get execution")
        .expect("execution");
    assert_eq!(reconciled.state, ToolExecutionState::Reconciled);
    assert_eq!(reconciled.decision_origin.as_deref(), Some("alice"));
    let state = session.state().await.expect("state");
    assert!(state.messages.iter().any(|record| {
        matches!(&record.message, Message::Assistant { content, .. } if content == "done")
    }));
}

struct FakeSandboxProvisioner;

#[async_trait]
impl EnvironmentProvisioner for FakeSandboxProvisioner {
    fn name(&self) -> &str {
        "fake-sandbox"
    }

    fn isolation_boundary(&self) -> IsolationBoundary {
        IsolationBoundary::Sandbox
    }

    async fn provision(&self, environment: &mut Environment) -> nano_types::Result<()> {
        environment.begin_provision(self.name())?;
        environment.mark_ready(self.isolation_boundary())
    }

    async fn stop(&self, environment: &mut Environment) -> nano_types::Result<()> {
        environment.begin_stop()?;
        environment.mark_stopped()
    }
}

async fn environment_lifecycle_scenario(store: Arc<dyn ServiceStore>, clock: Arc<ManualClock>) {
    let manager = EnvironmentManager::with_provisioner(
        Arc::clone(&store),
        clock.clone(),
        Arc::new(FakeSandboxProvisioner),
    );
    let managed = manager
        .create_owned_environment(alice(), RuntimeProfile::for_sandbox("alpine:3.20"))
        .await
        .expect("create environment");
    let id = managed.environment_id().to_owned();
    assert_eq!(managed.state(), EnvironmentState::Unprovisioned);
    assert_eq!(managed.profile_hash().len(), 64);
    assert_eq!(
        managed.owner.as_ref().map(|owner| owner.id.as_str()),
        Some("alice")
    );
    assert!(manager.require_sandbox_ready(&id).await.is_err());
    assert!(matches!(
        manager.assign_owner(&id, bob()).await,
        Err(ServiceError::OwnershipDenied(_))
    ));
    assert!(matches!(
        manager.acquire_lease(&id, "worker-1", 100).await.map(|env| env.lease_owner),
        Ok(Some(owner)) if owner == "worker-1"
    ));
    let conflict = manager
        .acquire_lease(&id, "worker-2", 100)
        .await
        .expect_err("active lease conflict");
    assert!(matches!(
        conflict,
        ServiceError::EnvironmentLeaseConflict(_)
    ));
    clock.advance(101);
    let reclaimed = manager
        .acquire_lease(&id, "worker-2", 100)
        .await
        .expect("expired lease reclaimed");
    assert_eq!(reclaimed.lease_owner.as_deref(), Some("worker-2"));
    let released = manager
        .release_lease(&id, "worker-2")
        .await
        .expect("release");
    assert!(released.lease_owner.is_none());

    let ready = manager
        .provision_environment(&id, "worker-1", 500)
        .await
        .expect("provision");
    assert_eq!(ready.state(), EnvironmentState::Ready);
    assert_eq!(ready.isolation(), IsolationBoundary::Sandbox);
    assert_eq!(ready.lease_owner.as_deref(), Some("worker-1"));
    let sandbox = manager
        .require_sandbox_ready(&id)
        .await
        .expect("ready sandbox");
    assert!(sandbox.is_isolated());
    let stopped = manager
        .stop_environment(&id, "worker-1", 500)
        .await
        .expect("stop");
    assert_eq!(stopped.state(), EnvironmentState::Stopped);
    assert_eq!(stopped.isolation(), IsolationBoundary::None);
    assert!(manager.require_sandbox_ready(&id).await.is_err());
    let listed = manager.list_environments().await.expect("list");
    assert!(listed.iter().any(|env| env.environment_id() == id));
}

#[tokio::test]
async fn memory_environment_lifecycle_and_sandbox_readiness() {
    let store = Arc::new(MemoryServiceStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    environment_lifecycle_scenario(store, clock).await;

    // The memory provisioner is explicitly non-isolating even after ready.
    let store = Arc::new(MemoryServiceStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    let manager = EnvironmentManager::new(store, clock);
    let managed = manager
        .create_owned_environment(alice(), RuntimeProfile::new())
        .await
        .expect("create");
    let ready = manager
        .provision_environment(managed.environment_id(), "worker", 500)
        .await
        .expect("provision");
    assert_eq!(ready.state(), EnvironmentState::Ready);
    assert_eq!(ready.isolation(), IsolationBoundary::None);
    assert!(
        manager
            .require_sandbox_ready(managed.environment_id())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn postgres_environment_lifecycle_persists_when_configured() {
    let Some(url) = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok() else {
        return;
    };
    let store = Arc::new(PostgresServiceStore::connect(&url).await.expect("postgres"));
    let clock = Arc::new(ManualClock::new(1_000));
    environment_lifecycle_scenario(store, clock).await;
}

#[tokio::test]
async fn api_environment_jobs_enforce_ownership_and_provision_through_worker() {
    let clock = Arc::new(ManualClock::new(1_000));
    let service_store = Arc::new(MemoryServiceStore::new());
    let environments = Arc::new(EnvironmentManager::with_provisioner(
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
        Arc::new(FakeSandboxProvisioner),
    ));
    let (sessions, _) = turn_sessions(clock.clone());
    let api = ServiceApi::new(
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
    )
    .with_environments(Arc::clone(&environments));
    let managed = api
        .create_environment(&alice(), RuntimeProfile::for_sandbox("alpine:3.20"))
        .await
        .expect("create env");
    let id = managed.environment_id().to_owned();
    assert_eq!(
        api.list_environments(&alice())
            .await
            .expect("alice envs")
            .len(),
        1
    );
    assert!(
        api.list_environments(&bob())
            .await
            .expect("bob envs")
            .is_empty()
    );
    assert!(matches!(
        api.submit_environment_provision(&bob(), &id).await,
        Err(ServiceError::OwnershipDenied(_))
    ));
    let provision_job = api
        .submit_environment_provision(&alice(), &id)
        .await
        .expect("provision job");
    assert_eq!(provision_job.kind, JobKind::EnvironmentProvision);
    assert!(matches!(
        &provision_job.request,
        JobRequest::EnvironmentProvision { environment_id } if environment_id == &id
    ));
    let worker = ServiceWorker::new(
        "worker-env",
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock,
        sessions,
    )
    .with_environments(Arc::clone(&environments));
    let provisioned = worker
        .process_next_job()
        .await
        .expect("process provision")
        .expect("provision job");
    assert_eq!(provisioned.status, JobStatus::Completed);
    let environment = environments.get_environment(&id).await.expect("env");
    assert_eq!(environment.state(), EnvironmentState::Ready);
    assert!(environment.is_isolated());

    let stop_job = api
        .submit_environment_stop(&alice(), &id)
        .await
        .expect("stop job");
    assert_eq!(stop_job.kind, JobKind::EnvironmentStop);
    let stopped = worker
        .process_next_job()
        .await
        .expect("process stop")
        .expect("stop job");
    assert_eq!(stopped.status, JobStatus::Completed);
    let environment = environments.get_environment(&id).await.expect("env");
    assert_eq!(environment.state(), EnvironmentState::Stopped);
    assert_eq!(
        environment.owner.as_ref().map(|owner| owner.id.as_str()),
        Some("alice")
    );
    assert!(environments.require_sandbox_ready(&id).await.is_err());
}

#[tokio::test]
async fn worker_handles_requeued_turn_after_expired_lease() {
    let clock = Arc::new(ManualClock::new(1_000));
    let service_store = Arc::new(MemoryServiceStore::new());
    let (sessions, _) = turn_sessions(clock.clone());
    let api = ServiceApi::new(
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
    );
    api.assign_session_owner("crash-session", alice())
        .await
        .expect("owner");
    let job = api
        .submit_turn(&alice(), "crash-session", "run once")
        .await
        .expect("turn");
    let crashed = service_store
        .claim_job("dead-worker", 100, 1_000)
        .await
        .expect("claim")
        .expect("job");
    assert_eq!(crashed.fencing_token, 1);
    // Simulate the first worker crashing before completion; lease expires.
    clock.advance(101);
    let worker = ServiceWorker::new(
        "worker-recovery",
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
        sessions.clone(),
    );
    let processed = worker
        .process_next_job()
        .await
        .expect("process")
        .expect("job");
    assert_eq!(processed.job_id, job.job_id);
    assert_eq!(processed.fencing_token, 2);
    assert_eq!(processed.attempts, 2);
    assert_eq!(processed.status, JobStatus::Completed);
    let stale = service_store
        .complete_job(&job.job_id, 1, json!({"from": "dead"}), clock.now_ms())
        .await
        .expect_err("dead worker fenced");
    assert!(matches!(stale, ServiceError::StaleLease { .. }));
    let state = sessions.open("crash-session").state().await.expect("state");
    assert!(state.messages.iter().any(|record| {
        matches!(&record.message, Message::Assistant { content, .. } if content == "pong")
    }));
}

#[allow(dead_code)]
fn _assert_job_result_template() -> Value {
    json!({"ok": true})
}
