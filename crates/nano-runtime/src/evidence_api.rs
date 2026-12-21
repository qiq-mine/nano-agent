//! Minimal read-only evidence HTTP API over [`SessionManager`].
//!
//! This is the P0 query surface used by the Protocol Inspector before the
//! full `nano-service` HTTP/SSE server lands. It exposes the runtime session
//! evidence chain (audit, trace, eval) and can trigger the 20-case intake eval
//! against a real session so every eval row is linked to runtime trace events.

use std::net::SocketAddr;

use nano_types::{GraphError, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use crate::session::SessionManager;
use crate::trace::build_trace_tree;

/// Running evidence HTTP server bound to an ephemeral or configured address.
pub struct EvidenceServer {
    addr: SocketAddr,
    handle: JoinHandle<()>,
}

impl EvidenceServer {
    /// Returns the bound socket address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the base URL for local HTTP clients.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Stops the accept loop.
    pub fn stop(self) {
        self.handle.abort();
    }
}

/// Session evidence HTTP API backed by a [`SessionManager`].
#[derive(Clone)]
pub struct EvidenceApi {
    sessions: SessionManager,
}

#[derive(Debug, Deserialize)]
struct EvalTrigger {
    run_id: String,
    #[serde(default)]
    enable_rewrite: bool,
}

impl EvidenceApi {
    /// Creates an evidence API for sessions opened through `sessions`.
    pub fn new(sessions: SessionManager) -> Self {
        Self { sessions }
    }

    /// Binds a TCP listener and serves HTTP requests in the background.
    pub async fn bind(self, addr: impl AsRef<str>) -> Result<EvidenceServer> {
        let listener = TcpListener::bind(addr.as_ref())
            .await
            .map_err(|error| GraphError::Internal(format!("evidence api bind failed: {error}")))?;
        let addr = listener
            .local_addr()
            .map_err(|error| GraphError::Internal(format!("evidence api local_addr: {error}")))?;
        let handle = tokio::spawn(async move {
            while let Ok((stream, _peer)) = listener.accept().await {
                let api = self.clone();
                tokio::spawn(async move {
                    let _ = api.serve_connection(stream).await;
                });
            }
        });
        Ok(EvidenceServer { addr, handle })
    }

    /// Handles one logical request without a network socket.
    ///
    /// Returns the HTTP status code and JSON body. This is useful for direct
    /// tests and for embedding the query surface in another transport.
    pub async fn handle_request(&self, method: &str, target: &str, body: &[u8]) -> (u16, Value) {
        if method.eq_ignore_ascii_case("OPTIONS") {
            return (204, Value::Null);
        }
        let (path, query) = target
            .split_once('?')
            .map_or((target, ""), |(path, query)| (path, query));
        let segments: Vec<&str> = path
            .trim_matches('/')
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect();
        if path == "/health" || segments.as_slice() == ["health"] {
            if method.eq_ignore_ascii_case("GET") {
                return (200, json!({ "status": "ok" }));
            }
            return method_not_allowed(method);
        }
        if segments.len() != 3 || segments[0] != "sessions" {
            return (
                404,
                json!({ "code": "not_found", "message": format!("unknown path `{path}`") }),
            );
        }
        let session_id = percent_decode(segments[1]);
        let resource = segments[2];
        let session = self.sessions.open(session_id.clone());
        match (method.to_ascii_uppercase().as_str(), resource) {
            ("GET", "audit") => match session.audit().await {
                Ok(events) => (200, json!(events)),
                Err(error) => error_response(error),
            },
            ("GET", "trace") => match session.trace().await {
                Ok(events) => {
                    let tree = build_trace_tree(events.clone());
                    (
                        200,
                        json!({
                            "session_id": session_id,
                            "events": events,
                            "tree": tree,
                        }),
                    )
                }
                Err(error) => error_response(error),
            },
            ("GET", "eval") => {
                let params = parse_query(query);
                let result = if let Some(run_id) = params.get("run_id") {
                    session
                        .eval_run(run_id)
                        .await
                        .map(|run| run.into_iter().collect::<Vec<_>>())
                } else if let Some(turn_id) = params.get("turn_id") {
                    session.eval_runs_for_turn(turn_id).await
                } else {
                    session.eval_runs().await
                };
                match result {
                    Ok(runs) => (200, json!(runs)),
                    Err(error) => error_response(error),
                }
            }
            ("POST", "eval") => {
                let request: EvalTrigger = match serde_json::from_slice(body) {
                    Ok(request) => request,
                    Err(error) => {
                        return (
                            400,
                            json!({
                                "code": "bad_request",
                                "message": format!("invalid eval request: {error}"),
                            }),
                        );
                    }
                };
                match session
                    .run_intake_eval(&request.run_id, request.enable_rewrite)
                    .await
                {
                    Ok(run) => (200, json!(run)),
                    Err(error) => error_response(error),
                }
            }
            ("GET", _) | ("POST", _) => (
                404,
                json!({
                    "code": "not_found",
                    "message": format!("unknown session resource `{resource}`"),
                }),
            ),
            _ => method_not_allowed(method),
        }
    }

    async fn serve_connection(&self, mut stream: TcpStream) -> Result<()> {
        let mut buffer = Vec::with_capacity(4096);
        let mut chunk = [0_u8; 4096];
        let header_end = loop {
            let read = stream
                .read(&mut chunk)
                .await
                .map_err(|error| GraphError::Internal(format!("evidence read: {error}")))?;
            if read == 0 {
                return Ok(());
            }
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(position) = find_header_end(&buffer) {
                break position;
            }
            if buffer.len() > 64 * 1024 {
                return Ok(());
            }
        };
        let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
        let mut lines = head.split("\r\n");
        let request_line = lines.next().unwrap_or_default();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("GET").to_string();
        let target = parts.next().unwrap_or("/").to_string();
        let mut content_length = 0_usize;
        for line in lines {
            if let Some((name, value)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("content-length")
            {
                content_length = value.trim().parse::<usize>().unwrap_or(0);
            }
        }
        let body_start = header_end + 4;
        let mut body = buffer[body_start..].to_vec();
        while body.len() < content_length {
            let read = stream
                .read(&mut chunk)
                .await
                .map_err(|error| GraphError::Internal(format!("evidence body read: {error}")))?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read]);
        }
        body.truncate(content_length);
        let (status, value) = self.handle_request(&method, &target, body.as_slice()).await;
        write_response(&mut stream, status, &value).await?;
        Ok(())
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

async fn write_response(stream: &mut TcpStream, status: u16, value: &Value) -> Result<()> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Internal Server Error",
    };
    let body = if status == 204 {
        String::new()
    } else {
        serde_json::to_string(value)?
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
         Access-Control-Allow-Headers: content-type\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .await
        .map_err(|error| GraphError::Internal(format!("evidence write: {error}")))?;
    stream
        .flush()
        .await
        .map_err(|error| GraphError::Internal(format!("evidence flush: {error}")))?;
    Ok(())
}

fn method_not_allowed(method: &str) -> (u16, Value) {
    (
        405,
        json!({
            "code": "method_not_allowed",
            "message": format!("method `{method}` is not supported"),
        }),
    )
}

fn error_response(error: GraphError) -> (u16, Value) {
    (
        500,
        json!({
            "code": "internal_error",
            "message": error.to_string(),
        }),
    )
}

fn parse_query(query: &str) -> std::collections::HashMap<String, String> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(key), percent_decode(value))
        })
        .collect()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
                if let Ok(value) = u8::from_str_radix(hex, 16) {
                    output.push(value);
                    index += 3;
                    continue;
                }
                output.push(bytes[index]);
                index += 1;
            }
            b'+' => {
                output.push(b' ');
                index += 1;
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}
