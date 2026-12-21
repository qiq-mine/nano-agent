//! Transport abstraction and JSON-RPC 2.0 envelope helpers.

use async_trait::async_trait;
use nano_types::{GraphError, Result};
use serde_json::{Value, json};

/// One MCP JSON-RPC transport.
#[async_trait]
pub(crate) trait Transport: Send + Sync {
    /// Sends a request with a caller-assigned numeric id and awaits its result.
    async fn request(&self, id: u64, method: &str, params: Value) -> Result<Value>;

    /// Sends a JSON-RPC notification (no response expected).
    async fn notify(&self, method: &str, params: Option<Value>) -> Result<()>;

    /// Best-effort request cancellation after a timeout or abort.
    async fn cancel(&self, id: u64, reason: &str) -> Result<()>;

    /// Closes the underlying transport and reaps resources.
    async fn close(&self) -> Result<()>;
}

/// Builds a JSON-RPC 2.0 request payload.
pub(crate) fn rpc_request(id: u64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

/// Builds a JSON-RPC 2.0 notification payload.
pub(crate) fn rpc_notification(method: &str, params: Option<Value>) -> Value {
    let mut payload = json!({
        "jsonrpc": "2.0",
        "method": method,
    });
    if let Some(params) = params {
        payload["params"] = params;
    }
    payload
}

/// Validates a JSON-RPC 2.0 response envelope and extracts `result`.
pub(crate) fn parse_rpc_response(
    server: &str,
    method: &str,
    expected_id: u64,
    value: Value,
) -> Result<Value> {
    let Some(object) = value.as_object() else {
        return Err(GraphError::Internal(format!(
            "mcp `{server}` `{method}` returned a non-object JSON-RPC response"
        )));
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(GraphError::Internal(format!(
            "mcp `{server}` `{method}` returned a non-JSON-RPC-2.0 response"
        )));
    }
    let response_id = object.get("id").and_then(Value::as_u64);
    if response_id != Some(expected_id) {
        return Err(GraphError::Internal(format!(
            "mcp `{server}` `{method}` response id mismatch: expected {expected_id}"
        )));
    }
    if let Some(error) = object.get("error")
        && !error.is_null()
    {
        let code = error.get("code").and_then(Value::as_i64).unwrap_or(-32603);
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        return Err(GraphError::Internal(format!(
            "mcp `{server}` `{method}` JSON-RPC error {code}: {message}"
        )));
    }
    object.get("result").cloned().ok_or_else(|| {
        GraphError::Internal(format!(
            "mcp `{server}` `{method}` response is missing `result`"
        ))
    })
}
