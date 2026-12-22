mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{MockResponse, MockServer};
use nano_prebuilt::{ChatModel, Message, ModelContext};
use nano_provider::{
    AnthropicChatModel, CredentialRef, MemoryCredentialResolver, OpenAiCompatible, ProviderConfig,
    ProviderKind, RetryPolicy,
};
use nano_stream::{CancellationToken, StreamWriter};
use nano_types::{ErrorCode, NodeId};
use serde_json::json;

async fn wait_for_requests(server: &MockServer, expected: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while server.recorded().len() < expected {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {expected} request(s)"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn provider_http_model_observes_cancel_token() {
    let server = MockServer::start(|_index, _request| {
        MockResponse::json(
            200,
            json!({
                "id": "chatcmpl-slow",
                "model": "gpt-test",
                "choices": [{
                    "finish_reason": "stop",
                    "message": { "role": "assistant", "content": "too slow" }
                }]
            }),
        )
        .delayed(Duration::from_secs(30))
    })
    .await;
    let config = ProviderConfig::new(ProviderKind::OpenAiCompatible, "gpt-test")
        .with_base_url(format!("{}/v1", server.base_url))
        .with_credential(CredentialRef::memory("openai-key"));
    let resolver = Arc::new(MemoryCredentialResolver::new().with_secret("openai-key", "secret"));
    let model = OpenAiCompatible::new(config, resolver).expect("model");
    let token = CancellationToken::new();
    let writer = StreamWriter::noop().with_cancel_token(token.clone());
    let node = NodeId::new("model");
    let call = tokio::spawn(async move {
        let messages = [Message::user("hi")];
        let ctx = ModelContext {
            node: &node,
            tools: &[],
            writer: &writer,
        };
        model.invoke_response(&messages, &ctx).await
    });
    wait_for_requests(&server, 1).await;
    token.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), call)
        .await
        .expect("cancel returns promptly")
        .expect("join")
        .expect_err("cancelled model");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
}

#[tokio::test]
async fn provider_retry_delay_cancels_without_starting_next_attempt() {
    let server = MockServer::start(|_index, _request| {
        MockResponse::json(500, json!({ "error": { "message": "upstream down" } }))
    })
    .await;
    let config = ProviderConfig::new(ProviderKind::OpenAiCompatible, "gpt-test")
        .with_base_url(format!("{}/v1", server.base_url))
        .with_credential(CredentialRef::memory("openai-key"))
        .with_retry(
            RetryPolicy::new()
                .with_max_attempts(3)
                .with_base_delay_ms(30_000)
                .with_max_delay_ms(30_000),
        );
    let resolver = Arc::new(MemoryCredentialResolver::new().with_secret("openai-key", "secret"));
    let model = OpenAiCompatible::new(config, resolver).expect("model");
    let token = CancellationToken::new();
    let writer = StreamWriter::noop().with_cancel_token(token.clone());
    let node = NodeId::new("model");
    let call = tokio::spawn(async move {
        let messages = [Message::user("hi")];
        let ctx = ModelContext {
            node: &node,
            tools: &[],
            writer: &writer,
        };
        model.invoke_response(&messages, &ctx).await
    });
    wait_for_requests(&server, 1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    token.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), call)
        .await
        .expect("cancel interrupts retry delay")
        .expect("join")
        .expect_err("cancelled model");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(server.recorded().len(), 1, "no retry after cancellation");
}

#[tokio::test]
async fn anthropic_http_request_observes_cancel_token() {
    let server = MockServer::start(|_index, _request| {
        MockResponse::json(
            200,
            json!({
                "id": "msg_slow",
                "model": "claude-test",
                "content": [{ "type": "text", "text": "too slow" }],
                "stop_reason": "end_turn"
            }),
        )
        .delayed(Duration::from_secs(30))
    })
    .await;
    let config = ProviderConfig::new(ProviderKind::Anthropic, "claude-test")
        .with_base_url(server.base_url.clone())
        .with_credential(CredentialRef::memory("anthropic-key"));
    let resolver = Arc::new(MemoryCredentialResolver::new().with_secret("anthropic-key", "secret"));
    let model = AnthropicChatModel::new(config, resolver).expect("model");
    let token = CancellationToken::new();
    let writer = StreamWriter::noop().with_cancel_token(token.clone());
    let node = NodeId::new("model");
    let call = tokio::spawn(async move {
        let messages = [Message::user("hi")];
        let ctx = ModelContext {
            node: &node,
            tools: &[],
            writer: &writer,
        };
        model.invoke_response(&messages, &ctx).await
    });
    wait_for_requests(&server, 1).await;
    token.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), call)
        .await
        .expect("cancel returns promptly")
        .expect("join")
        .expect_err("cancelled model");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
}

#[tokio::test]
async fn provider_cancel_during_retry_attempt_is_not_wrapped_as_failure() {
    let server = MockServer::start(|index, _request| {
        if index == 0 {
            MockResponse::json(500, json!({ "error": { "message": "first failed" } }))
        } else {
            MockResponse::json(
                200,
                json!({
                    "id": "chatcmpl-retry",
                    "model": "gpt-test",
                    "choices": [{
                        "finish_reason": "stop",
                        "message": { "role": "assistant", "content": "too slow" }
                    }]
                }),
            )
            .delayed(Duration::from_secs(30))
        }
    })
    .await;
    let config = ProviderConfig::new(ProviderKind::OpenAiCompatible, "gpt-test")
        .with_base_url(format!("{}/v1", server.base_url))
        .with_credential(CredentialRef::memory("openai-key"))
        .with_retry(
            RetryPolicy::new()
                .with_max_attempts(3)
                .with_base_delay_ms(1)
                .with_max_delay_ms(1),
        );
    let resolver = Arc::new(MemoryCredentialResolver::new().with_secret("openai-key", "secret"));
    let model = OpenAiCompatible::new(config, resolver).expect("model");
    let token = CancellationToken::new();
    let writer = StreamWriter::noop().with_cancel_token(token.clone());
    let node = NodeId::new("model");
    let call = tokio::spawn(async move {
        let messages = [Message::user("hi")];
        let ctx = ModelContext {
            node: &node,
            tools: &[],
            writer: &writer,
        };
        model.invoke_response(&messages, &ctx).await
    });
    wait_for_requests(&server, 2).await;
    token.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), call)
        .await
        .expect("cancel returns promptly")
        .expect("join")
        .expect_err("cancelled on retry");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
}
