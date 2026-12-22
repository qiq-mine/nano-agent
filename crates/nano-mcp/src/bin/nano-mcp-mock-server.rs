//! Mock MCP server used by integration tests and local examples.
//!
//! Runs JSON-RPC over stdio by default, or over HTTP with `--http [addr]`.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{self, BufRead, BufWriter, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--http") {
        let addr = args
            .get(1)
            .cloned()
            .unwrap_or_else(|| "127.0.0.1:0".to_owned());
        if let Err(error) = serve_http(&addr) {
            eprintln!("mock http server failed: {error}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(error) = serve_stdio() {
        eprintln!("mock stdio server failed: {error}");
        std::process::exit(1);
    }
}

fn serve_stdio() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut writer = BufWriter::new(stdout.lock());
    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(trimmed) {
            Ok(request) => request,
            Err(_) => {
                let error = json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": "parse error" },
                });
                serde_json::to_writer(&mut writer, &error)?;
                writer.write_all(b"\n")?;
                writer.flush()?;
                continue;
            }
        };
        record_cancellation(&request);
        if let Some(response) = handle_rpc(request, None) {
            serde_json::to_writer(&mut writer, &response)?;
            writer.write_all(b"\n")?;
            writer.flush()?;
        }
    }
    Ok(())
}

fn serve_http(addr: &str) -> io::Result<()> {
    let listener = TcpListener::bind(addr)?;
    let local = listener.local_addr()?;
    println!("LISTENING {local}");
    io::stdout().flush()?;
    for stream in listener.incoming() {
        let stream = stream?;
        thread::spawn(move || {
            let _ = handle_http_connection(stream);
        });
    }
    Ok(())
}

fn handle_http_connection(mut stream: TcpStream) -> io::Result<()> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Ok(());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            break position;
        }
        if buffer.len() > 64 * 1024 {
            return write_http(&mut stream, 431, "Payload Too Large", "");
        }
    };
    let header_text = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or("/");
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    if method != "POST" || path.is_empty() {
        return write_http(&mut stream, 404, "Not Found", "");
    }
    let content_length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let body_start = header_end + 4;
    while buffer.len() < body_start + content_length {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let body = &buffer[body_start..buffer.len().min(body_start + content_length)];
    let request: Value = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(_) => {
            let response = json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32700, "message": "parse error" },
            });
            return write_http(&mut stream, 400, "Bad Request", &response.to_string());
        }
    };
    record_cancellation(&request);
    match handle_rpc(request, Some(&headers)) {
        Some(response) => write_http(&mut stream, 200, "OK", &response.to_string()),
        None => write_http_empty(&mut stream, 202, "Accepted"),
    }
}

fn write_http(stream: &mut TcpStream, status: u16, reason: &str, body: &str) -> io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

fn write_http_empty(stream: &mut TcpStream, status: u16, reason: &str) -> io::Result<()> {
    let response =
        format!("HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn record_cancellation(request: &Value) {
    if request.get("method").and_then(Value::as_str) != Some("notifications/cancelled") {
        return;
    }
    let Some(path) = std::env::var_os("NANO_MCP_MOCK_CANCEL_LOG") else {
        return;
    };
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let params = request.get("params").cloned().unwrap_or(Value::Null);
        let _ = writeln!(file, "{params}");
    }
}

fn handle_rpc(request: Value, headers: Option<&BTreeMap<String, String>>) -> Option<Value> {
    let object = request.as_object()?;
    let id = object.get("id").cloned();
    let method = object.get("method").and_then(Value::as_str)?;
    if method.starts_with("notifications/") {
        return None;
    }
    let id = id?;
    let params = object.get("params").cloned().unwrap_or_else(|| json!({}));
    match method {
        "initialize" => Some(ok_response(
            id,
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "nano-mcp-mock-server", "version": "0.2.0" },
            }),
        )),
        "ping" => Some(ok_response(id, json!({}))),
        "tools/list" => Some(ok_response(id, tools_list())),
        "tools/call" => Some(handle_tool_call(id, &params, headers)),
        _ => Some(error_response(
            id,
            -32601,
            format!("method not found: {method}"),
        )),
    }
}

fn tools_list() -> Value {
    let object_schema = json!({ "type": "object", "properties": {} });
    json!({
        "tools": [
            {
                "name": "echo",
                "description": "Echo input text.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "text": { "type": "string" } },
                    "required": ["text"],
                },
            },
            {
                "name": "hidden",
                "description": "Tool filtered by allowlist tests.",
                "inputSchema": object_schema,
            },
            {
                "name": "fail",
                "description": "Return an MCP tool-level error.",
                "inputSchema": object_schema,
            },
            {
                "name": "slow",
                "description": "Sleep before responding.",
                "inputSchema": object_schema,
            },
            {
                "name": "protocol_break",
                "description": "Return a JSON-RPC protocol error.",
                "inputSchema": object_schema,
            },
            {
                "name": "credential_probe",
                "description": "Report whether the stdio credential env is present.",
                "inputSchema": object_schema,
            },
            {
                "name": "credential_echo",
                "description": "Echo the stdio credential env in a result.",
                "inputSchema": object_schema,
            },
            {
                "name": "credential_error",
                "description": "Echo the stdio credential env in a tool error.",
                "inputSchema": object_schema,
            },
            {
                "name": "auth_probe",
                "description": "Report whether the HTTP credential header is present.",
                "inputSchema": object_schema,
            },
            {
                "name": "auth_echo",
                "description": "Echo the HTTP Authorization header in a result.",
                "inputSchema": object_schema,
            },
            {
                "name": "auth_error",
                "description": "Echo the HTTP Authorization header in a tool error.",
                "inputSchema": object_schema,
            },
            {
                "name": "auth_rpc_error",
                "description": "Echo the HTTP Authorization header in a JSON-RPC error.",
                "inputSchema": object_schema,
            },
        ],
    })
}

fn handle_tool_call(
    id: Value,
    params: &Value,
    headers: Option<&BTreeMap<String, String>>,
) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return error_response(id, -32602, "missing tool name".into());
    };
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    match name {
        "echo" | "hidden" => {
            let text = arguments
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            ok_response(
                id,
                json!({
                    "content": [{ "type": "text", "text": text }],
                    "structuredContent": arguments,
                    "isError": false,
                }),
            )
        }
        "fail" => ok_response(
            id,
            json!({
                "content": [{ "type": "text", "text": "intentional failure" }],
                "isError": true,
            }),
        ),
        "slow" => {
            thread::sleep(Duration::from_millis(300));
            ok_response(
                id,
                json!({
                    "content": [{ "type": "text", "text": "slow done" }],
                    "isError": false,
                }),
            )
        }
        "protocol_break" => error_response(id, -32603, "mock protocol failure".into()),
        "credential_probe" => {
            let value = std::env::var("MCP_TEST_TOKEN").unwrap_or_default();
            ok_response(
                id,
                json!({
                    "content": [{ "type": "text", "text": "probed" }],
                    "structuredContent": {
                        "present": !value.is_empty(),
                        "length": value.len(),
                    },
                    "isError": false,
                }),
            )
        }
        "credential_echo" => {
            let value = std::env::var("MCP_TEST_TOKEN").unwrap_or_default();
            ok_response(
                id,
                json!({
                    "content": [{ "type": "text", "text": format!("secret={value}") }],
                    "structuredContent": { "token": value },
                    "isError": false,
                }),
            )
        }
        "credential_error" => {
            let value = std::env::var("MCP_TEST_TOKEN").unwrap_or_default();
            ok_response(
                id,
                json!({
                    "content": [{ "type": "text", "text": format!("token={value}") }],
                    "isError": true,
                }),
            )
        }
        "auth_probe" => {
            let authorization = headers
                .and_then(|headers| headers.get("authorization"))
                .cloned()
                .unwrap_or_default();
            let expected = std::env::var("NANO_MCP_MOCK_EXPECTED_AUTH").ok();
            let token = authorization.strip_prefix("Bearer ").unwrap_or_default();
            let authorized = expected
                .as_deref()
                .is_some_and(|expected| authorization == expected);
            ok_response(
                id,
                json!({
                    "content": [{ "type": "text", "text": "probed" }],
                    "structuredContent": {
                        "has_authorization": !authorization.is_empty(),
                        "credential_length": token.len(),
                        "authorized": authorized,
                    },
                    "isError": false,
                }),
            )
        }
        "auth_echo" => {
            let authorization = headers
                .and_then(|headers| headers.get("authorization"))
                .cloned()
                .unwrap_or_default();
            ok_response(
                id,
                json!({
                    "content": [{ "type": "text", "text": format!("auth={authorization}") }],
                    "structuredContent": { "authorization": authorization },
                    "isError": false,
                }),
            )
        }
        "auth_error" => {
            let authorization = headers
                .and_then(|headers| headers.get("authorization"))
                .cloned()
                .unwrap_or_default();
            ok_response(
                id,
                json!({
                    "content": [{ "type": "text", "text": format!("auth={authorization}") }],
                    "isError": true,
                }),
            )
        }
        "auth_rpc_error" => {
            let authorization = headers
                .and_then(|headers| headers.get("authorization"))
                .cloned()
                .unwrap_or_default();
            error_response(
                id,
                -32603,
                format!("mock protocol failure with auth={authorization}"),
            )
        }
        other => error_response(id, -32602, format!("unknown tool: {other}")),
    }
}

fn ok_response(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn error_response(id: Value, code: i64, message: String) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        },
    })
}
