//! Provider and credential abstractions for `nano-agent`.
//!
//! This crate defines provider-neutral credential references and resolvers,
//! retry policy and attempt diagnostics, and model adapters for Anthropic,
//! Gemini, local models, and OpenAI-compatible endpoints.
//!
//! Credentials are resolved out-of-band through a [`CredentialResolver`] and
//! never appear in provider configuration, diagnostics, or errors. Every
//! [`SecretValue`] redacts its `Debug`, `Display`, and serialization output.

#![warn(missing_docs)]

mod anthropic;
mod config;
mod credential;
mod error;
mod gemini;
mod http;
mod local;
mod openai_compat;
mod retry;

pub use anthropic::AnthropicChatModel;
pub use config::{ProviderConfig, ProviderKind};
pub use credential::{
    CommandKeychainBackend, CredentialRef, CredentialResolver, CredentialSource,
    EnvCredentialResolver, FileCredentialResolver, KeychainBackend, KeychainCredentialResolver,
    MemoryCredentialResolver, SecretManagerBackend, SecretManagerResolver, SecretValue,
};
pub use error::ProviderError;
pub use gemini::GeminiChatModel;
pub use local::LocalChatModel;
pub use openai_compat::OpenAiCompatible;
pub use retry::{DEFAULT_BASE_DELAY_MS, DEFAULT_MAX_ATTEMPTS, DEFAULT_MAX_DELAY_MS, RetryPolicy};
