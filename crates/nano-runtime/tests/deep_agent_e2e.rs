use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_prebuilt::{FnModel, Message, ToolCall};
use nano_runtime::{
    Backend, CompositeBackend, HarnessState, LocalFsBackend, MemoryExecutionStore, PolicyEngine,
    PolicyRule, PolicyRuleDecision, StateBackend, create_deep_agent,
};
use nano_store::MemoryStore;
use nano_types::{Command, Resume, RunnableConfig};
use serde_json::json;

fn temp_dir() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nano-runtime-e2e-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("temp");
    path
}

#[tokio::test]
async fn deep_agent_end_to_end_workflow() {
    let root = temp_dir();
    std::fs::write(root.join("note.txt"), "hello").expect("seed file");
    let local = Arc::new(LocalFsBackend::new(&root).expect("local"));
    let composite = CompositeBackend::new(Arc::new(StateBackend::new()))
        .mount("/workspace", Arc::clone(&local) as Arc<dyn Backend>)
        .expect("mount");
    let step = Arc::new(AtomicUsize::new(0));
    let model = FnModel::new({
        let step = Arc::clone(&step);
        move |_messages: &[Message]| {
            let current = step.fetch_add(1, Ordering::SeqCst);
            Ok(match current {
                0 => Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new(
                        "t1",
                        "write_todos",
                        json!({ "todos": [{ "id": "1", "content": "edit", "status": "in_progress" }] }),
                    )],
                ),
                1 => Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new(
                        "t2",
                        "edit_file",
                        json!({ "path": "/workspace/note.txt", "old": "hello", "new": "hello world" }),
                    )],
                ),
                2 => Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new(
                        "t3",
                        "task",
                        json!({ "subagent_type": "general-purpose", "prompt": "summarize" }),
                    )],
                ),
                3 => Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new(
                        "t4",
                        "write_file",
                        json!({ "path": "/workspace/done.txt", "content": "ok" }),
                    )],
                ),
                _ => Message::assistant("finished"),
            })
        }
    });

    let execution_store = Arc::new(MemoryExecutionStore::new());
    let execution_reader = execution_store.checkpoint_reader();
    let store = Arc::new(MemoryStore::new());
    let agent = create_deep_agent(Arc::new(model))
        .backend(Arc::new(composite))
        .policy(
            PolicyEngine::new()
                .with_rule(PolicyRule {
                    tool: "write_todos".into(),
                    effect: None,
                    path_prefix: None,
                    host: None,
                    argv_prefix: None,
                    command_prefix: None,
                    decision: PolicyRuleDecision::Allow,
                })
                .with_rule(PolicyRule {
                    tool: "edit_file".into(),
                    effect: None,
                    path_prefix: None,
                    host: None,
                    argv_prefix: None,
                    command_prefix: None,
                    decision: PolicyRuleDecision::Allow,
                })
                .with_rule(PolicyRule {
                    tool: "task".into(),
                    effect: None,
                    path_prefix: None,
                    host: None,
                    argv_prefix: None,
                    command_prefix: None,
                    decision: PolicyRuleDecision::Allow,
                })
                .with_rule(PolicyRule {
                    tool: "write_file".into(),
                    effect: None,
                    path_prefix: None,
                    host: None,
                    argv_prefix: None,
                    command_prefix: None,
                    decision: PolicyRuleDecision::Ask {
                        reason: "confirm write".into(),
                    },
                }),
        )
        .atomic_backend(execution_store, execution_reader)
        .store(store)
        .with_defaults()
        .compile()
        .expect("compile");

    let config = RunnableConfig::new().with_thread_id("e2e");
    let paused = agent
        .graph()
        .invoke(
            json!({
                "messages": [nano_runtime::MessageRecord::new("u1", Message::user("go")).with_source("user")]
            }),
            &config,
        )
        .await
        .expect("run");
    assert!(paused.get("__interrupt__").is_some());
    let payload = &paused["__interrupt__"][0]["value"];
    let finished = agent
        .graph()
        .invoke(
            Command::resume(Resume::single(json!({
                "approval_id": payload["approval_id"],
                "nonce": payload["nonce"],
                "args_hash": payload["args_hash"],
                "action": "approve",
            }))),
            &config,
        )
        .await
        .expect("resume");
    let state: HarnessState = serde_json::from_value({
        let mut value = finished.clone();
        if let Some(object) = value.as_object_mut() {
            object.remove("__interrupt__");
        }
        value
    })
    .expect("state");
    assert!(!state.todos.is_empty());
    assert!(state.usage.model_calls > 0);
    let edited = local.read("/note.txt", 0, 0).await.expect("read edited");
    assert_eq!(edited.content, "hello world");
}
