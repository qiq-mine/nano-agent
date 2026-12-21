//! Out-of-band credential resolution for MCP transports.

use std::collections::BTreeMap;
use std::fmt;

use nano_types::{GraphError, Result};
use serde_json::Value;

use crate::config::McpCredentialRef;

/// Resolved secret value. `Debug` output is always redacted, and the value
/// intentionally implements neither `Serialize` nor `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(String);

impl SecretValue {
    /// Wraps a secret value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Exposes the secret to transport code or trusted callers.
    pub fn expose_secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretValue(***)")
    }
}

/// Resolves MCP credential references out-of-band.
pub trait CredentialResolver: Send + Sync {
    /// Resolves `reference`, returning an error when the credential is missing.
    fn resolve(&self, reference: &McpCredentialRef) -> Result<SecretValue>;
}

/// Resolves credentials from process environment variables.
#[derive(Clone, Copy, Debug, Default)]
pub struct EnvCredentialResolver;

impl CredentialResolver for EnvCredentialResolver {
    fn resolve(&self, reference: &McpCredentialRef) -> Result<SecretValue> {
        match std::env::var(&reference.env) {
            Ok(value) if !value.is_empty() => Ok(SecretValue::new(value)),
            _ => Err(GraphError::Internal(format!(
                "mcp credential `{}` is missing",
                reference.env
            ))),
        }
    }
}

/// Deterministic in-memory resolver, useful for tests and embedding.
#[derive(Clone, Debug, Default)]
pub struct MapCredentialResolver {
    values: BTreeMap<String, SecretValue>,
}

impl MapCredentialResolver {
    /// Creates an empty resolver.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a secret for environment variable name `env`.
    pub fn with_secret(mut self, env: impl Into<String>, value: impl Into<String>) -> Self {
        self.values.insert(env.into(), SecretValue::new(value));
        self
    }
}

impl CredentialResolver for MapCredentialResolver {
    fn resolve(&self, reference: &McpCredentialRef) -> Result<SecretValue> {
        self.values.get(&reference.env).cloned().ok_or_else(|| {
            GraphError::Internal(format!("mcp credential `{}` is missing", reference.env))
        })
    }
}

/// Collects distinct non-empty secret values for transport-layer redaction.
pub(crate) fn collect_secret_values(credentials: &BTreeMap<String, SecretValue>) -> Vec<String> {
    let mut values: Vec<String> = credentials
        .values()
        .map(|secret| secret.expose_secret().to_owned())
        .filter(|secret| !secret.is_empty())
        .collect();
    values.sort();
    values.dedup();
    values
}

/// Replaces every occurrence of a resolved secret with `***`.
pub(crate) fn redact_text(message: &str, secrets: &[String]) -> String {
    let mut redacted = message.to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            redacted = redacted.replace(secret, "***");
        }
    }
    redacted
}

/// Recursively redacts resolved secrets from all string values in JSON.
pub(crate) fn redact_json_value(value: &mut Value, secrets: &[String]) {
    match value {
        Value::String(text) => {
            let redacted = redact_text(text, secrets);
            if redacted != *text {
                *text = redacted;
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_json_value(item, secrets);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                redact_json_value(item, secrets);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Resolves every reference, failing closed on the first missing credential.
///
/// Errors intentionally mention only the variable name, never a resolved or
/// partially resolved value.
pub(crate) fn resolve_all(
    resolver: &dyn CredentialResolver,
    references: &[McpCredentialRef],
) -> Result<BTreeMap<String, SecretValue>> {
    let mut resolved = BTreeMap::new();
    for reference in references {
        if resolved.contains_key(&reference.env) {
            continue;
        }
        let secret = resolver.resolve(reference).map_err(|_| {
            GraphError::Internal(format!(
                "mcp credential `{}` is missing or unavailable",
                reference.env
            ))
        })?;
        if secret.expose_secret().is_empty() {
            return Err(GraphError::Internal(format!(
                "mcp credential `{}` is empty",
                reference.env
            )));
        }
        resolved.insert(reference.env.clone(), secret);
    }
    Ok(resolved)
}
