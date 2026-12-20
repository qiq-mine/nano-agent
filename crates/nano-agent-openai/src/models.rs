//! `/models` listing and endpoint connectivity probe.

use std::collections::BTreeSet;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::OpenAiClient;
use crate::error::OpenAiError;
use crate::http::{
    MAX_MODELS_BODY_BYTES, http_error_from_response, map_reqwest_error, read_bounded_body,
};

/// One model advertised by an OpenAI-compatible `/models` endpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// Model identifier (with any leading `models/` prefix stripped).
    pub id: String,
    /// Optional owner string reported by the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
    /// Optional Unix timestamp when the model was created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<u64>,
    /// Raw JSON representation returned by the endpoint.
    #[serde(default)]
    pub raw: Value,
}

/// Result of a connectivity check performed by [`OpenAiClient::probe`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeResult {
    /// `true` when the endpoint returned a 2xx response.
    pub ok: bool,
    /// Round-trip latency in milliseconds.
    pub latency_ms: u64,
    /// HTTP status code when a response was received.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// Human-readable error message when `ok` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl OpenAiClient {
    /// Lists models advertised by `GET {models_url}`.
    ///
    /// Leniently decodes:
    /// 1. OpenAI format: `{"data": [{"id": "...", "owned_by": ..., "created": ...}]}`
    /// 2. Gemini format: `{"models": [{"name": "models/..."}]}`
    /// 3. Plain JSON string array: `["model-a", "model-b"]`
    pub async fn list_models(&self) -> Result<Vec<ModelInfo>, OpenAiError> {
        let mut resp = self
            .http()
            .get(self.config().models_url())
            .timeout(self.config().probe_timeout)
            .send()
            .await
            .map_err(map_reqwest_error)?;
        if !resp.status().is_success() {
            return Err(http_error_from_response(resp).await);
        }
        let bytes = read_bounded_body(&mut resp, MAX_MODELS_BODY_BYTES).await?;
        let payload: Value = serde_json::from_slice(&bytes)
            .map_err(|err| OpenAiError::Decode(format!("invalid /models JSON: {err}")))?;
        Ok(parse_models_payload(&payload))
    }

    /// Probes connectivity and authentication against `GET {models_url}`.
    pub async fn probe(&self) -> ProbeResult {
        let start = Instant::now();
        let result = self
            .http()
            .get(self.config().models_url())
            .timeout(self.config().probe_timeout)
            .send()
            .await;
        let latency_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);

        let resp = match result {
            Ok(resp) => resp,
            Err(err) => {
                let mapped = map_reqwest_error(err);
                return ProbeResult {
                    ok: false,
                    latency_ms,
                    status: None,
                    error: Some(mapped.to_string()),
                };
            }
        };

        let status = resp.status().as_u16();
        if resp.status().is_success() {
            return ProbeResult {
                ok: true,
                latency_ms,
                status: Some(status),
                error: None,
            };
        }

        let error = if status == 401 || status == 403 {
            format!("authentication rejected by provider (HTTP {status})")
        } else {
            format!("provider returned HTTP {status}")
        };
        ProbeResult {
            ok: false,
            latency_ms,
            status: Some(status),
            error: Some(error),
        }
    }
}

/// Parses OpenAI, Gemini, or plain string array `/models` payloads, deduplicating by ID.
pub(crate) fn parse_models_payload(payload: &Value) -> Vec<ModelInfo> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    if let Some(items) = payload.get("data").and_then(Value::as_array) {
        for item in items {
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                let owned_by = item
                    .get("owned_by")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let created = item.get("created").and_then(Value::as_u64);
                push_unique_model(&mut seen, &mut out, id, owned_by, created, item.clone());
            }
        }
        if !out.is_empty() {
            return out;
        }
    }

    if let Some(items) = payload.get("models").and_then(Value::as_array) {
        for item in items {
            if let Some(name) = item
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| item.get("id").and_then(Value::as_str))
            {
                push_unique_model(&mut seen, &mut out, name, None, None, item.clone());
            }
        }
        if !out.is_empty() {
            return out;
        }
    }

    if let Some(items) = payload.as_array() {
        for item in items {
            if let Some(id) = item.as_str() {
                push_unique_model(&mut seen, &mut out, id, None, None, item.clone());
            }
        }
    }

    out
}

fn push_unique_model(
    seen: &mut BTreeSet<String>,
    out: &mut Vec<ModelInfo>,
    raw_id: &str,
    owned_by: Option<String>,
    created: Option<u64>,
    raw: Value,
) {
    let cleaned = raw_id.trim();
    let cleaned = cleaned.strip_prefix("models/").unwrap_or(cleaned).trim();
    if cleaned.is_empty() || !seen.insert(cleaned.to_owned()) {
        return;
    }
    out.push(ModelInfo {
        id: cleaned.to_owned(),
        owned_by,
        created,
        raw,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_openai_gemini_and_plain_array_shapes() {
        let openai = json!({
            "data": [
                { "id": "gpt-4o", "owned_by": "openai", "created": 123 },
                { "id": "gpt-4o" },
                { "id": "  " },
                { "id": "deepseek-chat", "owned_by": "deepseek" }
            ]
        });
        let parsed = parse_models_payload(&openai);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "gpt-4o");
        assert_eq!(parsed[0].owned_by.as_deref(), Some("openai"));
        assert_eq!(parsed[0].created, Some(123));
        assert_eq!(parsed[1].id, "deepseek-chat");

        let gemini = json!({
            "models": [
                { "name": "models/gemini-2.5-flash" },
                { "name": "gemini-2.5-flash" },
                { "name": "models/gemini-2.5-pro" }
            ]
        });
        let parsed = parse_models_payload(&gemini);
        let ids: Vec<&str> = parsed.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["gemini-2.5-flash", "gemini-2.5-pro"]);

        let plain = json!(["qwen2.5", "llama3", "qwen2.5"]);
        let parsed = parse_models_payload(&plain);
        let ids: Vec<&str> = parsed.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["qwen2.5", "llama3"]);
    }
}
