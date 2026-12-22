//! Shared provider HTTP client helpers and redacted error mapping.

use std::time::Duration;

use nano_stream::CancellationToken;
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{Client, RequestBuilder, Response};
use serde_json::Value;

use crate::credential::redact_text;
use crate::error::ProviderError;

pub(crate) const MAX_RESPONSE_BODY_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_ERROR_BODY_BYTES: usize = 1024 * 1024;

/// Result of a successful JSON HTTP call.
pub(crate) struct JsonResponse {
    pub(crate) body: Value,
    pub(crate) request_id: Option<String>,
}

pub(crate) fn build_http_client() -> Result<Client, ProviderError> {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|error| {
            ProviderError::InvalidConfig(format!("failed to build provider HTTP client: {error}"))
        })
}

pub(crate) fn is_retryable_status(status: u16) -> bool {
    status == 429 || (500..=599).contains(&status)
}

pub(crate) fn request_id_from_headers(headers: &HeaderMap) -> Option<String> {
    for name in ["request-id", "x-request-id", "anthropic-request-id"] {
        if let Some(value) = headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.trim().is_empty())
        {
            return Some(value.trim().to_owned());
        }
    }
    None
}

async fn read_bounded_with_cancel(
    provider: &str,
    mut response: Response,
    max_bytes: usize,
    secrets: &[String],
    cancel: &CancellationToken,
) -> Result<Vec<u8>, ProviderError> {
    let mut buffer = Vec::new();
    loop {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let chunk = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ProviderError::Cancelled),
            chunk = response.chunk() => chunk.map_err(|error| transport_error(provider, &error, secrets))?,
        };
        let Some(chunk) = chunk else {
            break;
        };
        if buffer.len().saturating_add(chunk.len()) > max_bytes {
            return Ok(Vec::new());
        }
        buffer.extend_from_slice(&chunk);
    }
    Ok(buffer)
}

fn extract_error_message(bytes: &[u8]) -> String {
    if let Ok(value) = serde_json::from_slice::<Value>(bytes) {
        if let Some(message) = value
            .get("error")
            .and_then(|error| error.get("message").or(Some(error)))
            .and_then(Value::as_str)
            .or_else(|| value.get("message").and_then(Value::as_str))
            .filter(|message| !message.trim().is_empty())
        {
            return message.to_owned();
        }
        if value.is_object() || value.is_array() {
            return value.to_string();
        }
    }
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        "empty error body".into()
    } else {
        trimmed.chars().take(256).collect()
    }
}

pub(crate) async fn response_json_with_cancel(
    provider: &str,
    response: Response,
    secrets: &[String],
    cancel: &CancellationToken,
) -> Result<JsonResponse, ProviderError> {
    let status = response.status();
    let request_id =
        request_id_from_headers(response.headers()).map(|value| redact_text(&value, secrets));
    if !status.is_success() {
        let bytes = match read_bounded_with_cancel(
            provider,
            response,
            MAX_ERROR_BODY_BYTES,
            secrets,
            cancel,
        )
        .await
        {
            Ok(bytes) => bytes,
            Err(ProviderError::Cancelled) => return Err(ProviderError::Cancelled),
            Err(_) => Vec::new(),
        };
        let message = redact_text(&extract_error_message(&bytes), secrets);
        return Err(ProviderError::Http {
            provider: provider.to_owned(),
            status: status.as_u16(),
            message,
            retryable: is_retryable_status(status.as_u16()),
        });
    }
    let bytes =
        read_bounded_with_cancel(provider, response, MAX_RESPONSE_BODY_BYTES, secrets, cancel)
            .await?;
    if bytes.is_empty() {
        return Err(ProviderError::EmptyResponse(format!(
            "provider `{provider}` returned an empty body"
        )));
    }
    let body = serde_json::from_slice::<Value>(&bytes).map_err(|error| {
        ProviderError::Decode(redact_text(
            &format!("provider `{provider}` returned invalid JSON: {error}"),
            secrets,
        ))
    })?;
    Ok(JsonResponse { body, request_id })
}

pub(crate) fn transport_error(
    provider: &str,
    error: &reqwest::Error,
    secrets: &[String],
) -> ProviderError {
    ProviderError::Transport {
        provider: provider.to_owned(),
        message: redact_text(&error.to_string(), secrets),
        retryable: true,
    }
}

pub(crate) async fn send_for_json_with_cancel(
    provider: &str,
    request: RequestBuilder,
    secrets: &[String],
    cancel: &CancellationToken,
) -> Result<JsonResponse, ProviderError> {
    if cancel.is_cancelled() {
        return Err(ProviderError::Cancelled);
    }
    let response = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(ProviderError::Cancelled),
        response = request.send() => response.map_err(|error| transport_error(provider, &error, secrets))?,
    };
    response_json_with_cancel(provider, response, secrets, cancel).await
}

pub(crate) fn sensitive_header(value: &str) -> Result<HeaderValue, ProviderError> {
    HeaderValue::from_str(value).map_err(|_| {
        ProviderError::InvalidConfig("provider credential contains invalid header bytes".into())
    })
}
