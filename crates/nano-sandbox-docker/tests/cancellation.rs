//! R05c: sandbox cancellation, timeout cleanup, scoped teardown, and unknown outcomes.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nano_prebuilt::{FnModel, Message, ToolCall};
use nano_runtime::{
    Backend, Environment, EnvironmentProvisioner, ExecutionStore, MemoryExecutionStore,
    PolicyEngine, PolicyRule, PolicyRuleDecision, RuntimeProfile, SandboxBackend, SessionManager,
    ToolExecutionState, TurnIdentity, create_deep_agent,
};
use nano_sandbox_docker::{
    DockerEnvironmentProvisioner, DockerRuntime, EngineKind, TokioCommandRunner, engine_available,
};
use nano_types::ErrorCode;
use serde_json::json;

fn temp_parent(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("nano-sandbox-{label}-{nanos}"));
    std::fs::create_dir_all(&path).expect("temp dir");
    path
}

async fn wait_until_async<F, Fut>(mut condition: F, message: &str)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while !condition().await {
        assert!(tokio::time::Instant::now() < deadline, "{message}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn live_engine() -> Option<EngineKind> {
    let runner = TokioCommandRunner;
    if engine_available(&runner, "docker").await {
        return Some(EngineKind::Docker);
    }
    if engine_available(&runner, "podman").await {
        return Some(EngineKind::Podman);
    }
    None
}

fn image_available(engine: EngineKind, image: &str) -> bool {
    std::process::Command::new(engine.binary())
        .args(["image", "inspect", image])
        .output()
        .is_ok_and(|output| output.status.success())
}

fn inside_container(engine: EngineKind, container: &str, script: &str) -> bool {
    std::process::Command::new(engine.binary())
        .args(["exec", container, "sh", "-c", script])
        .output()
        .is_ok_and(|output| output.status.success())
}

fn process_running(engine: EngineKind, container: &str, pid: u32) -> bool {
    inside_container(
        engine,
        container,
        &format!(
            "if [ -r /proc/{pid}/stat ]; then state=$(awk '{{print $3}}' /proc/{pid}/stat); [ \"$state\" != \"Z\" ]; else false; fi"
        ),
    )
}

fn read_pid(path: &Path) -> u32 {
    std::fs::read_to_string(path)
        .expect("pid file")
        .trim()
        .parse()
        .expect("numeric pid")
}

async fn provision_ready(
    engine: EngineKind,
    parent: &Path,
) -> (
    DockerEnvironmentProvisioner,
    DockerRuntime,
    Environment,
    Arc<nano_sandbox_docker::DockerSandboxBackend>,
) {
    let profile = RuntimeProfile::for_sandbox("alpine:3.20");
    let runtime = DockerRuntime::new(engine).with_workspace_parent(parent);
    let provisioner = DockerEnvironmentProvisioner::from_runtime(runtime.clone());
    let mut environment = Environment::unprovisioned(profile).expect("bind");
    provisioner
        .provision(&mut environment)
        .await
        .expect("provision");
    let backend = Arc::new(runtime.sandbox_backend(&environment).expect("backend"));
    (provisioner, runtime, environment, backend)
}

#[tokio::test]
async fn live_pre_cancel_does_not_start_sandbox_command() {
    let Some(engine) = live_engine().await else {
        eprintln!("skipping live sandbox test: no Docker/Podman engine available");
        return;
    };
    if !image_available(engine, "alpine:3.20") {
        eprintln!("skipping live sandbox test: alpine:3.20 image is not present");
        return;
    }
    let parent = temp_parent("pre-cancel");
    let (provisioner, _runtime, mut environment, backend) = provision_ready(engine, &parent).await;
    let workspace = parent.join(environment.environment_id());
    let marker = workspace.join("must-not-exist");
    let token = nano_stream::CancellationToken::new();
    token.cancel();
    let error = backend
        .execute_with_cancel(
            nano_runtime::ExecRequest {
                argv: Vec::new(),
                command: Some(format!(
                    "echo started > '{}'; exec sleep 30",
                    marker.display()
                )),
                cwd: None,
                env: Default::default(),
                timeout_ms: Some(30_000),
                shell: true,
            },
            &token,
        )
        .await
        .expect_err("pre-cancelled sandbox exec must fail");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !marker.exists(),
        "pre-cancelled sandbox exec must not start a container command"
    );
    provisioner.stop(&mut environment).await.expect("stop");
}

#[tokio::test]
async fn live_cancel_kills_container_process_tree_and_respects_environment_scope() {
    let Some(engine) = live_engine().await else {
        eprintln!("skipping live sandbox test: no Docker/Podman engine available");
        return;
    };
    if !image_available(engine, "alpine:3.20") {
        eprintln!("skipping live sandbox test: alpine:3.20 image is not present");
        return;
    }
    let parent = temp_parent("cancel-scope");
    let (provisioner1, _runtime1, mut env1, backend1) = provision_ready(engine, &parent).await;
    let (provisioner2, _runtime2, mut env2, backend2) = provision_ready(engine, &parent).await;
    let workspace1 = parent.join(env1.environment_id());
    let workspace2 = parent.join(env2.environment_id());
    let pid_file1 = workspace1.join("exec.pid");
    let child_file1 = workspace1.join("child.pid");
    let pid_file2 = workspace2.join("exec.pid");
    let container1 = backend1.container_name().to_owned();
    let container2 = backend2.container_name().to_owned();
    assert_ne!(container1, container2);

    let token1 = nano_stream::CancellationToken::new();
    let cancel1 = token1.clone();
    let call1 = tokio::spawn(async move {
        backend1
            .execute_with_cancel(
                nano_runtime::ExecRequest {
                    argv: Vec::new(),
                    command: Some(
                        "echo $$ > /workspace/exec.pid; sleep 300 & echo $! > /workspace/child.pid; wait".into(),
                    ),
                    cwd: None,
                    env: Default::default(),
                    timeout_ms: Some(30_000),
                    shell: true,
                },
                &cancel1,
            )
            .await
    });
    let token2 = nano_stream::CancellationToken::new();
    let cancel2 = token2.clone();
    let call2 = tokio::spawn(async move {
        backend2
            .execute_with_cancel(
                nano_runtime::ExecRequest {
                    argv: Vec::new(),
                    command: Some("echo $$ > /workspace/exec.pid; exec sleep 300".into()),
                    cwd: None,
                    env: Default::default(),
                    timeout_ms: Some(30_000),
                    shell: true,
                },
                &cancel2,
            )
            .await
    });

    wait_until_async(
        || async {
            [&pid_file1, &child_file1, &pid_file2].iter().all(|path| {
                std::fs::read_to_string(path).is_ok_and(|contents| !contents.trim().is_empty())
            })
        },
        "sandbox exec pid files were not written",
    )
    .await;
    let pid1 = read_pid(&pid_file1);
    let child1 = read_pid(&child_file1);
    let pid2 = read_pid(&pid_file2);
    assert!(process_running(engine, &container1, pid1));
    assert!(process_running(engine, &container1, child1));
    assert!(process_running(engine, &container2, pid2));

    token1.cancel();
    let error = tokio::time::timeout(Duration::from_secs(6), call1)
        .await
        .expect("cancelled sandbox exec must settle promptly")
        .expect("join")
        .expect_err("sandbox exec must be cancelled");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    wait_until_async(
        || async {
            !process_running(engine, &container1, pid1)
                && !process_running(engine, &container1, child1)
        },
        "cancel must kill shell and descendant inside the target sandbox",
    )
    .await;
    assert!(
        process_running(engine, &container2, pid2),
        "cancelling one task environment must not affect another environment"
    );

    // Stopping one environment removes only its own container.
    provisioner1.stop(&mut env1).await.expect("stop env1");
    assert!(
        process_running(engine, &container2, pid2),
        "stopping env1 must not remove env2"
    );

    token2.cancel();
    let error = tokio::time::timeout(Duration::from_secs(6), call2)
        .await
        .expect("cancelled sandbox exec must settle promptly")
        .expect("join")
        .expect_err("sandbox exec must be cancelled");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    wait_until_async(
        || async { !process_running(engine, &container2, pid2) },
        "cancel must kill the second sandbox process",
    )
    .await;
    provisioner2.stop(&mut env2).await.expect("stop env2");
}

#[tokio::test]
async fn live_timeout_kills_container_process_and_cleans_pid_file() {
    let Some(engine) = live_engine().await else {
        eprintln!("skipping live sandbox test: no Docker/Podman engine available");
        return;
    };
    if !image_available(engine, "alpine:3.20") {
        eprintln!("skipping live sandbox test: alpine:3.20 image is not present");
        return;
    }
    let parent = temp_parent("timeout");
    let (provisioner, _runtime, mut environment, backend) = provision_ready(engine, &parent).await;
    let workspace = parent.join(environment.environment_id());
    let pid_file = workspace.join("timeout.pid");
    let container = backend.container_name().to_owned();
    let output = tokio::time::timeout(
        Duration::from_secs(8),
        backend.execute(nano_runtime::ExecRequest {
            argv: Vec::new(),
            command: Some("echo $$ > /workspace/timeout.pid; exec sleep 300".into()),
            cwd: None,
            env: Default::default(),
            timeout_ms: Some(1_200),
            shell: true,
        }),
    )
    .await
    .expect("timed-out sandbox exec must settle")
    .expect("timeout is a known ExecOutput result");
    assert!(output.timed_out);
    assert_eq!(output.exit_code, None);
    assert_eq!(
        output.execution_location,
        nano_runtime::ExecutionLocation::Sandbox
    );
    wait_until_async(
        || async { pid_file.exists() && !read_pid(&pid_file).to_string().is_empty() },
        "timed-out command must have started and written its pid",
    )
    .await;
    let pid = read_pid(&pid_file);
    wait_until_async(
        || async { !process_running(engine, &container, pid) },
        "timeout cleanup must kill the in-container process",
    )
    .await;
    wait_until_async(
        || async {
            inside_container(
                engine,
                &container,
                "! ls /tmp/nano-sandbox-*.pid >/dev/null 2>&1",
            )
        },
        "timeout cleanup must remove the tracked pid file",
    )
    .await;
    provisioner.stop(&mut environment).await.expect("stop");
}

fn allow_execute() -> PolicyEngine {
    PolicyEngine::new().with_rule(PolicyRule {
        tool: "execute".into(),
        effect: None,
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Allow,
    })
}

#[tokio::test]
async fn live_agent_cancel_marks_sandbox_journal_unknown() {
    let Some(engine) = live_engine().await else {
        eprintln!("skipping live sandbox test: no Docker/Podman engine available");
        return;
    };
    if !image_available(engine, "alpine:3.20") {
        eprintln!("skipping live sandbox test: alpine:3.20 image is not present");
        return;
    }
    let parent = temp_parent("agent-cancel");
    let profile = RuntimeProfile::for_sandbox("alpine:3.20");
    let runtime = DockerRuntime::new(engine).with_workspace_parent(&parent);
    let provisioner = DockerEnvironmentProvisioner::from_runtime(runtime.clone());
    let mut environment = Environment::unprovisioned(profile.clone()).expect("bind");
    provisioner
        .provision(&mut environment)
        .await
        .expect("provision");
    let workspace = parent.join(environment.environment_id());
    let pid_file = workspace.join("agent.pid");
    let backend = Arc::new(runtime.sandbox_backend(&environment).expect("backend"));
    let container = backend.container_name().to_owned();
    let script = "echo $$ > /workspace/agent.pid; exec sleep 300".to_owned();
    let model = FnModel::new(move |messages: &[Message]| {
        let saw_tool = messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }));
        Ok(if saw_tool {
            Message::assistant("done")
        } else {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new(
                    "t-exec",
                    "execute",
                    json!({
                        "command": script,
                        "shell": true,
                        "timeout_ms": 30_000
                    }),
                )],
            )
        })
    });
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(model))
        .backend(Arc::clone(&backend) as Arc<dyn Backend>)
        .runtime_profile(profile)
        .environment(environment.clone())
        .sandbox(backend)
        .policy(allow_execute())
        .with_defaults()
        .atomic_backend(
            Arc::clone(&store) as Arc<dyn ExecutionStore>,
            store.checkpoint_reader(),
        )
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent, None).open("sandbox-exec-cancel");
    let handle = session
        .start_send_with_identity("go", TurnIdentity::new().with_run_id("run-sandbox"))
        .await
        .expect("start");
    wait_until_async(
        || async {
            pid_file.exists()
                && !std::fs::read_to_string(&pid_file).is_ok_and(|s| s.trim().is_empty())
        },
        "sandbox child process must write its pid",
    )
    .await;
    let pid = read_pid(&pid_file);
    assert!(session.cancel_run("run-sandbox"));
    let outcome = tokio::time::timeout(Duration::from_secs(8), handle.wait())
        .await
        .expect("cancel returns promptly");
    let error = outcome.into_result().expect_err("cancelled");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    wait_until_async(
        || async { !process_running(engine, &container, pid) },
        "cancelled sandbox process must be killed",
    )
    .await;
    wait_until_async(
        || async {
            store
                .list_executions("sandbox-exec-cancel")
                .await
                .is_ok_and(|records| {
                    records
                        .iter()
                        .any(|record| record.state == ToolExecutionState::Unknown)
                })
        },
        "started sandbox journal must become unknown",
    )
    .await;
    let records = store
        .list_executions("sandbox-exec-cancel")
        .await
        .expect("journal");
    assert!(
        records.iter().all(|record| {
            record.state != ToolExecutionState::Committed
                && record.state != ToolExecutionState::Failed
        }),
        "cancelled sandbox tool must not be committed or marked failed: {records:?}"
    );
    let binding = session.binding().await.expect("binding");
    assert!(
        binding
            .as_ref()
            .is_none_or(|binding| binding.completed_turns.is_empty())
    );
    provisioner.stop(&mut environment).await.expect("stop");
}
