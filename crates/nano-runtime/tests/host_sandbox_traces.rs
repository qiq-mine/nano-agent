//! HostExec and sandbox stay distinguishable in API results, journal, and audit.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use nano_prebuilt::{FnModel, Message, ToolCall};
use nano_runtime::{
    Backend, EditResult, Environment, EnvironmentProvisioner, ExecOutput, ExecRequest,
    ExecutionStore, FileInfo, GrepHit, IsolationBoundary, LocalFsBackend, MemoryExecutionStore,
    PolicyEngine, PolicyRule, PolicyRuleDecision, ReadResult, RuntimeProfile, SandboxBackend,
    SessionManager, ToolExecutionState, TraceEventKind, WriteResult, create_deep_agent,
};
use nano_types::{GraphError, Result};
use serde_json::json;

fn temp_dir(label: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("nano-runtime-{label}-{nanos}"));
    std::fs::create_dir_all(&path).expect("temp dir");
    path
}

fn execute_model() -> FnModel<impl Fn(&[Message]) -> Result<Message>> {
    let step = Arc::new(AtomicUsize::new(0));
    FnModel::new(move |messages: &[Message]| {
        let saw_tool = messages
            .iter()
            .any(|message| matches!(message, Message::Tool { .. }));
        let current = step.fetch_add(1, Ordering::SeqCst);
        Ok(if saw_tool || current > 0 {
            Message::assistant("done")
        } else {
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new(
                    "t-exec",
                    "execute",
                    json!({
                        "argv": ["printf", "ok"],
                        "timeout_ms": 2_000,
                        "shell": false
                    }),
                )],
            )
        })
    })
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

fn execution_location_in(summary: &serde_json::Value) -> Option<&str> {
    summary
        .get("content")
        .and_then(|content| content.get("execution_location"))
        .or_else(|| summary.get("execution_location"))
        .and_then(serde_json::Value::as_str)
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

    async fn provision(&self, environment: &mut Environment) -> Result<()> {
        environment.begin_provision(self.name())?;
        environment.mark_ready(self.isolation_boundary())
    }

    async fn stop(&self, environment: &mut Environment) -> Result<()> {
        environment.begin_stop()?;
        environment.mark_stopped()
    }
}

struct DummySandbox;

#[async_trait]
impl Backend for DummySandbox {
    async fn ls(&self, _path: &str) -> Result<Vec<FileInfo>> {
        Ok(Vec::new())
    }

    async fn read(&self, _path: &str, _offset: usize, _limit: usize) -> Result<ReadResult> {
        Ok(ReadResult {
            content: String::new(),
            truncated: false,
        })
    }

    async fn write(&self, path: &str, content: &str, _create_only: bool) -> Result<WriteResult> {
        Ok(WriteResult {
            path: path.into(),
            bytes: content.len(),
        })
    }

    async fn edit(
        &self,
        path: &str,
        _old: &str,
        _new: &str,
        _replace_all: bool,
    ) -> Result<EditResult> {
        Ok(EditResult {
            path: path.into(),
            replacements: 0,
        })
    }

    async fn glob(&self, _pattern: &str, _base: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    async fn grep(&self, _query: &str, _base: &str, _max_hits: usize) -> Result<Vec<GrepHit>> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl SandboxBackend for DummySandbox {
    async fn execute(&self, _req: ExecRequest) -> Result<ExecOutput> {
        Ok(ExecOutput {
            exit_code: Some(0),
            stdout: "sandboxed".into(),
            stderr: String::new(),
            timed_out: false,
            truncated: false,
            execution_location: nano_runtime::ExecutionLocation::Sandbox,
        })
    }
}

struct UnknownSandbox;

#[async_trait]
impl Backend for UnknownSandbox {
    async fn ls(&self, _path: &str) -> Result<Vec<FileInfo>> {
        Ok(Vec::new())
    }

    async fn read(&self, _path: &str, _offset: usize, _limit: usize) -> Result<ReadResult> {
        Ok(ReadResult {
            content: String::new(),
            truncated: false,
        })
    }

    async fn write(&self, path: &str, content: &str, _create_only: bool) -> Result<WriteResult> {
        Ok(WriteResult {
            path: path.into(),
            bytes: content.len(),
        })
    }

    async fn edit(
        &self,
        path: &str,
        _old: &str,
        _new: &str,
        _replace_all: bool,
    ) -> Result<EditResult> {
        Ok(EditResult {
            path: path.into(),
            replacements: 0,
        })
    }

    async fn glob(&self, _pattern: &str, _base: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    async fn grep(&self, _query: &str, _base: &str, _max_hits: usize) -> Result<Vec<GrepHit>> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl SandboxBackend for UnknownSandbox {
    async fn execute(&self, _req: ExecRequest) -> Result<ExecOutput> {
        Err(GraphError::UnknownOutcome("sandbox connection lost".into()))
    }

    async fn execute_with_cancel(
        &self,
        _req: ExecRequest,
        _cancel: &nano_stream::CancellationToken,
    ) -> Result<ExecOutput> {
        Err(GraphError::UnknownOutcome("sandbox connection lost".into()))
    }
}

#[tokio::test]
async fn sandbox_disconnect_marks_journal_unknown_not_failed_or_committed() {
    let sandbox = Arc::new(UnknownSandbox);
    let mut environment =
        Environment::unprovisioned(RuntimeProfile::for_sandbox("alpine:3.20")).expect("bind");
    FakeSandboxProvisioner
        .provision(&mut environment)
        .await
        .expect("provision");
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(execute_model()))
        .backend(Arc::clone(&sandbox) as Arc<dyn Backend>)
        .runtime_profile(RuntimeProfile::for_sandbox("alpine:3.20"))
        .environment(environment)
        .sandbox(sandbox)
        .policy(allow_execute())
        .execution_store(Arc::clone(&store) as Arc<_>)
        .with_defaults()
        .compile()
        .expect("compile");
    SessionManager::new(agent, None)
        .create("trace-sandbox-unknown")
        .send("run")
        .await
        .expect("send");

    let records = store
        .list_executions("trace-sandbox-unknown")
        .await
        .expect("journal");
    let execute = records
        .iter()
        .find(|record| record.tool_name == "execute")
        .expect("execute journal");
    assert_eq!(execute.state, ToolExecutionState::Unknown);
    assert_eq!(execute.error_code.as_deref(), Some("UNKNOWN_OUTCOME"));
    assert!(
        records.iter().all(|record| {
            record.state != ToolExecutionState::Committed
                && record.state != ToolExecutionState::Failed
        }),
        "disconnected sandbox result must not become committed or failed: {records:?}"
    );
    let audit = store
        .list_audit("trace-sandbox-unknown")
        .await
        .expect("audit");
    assert!(
        audit
            .iter()
            .any(|event| event.execution_state == Some(ToolExecutionState::Unknown)),
        "unknown transition must be audited"
    );
    let trace = store
        .list_trace("trace-sandbox-unknown")
        .await
        .expect("trace");
    let trace_execute = trace
        .iter()
        .find(|event| event.kind == TraceEventKind::Tool && event.name == "execute")
        .expect("execute trace");
    assert_eq!(
        trace_execute.status,
        nano_runtime::TraceStatus::Unknown,
        "trace must surface unknown outcome"
    );
}

#[tokio::test]
async fn host_exec_journal_and_audit_record_host_exec() {
    let root = temp_dir("trace-host-exec");
    let backend = Arc::new(
        LocalFsBackend::new(&root)
            .expect("backend")
            .with_exec_enabled(true),
    );
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(execute_model()))
        .backend(Arc::clone(&backend) as Arc<dyn Backend>)
        .host_exec(backend)
        .policy(allow_execute())
        .execution_store(Arc::clone(&store) as Arc<_>)
        .with_defaults()
        .compile()
        .expect("compile");
    SessionManager::new(agent, None)
        .create("trace-host")
        .send("run")
        .await
        .expect("send");

    let records = store.list_executions("trace-host").await.expect("journal");
    let execute = records
        .iter()
        .find(|record| record.tool_name == "execute")
        .expect("execute journal");
    assert_eq!(execute.state, ToolExecutionState::Committed);
    assert_eq!(
        execution_location_in(execute.result_summary.as_ref().expect("summary")),
        Some("host_exec")
    );

    let audit = store.list_audit("trace-host").await.expect("audit");
    let finished = audit
        .iter()
        .find(|event| {
            event.tool_name.as_deref() == Some("execute") && event.result_summary.is_some()
        })
        .expect("execute audit");
    assert_eq!(
        execution_location_in(finished.result_summary.as_ref().expect("audit summary")),
        Some("host_exec")
    );
    let trace = store.list_trace("trace-host").await.expect("trace");
    let trace_execute = trace
        .iter()
        .find(|event| event.kind == TraceEventKind::Tool && event.name == "execute")
        .expect("execute trace");
    assert_eq!(trace_execute.attributes["execution_location"], "host_exec");
}

#[tokio::test]
async fn sandbox_journal_and_audit_record_sandbox() {
    let sandbox = Arc::new(DummySandbox);
    let mut environment =
        Environment::unprovisioned(RuntimeProfile::for_sandbox("alpine:3.20")).expect("bind");
    FakeSandboxProvisioner
        .provision(&mut environment)
        .await
        .expect("provision");
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(execute_model()))
        .backend(Arc::clone(&sandbox) as Arc<dyn Backend>)
        .runtime_profile(RuntimeProfile::for_sandbox("alpine:3.20"))
        .environment(environment)
        .sandbox(sandbox)
        .policy(allow_execute())
        .execution_store(Arc::clone(&store) as Arc<_>)
        .with_defaults()
        .compile()
        .expect("compile");
    SessionManager::new(agent, None)
        .create("trace-sandbox")
        .send("run")
        .await
        .expect("send");

    let records = store
        .list_executions("trace-sandbox")
        .await
        .expect("journal");
    let execute = records
        .iter()
        .find(|record| record.tool_name == "execute")
        .expect("execute journal");
    assert_eq!(execute.state, ToolExecutionState::Committed);
    assert_eq!(
        execution_location_in(execute.result_summary.as_ref().expect("summary")),
        Some("sandbox")
    );

    let audit = store.list_audit("trace-sandbox").await.expect("audit");
    let finished = audit
        .iter()
        .find(|event| {
            event.tool_name.as_deref() == Some("execute") && event.result_summary.is_some()
        })
        .expect("execute audit");
    assert_eq!(
        execution_location_in(finished.result_summary.as_ref().expect("audit summary")),
        Some("sandbox")
    );
    let trace = store.list_trace("trace-sandbox").await.expect("trace");
    let trace_execute = trace
        .iter()
        .find(|event| event.kind == TraceEventKind::Tool && event.name == "execute")
        .expect("execute trace");
    assert_eq!(trace_execute.attributes["execution_location"], "sandbox");
}
