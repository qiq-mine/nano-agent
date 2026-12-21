mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{MockResponse, MockServer, openai_ok};
use nano_prebuilt::{
    ChatModel, Message, ModelContext, ModelOutput, ProviderUsageState, ToolCall, ToolDefinition,
};
use nano_provider::{
    AnthropicChatModel, CredentialRef, EnvCredentialResolver, GeminiChatModel, LocalChatModel,
    MemoryCredentialResolver, OpenAiCompatible, ProviderConfig, ProviderError, ProviderKind,
    RetryPolicy,
};
use nano_stream::StreamWriter;
use nano_types::{GraphError, NodeId};
use serde_json::{Value, json};

async fn invoke_response(
    model: &dyn ChatModel,
    messages: &[Message],
    tools: &[ToolDefinition],
) -> Result<ModelOutput, GraphError> {
    let node = NodeId::new("model");
    let writer = StreamWriter::noop();
    let ctx = ModelContext {
        node: &node,
        tools,
        writer: &writer,
    };
    model.invoke_response(messages, &ctx).await
}

fn weather_tool() -> ToolDefinition {
    ToolDefinition {
        name: "get_weather".into(),
        description: "Get weather".into(),
        parameters: json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"]
        }),
    }
}

fn tool_history() -> Vec<Message> {
    vec![
        Message::system("be concise"),
        Message::user("weather?"),
        Message::assistant_with_tool_calls(
            "",
            vec![ToolCall::new(
                "call_1",
                "get_weather",
                json!({ "city": "Paris" }),
            )],
        ),
        Message::tool("call_1", "get_weather", json!({ "temp": 21 })),
    ]
}

#[tokio::test]
async fn anthropic_roundtrips_text_tool_use_tool_result_and_usage() {
    let secret = "sk-ant-secret";
    let server = MockServer::start(|_idx, _req| {
        MockResponse::json(
            200,
            json!({
                "id": "msg_123",
                "model": "claude-test",
                "content": [
                    { "type": "text", "text": "Checking weather." },
                    {
                        "type": "tool_use",
                        "id": "toolu_1",
                        "name": "get_weather",
                        "input": { "city": "Paris" }
                    }
                ],
                "stop_reason": "tool_use",
                "usage": { "input_tokens": 12, "output_tokens": 7 }
            }),
        )
    })
    .await;
    let config = ProviderConfig::new(ProviderKind::Anthropic, "claude-test")
        .with_base_url(server.base_url.clone())
        .with_credential(CredentialRef::memory("anthropic-key"))
        .with_pin("2026-12");
    let resolver = Arc::new(MemoryCredentialResolver::new().with_secret("anthropic-key", secret));
    let model = AnthropicChatModel::new(config, resolver).expect("anthropic model");
    assert_eq!(model.definition_provider(), "anthropic");
    assert_eq!(model.definition_model_name(), "claude-test");
    assert_eq!(model.definition_model_pin(), Some("2026-12"));
    assert!(!format!("{model:?}").contains(secret));

    let tools = vec![weather_tool()];
    let output = invoke_response(&model, &tool_history(), &tools)
        .await
        .expect("anthropic response");
    assert_eq!(output.message.text(), Some("Checking weather."));
    assert_eq!(output.message.tool_calls().len(), 1);
    assert_eq!(output.message.tool_calls()[0].id, "toolu_1");
    assert_eq!(output.message.tool_calls()[0].name, "get_weather");
    assert_eq!(
        output.message.tool_calls()[0].arguments,
        json!({ "city": "Paris" })
    );
    let usage = output.usage.as_ref().expect("usage");
    assert_eq!(usage.prompt_tokens, 12);
    assert_eq!(usage.completion_tokens, 7);
    assert_eq!(usage.total_tokens, 19);
    assert_eq!(output.finish_reason.as_deref(), Some("tool_use"));
    assert_eq!(output.model.as_deref(), Some("claude-test"));
    assert_eq!(output.id.as_deref(), Some("msg_123"));
    let diagnostics = output
        .provider_diagnostics
        .as_ref()
        .expect("anthropic diagnostics");
    assert_eq!(diagnostics.provider, "anthropic");
    assert_eq!(diagnostics.model, "claude-test");
    assert_eq!(diagnostics.request_id.as_deref(), Some("msg_123"));
    assert_eq!(diagnostics.attempt, 1);
    assert_eq!(diagnostics.status_code, Some(200));
    assert!(!diagnostics.retryable);
    assert_eq!(diagnostics.finish_reason.as_deref(), Some("tool_use"));
    assert_eq!(diagnostics.usage_state, ProviderUsageState::Known);
    assert!(diagnostics.error_code.is_none());
    assert!(diagnostics.error_message.is_none());
    assert!(
        !serde_json::to_string(&output)
            .expect("output json")
            .contains(secret)
    );

    let recorded = server.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(recorded[0].path, "/v1/messages");
    assert_eq!(recorded[0].header("x-api-key"), Some(secret));
    assert_eq!(recorded[0].header("anthropic-version"), Some("2023-06-01"));
    let body = recorded[0].json_body();
    assert_eq!(body["model"], "claude-test");
    assert_eq!(body["max_tokens"], 1024);
    assert_eq!(body["system"], "be concise");
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["messages"][0]["content"][0]["text"], "weather?");
    assert_eq!(body["messages"][1]["role"], "assistant");
    assert_eq!(body["messages"][1]["content"][0]["type"], "tool_use");
    assert_eq!(body["messages"][1]["content"][0]["id"], "call_1");
    assert_eq!(body["messages"][1]["content"][0]["name"], "get_weather");
    assert_eq!(body["messages"][1]["content"][0]["input"]["city"], "Paris");
    assert_eq!(body["messages"][2]["role"], "user");
    assert_eq!(body["messages"][2]["content"][0]["type"], "tool_result");
    assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "call_1");
    assert_eq!(body["tools"][0]["name"], "get_weather");
    assert_eq!(
        body["tools"][0]["input_schema"]["properties"]["city"]["type"],
        "string"
    );
}

#[tokio::test]
async fn anthropic_missing_usage_is_unknown() {
    let server = MockServer::start(|_idx, _req| {
        MockResponse::json(
            200,
            json!({
                "id": "msg_no_usage",
                "model": "claude-test",
                "content": [{ "type": "text", "text": "ok" }],
                "stop_reason": "end_turn"
            }),
        )
    })
    .await;
    let config = ProviderConfig::new(ProviderKind::Anthropic, "claude-test")
        .with_base_url(server.base_url.clone())
        .with_credential(CredentialRef::memory("key"));
    let resolver = Arc::new(MemoryCredentialResolver::new().with_secret("key", "secret"));
    let model = AnthropicChatModel::new(config, resolver).expect("model");
    let output = invoke_response(&model, &[Message::user("hi")], &[])
        .await
        .expect("response");
    assert!(output.usage.is_none());
    let diagnostics = output.provider_diagnostics.expect("diagnostics");
    assert_eq!(diagnostics.usage_state, ProviderUsageState::Unknown);
}

#[tokio::test]
async fn gemini_roundtrips_function_calls_and_zero_usage() {
    let secret = "gemini-secret-key";
    let server = MockServer::start(|_idx, _req| {
        MockResponse::json(
            200,
            json!({
                "responseId": "resp_1",
                "modelVersion": "gemini-test",
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [
                            { "text": "Calling function" },
                            {
                                "functionCall": {
                                    "name": "get_weather",
                                    "args": { "city": "Paris" }
                                }
                            }
                        ]
                    },
                    "finishReason": "STOP"
                }],
                "usageMetadata": {
                    "promptTokenCount": 0,
                    "candidatesTokenCount": 0,
                    "totalTokenCount": 0
                }
            }),
        )
    })
    .await;
    let config = ProviderConfig::new(ProviderKind::Gemini, "gemini-test")
        .with_base_url(server.base_url.clone())
        .with_credential(CredentialRef::memory("gemini-key"))
        .with_pin("gemini-pin");
    let resolver = Arc::new(MemoryCredentialResolver::new().with_secret("gemini-key", secret));
    let model = GeminiChatModel::new(config, resolver).expect("gemini model");
    assert_eq!(model.definition_provider(), "gemini");
    assert_eq!(model.definition_model_name(), "gemini-test");
    assert_eq!(model.definition_model_pin(), Some("gemini-pin"));
    assert!(!format!("{model:?}").contains(secret));

    let tools = vec![weather_tool()];
    let output = invoke_response(&model, &tool_history(), &tools)
        .await
        .expect("gemini response");
    assert_eq!(output.message.text(), Some("Calling function"));
    assert_eq!(output.message.tool_calls().len(), 1);
    assert_eq!(output.message.tool_calls()[0].id, "call-0");
    assert_eq!(output.message.tool_calls()[0].name, "get_weather");
    assert_eq!(
        output.message.tool_calls()[0].arguments,
        json!({ "city": "Paris" })
    );
    let usage = output.usage.as_ref().expect("zero usage is present");
    assert_eq!(usage.prompt_tokens, 0);
    assert_eq!(usage.completion_tokens, 0);
    assert_eq!(usage.total_tokens, 0);
    assert_eq!(output.finish_reason.as_deref(), Some("STOP"));
    assert_eq!(output.model.as_deref(), Some("gemini-test"));
    assert_eq!(output.id.as_deref(), Some("resp_1"));
    let diagnostics = output.provider_diagnostics.as_ref().expect("diagnostics");
    assert_eq!(diagnostics.provider, "gemini");
    assert_eq!(diagnostics.model, "gemini-test");
    assert_eq!(diagnostics.request_id.as_deref(), Some("resp_1"));
    assert_eq!(diagnostics.attempt, 1);
    assert_eq!(diagnostics.status_code, Some(200));
    assert_eq!(diagnostics.finish_reason.as_deref(), Some("STOP"));
    assert_eq!(diagnostics.usage_state, ProviderUsageState::Known);
    assert!(
        !serde_json::to_string(&output)
            .expect("json")
            .contains(secret)
    );

    let recorded = server.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].path,
        "/v1beta/models/gemini-test:generateContent"
    );
    assert_eq!(recorded[0].header("x-goog-api-key"), Some(secret));
    let body = recorded[0].json_body();
    assert_eq!(body["systemInstruction"]["parts"][0]["text"], "be concise");
    assert_eq!(body["contents"][0]["role"], "user");
    assert_eq!(body["contents"][0]["parts"][0]["text"], "weather?");
    assert_eq!(body["contents"][1]["role"], "model");
    assert_eq!(
        body["contents"][1]["parts"][0]["functionCall"]["name"],
        "get_weather"
    );
    assert_eq!(
        body["contents"][1]["parts"][0]["functionCall"]["args"]["city"],
        "Paris"
    );
    assert_eq!(body["contents"][2]["role"], "user");
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["name"],
        "get_weather"
    );
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["response"]["temp"],
        21
    );
    assert_eq!(
        body["tools"][0]["functionDeclarations"][0]["name"],
        "get_weather"
    );
}

#[tokio::test]
async fn openai_compatible_retries_429_then_succeeds() {
    let secret = "sk-retry-secret";
    let server = MockServer::start(|idx, _req| {
        if idx == 0 {
            MockResponse::json(429, json!({ "error": { "message": "rate limited" } }))
        } else {
            openai_ok(
                "ok after retry",
                Some(json!({
                    "prompt_tokens": 0,
                    "completion_tokens": 0,
                    "total_tokens": 0
                })),
            )
        }
    })
    .await;
    let config = ProviderConfig::new(ProviderKind::OpenAiCompatible, "gpt-test")
        .with_base_url(format!("{}/v1", server.base_url))
        .with_credential(CredentialRef::memory("openai-key"))
        .with_pin("rev-1")
        .with_retry(
            RetryPolicy::new()
                .with_max_attempts(3)
                .with_base_delay_ms(1)
                .with_max_delay_ms(5),
        );
    let resolver = Arc::new(MemoryCredentialResolver::new().with_secret("openai-key", secret));
    let model = OpenAiCompatible::new(config, resolver).expect("openai model");
    assert_eq!(model.definition_provider(), "openai-compatible");
    assert_eq!(model.definition_model_name(), "gpt-test");
    assert_eq!(model.definition_model_pin(), Some("rev-1"));
    assert!(!format!("{model:?}").contains(secret));

    let output = invoke_response(&model, &[Message::user("hi")], &[])
        .await
        .expect("response after retry");
    assert_eq!(output.message.text(), Some("ok after retry"));
    let usage = output.usage.as_ref().expect("zero usage");
    assert_eq!(usage.total_tokens, 0);
    let diagnostics = output.provider_diagnostics.as_ref().expect("diagnostics");
    assert_eq!(diagnostics.provider, "openai-compatible");
    assert_eq!(diagnostics.attempt, 2);
    assert_eq!(diagnostics.status_code, Some(200));
    assert_eq!(diagnostics.usage_state, ProviderUsageState::Known);
    assert!(!diagnostics.retryable);
    assert_eq!(diagnostics.request_id.as_deref(), Some("chatcmpl-test"));
    assert!(
        !serde_json::to_string(&output)
            .expect("json")
            .contains(secret)
    );

    let recorded = server.recorded();
    assert_eq!(recorded.len(), 2);
    for request in &recorded {
        assert_eq!(request.path, "/v1/chat/completions");
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {secret}").as_str())
        );
        assert_eq!(request.json_body()["model"], "gpt-test");
    }
}

#[tokio::test]
async fn openai_compatible_4xx_is_not_retried_and_error_is_redacted() {
    let secret = "sk-bad-secret";
    let server = MockServer::start(move |_idx, _req| {
        MockResponse::json(
            401,
            json!({ "error": { "message": format!("invalid key {secret}") } }),
        )
    })
    .await;
    let config = ProviderConfig::new(ProviderKind::OpenAiCompatible, "gpt-test")
        .with_base_url(format!("{}/v1", server.base_url))
        .with_credential(CredentialRef::memory("openai-key"))
        .with_retry(
            RetryPolicy::new()
                .with_max_attempts(3)
                .with_base_delay_ms(1)
                .with_max_delay_ms(5),
        );
    let resolver = Arc::new(MemoryCredentialResolver::new().with_secret("openai-key", secret));
    let model = OpenAiCompatible::new(config, resolver).expect("model");
    let error = invoke_response(&model, &[Message::user("hi")], &[])
        .await
        .expect_err("401 must fail");
    let message = error.to_string();
    assert!(message.contains("HTTP 401"), "{message}");
    assert!(message.contains("***"), "{message}");
    assert!(!message.contains(secret), "{message}");
    assert_eq!(server.recorded().len(), 1, "4xx must not be retried");
}

#[tokio::test]
async fn openai_compatible_redacts_success_response_and_diagnostics() {
    let secret = "sk-echo-secret";
    let server = MockServer::start(move |_idx, _req| {
        MockResponse::json(
            200,
            json!({
                "id": format!("chatcmpl-{secret}"),
                "model": format!("gpt-{secret}"),
                "choices": [{
                    "finish_reason": format!("stop-{secret}"),
                    "message": {
                        "role": "assistant",
                        "content": format!("echo {secret}")
                    }
                }],
                "usage": {
                    "prompt_tokens": 1,
                    "completion_tokens": 1,
                    "total_tokens": 2,
                    "raw_note": secret
                }
            }),
        )
    })
    .await;
    let config = ProviderConfig::new(ProviderKind::OpenAiCompatible, "gpt-test")
        .with_base_url(format!("{}/v1", server.base_url))
        .with_credential(CredentialRef::memory("openai-key"));
    let resolver = Arc::new(MemoryCredentialResolver::new().with_secret("openai-key", secret));
    let model = OpenAiCompatible::new(config, resolver).expect("model");
    let output = invoke_response(&model, &[Message::user("hi")], &[])
        .await
        .expect("response");
    assert_eq!(output.message.text(), Some("echo ***"));
    let diagnostics = output.provider_diagnostics.as_ref().expect("diagnostics");
    assert_eq!(diagnostics.request_id.as_deref(), Some("chatcmpl-***"));
    assert_eq!(diagnostics.model, "gpt-***");
    assert_eq!(diagnostics.finish_reason.as_deref(), Some("stop-***"));
    assert!(
        !serde_json::to_string(&output)
            .expect("json")
            .contains(secret)
    );
    assert!(!format!("{model:?}").contains(secret));
}

#[tokio::test]
async fn openai_compatible_retries_5xx_then_succeeds() {
    let server = MockServer::start(|idx, _req| {
        if idx == 0 {
            MockResponse::json(
                503,
                json!({ "error": { "message": "temporarily unavailable" } }),
            )
        } else {
            openai_ok("after 5xx", None)
        }
    })
    .await;
    let config = ProviderConfig::new(ProviderKind::OpenAiCompatible, "gpt-test")
        .with_base_url(format!("{}/v1", server.base_url))
        .with_retry(
            RetryPolicy::new()
                .with_max_attempts(2)
                .with_base_delay_ms(1)
                .with_max_delay_ms(1),
        );
    let model = OpenAiCompatible::new(config, Arc::new(MemoryCredentialResolver::new()))
        .expect("model without credential");
    let output = invoke_response(&model, &[Message::user("hi")], &[])
        .await
        .expect("response after 5xx retry");
    assert_eq!(output.message.text(), Some("after 5xx"));
    let diagnostics = output.provider_diagnostics.expect("diagnostics");
    assert_eq!(diagnostics.attempt, 2);
    assert_eq!(diagnostics.usage_state, ProviderUsageState::Unknown);
    assert_eq!(server.recorded().len(), 2);
}

#[tokio::test]
async fn provider_timeout_is_retried() {
    let server = MockServer::start(|idx, _req| {
        if idx == 0 {
            MockResponse::json(
                200,
                json!({
                    "id": "msg_slow",
                    "model": "claude-test",
                    "content": [{ "type": "text", "text": "too slow" }],
                    "stop_reason": "end_turn"
                }),
            )
            .delayed(Duration::from_millis(200))
        } else {
            MockResponse::json(
                200,
                json!({
                    "id": "msg_fast",
                    "model": "claude-test",
                    "content": [{ "type": "text", "text": "after timeout" }],
                    "stop_reason": "end_turn"
                }),
            )
        }
    })
    .await;
    let config = ProviderConfig::new(ProviderKind::Anthropic, "claude-test")
        .with_base_url(server.base_url.clone())
        .with_credential(CredentialRef::memory("key"))
        .with_retry(
            RetryPolicy::new()
                .with_max_attempts(2)
                .with_base_delay_ms(1)
                .with_max_delay_ms(1),
        );
    let resolver = Arc::new(MemoryCredentialResolver::new().with_secret("key", "secret"));
    let model = AnthropicChatModel::new(config, resolver)
        .expect("model")
        .with_timeout(Duration::from_millis(50));
    let output = invoke_response(&model, &[Message::user("hi")], &[])
        .await
        .expect("response after timeout retry");
    assert_eq!(output.message.text(), Some("after timeout"));
    let diagnostics = output.provider_diagnostics.expect("diagnostics");
    assert_eq!(diagnostics.attempt, 2);
    assert_eq!(diagnostics.provider, "anthropic");
    assert_eq!(server.recorded().len(), 2);
}

#[tokio::test]
async fn missing_credentials_fail_closed_before_http_requests() {
    let server = MockServer::start(|_idx, _req| openai_ok("should not be called", None)).await;
    let missing = "NANO_PROVIDER_TEST_MISSING_KEY_5b6c7d";
    let env = Arc::new(EnvCredentialResolver::new());

    let anthropic = ProviderConfig::new(ProviderKind::Anthropic, "claude-test")
        .with_base_url(server.base_url.clone())
        .with_credential(CredentialRef::env(missing));
    let error =
        AnthropicChatModel::new(anthropic, env.clone()).expect_err("anthropic missing credential");
    assert!(matches!(error, ProviderError::MissingCredential(_)));
    assert!(error.to_string().contains(missing));

    let anthropic_no_ref = ProviderConfig::new(ProviderKind::Anthropic, "claude-test")
        .with_base_url(server.base_url.clone());
    let error = AnthropicChatModel::new(anthropic_no_ref, env.clone())
        .expect_err("anthropic no credential ref");
    assert!(matches!(error, ProviderError::MissingCredential(_)));

    let gemini = ProviderConfig::new(ProviderKind::Gemini, "gemini-test")
        .with_base_url(server.base_url.clone())
        .with_credential(CredentialRef::env(missing));
    let error = GeminiChatModel::new(gemini, env.clone()).expect_err("gemini missing credential");
    assert!(matches!(error, ProviderError::MissingCredential(_)));

    let openai = ProviderConfig::new(ProviderKind::OpenAiCompatible, "gpt-test")
        .with_base_url(format!("{}/v1", server.base_url))
        .with_credential(CredentialRef::env(missing));
    let error = OpenAiCompatible::new(openai, env).expect_err("openai missing credential");
    assert!(matches!(error, ProviderError::MissingCredential(_)));

    assert!(
        server.recorded().is_empty(),
        "missing credentials must fail before any HTTP request"
    );
}

#[tokio::test]
async fn local_http_and_in_process_models_report_local_provider() {
    let server = MockServer::start(|_idx, _req| {
        MockResponse::json(
            200,
            json!({
                "id": "chatcmpl-local",
                "model": "local-test",
                "choices": [{
                    "finish_reason": "stop",
                    "message": { "role": "assistant", "content": "local ok" }
                }]
            }),
        )
    })
    .await;
    let config = ProviderConfig::new(ProviderKind::Local, "local-test")
        .with_base_url(format!("{}/v1", server.base_url));
    let model = LocalChatModel::http(config)
        .expect("local http")
        .with_pin("local-pin");
    assert_eq!(model.definition_provider(), "local");
    assert_eq!(model.definition_model_name(), "local-test");
    assert_eq!(model.definition_model_pin(), Some("local-pin"));
    let output = invoke_response(&model, &[Message::user("hi")], &[])
        .await
        .expect("local response");
    assert_eq!(output.message.text(), Some("local ok"));
    assert!(output.usage.is_none());
    let diagnostics = output.provider_diagnostics.expect("diagnostics");
    assert_eq!(diagnostics.provider, "local");
    assert_eq!(diagnostics.model, "local-test");
    assert_eq!(diagnostics.status_code, Some(200));
    assert_eq!(diagnostics.attempt, 1);
    assert_eq!(diagnostics.usage_state, ProviderUsageState::Unknown);
    let recorded = server.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].path, "/v1/chat/completions");
    assert!(recorded[0].header("authorization").is_none());
    assert!(recorded[0].header("x-api-key").is_none());
    assert_eq!(recorded[0].json_body()["model"], "local-test");

    let in_process =
        LocalChatModel::from_fn(|_messages: &[Message]| Ok(Message::assistant("in process")))
            .with_pin("fn-pin");
    assert_eq!(in_process.definition_provider(), "local");
    assert_eq!(in_process.definition_model_name(), "local");
    assert_eq!(in_process.definition_model_pin(), Some("fn-pin"));
    let output = invoke_response(&in_process, &[Message::user("hi")], &[])
        .await
        .expect("in-process response");
    assert_eq!(output.message.text(), Some("in process"));
    let diagnostics = output.provider_diagnostics.expect("diagnostics");
    assert_eq!(diagnostics.provider, "local");
    assert_eq!(diagnostics.model, "local");
    assert_eq!(diagnostics.status_code, None);
    assert_eq!(diagnostics.usage_state, ProviderUsageState::Unknown);

    let local_with_credential = ProviderConfig::new(ProviderKind::Local, "local-test")
        .with_base_url(format!("{}/v1", server.base_url))
        .with_credential(CredentialRef::memory("key"));
    assert!(matches!(
        LocalChatModel::http(local_with_credential),
        Err(ProviderError::InvalidConfig(_))
    ));
}

#[test]
fn provider_config_and_credentials_serialize_without_plaintext() {
    let config = ProviderConfig::new(ProviderKind::Anthropic, "claude-test")
        .with_credential(CredentialRef::env("ANTHROPIC_API_KEY"))
        .with_pin("pin-1");
    let rendered = format!("{config:?}");
    let serialized = serde_json::to_string(&config).expect("config json");
    assert!(serialized.contains("ANTHROPIC_API_KEY"));
    assert!(!rendered.contains("sk-secret"));
    let parsed: Value = serde_json::from_str(&serialized).expect("parse config");
    assert_eq!(parsed["provider"], "anthropic");
    assert_eq!(parsed["credential"]["source"], "env");
    assert_eq!(parsed["retry"]["max_attempts"], 3);
}
