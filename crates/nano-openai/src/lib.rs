//! Lightweight OpenAI-compatible HTTP/SSE client for `nano-harness`.
//!
//! Covers `POST /chat/completions` (non-streaming and SSE streaming with tool
//! calling and `reasoning_content` round-trip), batched `POST /embeddings`, and
//! `GET /models` (listing and connectivity probing), with SSRF protection,
//! redirect limits, bounded response reads, and redacted `Debug` output.

#![warn(missing_docs)]

pub mod chat;
pub mod client;
pub mod config;
pub mod embeddings;
pub mod error;
mod http;
pub mod models;
pub mod sse;

pub use chat::{ChatDelta, ChatRequest, ChatResponse, OpenAiChatModel, TokenUsage};
pub use client::OpenAiClient;
pub use config::{
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_EMBEDDINGS_TIMEOUT, DEFAULT_PROBE_TIMEOUT,
    DEFAULT_READ_TIMEOUT, OpenAiConfig, ProxyConfig,
};
pub use embeddings::{DEFAULT_EMBEDDING_BATCH_SIZE, EmbeddingsRequest, EmbeddingsResponse};
pub use error::OpenAiError;
pub use models::{ModelInfo, ProbeResult};
pub use sse::{SseEvent, SseParser};
