use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use nano_checkpoint_sqlite::SqliteSaver;
use nano_prebuilt::{Effect, FnModel, FnTool, Message, ToolDescriptor, ToolRegistry};
use nano_runtime::{
    AgentDefinitionModel, AuditEventKind, DefinitionMigration, HarnessContext,
    MemoryExecutionStore, Middleware, PolicyEngine, PolicyRule, PolicyRuleDecision, RuntimeProfile,
    SessionManager, SqliteExecutionStore, create_deep_agent,
};
use nano_types::{ErrorCode, RunnableConfig};
use serde_json::json;

fn idle_model() -> FnModel<impl Fn(&[Message]) -> nano_types::Result<Message>> {
    FnModel::new(|_messages: &[Message]| Ok(Message::assistant("idle")))
}

fn counting_model(
    calls: Arc<AtomicUsize>,
) -> FnModel<impl Fn(&[Message]) -> nano_types::Result<Message>> {
    FnModel::new(move |_messages: &[Message]| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(Message::assistant("ok"))
    })
}

struct NamedMiddleware(&'static str);

#[async_trait]
impl Middleware for NamedMiddleware {
    fn name(&self) -> &str {
        self.0
    }

    async fn before_model(
        &self,
        _ctx: &HarnessContext<'_>,
        _req: &mut nano_runtime::ModelCallRequest,
    ) -> nano_types::Result<()> {
        Ok(())
    }
}

fn read_tool(
    name: &'static str,
) -> FnTool<impl Fn(serde_json::Value) -> nano_types::Result<serde_json::Value>> {
    FnTool::new(name, "read", |_args| Ok(json!("ok"))).with_descriptor(
        ToolDescriptor::with_effects(name, "read", vec![Effect::Read]),
    )
}

#[test]
fn definition_hash_covers_frozen_fields() {
    let base = create_deep_agent(Arc::new(idle_model()))
        .system_prompt("help")
        .compile()
        .expect("base");
    let same = create_deep_agent(Arc::new(idle_model()))
        .system_prompt("help")
        .compile()
        .expect("same");
    assert_eq!(base.definition_hash(), same.definition_hash());
    assert_eq!(base.definition().definition_hash, base.definition_hash());
    assert_eq!(base.definition().instructions_hash.len(), 64);
    assert!(!base.definition().policy_hash.is_empty());
    assert!(
        base.definition()
            .middleware
            .iter()
            .any(|name| name == "policy")
    );

    let instructions = create_deep_agent(Arc::new(idle_model()))
        .system_prompt("other")
        .compile()
        .expect("instructions");
    assert_ne!(base.definition_hash(), instructions.definition_hash());

    let model = create_deep_agent(Arc::new(idle_model()))
        .system_prompt("help")
        .model_identity(AgentDefinitionModel::new(
            "openai-compatible",
            "gpt-test",
            Some("pin-1".into()),
        ))
        .compile()
        .expect("model");
    assert_ne!(base.definition_hash(), model.definition_hash());

    let tools = create_deep_agent(Arc::new(idle_model()))
        .system_prompt("help")
        .tools(ToolRegistry::new().with_tool(read_tool("lookup")))
        .compile()
        .expect("tools");
    assert_ne!(base.definition_hash(), tools.definition_hash());

    let policy = create_deep_agent(Arc::new(idle_model()))
        .system_prompt("help")
        .policy(PolicyEngine::new().with_rule(PolicyRule {
            tool: "lookup".into(),
            effect: None,
            path_prefix: None,
            host: None,
            argv_prefix: None,
            command_prefix: None,
            decision: PolicyRuleDecision::Allow,
        }))
        .compile()
        .expect("policy");
    assert_ne!(base.definition_hash(), policy.definition_hash());

    let middleware = create_deep_agent(Arc::new(idle_model()))
        .system_prompt("help")
        .middleware(NamedMiddleware("custom"))
        .compile()
        .expect("middleware");
    assert_ne!(base.definition_hash(), middleware.definition_hash());

    let profile = create_deep_agent(Arc::new(idle_model()))
        .system_prompt("help")
        .runtime_profile(RuntimeProfile::for_sandbox("alpine:3.20"))
        .compile()
        .expect("profile");
    assert_ne!(base.definition_hash(), profile.definition_hash());
}

#[tokio::test]
async fn matching_hash_restores_and_continues() {
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(idle_model()))
        .atomic_backend(Arc::clone(&store) as Arc<_>, store.checkpoint_reader())
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent.clone(), None).create("compat");
    session.send("hello").await.expect("send");
    session.restore().await.expect("restore");
    let opened = SessionManager::new(agent, None).open("compat");
    opened.restore().await.expect("open restore");
    opened.send("again").await.expect("continue");
    let binding = opened.binding().await.expect("binding").expect("present");
    assert_eq!(binding.definition_hash, opened_hash(&store, "compat").await);
}

async fn opened_hash(store: &MemoryExecutionStore, session_id: &str) -> String {
    use nano_runtime::ExecutionStore;
    store
        .get_session_binding(session_id)
        .await
        .expect("get")
        .expect("binding")
        .definition_hash
}

#[tokio::test]
async fn changed_definition_returns_mismatch_and_does_not_run_tools() {
    let store = Arc::new(MemoryExecutionStore::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let original = create_deep_agent(Arc::new(counting_model(Arc::clone(&calls))))
        .system_prompt("help")
        .atomic_backend(Arc::clone(&store) as Arc<_>, store.checkpoint_reader())
        .compile()
        .expect("original");
    SessionManager::new(original, None)
        .create("mismatch")
        .send("hello")
        .await
        .expect("send");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let changed = create_deep_agent(Arc::new(counting_model(Arc::clone(&calls))))
        .system_prompt("changed")
        .atomic_backend(Arc::clone(&store) as Arc<_>, store.checkpoint_reader())
        .compile()
        .expect("changed");
    let session = SessionManager::new(changed, None).open("mismatch");
    let restore = session.restore().await.expect_err("mismatch");
    assert_eq!(restore.error_code(), ErrorCode::SessionExecutionMismatch);
    let send = session.send("again").await.expect_err("send blocked");
    assert_eq!(send.error_code(), ErrorCode::SessionExecutionMismatch);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn explicit_migration_rebinds_and_writes_audit() {
    let store = Arc::new(MemoryExecutionStore::new());
    let original = create_deep_agent(Arc::new(idle_model()))
        .system_prompt("help")
        .atomic_backend(Arc::clone(&store) as Arc<_>, store.checkpoint_reader())
        .compile()
        .expect("original");
    let old_hash = original.definition_hash().to_owned();
    SessionManager::new(original, None)
        .create("migrate")
        .send("hello")
        .await
        .expect("send");

    let changed = create_deep_agent(Arc::new(idle_model()))
        .system_prompt("changed")
        .atomic_backend(Arc::clone(&store) as Arc<_>, store.checkpoint_reader())
        .compile()
        .expect("changed");
    let session = SessionManager::new(changed.clone(), None).open("migrate");
    session
        .migrate(DefinitionMigration::from_hash(old_hash, "prompt update"))
        .await
        .expect("migrate");
    session.restore().await.expect("compatible after migrate");
    session.send("again").await.expect("continue");
    let binding = session.binding().await.expect("binding").expect("present");
    assert_eq!(binding.definition_hash, changed.definition_hash());
    let audit = session.audit().await.expect("audit");
    let migrated = audit
        .iter()
        .find(|event| event.kind == AuditEventKind::DefinitionMigrated)
        .expect("migration audit");
    assert_eq!(migrated.decision, "migrate");
    assert_eq!(
        migrated.result_summary.as_ref().expect("summary")["reason"],
        json!("prompt update")
    );
}

#[tokio::test]
async fn unhashed_legacy_session_is_incompatible_until_migrated() {
    let path = std::env::temp_dir().join(format!(
        "nano-definition-legacy-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    let store = Arc::new(SqliteExecutionStore::open(&path).expect("open store"));
    let reader = Arc::new(SqliteSaver::open(&path).expect("open reader"));
    let agent = create_deep_agent(Arc::new(idle_model()))
        .atomic_backend(Arc::clone(&store) as Arc<_>, Arc::clone(&reader) as Arc<_>)
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent.clone(), None).create("legacy");
    session.send("hello").await.expect("send");
    agent
        .graph()
        .update_state(
            &RunnableConfig::new().with_thread_id("legacy"),
            json!({ "definition_hash": "" }),
        )
        .await
        .expect("clear hash");
    // 0.1.x sessions had no execution-store binding; remove the 0.2 binding so
    // restore must read the legacy unhashed checkpoint state instead.
    let conn = rusqlite::Connection::open(&path).expect("open raw sqlite");
    conn.execute(
        "DELETE FROM nano_agent_session_bindings WHERE session_id = ?1",
        ["legacy"],
    )
    .expect("delete legacy binding");
    drop(conn);

    let restored_agent = create_deep_agent(Arc::new(idle_model()))
        .atomic_backend(Arc::clone(&store) as Arc<_>, reader)
        .compile()
        .expect("restore agent");
    let restored = SessionManager::new(restored_agent, None).open("legacy");
    let error = restored.restore().await.expect_err("legacy");
    assert_eq!(error.error_code(), ErrorCode::SessionExecutionMismatch);
    restored
        .migrate(DefinitionMigration::unhashed("upgrade 0.1.x session"))
        .await
        .expect("migrate legacy");
    restored.restore().await.expect("after migrate");
    restored.send("again").await.expect("continue");
    let audit = restored.audit().await.expect("audit");
    assert!(
        audit
            .iter()
            .any(|event| event.kind == AuditEventKind::DefinitionMigrated)
    );
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("sqlite-wal"));
    let _ = std::fs::remove_file(path.with_extension("sqlite-shm"));
}

#[tokio::test]
async fn migration_rejects_wrong_from_hash() {
    let store = Arc::new(MemoryExecutionStore::new());
    let original = create_deep_agent(Arc::new(idle_model()))
        .system_prompt("help")
        .execution_store(Arc::clone(&store) as Arc<_>)
        .compile()
        .expect("original");
    SessionManager::new(original, None)
        .create("wrong")
        .send("hello")
        .await
        .expect("send");
    let changed = create_deep_agent(Arc::new(idle_model()))
        .system_prompt("changed")
        .execution_store(store)
        .compile()
        .expect("changed");
    let session = SessionManager::new(changed, None).open("wrong");
    let error = session
        .migrate(DefinitionMigration::from_hash("deadbeef", "nope"))
        .await
        .expect_err("wrong hash");
    assert_eq!(error.error_code(), ErrorCode::SessionExecutionMismatch);
}
