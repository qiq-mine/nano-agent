use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_prebuilt::{Effect, FnModel, FnTool, Message, ToolCall, ToolDescriptor, ToolRegistry};
use nano_runtime::{
    Attendance, Backend, LocalFsBackend, MemoryExecutionStore, PolicyContext, PolicyEngine,
    PolicyOrigin, PolicyRule, PolicyRuleDecision, canonicalize_arguments, create_deep_agent,
    path_hits_hard_floor,
};
use nano_types::{ErrorCode, RunnableConfig};
use serde_json::json;

fn temp_dir() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nano-runtime-policy-v2-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("temp");
    path
}

fn eval(
    engine: &PolicyEngine,
    name: &str,
    arguments: serde_json::Value,
) -> nano_runtime::PolicyDecision {
    engine.evaluate(&ToolCall::new("c1", name, arguments))
}

#[test]
fn default_effects_are_deterministic() {
    let engine = PolicyEngine::new();
    assert!(eval(&engine, "read_file", json!({ "path": "/note.txt" })).is_allow());
    assert!(eval(&engine, "ls", json!({ "path": "/" })).is_allow());
    assert!(
        eval(
            &engine,
            "write_file",
            json!({ "path": "/note.txt", "content": "x" })
        )
        .is_ask()
    );
    assert!(
        eval(
            &engine,
            "edit_file",
            json!({ "path": "/note.txt", "old": "a", "new": "b" })
        )
        .is_ask()
    );
    assert!(eval(&engine, "execute", json!({ "argv": ["echo", "hi"] })).is_ask());
    assert!(
        eval(
            &engine,
            "task",
            json!({ "prompt": "go", "subagent_type": "general-purpose" })
        )
        .is_ask()
    );

    let mut egress = ToolDescriptor::with_effects("fetch", "fetch", vec![Effect::Egress]);
    egress.argument_hosts = vec!["host".into()];
    let decision = engine
        .evaluate_call(
            &ToolCall::new("c1", "fetch", json!({ "host": "example.com" })),
            &egress,
            &PolicyContext::default(),
        )
        .decision;
    assert!(decision.is_ask());
    assert_eq!(decision.origin(), PolicyOrigin::DefaultEffect);
}

#[test]
fn undeclared_effects_never_default_allow() {
    let engine = PolicyEngine::new();
    let decision = eval(&engine, "custom_tool", json!({ "value": 1 }));
    assert!(decision.is_ask());
    assert_ne!(decision.origin(), PolicyOrigin::Bypass);

    let unattended = PolicyEngine::new().with_attendance(Attendance::Unattended);
    let denied = unattended.evaluate(&ToolCall::new("c1", "custom_tool", json!({})));
    assert!(denied.is_deny());
    assert_eq!(denied.origin(), PolicyOrigin::Unattended);
}

#[test]
fn unattended_ask_becomes_deny() {
    let engine = PolicyEngine::new().with_attendance(Attendance::Unattended);
    let evaluation = engine.evaluate_call(
        &ToolCall::new(
            "c1",
            "write_file",
            json!({ "path": "/a.txt", "content": "x" }),
        ),
        &nano_runtime::builtin::descriptor_for("write_file"),
        &PolicyContext {
            attendance: Attendance::Unattended,
            ..PolicyContext::default()
        },
    );
    assert!(evaluation.decision.is_deny());
    assert_eq!(evaluation.error_code, Some(ErrorCode::UnattendedAskDenied));
}

#[test]
fn hard_floor_cannot_be_allowed_or_bypassed() {
    let engine = PolicyEngine::new().with_rule(PolicyRule {
        tool: "write_file".into(),
        effect: None,
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Allow,
    });
    let denied = engine.evaluate(&ToolCall::new(
        "c1",
        "write_file",
        json!({ "path": "/.env", "content": "SECRET=1" }),
    ));
    assert!(denied.is_deny());
    assert_eq!(denied.origin(), PolicyOrigin::HardFloor);

    let bypass = PolicyEngine::new().with_bypass(true);
    let still_denied = bypass.evaluate(&ToolCall::new(
        "c1",
        "write_file",
        json!({ "path": "/.ssh/id_ed25519", "content": "nope" }),
    ));
    assert!(still_denied.is_deny());
    assert_eq!(still_denied.origin(), PolicyOrigin::HardFloor);
}

#[test]
fn canonicalization_failure_is_invalid_tool_arguments() {
    let engine = PolicyEngine::new();
    let evaluation = engine.evaluate_call(
        &ToolCall::new("c1", "read_file", json!({ "path": "../secret" })),
        &nano_runtime::builtin::descriptor_for("read_file"),
        &PolicyContext::default(),
    );
    assert!(evaluation.decision.is_deny());
    assert_eq!(evaluation.error_code, Some(ErrorCode::InvalidToolArguments));
}

#[test]
fn args_hash_uses_canonical_bytes() {
    let descriptor = nano_runtime::builtin::descriptor_for("write_file");
    let left = canonicalize_arguments(
        &json!({ "content": "x", "path": "/workspace/./a.txt" }),
        &descriptor,
    )
    .expect("left");
    let right = canonicalize_arguments(
        &json!({ "path": "/workspace/a.txt", "content": "x" }),
        &descriptor,
    )
    .expect("right");
    assert_eq!(left.args_hash, right.args_hash);
    assert_eq!(left.arguments["path"], json!("/workspace/a.txt"));
}

#[tokio::test]
async fn unconfigured_policy_does_not_allow_writes() {
    let root = temp_dir();
    let backend = Arc::new(LocalFsBackend::new(&root).expect("backend"));
    let step = Arc::new(AtomicUsize::new(0));
    let model = FnModel::new({
        let step = Arc::clone(&step);
        move |_messages: &[Message]| {
            let current = step.fetch_add(1, Ordering::SeqCst);
            Ok(if current == 0 {
                Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new(
                        "t1",
                        "write_file",
                        json!({ "path": "/note.txt", "content": "blocked" }),
                    )],
                )
            } else {
                Message::assistant("done")
            })
        }
    });
    let execution_store = Arc::new(MemoryExecutionStore::new());
    let execution_reader = execution_store.checkpoint_reader();
    let agent = create_deep_agent(Arc::new(model))
        .backend(backend)
        .atomic_backend(execution_store, execution_reader)
        .with_defaults()
        .compile()
        .expect("compile");
    let paused = agent
        .graph()
        .invoke(
            json!({
                "messages": [nano_runtime::MessageRecord::new("u1", Message::user("go")).with_source("user")]
            }),
            &RunnableConfig::new().with_thread_id("default-ask"),
        )
        .await
        .expect("run");
    assert!(paused.get("__interrupt__").is_some());
    assert!(!root.join("note.txt").exists());
}

#[tokio::test]
async fn unattended_write_is_denied_without_hanging() {
    let root = temp_dir();
    let backend = Arc::new(LocalFsBackend::new(&root).expect("backend"));
    let step = Arc::new(AtomicUsize::new(0));
    let model = FnModel::new({
        let step = Arc::clone(&step);
        move |_messages: &[Message]| {
            let current = step.fetch_add(1, Ordering::SeqCst);
            Ok(if current == 0 {
                Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new(
                        "t1",
                        "write_file",
                        json!({ "path": "/note.txt", "content": "blocked" }),
                    )],
                )
            } else {
                Message::assistant("done")
            })
        }
    });
    let agent = create_deep_agent(Arc::new(model))
        .backend(backend)
        .unattended()
        .with_defaults()
        .compile()
        .expect("compile");
    let finished = agent
        .graph()
        .invoke(
            json!({
                "messages": [nano_runtime::MessageRecord::new("u1", Message::user("go")).with_source("user")]
            }),
            &RunnableConfig::new().with_thread_id("unattended"),
        )
        .await
        .expect("run");
    assert!(finished.get("__interrupt__").is_none());
    assert!(!root.join("note.txt").exists());
}

#[tokio::test]
async fn backend_hard_floor_blocks_symlink_and_bypass() {
    let root = temp_dir();
    std::fs::write(root.join(".env"), "SECRET=1").expect("seed");
    std::os::unix::fs::symlink(root.join(".env"), root.join("notes.txt")).expect("symlink");
    let backend = LocalFsBackend::new(&root).expect("backend");
    let error = backend
        .write("/notes.txt", "leaked", false)
        .await
        .expect_err("symlink hard floor");
    assert_eq!(error.error_code(), ErrorCode::HardFloorDenied);
    assert!(path_hits_hard_floor("/workspace/.env.local"));

    let bypass_root = temp_dir();
    std::fs::write(bypass_root.join(".env"), "SECRET=1").expect("seed");
    let backend = Arc::new(LocalFsBackend::new(&bypass_root).expect("backend"));
    let step = Arc::new(AtomicUsize::new(0));
    let model = FnModel::new({
        let step = Arc::clone(&step);
        move |_messages: &[Message]| {
            let current = step.fetch_add(1, Ordering::SeqCst);
            Ok(if current == 0 {
                Message::assistant_with_tool_calls(
                    "",
                    vec![ToolCall::new(
                        "t1",
                        "write_file",
                        json!({ "path": "/.env", "content": "pwned" }),
                    )],
                )
            } else {
                Message::assistant("done")
            })
        }
    });
    let agent = create_deep_agent(Arc::new(model))
        .backend(backend)
        .policy_bypass(true)
        .with_defaults()
        .compile()
        .expect("compile");
    let finished = agent
        .graph()
        .invoke(
            json!({
                "messages": [nano_runtime::MessageRecord::new("u1", Message::user("go")).with_source("user")]
            }),
            &RunnableConfig::new().with_thread_id("bypass-floor"),
        )
        .await
        .expect("run");
    assert!(finished.get("__interrupt__").is_none());
    let content = std::fs::read_to_string(bypass_root.join(".env")).expect("env");
    assert_eq!(content, "SECRET=1");
}

#[test]
fn custom_tool_without_descriptor_is_undeclared() {
    let mut registry = ToolRegistry::new();
    registry.register(FnTool::new("custom_tool", "custom", |_args| {
        Ok(json!("ok"))
    }));
    let tool = registry.get("custom_tool").expect("tool");
    assert!(tool.descriptor().effects_undeclared());
}
