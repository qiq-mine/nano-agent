//! Service API/worker separation, leased jobs with fencing, ownership, and environments.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use nano_prebuilt::{FnModel, FnTool, Message, ToolCall, ToolRegistry};
use nano_runtime::{
    ApprovalAction, ApprovalResponse, Clock, Environment, EnvironmentProvisioner, EnvironmentState,
    ExecutionIdentity, ExecutionStore, IsolationBoundary, ManualClock, MemoryExecutionStore,
    PolicyEngine, PolicyRule, PolicyRuleDecision, Principal, PrincipalKind, QuestionRequest,
    ReconcileOutcome, ReconcileRequest, RuntimeProfile, SessionManager, ToolExecution,
    ToolExecutionState, TurnIdentity, create_deep_agent,
};
use nano_service::{
    EnvironmentManager, Job, JobKind, JobRequest, JobStatus, MemoryServiceStore,
    PostgresServiceStore, ServiceApi, ServiceError, ServiceStore, ServiceWorker,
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

async fn create_postgres_test_schema(base_url: &str) -> (String, String) {
    let schema = format!("nano_svc_{}", unique_suffix());
    let (client, connection) = tokio_postgres::connect(base_url, tokio_postgres::NoTls)
        .await
        .expect("connect postgres admin");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .batch_execute(&format!("CREATE SCHEMA \"{schema}\""))
        .await
        .expect("create service test schema");
    let separator = if base_url.contains('?') { '&' } else { '?' };
    let url = format!("{base_url}{separator}options=-csearch_path%3D{schema}");
    (schema, url)
}

async fn drop_postgres_test_schema(base_url: &str, schema: &str) {
    let (client, connection) = tokio_postgres::connect(base_url, tokio_postgres::NoTls)
        .await
        .expect("connect postgres admin");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let _ = client
        .batch_execute(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .await;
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
    let Some(base_url) = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok() else {
        return;
    };
    let (schema, url) = create_postgres_test_schema(&base_url).await;
    let store = Arc::new(PostgresServiceStore::connect(&url).await.expect("postgres"));
    let clock = Arc::new(ManualClock::new(1_000));
    lease_fencing_and_retry_scenario(store, clock).await;
    drop_postgres_test_schema(&base_url, &schema).await;
}

fn turn_sessions(clock: Arc<ManualClock>) -> (SessionManager, Arc<MemoryExecutionStore>) {
    let store = Arc::new(MemoryExecutionStore::new());
    let model = FnModel::new(|_messages: &[Message]| Ok(Message::assistant("pong")));
    let agent = create_deep_agent(Arc::new(model))
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .clock(clock)
        .compile()
        .expect("compile");
    (SessionManager::new(agent, None), store)
}

fn counting_turn_sessions(
    clock: Arc<ManualClock>,
    calls: Arc<AtomicUsize>,
) -> (SessionManager, Arc<MemoryExecutionStore>) {
    let store = Arc::new(MemoryExecutionStore::new());
    let model = FnModel::new(move |_messages: &[Message]| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(Message::assistant("pong"))
    });
    let agent = create_deep_agent(Arc::new(model))
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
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
        .atomic_backend(
            Arc::clone(&runtime_store) as Arc<dyn ExecutionStore>,
            runtime_store.checkpoint_reader(),
        )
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

async fn idempotent_turn_scenario(
    store: Arc<dyn ServiceStore>,
    clock: Arc<ManualClock>,
    reopen_url: Option<&str>,
) {
    let suffix = unique_suffix();
    let session_id = format!("idem-session-{suffix}");
    let key1 = format!("key-1-{suffix}");
    let key2 = format!("key-2-{suffix}");
    let key3 = format!("key-3-{suffix}");
    let explicit_run = format!("run-explicit-{suffix}");
    let api = ServiceApi::new(Arc::clone(&store), clock.clone());
    api.assign_session_owner(&session_id, alice())
        .await
        .expect("owner");

    let job1 = api
        .submit_turn_with_identity(&alice(), &session_id, "hello", Some(&key1), None)
        .await
        .expect("submit key1");
    assert_eq!(job1.status, JobStatus::Queued);
    assert_eq!(job1.kind, JobKind::Turn);
    assert!(job1.run_id.as_deref().unwrap().starts_with("run-"));
    assert_eq!(job1.idempotency_key.as_deref(), Some(key1.as_str()));
    match &job1.request {
        JobRequest::Turn {
            run_id,
            idempotency_key,
            ..
        } => {
            assert_eq!(run_id.as_deref(), job1.run_id.as_deref());
            assert_eq!(idempotency_key.as_deref(), Some(key1.as_str()));
        }
        other => panic!("unexpected request: {other:?}"),
    }

    let repeat = api
        .submit_turn_with_identity(&alice(), &session_id, "hello", Some(&key1), None)
        .await
        .expect("same key retry");
    assert_eq!(repeat.job_id, job1.job_id);
    assert_eq!(repeat.run_id, job1.run_id);

    let conflict = api
        .submit_turn_with_identity(&alice(), &session_id, "changed", Some(&key1), None)
        .await
        .expect_err("key reuse with different payload");
    assert!(matches!(conflict, ServiceError::IdempotencyConflict(_)));

    let job2 = api
        .submit_turn_with_identity(&alice(), &session_id, "hello", Some(&key2), None)
        .await
        .expect("different key");
    assert_ne!(job2.job_id, job1.job_id);
    assert_ne!(job2.run_id, job1.run_id);

    let run_conflict = api
        .submit_turn_with_identity(
            &alice(),
            &session_id,
            "other",
            Some(&key3),
            job1.run_id.as_deref(),
        )
        .await
        .expect_err("run id reuse by a different key");
    assert!(matches!(run_conflict, ServiceError::RunConflict(_)));

    let explicit = api
        .submit_turn_with_identity(&alice(), &session_id, "explicit", None, Some(&explicit_run))
        .await
        .expect("explicit run");
    assert_eq!(explicit.run_id.as_deref(), Some(explicit_run.as_str()));
    let explicit_repeat = api
        .submit_turn_with_identity(&alice(), &session_id, "explicit", None, Some(&explicit_run))
        .await
        .expect("explicit run retry");
    assert_eq!(explicit_repeat.job_id, explicit.job_id);
    let explicit_conflict = api
        .submit_turn_with_identity(&alice(), &session_id, "changed", None, Some(&explicit_run))
        .await
        .expect_err("explicit run payload conflict");
    assert!(matches!(explicit_conflict, ServiceError::RunConflict(_)));

    let jobs = api
        .list_session_jobs(&alice(), &session_id)
        .await
        .expect("session jobs");
    assert_eq!(jobs.len(), 3, "only distinct submissions create jobs");
    assert_eq!(
        api.submit_turn_idempotent(&alice(), &session_id, "hello", &key1)
            .await
            .expect("convenience retry")
            .job_id,
        job1.job_id
    );

    let sessions = turn_sessions(clock.clone()).0;
    let worker = ServiceWorker::new("worker-idem", Arc::clone(&store), clock.clone(), sessions);
    let processed = worker.process_available(10).await.expect("process jobs");
    assert_eq!(processed.len(), 3);
    let completed = store
        .get_job(&job1.job_id)
        .await
        .expect("get job")
        .expect("job");
    assert_eq!(completed.status, JobStatus::Completed);
    let result = completed.result.clone().expect("job result");
    assert_eq!(result["run_id"], job1.run_id.clone().expect("run id"));
    assert_eq!(
        result["submission_id"],
        job1.run_id.clone().expect("run id")
    );

    let after_completion = api
        .submit_turn_with_identity(&alice(), &session_id, "hello", Some(&key1), None)
        .await
        .expect("completed retry");
    assert_eq!(after_completion.job_id, job1.job_id);
    assert_eq!(after_completion.status, JobStatus::Completed);
    assert_eq!(
        api.list_session_jobs(&alice(), &session_id)
            .await
            .expect("jobs")
            .len(),
        3
    );

    if let Some(url) = reopen_url {
        let reopened_store = Arc::new(
            PostgresServiceStore::connect(url)
                .await
                .expect("reopen postgres"),
        );
        let reopened_api =
            ServiceApi::new(Arc::clone(&reopened_store) as Arc<dyn ServiceStore>, clock);
        let persisted = reopened_api
            .submit_turn_with_identity(&alice(), &session_id, "hello", Some(&key1), None)
            .await
            .expect("postgres restart retry");
        assert_eq!(persisted.job_id, job1.job_id);
        assert_eq!(persisted.status, JobStatus::Completed);
        assert_eq!(persisted.result, completed.result);
        let persisted_conflict = reopened_api
            .submit_turn_with_identity(&alice(), &session_id, "changed", Some(&key1), None)
            .await
            .expect_err("postgres restart conflict");
        assert!(matches!(
            persisted_conflict,
            ServiceError::IdempotencyConflict(_)
        ));
    }
}

#[tokio::test]
async fn memory_idempotent_turn_submission_returns_same_job_and_run() {
    let store = Arc::new(MemoryServiceStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    idempotent_turn_scenario(store, clock, None).await;
}

#[tokio::test]
async fn postgres_idempotent_turn_submission_survives_restart_when_configured() {
    let Some(base_url) = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok() else {
        return;
    };
    let (schema, url) = create_postgres_test_schema(&base_url).await;
    let store = Arc::new(PostgresServiceStore::connect(&url).await.expect("postgres"));
    let clock = Arc::new(ManualClock::new(1_000));
    idempotent_turn_scenario(store, clock, Some(&url)).await;
    drop_postgres_test_schema(&base_url, &schema).await;
}

#[tokio::test]
async fn worker_retry_reuses_run_identity_without_rerunning_committed_turn() {
    let clock = Arc::new(ManualClock::new(1_000));
    let calls = Arc::new(AtomicUsize::new(0));
    let service_store = Arc::new(MemoryServiceStore::new());
    let (sessions, _) = counting_turn_sessions(clock.clone(), Arc::clone(&calls));
    let api = ServiceApi::new(
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
    );
    api.assign_session_owner("retry-session", alice())
        .await
        .expect("owner");
    let job = api
        .submit_turn_with_identity(&alice(), "retry-session", "once", Some("retry-key"), None)
        .await
        .expect("job");
    let claimed = service_store
        .claim_job("dead-worker", 100, 1_000)
        .await
        .expect("claim")
        .expect("job");
    assert_eq!(claimed.job_id, job.job_id);
    let run_id = job.run_id.clone().expect("run id");
    let state = sessions
        .open("retry-session")
        .send_with_identity(
            "once",
            TurnIdentity::new()
                .with_run_id(run_id.clone())
                .with_idempotency_key("retry-key"),
        )
        .await
        .expect("simulated committed turn");
    assert_eq!(state.run_id, run_id);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    clock.advance(101);
    let worker = ServiceWorker::new(
        "worker-recovery",
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock,
        sessions.clone(),
    );
    let completed = worker
        .process_next_job()
        .await
        .expect("process")
        .expect("job");
    assert_eq!(completed.job_id, job.job_id);
    assert_eq!(completed.status, JobStatus::Completed);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "job retry must reuse the committed run identity"
    );
    let result = completed.result.expect("result");
    assert_eq!(result["run_id"], run_id);
    assert_eq!(result["submission_id"], run_id);
}

#[tokio::test]
async fn legacy_submit_turn_uses_fresh_run_ids_equal_to_submission_ids() {
    let clock = Arc::new(ManualClock::new(1_000));
    let service_store = Arc::new(MemoryServiceStore::new());
    let (sessions, _) = turn_sessions(clock.clone());
    let api = ServiceApi::new(
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
    );
    api.assign_session_owner("legacy-turn", alice())
        .await
        .expect("owner");

    let first = api
        .submit_turn(&alice(), "legacy-turn", "same text")
        .await
        .expect("first legacy turn");
    let second = api
        .submit_turn(&alice(), "legacy-turn", "same text")
        .await
        .expect("second legacy turn");
    assert_ne!(first.job_id, second.job_id);
    let first_run = first.run_id.clone().expect("first run");
    let second_run = second.run_id.clone().expect("second run");
    assert!(first_run.starts_with("sub-"));
    assert!(second_run.starts_with("sub-"));
    assert_ne!(first_run, second_run);
    assert!(first.idempotency_key.is_none());
    assert!(second.idempotency_key.is_none());
    match &first.request {
        JobRequest::Turn {
            run_id,
            idempotency_key,
            ..
        } => {
            assert_eq!(run_id.as_deref(), Some(first_run.as_str()));
            assert!(idempotency_key.is_none());
        }
        other => panic!("unexpected request: {other:?}"),
    }

    let worker = ServiceWorker::new(
        "worker-legacy",
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock,
        sessions,
    );
    let processed = worker.process_available(10).await.expect("process legacy");
    assert_eq!(processed.len(), 2);
    for job in [&first, &second] {
        let completed = service_store
            .get_job(&job.job_id)
            .await
            .expect("get job")
            .expect("job");
        let result = completed.result.expect("result");
        assert_eq!(result["run_id"], job.run_id.clone().expect("run id"));
        assert_eq!(result["submission_id"], job.run_id.clone().expect("run id"));
    }
}

#[test]
fn legacy_turn_job_json_defaults_optional_identity_fields() {
    let request: JobRequest = serde_json::from_value(json!({
        "type": "turn",
        "session_id": "s-legacy",
        "text": "hi"
    }))
    .expect("legacy request");
    match &request {
        JobRequest::Turn {
            run_id,
            idempotency_key,
            ..
        } => {
            assert!(run_id.is_none());
            assert!(idempotency_key.is_none());
        }
        other => panic!("unexpected request: {other:?}"),
    }
    let job: Job = serde_json::from_value(json!({
        "job_id": "job-legacy",
        "kind": "turn",
        "request": {
            "type": "turn",
            "session_id": "s-legacy",
            "text": "hi"
        },
        "owner": alice(),
        "status": "queued",
        "attempts": 0,
        "fencing_token": 0,
        "created_at_ms": 1,
        "updated_at_ms": 1
    }))
    .expect("legacy job");
    assert_eq!(job.job_id, "job-legacy");
    assert!(job.run_id.is_none());
    assert!(job.idempotency_key.is_none());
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
    let Some(base_url) = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok() else {
        return;
    };
    let (schema, url) = create_postgres_test_schema(&base_url).await;
    let store = Arc::new(PostgresServiceStore::connect(&url).await.expect("postgres"));
    let clock = Arc::new(ManualClock::new(1_000));
    environment_lifecycle_scenario(store, clock).await;
    drop_postgres_test_schema(&base_url, &schema).await;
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

async fn session_write_scheduling_scenario(store: Arc<dyn ServiceStore>, clock: Arc<ManualClock>) {
    let suffix = unique_suffix();
    let session_a = format!("schedule-a-{suffix}");
    let session_b = format!("schedule-b-{suffix}");
    let api = ServiceApi::new(Arc::clone(&store), clock);
    api.assign_session_owner(&session_a, alice())
        .await
        .expect("owner a");
    api.assign_session_owner(&session_b, alice())
        .await
        .expect("owner b");

    let a1 = api
        .submit_turn(&alice(), &session_a, "a1")
        .await
        .expect("a1");
    let a2 = api
        .submit_turn(&alice(), &session_a, "a2")
        .await
        .expect("a2");
    let b1 = api
        .submit_turn(&alice(), &session_b, "b1")
        .await
        .expect("b1");
    let listed = api
        .list_session_jobs(&alice(), &session_a)
        .await
        .expect("list a");
    assert_eq!(
        listed
            .iter()
            .map(|job| job.job_id.clone())
            .collect::<Vec<_>>(),
        vec![a1.job_id.clone(), a2.job_id.clone()],
        "same-session jobs keep enqueue order even with identical timestamps"
    );

    let claimed_a1 = store
        .claim_job("worker-a", 100, 1_000)
        .await
        .expect("claim a1")
        .expect("a1 available");
    assert_eq!(claimed_a1.job_id, a1.job_id);
    let claimed_b1 = store
        .claim_job("worker-b", 100, 1_000)
        .await
        .expect("claim b1")
        .expect("cross-session job must remain claimable");
    assert_eq!(claimed_b1.job_id, b1.job_id);
    assert!(
        store
            .claim_job("worker-c", 100, 1_000)
            .await
            .expect("claim while session busy")
            .is_none(),
        "second write turn of a busy session must stay queued"
    );
    store
        .complete_job(&b1.job_id, 1, json!({"ok": "b1"}), 1_005)
        .await
        .expect("complete b1");

    store
        .complete_job(&a1.job_id, 1, json!({"ok": "a1"}), 1_010)
        .await
        .expect("complete a1");
    let claimed_a2 = store
        .claim_job("worker-c", 100, 1_010)
        .await
        .expect("claim a2 after release")
        .expect("a2 available after a1 completed");
    assert_eq!(claimed_a2.job_id, a2.job_id);
    store
        .complete_job(&a2.job_id, 1, json!({"ok": "a2"}), 1_020)
        .await
        .expect("complete a2");

    // Retryable failure requeues the same head job and still blocks later
    // same-session turns until it finishes.
    let a3 = api
        .submit_turn(&alice(), &session_a, "a3")
        .await
        .expect("a3");
    let a4 = api
        .submit_turn(&alice(), &session_a, "a4")
        .await
        .expect("a4");
    let claimed_a3 = store
        .claim_job("worker-a", 100, 1_100)
        .await
        .expect("claim a3")
        .expect("a3");
    assert_eq!(claimed_a3.job_id, a3.job_id);
    let cancel = api
        .submit_cancel(&alice(), &session_a, "pending-interaction")
        .await
        .expect("cancel job");
    let claimed_cancel = store
        .claim_job("worker-b", 100, 1_105)
        .await
        .expect("claim cancel")
        .expect("non-write cancel is not blocked by an active turn");
    assert_eq!(claimed_cancel.job_id, cancel.job_id);
    store
        .complete_job(&cancel.job_id, 1, json!({"cancelled": true}), 1_106)
        .await
        .expect("complete cancel");
    assert!(
        store
            .claim_job("worker-c", 100, 1_107)
            .await
            .expect("claim a4 while a3 active")
            .is_none()
    );
    let requeued = store
        .fail_job(&a3.job_id, 1, "transient".into(), true, 1_110)
        .await
        .expect("requeue a3");
    assert_eq!(requeued.status, JobStatus::Queued);
    let reclaimed_a3 = store
        .claim_job("worker-b", 100, 1_120)
        .await
        .expect("reclaim a3")
        .expect("head retry");
    assert_eq!(reclaimed_a3.job_id, a3.job_id);
    assert_eq!(reclaimed_a3.fencing_token, 2);
    assert!(
        store
            .claim_job("worker-c", 100, 1_121)
            .await
            .expect("claim a4 while a3 retry active")
            .is_none()
    );
    store
        .complete_job(&a3.job_id, 2, json!({"ok": "a3"}), 1_130)
        .await
        .expect("complete a3 retry");
    let claimed_a4 = store
        .claim_job("worker-c", 100, 1_131)
        .await
        .expect("claim a4")
        .expect("a4 after retry completes");
    assert_eq!(claimed_a4.job_id, a4.job_id);
    store
        .complete_job(&a4.job_id, 1, json!({"ok": "a4"}), 1_140)
        .await
        .expect("complete a4");

    // Expired leases are reclaimable and remain ahead of later same-session
    // queued turns.
    let a5 = api
        .submit_turn(&alice(), &session_a, "a5")
        .await
        .expect("a5");
    let a6 = api
        .submit_turn(&alice(), &session_a, "a6")
        .await
        .expect("a6");
    let claimed_a5 = store
        .claim_job("worker-a", 100, 1_200)
        .await
        .expect("claim a5")
        .expect("a5");
    assert_eq!(claimed_a5.job_id, a5.job_id);
    let reclaimed_a5 = store
        .claim_job("worker-b", 100, 1_301)
        .await
        .expect("reclaim expired a5")
        .expect("expired head lease");
    assert_eq!(reclaimed_a5.job_id, a5.job_id);
    assert_eq!(reclaimed_a5.fencing_token, 2);
    store
        .complete_job(&a5.job_id, 2, json!({"ok": "a5"}), 1_310)
        .await
        .expect("complete reclaimed a5");
    let claimed_a6 = store
        .claim_job("worker-c", 100, 1_311)
        .await
        .expect("claim a6")
        .expect("a6");
    assert_eq!(claimed_a6.job_id, a6.job_id);
    store
        .complete_job(&a6.job_id, 1, json!({"ok": "a6"}), 1_320)
        .await
        .expect("complete a6");
}

#[tokio::test]
async fn memory_same_session_turns_are_single_flight_and_ordered() {
    let store = Arc::new(MemoryServiceStore::new());
    let clock = Arc::new(ManualClock::new(1_000));
    session_write_scheduling_scenario(store, clock).await;
}

#[tokio::test]
async fn postgres_same_session_turns_are_single_flight_and_ordered() {
    let Some(base_url) = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok() else {
        return;
    };
    let (schema, url) = create_postgres_test_schema(&base_url).await;
    let store = Arc::new(PostgresServiceStore::connect(&url).await.expect("postgres"));
    let clock = Arc::new(ManualClock::new(1_000));
    session_write_scheduling_scenario(store, clock).await;
    drop_postgres_test_schema(&base_url, &schema).await;
}

fn concurrency_turn_sessions(
    clock: Arc<ManualClock>,
    active: Arc<AtomicUsize>,
    max_active: Arc<AtomicUsize>,
    seen_user_counts: Arc<std::sync::Mutex<Vec<usize>>>,
) -> (SessionManager, Arc<MemoryExecutionStore>) {
    let store = Arc::new(MemoryExecutionStore::new());
    let model = FnModel::new(move |messages: &[Message]| {
        let current = active.fetch_add(1, Ordering::SeqCst) + 1;
        max_active.fetch_max(current, Ordering::SeqCst);
        let user_count = messages
            .iter()
            .filter(|message| matches!(message, Message::User { .. }))
            .count();
        seen_user_counts
            .lock()
            .expect("seen users lock")
            .push(user_count);
        let last_user = messages
            .iter()
            .rev()
            .find_map(|message| match message {
                Message::User { content } => Some(content.clone()),
                _ => None,
            })
            .unwrap_or_default();
        std::thread::sleep(std::time::Duration::from_millis(60));
        active.fetch_sub(1, Ordering::SeqCst);
        Ok(Message::assistant(format!("reply:{last_user}")))
    });
    let agent = create_deep_agent(Arc::new(model))
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .clock(clock)
        .compile()
        .expect("compile");
    (SessionManager::new(agent, None), store)
}

async fn drain_jobs_with_workers(
    store: Arc<dyn ServiceStore>,
    clock: Arc<dyn Clock>,
    sessions: SessionManager,
    worker_ids: &[&str],
) -> Vec<Job> {
    let mut handles = Vec::new();
    for worker_id in worker_ids {
        let worker = ServiceWorker::new(
            (*worker_id).to_owned(),
            Arc::clone(&store),
            Arc::clone(&clock),
            sessions.clone(),
        );
        handles.push(tokio::spawn(async move {
            let mut completed = Vec::new();
            loop {
                match worker.process_next_job().await {
                    Ok(Some(job)) => completed.push(job),
                    Ok(None) => break,
                    Err(error) => panic!("worker failed: {error}"),
                }
            }
            completed
        }));
    }
    let mut completed = Vec::new();
    for handle in handles {
        completed.extend(handle.await.expect("worker join"));
    }
    completed
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_same_session_turns_do_not_overlap_or_fork_checkpoint() {
    let clock = Arc::new(ManualClock::new(1_000));
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let seen_user_counts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (sessions, _) = concurrency_turn_sessions(
        clock.clone(),
        Arc::clone(&active),
        Arc::clone(&max_active),
        Arc::clone(&seen_user_counts),
    );
    let service_store = Arc::new(MemoryServiceStore::new());
    let api = ServiceApi::new(
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
    );
    api.assign_session_owner("ordered-session", alice())
        .await
        .expect("owner");

    // Enqueue concurrently; all submissions must be accepted and uniquely
    // queued, then executed one at a time in queue order.
    let mut handles = Vec::new();
    for index in 0..4 {
        let api = api.clone();
        handles.push(tokio::spawn(async move {
            api.submit_turn(&alice(), "ordered-session", format!("message-{index}"))
                .await
                .expect("concurrent enqueue")
        }));
    }
    let mut enqueued = Vec::new();
    for handle in handles {
        enqueued.push(handle.await.expect("enqueue join"));
    }
    let mut unique_ids: Vec<String> = enqueued.iter().map(|job| job.job_id.clone()).collect();
    unique_ids.sort();
    unique_ids.dedup();
    assert_eq!(unique_ids.len(), 4);
    let listed = api
        .list_session_jobs(&alice(), "ordered-session")
        .await
        .expect("listed jobs");
    let mut listed_ids: Vec<String> = listed.iter().map(|job| job.job_id.clone()).collect();
    listed_ids.sort();
    assert_eq!(listed_ids, unique_ids);
    let expected_texts: Vec<String> = listed
        .iter()
        .map(|job| match &job.request {
            JobRequest::Turn { text, .. } => text.clone(),
            other => panic!("unexpected request: {other:?}"),
        })
        .collect();

    let completed = drain_jobs_with_workers(
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock,
        sessions.clone(),
        &["worker-a", "worker-b", "worker-c"],
    )
    .await;
    assert_eq!(completed.len(), 4);
    assert_eq!(
        max_active.load(Ordering::SeqCst),
        1,
        "same-session write turns must never execute concurrently"
    );
    let counts = seen_user_counts.lock().expect("seen users lock").clone();
    assert_eq!(
        counts,
        vec![1, 2, 3, 4],
        "each turn must observe the previous committed checkpoint"
    );
    let state = sessions
        .open("ordered-session")
        .state()
        .await
        .expect("state");
    let transcript: Vec<(bool, String)> = state
        .messages
        .iter()
        .filter_map(|record| match &record.message {
            Message::User { content } => Some((true, content.clone())),
            Message::Assistant { content, .. } => Some((false, content.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(transcript.len(), 8);
    for (index, pair) in transcript.chunks(2).enumerate() {
        assert_eq!(
            pair.len(),
            2,
            "turn {index} must contain a user/assistant pair"
        );
        assert!(pair[0].0, "user message expected at turn {index}");
        assert_eq!(pair[1].1, format!("reply:{}", pair[0].1));
    }
    let texts: Vec<String> = transcript
        .iter()
        .filter(|(is_user, _)| *is_user)
        .map(|(_, content)| content.clone())
        .collect();
    assert_eq!(
        texts, expected_texts,
        "turns execute in durable enqueue order"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn different_sessions_execute_concurrently_without_global_lock() {
    let clock = Arc::new(ManualClock::new(1_000));
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let seen_user_counts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (sessions, _) = concurrency_turn_sessions(
        clock.clone(),
        Arc::clone(&active),
        Arc::clone(&max_active),
        Arc::clone(&seen_user_counts),
    );
    let service_store = Arc::new(MemoryServiceStore::new());
    let api = ServiceApi::new(
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
    );
    for session_id in ["cross-a", "cross-b"] {
        api.assign_session_owner(session_id, alice())
            .await
            .expect("owner");
        api.submit_turn(&alice(), session_id, format!("text-{session_id}"))
            .await
            .expect("submit");
    }
    let completed = drain_jobs_with_workers(
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock,
        sessions,
        &["worker-a", "worker-b"],
    )
    .await;
    assert_eq!(completed.len(), 2);
    assert!(
        max_active.load(Ordering::SeqCst) >= 2,
        "different sessions must be able to execute concurrently"
    );
}

#[tokio::test]
async fn postgres_service_store_upgrades_legacy_jobs_table_with_queue_order() {
    let Some(base_url) = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok() else {
        return;
    };
    let (schema, url) = create_postgres_test_schema(&base_url).await;
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .expect("connect schema");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .batch_execute(
            "CREATE TABLE nano_agent_jobs (
                job_id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at_ms BIGINT NOT NULL,
                lease_expires_at_ms BIGINT,
                payload TEXT NOT NULL
            )",
        )
        .await
        .expect("legacy jobs table");
    drop(client);
    let store = Arc::new(PostgresServiceStore::connect(&url).await.expect("upgrade"));
    let clock = Arc::new(ManualClock::new(1_000));
    session_write_scheduling_scenario(store, clock).await;
    drop_postgres_test_schema(&base_url, &schema).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_concurrent_claims_keep_same_session_single_flight() {
    let Some(base_url) = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok() else {
        return;
    };
    let (schema, url) = create_postgres_test_schema(&base_url).await;
    let store_a = Arc::new(PostgresServiceStore::connect(&url).await.expect("store a"));
    let store_b = Arc::new(PostgresServiceStore::connect(&url).await.expect("store b"));
    let clock = Arc::new(ManualClock::new(1_000));
    let api = ServiceApi::new(Arc::clone(&store_a) as Arc<dyn ServiceStore>, clock.clone());
    api.assign_session_owner("pg-serial-session", alice())
        .await
        .expect("owner");
    let first = api
        .submit_turn(&alice(), "pg-serial-session", "first")
        .await
        .expect("first");
    let second = api
        .submit_turn(&alice(), "pg-serial-session", "second")
        .await
        .expect("second");

    let claim_a = tokio::spawn({
        let store = Arc::clone(&store_a) as Arc<dyn ServiceStore>;
        async move { store.claim_job("pg-worker-a", 100, 1_000).await }
    });
    let claim_b = tokio::spawn({
        let store = Arc::clone(&store_b) as Arc<dyn ServiceStore>;
        async move { store.claim_job("pg-worker-b", 100, 1_000).await }
    });
    let claimed_a = claim_a.await.expect("join a").expect("claim a");
    let claimed_b = claim_b.await.expect("join b").expect("claim b");
    let mut claimed_ids: Vec<String> = [claimed_a, claimed_b]
        .into_iter()
        .flatten()
        .map(|job| job.job_id)
        .collect();
    assert_eq!(
        claimed_ids,
        vec![first.job_id.clone()],
        "only one same-session write turn may be leased"
    );
    claimed_ids.clear();

    let head = store_a
        .get_job(&first.job_id)
        .await
        .expect("get first")
        .expect("job");
    store_b
        .complete_job(
            &first.job_id,
            head.fencing_token,
            json!({"ok": true}),
            1_010,
        )
        .await
        .expect("complete first");
    let next = store_b
        .claim_job("pg-worker-b", 100, 1_010)
        .await
        .expect("claim second")
        .expect("second available");
    assert_eq!(next.job_id, second.job_id);
    store_a
        .complete_job(
            &second.job_id,
            next.fencing_token,
            json!({"ok": true}),
            1_020,
        )
        .await
        .expect("complete second");
    drop_postgres_test_schema(&base_url, &schema).await;
}

fn blocking_turn_sessions(
    clock: Arc<ManualClock>,
    started: Arc<tokio::sync::Semaphore>,
    release_rx: Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
    calls: Arc<AtomicUsize>,
) -> (SessionManager, Arc<MemoryExecutionStore>) {
    let store = Arc::new(MemoryExecutionStore::new());
    let model = FnModel::new(move |_messages: &[Message]| {
        calls.fetch_add(1, Ordering::SeqCst);
        started.add_permits(1);
        release_rx
            .lock()
            .expect("release receiver lock")
            .recv()
            .expect("release signal");
        Ok(Message::assistant("slow-done"))
    });
    let agent = create_deep_agent(Arc::new(model))
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .clock(clock)
        .compile()
        .expect("compile");
    (SessionManager::new(agent, None), store)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn worker_heartbeat_renews_default_ttl_lease_across_slow_model() {
    let clock = Arc::new(ManualClock::new(1_000));
    let started = Arc::new(tokio::sync::Semaphore::new(0));
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let (sessions, _) = blocking_turn_sessions(
        clock.clone(),
        Arc::clone(&started),
        Arc::new(std::sync::Mutex::new(release_rx)),
        Arc::clone(&calls),
    );
    let service_store = Arc::new(MemoryServiceStore::new());
    let api = ServiceApi::new(
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
    );
    api.assign_session_owner("heartbeat-session", alice())
        .await
        .expect("owner");
    let job = api
        .submit_turn(&alice(), "heartbeat-session", "slow")
        .await
        .expect("job");
    let worker = ServiceWorker::new(
        "heartbeat-worker",
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
        sessions,
    )
    .with_heartbeat_interval_ms(5);
    assert_eq!(
        worker.lease_ms(),
        nano_service::DEFAULT_WORKER_LEASE_MS,
        "test must exercise the default lease TTL"
    );
    let mut lost_rx = worker.subscribe_lease_lost();
    let worker_task = tokio::spawn(async move { worker.process_next_job().await });
    tokio::time::timeout(std::time::Duration::from_secs(2), started.acquire())
        .await
        .expect("model started")
        .expect("started permit")
        .forget();

    let initial = service_store
        .get_job(&job.job_id)
        .await
        .expect("get job")
        .expect("job");
    assert_eq!(
        initial.lease_expires_at_ms,
        Some(1_000 + nano_service::DEFAULT_WORKER_LEASE_MS)
    );

    // Jump past the default TTL. The wall-clock heartbeat must renew using
    // the controllable clock before another worker can reclaim the job.
    clock.advance(nano_service::DEFAULT_WORKER_LEASE_MS + 5_000);
    let expected_expiry = clock.now_ms() + nano_service::DEFAULT_WORKER_LEASE_MS;
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let current = service_store
                .get_job(&job.job_id)
                .await
                .expect("get job")
                .expect("job");
            if current.lease_expires_at_ms == Some(expected_expiry) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("heartbeat renewed lease at advanced clock");

    let duplicate = service_store
        .claim_job(
            "other-worker",
            nano_service::DEFAULT_WORKER_LEASE_MS,
            clock.now_ms(),
        )
        .await
        .expect("claim attempt");
    assert!(
        duplicate.is_none(),
        "heartbeat renewal must prevent duplicate claim across TTL"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        lost_rx.try_recv().is_err(),
        "healthy renewal must not notify loss"
    );

    release_tx.send(()).expect("release model");
    let completed = tokio::time::timeout(std::time::Duration::from_secs(2), worker_task)
        .await
        .expect("worker join")
        .expect("worker task")
        .expect("process")
        .expect("completed job");
    assert_eq!(completed.job_id, job.job_id);
    assert_eq!(completed.status, JobStatus::Completed);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        lost_rx.try_recv().is_err(),
        "heartbeat must stop cleanly before completion"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_worker_receives_lease_lost_and_cannot_complete() {
    let clock = Arc::new(ManualClock::new(1_000));
    let started = Arc::new(tokio::sync::Semaphore::new(0));
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let (sessions, _) = blocking_turn_sessions(
        clock.clone(),
        Arc::clone(&started),
        Arc::new(std::sync::Mutex::new(release_rx)),
        Arc::clone(&calls),
    );
    let service_store = Arc::new(MemoryServiceStore::new());
    let api = ServiceApi::new(
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
    );
    api.assign_session_owner("stale-session", alice())
        .await
        .expect("owner");
    let job = api
        .submit_turn(&alice(), "stale-session", "slow")
        .await
        .expect("job");
    let worker = ServiceWorker::new(
        "stale-worker",
        Arc::clone(&service_store) as Arc<dyn ServiceStore>,
        clock.clone(),
        sessions,
    )
    .with_lease_ms(100)
    .with_heartbeat_interval_ms(80);
    let mut lost_rx = worker.subscribe_lease_lost();
    let worker_task = tokio::spawn(async move { worker.process_next_job().await });
    tokio::time::timeout(std::time::Duration::from_secs(2), started.acquire())
        .await
        .expect("model started")
        .expect("started permit")
        .forget();

    let thief = service_store
        .claim_job("thief-worker", 100, 1_101)
        .await
        .expect("reclaim")
        .expect("expired lease is reclaimable");
    assert_eq!(thief.job_id, job.job_id);
    assert_eq!(thief.fencing_token, 2);
    clock.set(1_101);

    let lost = tokio::time::timeout(std::time::Duration::from_secs(2), lost_rx.recv())
        .await
        .expect("lease-lost notification")
        .expect("notification event");
    assert_eq!(lost.job_id, job.job_id);
    assert_eq!(lost.worker_id, "stale-worker");
    assert_eq!(lost.fencing_token, 1);
    assert!(lost.reason.contains("token 2"), "{}", lost.reason);

    let stale_renew = service_store
        .renew_job_lease(&job.job_id, 1, 100, 1_101)
        .await
        .expect_err("old fencing token cannot renew");
    assert!(matches!(
        stale_renew,
        ServiceError::StaleLease {
            presented: 1,
            current: 2,
            ..
        }
    ));

    release_tx.send(()).expect("release model");
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), worker_task)
        .await
        .expect("worker join")
        .expect("worker task");
    let error = result.expect_err("stale worker must not complete the job");
    assert!(matches!(
        error,
        ServiceError::StaleLease {
            presented: 1,
            current: 2,
            ..
        }
    ));
    let stored = service_store
        .get_job(&job.job_id)
        .await
        .expect("get job")
        .expect("job");
    assert_eq!(stored.status, JobStatus::Leased);
    assert_eq!(stored.fencing_token, 2);
    assert_eq!(stored.lease_owner.as_deref(), Some("thief-worker"));
    assert!(stored.result.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let completed = service_store
        .complete_job(&job.job_id, 2, json!({"ok": true}), 1_101)
        .await
        .expect("thief completes");
    assert_eq!(completed.status, JobStatus::Completed);
}
