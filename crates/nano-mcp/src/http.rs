//! JSON-RPC over HTTP transport.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use nano_stream::CancellationToken;
use nano_types::{GraphError, Result};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;

use crate::config::McpHttpConfig;
use crate::credentials::{SecretValue, collect_secret_values, redact_text};
use crate::transport::{Transport, parse_rpc_response, rpc_notification, rpc_request};

/// HTTP JSON-RPC transport.
pub(crate) struct HttpTransport {
    server_name: String,
    client: reqwest::Client,
    url: reqwest::Url,
    headers: HeaderMap,
    session_id: Mutex<Option<String>>,
    secrets: Vec<String>,
    closed: CancellationToken,
}

impl HttpTransport {
    pub(crate) fn connect(
        server_name: String,
        config: &McpHttpConfig,
        credentials: &BTreeMap<String, SecretValue>,
    ) -> Result<Self> {
        let url = reqwest::Url::parse(&config.url)
            .map_err(|error| GraphError::InvalidGraph(format!("invalid mcp http url: {error}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(GraphError::InvalidGraph(
                "mcp http url must use http or https".into(),
            ));
        }
        if !host_allowed(&url, &config.network_allowlist) {
            return Err(GraphError::InvalidGraph(format!(
                "mcp `{server_name}` http host is not in network_allowlist"
            )));
        }
        let mut headers = HeaderMap::new();
        for (name, template) in &config.headers {
            let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
                GraphError::InvalidGraph(format!(
                    "mcp `{server_name}` has invalid http header name `{name}`"
                ))
            })?;
            let rendered = render_header_value(&server_name, name, template, credentials)?;
            let header_value = HeaderValue::from_str(&rendered).map_err(|_| {
                GraphError::InvalidGraph(format!(
                    "mcp `{server_name}` has invalid value for http header `{name}`"
                ))
            })?;
            headers.insert(header_name, header_value);
        }
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|error| {
                GraphError::Internal(format!(
                    "mcp `{server_name}` failed to build http client: {error}"
                ))
            })?;
        let secrets = collect_secret_values(credentials);
        Ok(Self {
            server_name,
            client,
            url,
            headers,
            session_id: Mutex::new(None),
            secrets,
            closed: CancellationToken::new(),
        })
    }

    fn redact(&self, message: impl Into<String>) -> String {
        redact_text(&message.into(), &self.secrets)
    }

    fn sanitize_error(&self, error: GraphError) -> GraphError {
        GraphError::Internal(self.redact(error.to_string()))
    }

    fn request_builder(&self) -> reqwest::RequestBuilder {
        let mut builder = self
            .client
            .post(self.url.clone())
            .headers(self.headers.clone());
        if let Ok(guard) = self.session_id.lock()
            && let Some(session_id) = guard.as_deref()
        {
            builder = builder.header("mcp-session-id", session_id);
        }
        builder
    }

    fn remember_session(&self, headers: &reqwest::header::HeaderMap) {
        if let Some(value) = headers
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.is_empty())
            && let Ok(mut guard) = self.session_id.lock()
        {
            *guard = Some(value.to_owned());
        }
    }
}

impl HttpTransport {
    async fn request_inner(&self, id: u64, method: &str, params: Value) -> Result<Value> {
        let payload = rpc_request(id, method, params);
        let response = self
            .request_builder()
            .json(&payload)
            .send()
            .await
            .map_err(|error| {
                GraphError::Internal(self.redact(format!(
                    "mcp `{}` http request `{method}` failed: {error}",
                    self.server_name
                )))
            })?;
        let status = response.status();
        self.remember_session(response.headers());
        let text = response.text().await.map_err(|error| {
            GraphError::Internal(self.redact(format!(
                "mcp `{}` http `{method}` response body failed: {error}",
                self.server_name
            )))
        })?;
        if !status.is_success() {
            let summary = truncate(&self.redact(text), 200);
            return Err(GraphError::Internal(format!(
                "mcp `{}` http `{method}` returned status {status}: {summary}",
                self.server_name
            )));
        }
        let value: Value = serde_json::from_str(&text).map_err(|error| {
            GraphError::Internal(self.redact(format!(
                "mcp `{}` http `{method}` returned invalid JSON: {error}",
                self.server_name
            )))
        })?;
        parse_rpc_response(&self.server_name, method, id, value)
            .map_err(|error| self.sanitize_error(error))
    }

    async fn notify_inner(&self, method: &str, params: Option<Value>) -> Result<()> {
        let payload = rpc_notification(method, params);
        let response = self
            .request_builder()
            .json(&payload)
            .send()
            .await
            .map_err(|error| {
                GraphError::Internal(self.redact(format!(
                    "mcp `{}` http notification `{method}` failed: {error}",
                    self.server_name
                )))
            })?;
        let status = response.status();
        self.remember_session(response.headers());
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            let summary = truncate(&self.redact(text), 200);
            return Err(GraphError::Internal(format!(
                "mcp `{}` http notification `{method}` returned status {status}: {summary}",
                self.server_name
            )));
        }
        Ok(())
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn request(&self, id: u64, method: &str, params: Value) -> Result<Value> {
        if self.closed.is_cancelled() {
            return Err(GraphError::Internal(format!(
                "mcp `{}` http transport is closed",
                self.server_name
            )));
        }
        let inner = self.request_inner(id, method, params);
        tokio::pin!(inner);
        tokio::select! {
            biased;
            () = self.closed.cancelled() => Err(GraphError::Internal(format!(
                "mcp `{}` http transport closed before `{method}` completed",
                self.server_name
            ))),
            result = &mut inner => result,
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        if self.closed.is_cancelled() {
            return Err(GraphError::Internal(format!(
                "mcp `{}` http transport is closed",
                self.server_name
            )));
        }
        let inner = self.notify_inner(method, params);
        tokio::pin!(inner);
        tokio::select! {
            biased;
            () = self.closed.cancelled() => Err(GraphError::Internal(format!(
                "mcp `{}` http transport closed before `{method}` completed",
                self.server_name
            ))),
            result = &mut inner => result,
        }
    }

    async fn cancel(&self, id: u64, reason: &str) -> Result<()> {
        let notify = self.notify(
            "notifications/cancelled",
            Some(serde_json::json!({
                "requestId": id,
                "reason": reason,
            })),
        );
        match tokio::time::timeout(Duration::from_secs(1), notify).await {
            Ok(result) => result,
            Err(_) => Err(GraphError::Internal(format!(
                "mcp `{}` http cancel notification timed out",
                self.server_name
            ))),
        }
    }

    async fn close(&self) -> Result<()> {
        self.closed.cancel();
        Ok(())
    }
}

fn render_header_value(
    server: &str,
    header_name: &str,
    template: &str,
    credentials: &BTreeMap<String, SecretValue>,
) -> Result<String> {
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        rendered.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            return Err(GraphError::InvalidGraph(format!(
                "mcp `{server}` http header `{header_name}` has an unclosed credential placeholder"
            )));
        };
        let name = &after[..end];
        let Some(secret) = credentials.get(name) else {
            return Err(GraphError::InvalidGraph(format!(
                "mcp `{server}` http header `{header_name}` references unresolved credential `{name}`"
            )));
        };
        rendered.push_str(secret.expose_secret());
        rest = &after[end + 1..];
    }
    rendered.push_str(rest);
    Ok(rendered)
}

fn truncate(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        value.to_owned()
    } else {
        let mut truncated: String = value.chars().take(max_chars).collect();
        truncated.push_str("...");
        truncated
    }
}

fn host_allowed(url: &reqwest::Url, allowlist: &[String]) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    let port = url.port_or_known_default();
    allowlist.iter().any(|entry| {
        let entry = entry.trim().to_ascii_lowercase();
        if entry.is_empty() {
            return false;
        }
        let (pattern_host, pattern_port) = split_host_port(&entry);
        if pattern_port.is_some() && pattern_port != port {
            return false;
        }
        host == pattern_host || host.ends_with(&format!(".{pattern_host}"))
    })
}

fn split_host_port(entry: &str) -> (String, Option<u16>) {
    if let Some(rest) = entry.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        let host = rest[..end].to_owned();
        let port = rest[end + 1..]
            .strip_prefix(':')
            .and_then(|value| value.parse::<u16>().ok());
        return (host, port);
    }
    if let Some((host, port)) = entry.rsplit_once(':')
        && let Ok(port) = port.parse::<u16>()
    {
        return (host.to_owned(), Some(port));
    }
    (entry.to_owned(), None)
}
