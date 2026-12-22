//! Guarded HTTP client builder with SSRF protection, redirect limits, and bounded reads.

use std::net::IpAddr;
use std::str::FromStr;
use std::sync::Arc;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Proxy, Response, Url, redirect};
use serde_json::Value;

use nano_stream::CancellationToken;

use crate::config::{OpenAiConfig, ProxyConfig};
use crate::error::OpenAiError;

/// Maximum error body size read when turning a non-2xx response into [`OpenAiError::Http`].
pub(crate) const MAX_ERROR_BODY_BYTES: usize = 1024 * 1024;
/// Maximum response body size for non-streaming `/chat/completions`.
pub(crate) const MAX_CHAT_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum response body size for `/models`.
pub(crate) const MAX_MODELS_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum response body size for `/embeddings`.
pub(crate) const MAX_EMBEDDINGS_BODY_BYTES: usize = 32 * 1024 * 1024;
/// Maximum number of HTTP redirects followed.
pub(crate) const MAX_REDIRECTS: usize = 3;

/// Validates that an IP address is allowed for outbound provider requests.
///
/// Loopback and private LAN addresses remain allowed so local Ollama/vLLM/gateway
/// deployments work. Link-local (including cloud metadata `169.254.169.254`),
/// unspecified, multicast, and broadcast addresses are always rejected.
pub(crate) fn validate_ip(ip: IpAddr) -> Result<(), OpenAiError> {
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_link_local() || v4.is_unspecified() || v4.is_multicast() || v4.is_broadcast() {
                return Err(OpenAiError::ForbiddenAddress(format!(
                    "outbound URL resolves to a forbidden address ({v4})"
                )));
            }
            Ok(())
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return validate_ip(IpAddr::V4(v4));
            }
            let is_link_local = (v6.segments()[0] & 0xffc0) == 0xfe80;
            if is_link_local || v6.is_unspecified() || v6.is_multicast() {
                return Err(OpenAiError::ForbiddenAddress(format!(
                    "outbound URL resolves to a forbidden address ({v6})"
                )));
            }
            Ok(())
        }
    }
}

/// Validates URL scheme (`http`/`https`) and checks literal IP hosts immediately.
pub(crate) fn validate_url(raw: &str) -> Result<Url, OpenAiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(OpenAiError::InvalidConfig(
            "base_url must not be empty".into(),
        ));
    }
    let url = Url::parse(trimmed)
        .map_err(|err| OpenAiError::InvalidConfig(format!("invalid URL `{trimmed}`: {err}")))?;
    validate_parsed_url(&url)?;
    Ok(url)
}

fn validate_parsed_url(url: &Url) -> Result<(), OpenAiError> {
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(OpenAiError::ForbiddenAddress(format!(
                "unsupported URL scheme `{other}` (only http and https are allowed)"
            )));
        }
    }
    let Some(host) = url.host_str() else {
        return Err(OpenAiError::InvalidConfig(format!(
            "URL `{url}` is missing a host"
        )));
    };
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = IpAddr::from_str(unbracketed) {
        validate_ip(ip)?;
    }
    Ok(())
}

/// Custom DNS resolver rejecting any forbidden IP address (including DNS rebinding).
#[derive(Debug, Default)]
struct GuardedResolver;

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|err| Box::new(err) as Box<dyn std::error::Error + Send + Sync>)?;
            let mut safe = Vec::new();
            for addr in addrs {
                validate_ip(addr.ip())
                    .map_err(|err| Box::new(err) as Box<dyn std::error::Error + Send + Sync>)?;
                safe.push(addr);
            }
            if safe.is_empty() {
                let err = std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("DNS resolution returned no addresses for `{host}`"),
                );
                return Err(Box::new(err) as Box<dyn std::error::Error + Send + Sync>);
            }
            let iter: Addrs = Box::new(safe.into_iter());
            Ok(iter)
        })
    }
}

fn redirect_policy() -> redirect::Policy {
    redirect::Policy::custom(|attempt| {
        if attempt.previous().len() > MAX_REDIRECTS {
            return attempt.error(OpenAiError::ForbiddenAddress(format!(
                "too many redirects (max {MAX_REDIRECTS})"
            )));
        }
        let scheme = attempt.url().scheme();
        if scheme != "http" && scheme != "https" {
            let msg = format!("redirect to non-http(s) URL scheme `{scheme}`");
            return attempt.error(OpenAiError::ForbiddenAddress(msg));
        }
        if attempt
            .previous()
            .iter()
            .any(|prev| prev.scheme() == "https")
            && attempt.url().scheme() != "https"
        {
            return attempt.error(OpenAiError::ForbiddenAddress(
                "redirect downgrades https to http".into(),
            ));
        }
        if let Err(err) = validate_parsed_url(attempt.url()) {
            return attempt.error(err);
        }
        attempt.follow()
    })
}

/// Builds a configured `reqwest::Client` applying SSRF, timeout, redirect, and header rules.
pub(crate) fn build_http_client(config: &OpenAiConfig) -> Result<Client, OpenAiError> {
    validate_url(&config.base_url)?;

    let mut headers = HeaderMap::new();
    if let Some(api_key) = &config.api_key {
        let mut value = HeaderValue::from_str(&format!("Bearer {api_key}"))
            .map_err(|err| OpenAiError::InvalidConfig(format!("invalid api_key header: {err}")))?;
        value.set_sensitive(true);
        headers.insert(AUTHORIZATION, value);
    }
    for (name, raw_value) in &config.headers {
        let header_name = HeaderName::from_str(name).map_err(|err| {
            OpenAiError::InvalidConfig(format!("invalid header name `{name}`: {err}"))
        })?;
        let mut header_value = HeaderValue::from_str(raw_value).map_err(|err| {
            OpenAiError::InvalidConfig(format!("invalid header value for `{name}`: {err}"))
        })?;
        if name.eq_ignore_ascii_case("authorization") || name.eq_ignore_ascii_case("x-api-key") {
            header_value.set_sensitive(true);
        }
        headers.insert(header_name, header_value);
    }

    let mut builder = Client::builder()
        .connect_timeout(config.connect_timeout)
        .read_timeout(config.read_timeout)
        .default_headers(headers)
        .dns_resolver(Arc::new(GuardedResolver))
        .redirect(redirect_policy());

    match &config.proxy {
        ProxyConfig::None => {
            builder = builder.no_proxy();
        }
        ProxyConfig::Env => {}
        ProxyConfig::Url(url) => {
            let proxy = Proxy::all(url).map_err(|err| {
                OpenAiError::InvalidConfig(format!("invalid proxy URL `{url}`: {err}"))
            })?;
            builder = builder.no_proxy().proxy(proxy);
        }
    }

    builder
        .build()
        .map_err(|err| OpenAiError::Transport(format!("failed to build HTTP client: {err}")))
}

/// Maps a `reqwest::Error` into [`OpenAiError`], preserving [`OpenAiError::ForbiddenAddress`]
/// thrown by [`GuardedResolver`] or the redirect policy.
pub(crate) fn map_reqwest_error(err: reqwest::Error) -> OpenAiError {
    let text = err.to_string();
    if let Some(source) = find_forbidden_error(&err) {
        return OpenAiError::ForbiddenAddress(source);
    }
    if text.contains("forbidden outbound address") {
        return OpenAiError::ForbiddenAddress(text);
    }
    OpenAiError::Transport(text)
}

fn find_forbidden_error(err: &(dyn std::error::Error + 'static)) -> Option<String> {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(node) = current {
        if let Some(openai_err) = node.downcast_ref::<OpenAiError>()
            && let OpenAiError::ForbiddenAddress(msg) = openai_err
        {
            return Some(msg.clone());
        }
        current = node.source();
    }
    None
}

/// Reads an HTTP response body enforcing a hard byte limit.
pub(crate) async fn read_bounded_body(
    resp: &mut Response,
    max_bytes: usize,
) -> Result<Vec<u8>, OpenAiError> {
    let cancel = CancellationToken::new();
    read_bounded_body_with_cancel(resp, max_bytes, &cancel).await
}

/// Reads an HTTP response body enforcing a hard byte limit and cooperative
/// cancellation between chunks.
pub(crate) async fn read_bounded_body_with_cancel(
    resp: &mut Response,
    max_bytes: usize,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, OpenAiError> {
    let mut buf = Vec::new();
    loop {
        if cancel.is_cancelled() {
            return Err(OpenAiError::Cancelled);
        }
        let chunk = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(OpenAiError::Cancelled),
            chunk = resp.chunk() => chunk.map_err(map_reqwest_error)?,
        };
        let Some(chunk) = chunk else {
            break;
        };
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(OpenAiError::Decode(format!(
                "response body exceeded maximum size of {max_bytes} bytes"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Converts a non-2xx HTTP response into [`OpenAiError::Http`] using a bounded read.
pub(crate) async fn http_error_from_response(resp: Response) -> OpenAiError {
    let cancel = CancellationToken::new();
    http_error_from_response_with_cancel(resp, &cancel).await
}

/// Cancel-aware variant of [`http_error_from_response`].
pub(crate) async fn http_error_from_response_with_cancel(
    mut resp: Response,
    cancel: &CancellationToken,
) -> OpenAiError {
    let status = resp.status().as_u16();
    let bytes = match read_bounded_body_with_cancel(&mut resp, MAX_ERROR_BODY_BYTES, cancel).await {
        Ok(bytes) => bytes,
        Err(OpenAiError::Cancelled) => return OpenAiError::Cancelled,
        Err(err) => {
            return OpenAiError::Http {
                status,
                message: format!("HTTP {status} (failed to read error body: {err})"),
                body: None,
            };
        }
    };
    let parsed = serde_json::from_slice::<Value>(&bytes).ok();
    let message = parsed
        .as_ref()
        .and_then(|value| {
            value
                .get("error")
                .and_then(|err| err.get("message").or(Some(err)))
                .and_then(Value::as_str)
                .or_else(|| value.get("message").and_then(Value::as_str))
                .map(str::to_owned)
        })
        .filter(|msg| !msg.trim().is_empty())
        .unwrap_or_else(|| {
            let text = String::from_utf8_lossy(&bytes);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                format!("HTTP {status}")
            } else {
                let snippet: String = trimmed.chars().take(256).collect();
                snippet
            }
        });
    OpenAiError::Http {
        status,
        message,
        body: parsed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_ip_allows_loopback_and_private_lan() {
        for addr in [
            "127.0.0.1",
            "10.0.0.5",
            "172.16.1.2",
            "192.168.1.10",
            "8.8.8.8",
            "::1",
            "fc00::1",
        ] {
            let ip: IpAddr = addr.parse().expect("valid ip");
            assert!(validate_ip(ip).is_ok(), "expected {addr} to be allowed");
        }
    }

    #[test]
    fn validate_ip_blocks_link_local_unspecified_multicast_broadcast() {
        for addr in [
            "169.254.169.254",
            "169.254.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "fe80::1",
            "ff02::1",
            "::ffff:169.254.169.254",
            "::ffff:0.0.0.0",
        ] {
            let ip: IpAddr = addr.parse().expect("valid ip");
            assert!(
                matches!(validate_ip(ip), Err(OpenAiError::ForbiddenAddress(_))),
                "expected {addr} to be blocked"
            );
        }
    }

    #[test]
    fn validate_url_rejects_bad_schemes_and_literal_forbidden_ips() {
        assert!(matches!(
            validate_url("file:///etc/passwd"),
            Err(OpenAiError::ForbiddenAddress(_))
        ));
        assert!(matches!(
            validate_url("http://169.254.169.254/latest/meta-data/"),
            Err(OpenAiError::ForbiddenAddress(_))
        ));
        assert!(matches!(
            validate_url("http://[fe80::1]/v1"),
            Err(OpenAiError::ForbiddenAddress(_))
        ));
        assert!(matches!(
            validate_url(""),
            Err(OpenAiError::InvalidConfig(_))
        ));
        assert!(validate_url("http://127.0.0.1:8080/v1").is_ok());
        assert!(validate_url("https://api.openai.com/v1").is_ok());
    }
}
