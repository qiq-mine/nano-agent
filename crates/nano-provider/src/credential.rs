//! Credential references, redacted secret values, and out-of-band resolvers.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use nano_prebuilt::Message;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

use crate::error::ProviderError;

/// Where a credential value is stored outside provider configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialSource {
    /// In-memory test/embedding resolver.
    Memory,
    /// Process environment variable.
    Env,
    /// OS keychain or a pluggable command backend.
    Keychain,
    /// External secret-manager adapter.
    SecretManager,
    /// File on disk.
    File,
}

impl CredentialSource {
    /// Returns the stable snake_case source label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Env => "env",
            Self::Keychain => "keychain",
            Self::SecretManager => "secret_manager",
            Self::File => "file",
        }
    }
}

impl fmt::Display for CredentialSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Serializable reference to a credential. Plaintext never appears here.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CredentialRef {
    /// Credential source kind.
    pub source: CredentialSource,
    /// Logical credential name, or environment variable name for `env`.
    pub name: String,
    /// Optional source-specific key, such as an env var name or secret field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

impl CredentialRef {
    /// Creates a reference for `source` and `name`.
    pub fn new(source: CredentialSource, name: impl Into<String>) -> Self {
        Self {
            source,
            name: name.into(),
            key: None,
        }
    }

    /// Creates an in-memory credential reference.
    pub fn memory(name: impl Into<String>) -> Self {
        Self::new(CredentialSource::Memory, name)
    }

    /// Creates an environment-variable credential reference.
    pub fn env(name: impl Into<String>) -> Self {
        Self::new(CredentialSource::Env, name)
    }

    /// Creates a keychain credential reference.
    pub fn keychain(name: impl Into<String>) -> Self {
        Self::new(CredentialSource::Keychain, name)
    }

    /// Creates a secret-manager credential reference.
    pub fn secret_manager(name: impl Into<String>) -> Self {
        Self::new(CredentialSource::SecretManager, name)
    }

    /// Creates a file credential reference.
    pub fn file(name: impl Into<String>) -> Self {
        Self::new(CredentialSource::File, name)
    }

    /// Attaches a source-specific key.
    pub fn with_key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// Validates the reference without resolving any secret.
    pub fn validate(&self) -> Result<(), ProviderError> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(ProviderError::InvalidConfig(
                "credential reference name must not be empty".into(),
            ));
        }
        if self.name.contains('\0') {
            return Err(ProviderError::InvalidConfig(
                "credential reference name must not contain NUL".into(),
            ));
        }
        if let Some(key) = &self.key
            && (key.trim().is_empty() || key.contains('\0'))
        {
            return Err(ProviderError::InvalidConfig(
                "credential reference key must be non-empty and contain no NUL".into(),
            ));
        }
        Ok(())
    }
}

/// Resolved secret value. `Debug`, `Display`, and serde serialization always
/// render `***`; only [`Self::expose_secret`] returns the plaintext.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(String);

impl SecretValue {
    /// Wraps a secret value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Exposes the plaintext secret to trusted transport/authentication code.
    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    /// Returns whether the secret is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretValue(***)")
    }
}

impl fmt::Display for SecretValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("***")
    }
}

impl Serialize for SecretValue {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str("***")
    }
}

impl From<String> for SecretValue {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for SecretValue {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Out-of-band credential resolver. Implementations must fail closed.
pub trait CredentialResolver: Send + Sync {
    /// Resolves `reference` into a secret value.
    fn resolve(&self, reference: &CredentialRef) -> Result<SecretValue, ProviderError>;
}

impl<R> CredentialResolver for Arc<R>
where
    R: CredentialResolver + ?Sized,
{
    fn resolve(&self, reference: &CredentialRef) -> Result<SecretValue, ProviderError> {
        (**self).resolve(reference)
    }
}

fn unsupported(resolver: &'static str, reference: &CredentialRef) -> ProviderError {
    ProviderError::UnsupportedCredentialSource {
        resolver,
        credential_source: reference.source,
    }
}

fn validate_and_lookup(reference: &CredentialRef) -> Result<(), ProviderError> {
    reference.validate()
}

fn non_empty(
    reference: &CredentialRef,
    secret: SecretValue,
    context: &str,
) -> Result<SecretValue, ProviderError> {
    if secret.is_empty() {
        return Err(ProviderError::MissingCredential(format!(
            "{context} `{}` resolved to an empty value",
            reference.name
        )));
    }
    Ok(secret)
}

/// In-memory credential resolver for tests and embedding.
#[derive(Clone, Debug, Default)]
pub struct MemoryCredentialResolver {
    entries: BTreeMap<(String, Option<String>), SecretValue>,
}

impl MemoryCredentialResolver {
    /// Creates an empty resolver.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores a secret for a memory credential name without a key.
    pub fn with_secret(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.insert(name, None, value);
        self
    }

    /// Stores a secret for a memory credential name and optional key.
    pub fn with_keyed_secret(
        mut self,
        name: impl Into<String>,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        self.insert(name, Some(key.into()), value);
        self
    }

    /// Inserts or replaces a secret.
    pub fn insert(
        &mut self,
        name: impl Into<String>,
        key: Option<String>,
        value: impl Into<String>,
    ) {
        self.entries
            .insert((name.into(), key), SecretValue::new(value));
    }
}

impl CredentialResolver for MemoryCredentialResolver {
    fn resolve(&self, reference: &CredentialRef) -> Result<SecretValue, ProviderError> {
        if reference.source != CredentialSource::Memory {
            return Err(unsupported("memory", reference));
        }
        validate_and_lookup(reference)?;
        let exact = self
            .entries
            .get(&(reference.name.clone(), reference.key.clone()));
        if let Some(secret) = exact {
            return non_empty(reference, secret.clone(), "memory credential");
        }
        if reference.key.is_some()
            && let Some(secret) = self.entries.get(&(reference.name.clone(), None))
        {
            return non_empty(reference, secret.clone(), "memory credential");
        }
        Err(ProviderError::MissingCredential(format!(
            "memory credential `{}` was not found",
            reference.name
        )))
    }
}

/// Resolves `env` credential references from process environment variables.
///
/// `CredentialRef.key` overrides `CredentialRef.name` as the variable name.
#[derive(Clone, Copy, Debug, Default)]
pub struct EnvCredentialResolver;

impl EnvCredentialResolver {
    /// Creates an environment resolver.
    pub const fn new() -> Self {
        Self
    }
}

impl CredentialResolver for EnvCredentialResolver {
    fn resolve(&self, reference: &CredentialRef) -> Result<SecretValue, ProviderError> {
        if reference.source != CredentialSource::Env {
            return Err(unsupported("env", reference));
        }
        validate_and_lookup(reference)?;
        let variable = reference.key.as_deref().unwrap_or(&reference.name);
        if variable.is_empty()
            || variable.contains('=')
            || variable.contains('\0')
            || variable.chars().any(char::is_whitespace)
        {
            return Err(ProviderError::InvalidConfig(format!(
                "invalid env credential variable name `{variable}`"
            )));
        }
        match std::env::var(variable) {
            Ok(value) if !value.is_empty() => Ok(SecretValue::new(value)),
            Ok(_) => Err(ProviderError::MissingCredential(format!(
                "environment credential `{variable}` is empty"
            ))),
            Err(_) => Err(ProviderError::MissingCredential(format!(
                "environment credential `{variable}` is missing"
            ))),
        }
    }
}

/// Pluggable keychain backend.
pub trait KeychainBackend: Send + Sync {
    /// Resolves a `keychain` credential reference.
    fn get_secret(&self, reference: &CredentialRef) -> Result<SecretValue, ProviderError>;
}

/// Keychain backend that invokes an external command.
///
/// The credential name and optional key are passed as the
/// `NANO_CREDENTIAL_NAME` and `NANO_CREDENTIAL_KEY` environment variables. The
/// command must write the plaintext secret to stdout; trailing newlines are
/// stripped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandKeychainBackend {
    program: String,
    args: Vec<String>,
}

impl CommandKeychainBackend {
    /// Creates a command backend for `program`.
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
        }
    }

    /// Appends one command argument.
    pub fn with_arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Appends multiple command arguments.
    pub fn with_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }
}

impl KeychainBackend for CommandKeychainBackend {
    fn get_secret(&self, reference: &CredentialRef) -> Result<SecretValue, ProviderError> {
        if reference.source != CredentialSource::Keychain {
            return Err(unsupported("keychain-command", reference));
        }
        reference.validate()?;
        if self.program.trim().is_empty() {
            return Err(ProviderError::KeychainUnavailable(
                "keychain command program must not be empty".into(),
            ));
        }
        let output = std::process::Command::new(&self.program)
            .args(&self.args)
            .env("NANO_CREDENTIAL_NAME", &reference.name)
            .env(
                "NANO_CREDENTIAL_KEY",
                reference.key.as_deref().unwrap_or_default(),
            )
            .output()
            .map_err(|error| {
                ProviderError::KeychainUnavailable(format!(
                    "keychain command `{}` is unavailable: {error}",
                    self.program
                ))
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let snippet: String = stderr.trim().chars().take(200).collect();
            return Err(ProviderError::KeychainUnavailable(format!(
                "keychain command `{}` exited with {}: {snippet}",
                self.program, output.status
            )));
        }
        let text = String::from_utf8(output.stdout).map_err(|_| {
            ProviderError::KeychainUnavailable("keychain command output was not valid UTF-8".into())
        })?;
        let trimmed = text.trim_end_matches(['\r', '\n']).to_owned();
        non_empty(reference, SecretValue::new(trimmed), "keychain credential")
    }
}

/// Resolves `keychain` references through a pluggable backend.
#[derive(Clone, Default)]
pub struct KeychainCredentialResolver {
    backend: Option<Arc<dyn KeychainBackend>>,
}

impl fmt::Debug for KeychainCredentialResolver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KeychainCredentialResolver")
            .field("has_backend", &self.backend.is_some())
            .finish()
    }
}

impl KeychainCredentialResolver {
    /// Creates a resolver with no system backend configured; resolution returns
    /// an explicit unavailable error.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a resolver backed by `backend`.
    pub fn with_backend<B>(backend: B) -> Self
    where
        B: KeychainBackend + 'static,
    {
        Self {
            backend: Some(Arc::new(backend)),
        }
    }

    /// Creates a resolver backed by a shared backend.
    pub fn from_shared(backend: Arc<dyn KeychainBackend>) -> Self {
        Self {
            backend: Some(backend),
        }
    }

    /// Creates a resolver backed by an external command.
    pub fn command(program: impl Into<String>) -> Self {
        Self::with_backend(CommandKeychainBackend::new(program))
    }
}

impl CredentialResolver for KeychainCredentialResolver {
    fn resolve(&self, reference: &CredentialRef) -> Result<SecretValue, ProviderError> {
        if reference.source != CredentialSource::Keychain {
            return Err(unsupported("keychain", reference));
        }
        reference.validate()?;
        let Some(backend) = &self.backend else {
            return Err(ProviderError::KeychainUnavailable(
                "no system keychain backend is available; configure a command or custom backend"
                    .into(),
            ));
        };
        backend.get_secret(reference)
    }
}

/// Pluggable secret-manager backend adapter.
pub trait SecretManagerBackend: Send + Sync {
    /// Returns `Ok(None)` when the secret does not exist.
    fn get_secret(&self, reference: &CredentialRef) -> Result<Option<SecretValue>, ProviderError>;
}

/// Resolves `secret_manager` references through a [`SecretManagerBackend`].
pub struct SecretManagerResolver {
    backend: Arc<dyn SecretManagerBackend>,
}

impl fmt::Debug for SecretManagerResolver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SecretManagerResolver")
            .finish_non_exhaustive()
    }
}

impl SecretManagerResolver {
    /// Creates a resolver backed by `backend`.
    pub fn new<B>(backend: B) -> Self
    where
        B: SecretManagerBackend + 'static,
    {
        Self {
            backend: Arc::new(backend),
        }
    }

    /// Creates a resolver backed by a shared backend.
    pub fn from_shared(backend: Arc<dyn SecretManagerBackend>) -> Self {
        Self { backend }
    }
}

impl CredentialResolver for SecretManagerResolver {
    fn resolve(&self, reference: &CredentialRef) -> Result<SecretValue, ProviderError> {
        if reference.source != CredentialSource::SecretManager {
            return Err(unsupported("secret-manager", reference));
        }
        reference.validate()?;
        let secret = self.backend.get_secret(reference)?;
        match secret {
            Some(secret) => non_empty(reference, secret, "secret-manager credential"),
            None => Err(ProviderError::MissingCredential(format!(
                "secret-manager credential `{}` was not found",
                reference.name
            ))),
        }
    }
}

/// Resolves `file` credential references by reading a file and trimming
/// trailing newlines.
///
/// `CredentialRef.key` overrides `CredentialRef.name` as the file path.
#[derive(Clone, Copy, Debug, Default)]
pub struct FileCredentialResolver;

impl FileCredentialResolver {
    /// Creates a file resolver.
    pub const fn new() -> Self {
        Self
    }
}

impl CredentialResolver for FileCredentialResolver {
    fn resolve(&self, reference: &CredentialRef) -> Result<SecretValue, ProviderError> {
        if reference.source != CredentialSource::File {
            return Err(unsupported("file", reference));
        }
        validate_and_lookup(reference)?;
        let path = reference.key.as_deref().unwrap_or(&reference.name);
        let text = std::fs::read_to_string(path).map_err(|error| {
            ProviderError::FileUnavailable(format!(
                "credential `{}` could not be read: {error}",
                reference.name
            ))
        })?;
        let trimmed = text.trim_end_matches(['\r', '\n']).to_owned();
        non_empty(reference, SecretValue::new(trimmed), "file credential")
    }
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

/// Collects distinct non-empty secret values for transport-layer redaction.
pub(crate) fn secret_strings(secrets: &[SecretValue]) -> Vec<String> {
    let mut values: Vec<String> = secrets
        .iter()
        .map(|secret| secret.expose_secret().to_owned())
        .filter(|secret| !secret.is_empty())
        .collect();
    values.sort();
    values.dedup();
    values
}

/// Recursively redacts secret strings inside JSON values.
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

/// Redacts resolved secrets from every text field in a chat message.
pub(crate) fn redact_message(message: &mut Message, secrets: &[String]) {
    match message {
        Message::System { content } | Message::User { content } => {
            *content = redact_text(content, secrets);
        }
        Message::Assistant {
            content,
            tool_calls,
            reasoning_content,
        } => {
            *content = redact_text(content, secrets);
            if let Some(reasoning) = reasoning_content {
                *reasoning = redact_text(reasoning, secrets);
            }
            for call in tool_calls {
                redact_json_value(&mut call.arguments, secrets);
            }
        }
        Message::Tool { content, .. } => {
            redact_json_value(content, secrets);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retry::RetryPolicy;

    #[test]
    fn secret_value_never_exposes_plaintext_through_debug_display_or_serde() {
        let secret = SecretValue::new("super-secret-value");
        assert_eq!(format!("{secret:?}"), "SecretValue(***)");
        assert_eq!(format!("{secret}"), "***");
        assert_eq!(
            serde_json::to_string(&secret).expect("serialize"),
            "\"***\""
        );
        assert_eq!(secret.expose_secret(), "super-secret-value");
    }

    #[test]
    fn retry_policy_delay_is_exponential_and_capped() {
        let policy = RetryPolicy::new()
            .with_max_attempts(5)
            .with_base_delay_ms(10)
            .with_max_delay_ms(25);
        assert_eq!(policy.delay_ms(1), 10);
        assert_eq!(policy.delay_ms(2), 20);
        assert_eq!(policy.delay_ms(3), 25);
        assert_eq!(policy.delay_ms(30), 25);
        assert!(policy.validate().is_ok());
        assert!(RetryPolicy::new().with_max_attempts(0).validate().is_err());
    }

    #[test]
    fn redaction_replaces_all_secret_occurrences() {
        let secrets = secret_strings(&[SecretValue::new("abc"), SecretValue::new("abc")]);
        assert_eq!(redact_text("x abc y abc", &secrets), "x *** y ***");
    }
}
