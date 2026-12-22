//! JSON-RPC over stdio transport.

use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use nano_types::{GraphError, Result};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;

use crate::config::McpStdioConfig;
use crate::credentials::SecretValue;
use crate::transport::{Transport, parse_rpc_response, rpc_notification, rpc_request};

struct PendingRequest {
    method: String,
    sender: oneshot::Sender<Result<Value>>,
}

type PendingMap = Arc<Mutex<HashMap<u64, PendingRequest>>>;

/// Child-process JSON-RPC transport.
pub(crate) struct StdioTransport {
    server_name: String,
    writer: Mutex<ChildStdin>,
    pending: PendingMap,
    closed: AtomicBool,
    child: StdMutex<Option<Child>>,
    reader: StdMutex<Option<JoinHandle<()>>>,
}

impl StdioTransport {
    pub(crate) async fn spawn(
        server_name: String,
        config: &McpStdioConfig,
        credentials: &BTreeMap<String, SecretValue>,
    ) -> Result<Self> {
        let mut command = Command::new(&config.command);
        command
            .args(&config.args)
            .envs(&config.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for (env, secret) in credentials {
            command.env(env, secret.expose_secret());
        }
        let mut child = command.spawn().map_err(|error| {
            GraphError::Internal(format!(
                "mcp `{server_name}` failed to spawn stdio server: {error}"
            ))
        })?;
        let stdin = child.stdin.take().ok_or_else(|| {
            GraphError::Internal(format!(
                "mcp `{server_name}` stdio server has no stdin pipe"
            ))
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            GraphError::Internal(format!(
                "mcp `{server_name}` stdio server has no stdout pipe"
            ))
        })?;
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let reader_pending = Arc::clone(&pending);
        let reader_server = server_name.clone();
        let reader = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let fatal_error = loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let value: Value = match serde_json::from_str(trimmed) {
                            Ok(value) => value,
                            Err(error) => {
                                break format!(
                                    "mcp `{reader_server}` stdio server emitted invalid JSON: {error}"
                                );
                            }
                        };
                        if let Some(id) = value.get("id").and_then(Value::as_u64) {
                            let pending = reader_pending.lock().await.remove(&id);
                            if let Some(pending) = pending {
                                let result =
                                    parse_rpc_response(&reader_server, &pending.method, id, value);
                                let _ = pending.sender.send(result);
                            }
                            // Stale responses (for timed-out calls) are ignored.
                        } else if value.get("method").is_some() {
                            // Server-initiated notifications are not requests to the client.
                        } else {
                            break format!(
                                "mcp `{reader_server}` stdio server emitted a message without id or method"
                            );
                        }
                    }
                    Ok(None) => {
                        break format!("mcp `{reader_server}` stdio server closed stdout");
                    }
                    Err(error) => {
                        break format!("mcp `{reader_server}` stdio read failed: {error}");
                    }
                }
            };
            fail_all(&reader_pending, fatal_error).await;
        });
        Ok(Self {
            server_name,
            writer: Mutex::new(stdin),
            pending,
            closed: AtomicBool::new(false),
            child: StdMutex::new(Some(child)),
            reader: StdMutex::new(Some(reader)),
        })
    }

    async fn write_message(&self, payload: &Value) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(GraphError::Internal(format!(
                "mcp `{}` stdio transport is closed",
                self.server_name
            )));
        }
        let mut encoded = serde_json::to_vec(payload)?;
        encoded.push(b'\n');
        let mut writer = self.writer.lock().await;
        writer.write_all(&encoded).await.map_err(|error| {
            GraphError::Internal(format!(
                "mcp `{}` stdio write failed: {error}",
                self.server_name
            ))
        })?;
        writer.flush().await.map_err(|error| {
            GraphError::Internal(format!(
                "mcp `{}` stdio flush failed: {error}",
                self.server_name
            ))
        })
    }
}

async fn fail_all(pending: &PendingMap, message: String) {
    let mut map = pending.lock().await;
    let entries: Vec<PendingRequest> = map.drain().map(|(_, request)| request).collect();
    drop(map);
    for request in entries {
        let _ = request
            .sender
            .send(Err(GraphError::Internal(message.clone())));
    }
}

#[async_trait]
impl Transport for StdioTransport {
    async fn request(&self, id: u64, method: &str, params: Value) -> Result<Value> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(GraphError::Internal(format!(
                "mcp `{}` stdio transport is closed",
                self.server_name
            )));
        }
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().await.insert(
            id,
            PendingRequest {
                method: method.to_owned(),
                sender,
            },
        );
        let payload = rpc_request(id, method, params);
        if let Err(error) = self.write_message(&payload).await {
            self.pending.lock().await.remove(&id);
            return Err(error);
        }
        match receiver.await {
            Ok(result) => result,
            Err(_) => Err(GraphError::Internal(format!(
                "mcp `{}` stdio transport closed before responding to `{method}`",
                self.server_name
            ))),
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        let payload = rpc_notification(method, params);
        self.write_message(&payload).await
    }

    async fn cancel(&self, id: u64, reason: &str) -> Result<()> {
        self.pending.lock().await.remove(&id);
        let payload = rpc_notification(
            "notifications/cancelled",
            Some(serde_json::json!({
                "requestId": id,
                "reason": reason,
            })),
        );
        match tokio::time::timeout(Duration::from_secs(1), self.write_message(&payload)).await {
            Ok(result) => result,
            Err(_) => Err(GraphError::Internal(format!(
                "mcp `{}` stdio cancel notification timed out",
                self.server_name
            ))),
        }
    }

    async fn close(&self) -> Result<()> {
        if self.closed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        if let Some(reader) = self.reader.lock().ok().and_then(|mut guard| guard.take()) {
            reader.abort();
        }
        if let Some(mut child) = self.child.lock().ok().and_then(|mut guard| guard.take()) {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
        fail_all(
            &self.pending,
            format!("mcp `{}` stdio transport closed", self.server_name),
        )
        .await;
        Ok(())
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Ok(mut reader) = self.reader.lock()
            && let Some(reader) = reader.take()
        {
            reader.abort();
        }
        if let Ok(mut child) = self.child.lock()
            && let Some(mut child) = child.take()
        {
            let _ = child.start_kill();
            // Reap the killed child asynchronously so dropping a transport does
            // not leave a zombie behind.
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    let _ = child.wait().await;
                });
            }
        }
    }
}
