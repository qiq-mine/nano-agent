//! Pending question interactions: CAS answers, expiry, cancellation, audit, persistence.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use nano_checkpoint::MemorySaver;
use nano_prebuilt::{FnModel, Message};
use nano_runtime::{
    AuditEventKind, Clock, ExecutionStore, ManualClock, MemoryExecutionStore, PendingInteraction,
    Principal, PrincipalKind, QuestionRequest, QuestionResponse, QuestionStatus, Session,
    SessionManager, SqliteExecutionStore, create_deep_agent,
};
use nano_types::ErrorCode;
use serde_json::json;

struct Setup {
    clock: Arc<ManualClock>,
    store: Arc<MemoryExecutionStore>,
    manager: SessionManager,
    principal: Principal,
}

fn setup() -> Setup {
    let clock = Arc::new(ManualClock::new(1_000));
    let store = Arc::new(MemoryExecutionStore::new());
    let principal = Principal {
        id: "app-user".into(),
        kind: PrincipalKind::User,
        display_name: Some("App User".into()),
    };
    let model = FnModel::new(|_messages: &[Message]| Ok(Message::assistant("ok")));
    let agent = create_deep_agent(Arc::new(model))
        .checkpointer(Arc::new(MemorySaver::new()))
        .execution_store(Arc::clone(&store) as Arc<_>)
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .principal(principal.clone())
        .compile()
        .expect("compile");
    let manager = SessionManager::new(agent, None);
    Setup {
        clock,
        store,
        manager,
        principal,
    }
}

#[tokio::test]
async fn question_lifecycle_is_one_shot_audited_and_session_bound() {
    let setup = setup();
    let session = setup.manager.create("s-question");
    let request = QuestionRequest::new("Which environment?")
        .with_options(vec!["dev".into(), "prod".into()])
        .allow_free_text(false)
        .with_context(json!({ "branch": "main" }));
    let question = session.ask_question(request).await.expect("ask");
    assert_eq!(question.kind, "question");
    assert_eq!(question.status, QuestionStatus::Pending);
    assert_eq!(question.session_id, "s-question");
    assert_eq!(question.created_at_ms, 1_000);
    assert!(question.expires_at_ms > question.created_at_ms);
    assert_eq!(question.options, vec!["dev", "prod"]);
    assert!(!question.allow_free_text);
    assert_eq!(question.context, Some(json!({ "branch": "main" })));

    // Two questions created at the same millisecond still get unique ids.
    let second = session
        .ask_question(QuestionRequest::new("Any notes?"))
        .await
        .expect("second ask");
    assert_ne!(question.interaction_id, second.interaction_id);

    // Existing approval-only API remains approval-only; unified list has questions.
    assert!(session.pending().await.expect("pending").is_empty());
    assert_eq!(
        session.pending_questions().await.expect("questions").len(),
        2
    );
    let interactions = session.pending_interactions().await.expect("interactions");
    assert_eq!(interactions.len(), 2);
    assert!(
        interactions
            .iter()
            .all(|interaction| matches!(interaction, PendingInteraction::Question(_)))
    );

    // Disallowed option and empty answer are rejected without consuming the question.
    for answer in ["staging", "  "] {
        let rejected = session
            .respond_question(
                &question.interaction_id,
                QuestionResponse {
                    question_id: question.interaction_id.clone(),
                    answer: answer.into(),
                },
            )
            .await
            .expect_err("reject invalid answer");
        assert_eq!(rejected.error_code(), ErrorCode::QuestionInvalid);
    }
    let still_pending = setup
        .store
        .get_question(&question.interaction_id)
        .await
        .expect("get")
        .expect("question");
    assert_eq!(still_pending.status, QuestionStatus::Pending);
    assert!(still_pending.answer.is_none());
    assert!(still_pending.answered_by.is_none());

    let answered = session
        .respond_question(
            &question.interaction_id,
            QuestionResponse {
                question_id: question.interaction_id.clone(),
                answer: "prod".into(),
            },
        )
        .await
        .expect("answer");
    assert_eq!(answered.status, QuestionStatus::Answered);
    assert_eq!(answered.answer.as_deref(), Some("prod"));
    assert_eq!(answered.answered_by, Some(setup.principal.clone()));
    assert_eq!(answered.answered_at_ms, Some(1_000));

    // One-shot CAS: a second answer fails and cannot overwrite the first.
    let duplicate = session
        .respond_question(
            &question.interaction_id,
            QuestionResponse {
                question_id: question.interaction_id.clone(),
                answer: "dev".into(),
            },
        )
        .await
        .expect_err("duplicate answer");
    assert_eq!(duplicate.error_code(), ErrorCode::QuestionInvalid);
    let persisted = setup
        .store
        .get_question(&question.interaction_id)
        .await
        .expect("get")
        .expect("question");
    assert_eq!(persisted.answer.as_deref(), Some("prod"));

    // Another session cannot answer or cancel this session's interactions.
    let other = setup.manager.create("s-other");
    let cross_answer = other
        .respond_question(
            &second.interaction_id,
            QuestionResponse {
                question_id: second.interaction_id.clone(),
                answer: "hijack".into(),
            },
        )
        .await
        .expect_err("cross-session answer");
    assert_eq!(cross_answer.error_code(), ErrorCode::QuestionInvalid);
    let cross_cancel = other
        .cancel_interaction(&second.interaction_id)
        .await
        .expect_err("cross-session cancel");
    assert_eq!(cross_cancel.error_code(), ErrorCode::QuestionInvalid);

    // Cancellation removes it from pending and prevents later answers.
    session
        .cancel_interaction(&second.interaction_id)
        .await
        .expect("cancel");
    assert!(
        session
            .pending_questions()
            .await
            .expect("pending")
            .is_empty()
    );
    let cancelled = session
        .respond_question(
            &second.interaction_id,
            QuestionResponse {
                question_id: second.interaction_id.clone(),
                answer: "late".into(),
            },
        )
        .await
        .expect_err("cancelled answer");
    assert_eq!(cancelled.error_code(), ErrorCode::QuestionInvalid);
    let cancelled_record = setup
        .store
        .get_question(&second.interaction_id)
        .await
        .expect("get")
        .expect("question");
    assert_eq!(cancelled_record.status, QuestionStatus::Cancelled);

    let audit = session.audit().await.expect("audit");
    let asked = audit
        .iter()
        .filter(|event| event.kind == AuditEventKind::QuestionAsked)
        .count();
    let answered_events = audit
        .iter()
        .filter(|event| event.kind == AuditEventKind::QuestionAnswered)
        .count();
    assert_eq!(asked, 2);
    assert_eq!(answered_events, 1);
    let answer_event = audit
        .iter()
        .find(|event| event.kind == AuditEventKind::QuestionAnswered)
        .expect("answered audit");
    assert_eq!(answer_event.actor.id, "app-user");
    assert_eq!(
        answer_event.attempt_id.as_deref(),
        Some(question.interaction_id.as_str())
    );
}

#[tokio::test]
async fn question_expires_and_cannot_be_answered_or_listed() {
    let setup = setup();
    let session = setup.manager.create("s-expire");
    let mut request = QuestionRequest::new("Short lived?");
    request.ttl_ms = Some(10);
    let question = session.ask_question(request).await.expect("ask");
    assert_eq!(question.expires_at_ms, 1_010);

    setup.clock.advance(10);
    assert!(
        session
            .pending_questions()
            .await
            .expect("pending")
            .is_empty()
    );
    let interactions = session.pending_interactions().await.expect("interactions");
    assert!(interactions.is_empty());

    let expired = session
        .respond_question(
            &question.interaction_id,
            QuestionResponse {
                question_id: question.interaction_id.clone(),
                answer: "too late".into(),
            },
        )
        .await
        .expect_err("expired answer");
    assert_eq!(expired.error_code(), ErrorCode::QuestionInvalid);
    let record = setup
        .store
        .get_question(&question.interaction_id)
        .await
        .expect("get")
        .expect("question");
    assert_eq!(record.status, QuestionStatus::Expired);
    assert!(record.answer.is_none());
}

#[tokio::test]
async fn empty_question_is_rejected() {
    let setup = setup();
    let session = setup.manager.create("s-empty");
    let error = session
        .ask_question(QuestionRequest::new("   "))
        .await
        .expect_err("empty question");
    assert_eq!(error.error_code(), ErrorCode::QuestionInvalid);
    assert!(
        session
            .pending_questions()
            .await
            .expect("pending")
            .is_empty()
    );
}

fn sqlite_path(label: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "nano-{label}-{}-{nanos}.sqlite",
        std::process::id()
    ))
}

fn manager_for_store(store: Arc<dyn nano_runtime::ExecutionStore>) -> SessionManager {
    let model = FnModel::new(|_messages: &[Message]| Ok(Message::assistant("ok")));
    let agent = create_deep_agent(Arc::new(model))
        .execution_store(store)
        .compile()
        .expect("compile");
    SessionManager::new(agent, None)
}

#[tokio::test]
async fn sqlite_questions_persist_across_reopen() {
    let path = sqlite_path("pending-question");
    let question_id;
    {
        let store = Arc::new(SqliteExecutionStore::open(&path).expect("open"));
        let manager = manager_for_store(store);
        let session: Session = manager.create("s-persist");
        let question = session
            .ask_question(QuestionRequest::new("Persisted?"))
            .await
            .expect("ask");
        question_id = question.interaction_id.clone();
    }
    {
        let reopened = Arc::new(SqliteExecutionStore::open(&path).expect("reopen"));
        let loaded = reopened
            .get_question(&question_id)
            .await
            .expect("get")
            .expect("persisted question");
        assert_eq!(loaded.status, QuestionStatus::Pending);
        assert_eq!(loaded.question, "Persisted?");
        let manager = manager_for_store(reopened);
        let session = manager.create("s-persist");
        let answered = session
            .respond_question(
                &question_id,
                QuestionResponse {
                    question_id: question_id.clone(),
                    answer: "yes".into(),
                },
            )
            .await
            .expect("answer after reopen");
        assert_eq!(answered.status, QuestionStatus::Answered);
        assert_eq!(answered.answer.as_deref(), Some("yes"));
    }
    let conn = rusqlite::Connection::open(&path).expect("inspect");
    let table: String = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'nano_agent_pending_questions'",
            [],
            |row| row.get(0),
        )
        .expect("questions table");
    assert_eq!(table, "nano_agent_pending_questions");
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn postgres_questions_persist_when_configured() {
    let Some(url) = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok() else {
        return;
    };
    let store = Arc::new(
        nano_runtime::PostgresExecutionStore::connect(&url)
            .await
            .expect("connect postgres"),
    );
    let session_id = format!(
        "s-pg-question-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    );
    let manager = manager_for_store(store.clone());
    let session = manager.create(&session_id);
    let question = session
        .ask_question(QuestionRequest::new("Postgres question?"))
        .await
        .expect("ask");
    let loaded = store
        .get_question(&question.interaction_id)
        .await
        .expect("get")
        .expect("question");
    assert_eq!(loaded.session_id, session_id);
    let answered = store
        .consume_question(
            &question.interaction_id,
            QuestionResponse {
                question_id: question.interaction_id.clone(),
                answer: "pg".into(),
            },
            &session.principal().clone(),
            2_000,
        )
        .await
        .expect("consume");
    assert_eq!(answered.status, QuestionStatus::Answered);
    assert_eq!(answered.answer.as_deref(), Some("pg"));
}
