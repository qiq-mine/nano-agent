mod common;

use std::sync::Arc;

use common::{MockResponse, MockServer};
use nano_checkpoint::MemorySaver;
use nano_prebuilt::ProviderUsageState;
use nano_provider::{
    AnthropicChatModel, CredentialRef, GeminiChatModel, LocalChatModel, MemoryCredentialResolver,
    OpenAiCompatible, ProviderConfig, ProviderKind, RetryPolicy,
};
use nano_runtime::{
    AgentDefinition, AgentDefinitionInput, AgentDefinitionModel, MemoryExecutionStore,
    PolicyEngine, SessionManager, TraceEventKind, TraceUsage, create_deep_agent,
};
use serde_json::json;

fn anthropic_ok(content: &str, usage: Option<serde_json::Value>) -> MockResponse {
    let mut payload = json!({
        "id": "msg_trace",
        "model": "claude-trace",
        "content": [{ "type": "text", "text": content }],
        "stop_reason": "end_turn"
    });
    if let Some(usage) = usage {
        payload["usage"] = usage;
    }
    MockResponse::json(200, payload)
}

#[tokio::test]
async fn provider_retry_and_zero_usage_enter_runtime_trace() {
    let secret = "trace-secret-never-leak";
    let server = MockServer::start(|idx, _req| {
        if idx == 0 {
            MockResponse::json(429, json!({ "error": { "message": "rate limited" } }))
        } else {
            anthropic_ok(
                "ok after retry",
                Some(json!({ "input_tokens": 0, "output_tokens": 0 })),
            )
        }
    })
    .await;
    let config = ProviderConfig::new(ProviderKind::Anthropic, "claude-trace")
        .with_base_url(server.base_url.clone())
        .with_credential(CredentialRef::memory("key"))
        .with_pin("trace-pin")
        .with_retry(
            RetryPolicy::new()
                .with_max_attempts(2)
                .with_base_delay_ms(1)
                .with_max_delay_ms(1),
        );
    let resolver = Arc::new(MemoryCredentialResolver::new().with_secret("key", secret));
    let model = AnthropicChatModel::new(config, resolver).expect("model");
    let identity = AgentDefinitionModel::from_chat_model(&model);
    assert_eq!(identity.provider, "anthropic");
    assert_eq!(identity.name, "claude-trace");
    assert_eq!(identity.pin.as_deref(), Some("trace-pin"));

    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(model))
        .checkpointer(Arc::new(MemorySaver::new()))
        .execution_store(Arc::clone(&store) as Arc<_>)
        .policy(PolicyEngine::new())
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent, None).create("provider-trace-zero");
    session.send("hello").await.expect("send");
    let trace = session.trace().await.expect("trace");
    let model_event = trace
        .iter()
        .find(|event| event.kind == TraceEventKind::Model)
        .expect("model trace event");
    assert_eq!(
        model_event.usage,
        TraceUsage::Known {
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
        }
    );
    assert_eq!(model_event.retry_count, 1);
    let diagnostics = model_event.diagnostics.as_ref().expect("diagnostics");
    assert_eq!(diagnostics.provider, "anthropic");
    assert_eq!(diagnostics.model, "claude-trace");
    assert_eq!(diagnostics.attempt, 2);
    assert_eq!(diagnostics.status_code, Some(200));
    assert_eq!(diagnostics.usage_state, ProviderUsageState::Known);
    assert_eq!(model_event.attributes["provider"], "anthropic");
    assert_eq!(model_event.attributes["usage_state"], "known");
    let rendered = format!(
        "{} {}",
        serde_json::to_string(&trace).expect("trace json"),
        serde_json::to_string(model_event.diagnostics.as_ref().expect("diag"))
            .expect("diagnostics json")
    );
    assert!(!rendered.contains(secret));
}

#[tokio::test]
async fn provider_missing_usage_stays_unknown_in_runtime_trace() {
    let secret = "unknown-secret-never-leak";
    let server = MockServer::start(|_idx, _req| anthropic_ok("ok without usage", None)).await;
    let config = ProviderConfig::new(ProviderKind::Anthropic, "claude-trace")
        .with_base_url(server.base_url.clone())
        .with_credential(CredentialRef::memory("key"));
    let resolver = Arc::new(MemoryCredentialResolver::new().with_secret("key", secret));
    let model = AnthropicChatModel::new(config, resolver).expect("model");
    let store = Arc::new(MemoryExecutionStore::new());
    let agent = create_deep_agent(Arc::new(model))
        .checkpointer(Arc::new(MemorySaver::new()))
        .execution_store(Arc::clone(&store) as Arc<_>)
        .policy(PolicyEngine::new())
        .compile()
        .expect("compile");
    let session = SessionManager::new(agent, None).create("provider-trace-unknown");
    session.send("hello").await.expect("send");
    let trace = session.trace().await.expect("trace");
    let model_event = trace
        .iter()
        .find(|event| event.kind == TraceEventKind::Model)
        .expect("model trace event");
    assert_eq!(model_event.usage, TraceUsage::Unknown);
    assert_eq!(model_event.retry_count, 0);
    let diagnostics = model_event.diagnostics.as_ref().expect("diagnostics");
    assert_eq!(diagnostics.provider, "anthropic");
    assert_eq!(diagnostics.usage_state, ProviderUsageState::Unknown);
    assert_eq!(model_event.attributes["usage_state"], "unknown");
    assert!(
        !serde_json::to_string(&trace)
            .expect("trace json")
            .contains(secret)
    );
}

#[test]
fn nano_provider_is_not_in_engine_or_graph_dependencies() {
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for relative in [
        "crates/nano-engine/Cargo.toml",
        "crates/nano-graph/Cargo.toml",
    ] {
        let manifest = std::fs::read_to_string(workspace.join(relative)).expect(relative);
        let lowered = manifest.to_ascii_lowercase();
        assert!(
            !lowered.contains("nano-provider") && !lowered.contains("nano_provider"),
            "{relative} must not depend on nano-provider"
        );
    }
    let provider_manifest =
        std::fs::read_to_string(workspace.join("crates/nano-provider/Cargo.toml"))
            .expect("provider manifest");
    let dependencies = provider_manifest
        .split("[dev-dependencies]")
        .next()
        .expect("dependencies section");
    assert!(!dependencies.contains("nano-engine"));
    assert!(!dependencies.contains("nano-graph"));
    assert!(!dependencies.contains("nano-runtime"));
}

#[test]
fn provider_identity_includes_provider_model_and_pin_in_definition_hash() {
    let resolver = Arc::new(
        MemoryCredentialResolver::new()
            .with_secret("key", "secret")
            .with_secret("openai-key", "secret"),
    );
    let anthropic = AnthropicChatModel::new(
        ProviderConfig::new(ProviderKind::Anthropic, "claude-test")
            .with_base_url("http://127.0.0.1:1")
            .with_credential(CredentialRef::memory("key"))
            .with_pin("pin-a"),
        resolver.clone(),
    )
    .expect("anthropic");
    let gemini = GeminiChatModel::new(
        ProviderConfig::new(ProviderKind::Gemini, "gemini-test")
            .with_base_url("http://127.0.0.1:1")
            .with_credential(CredentialRef::memory("key"))
            .with_pin("pin-g"),
        resolver.clone(),
    )
    .expect("gemini");
    let openai = OpenAiCompatible::new(
        ProviderConfig::new(ProviderKind::OpenAiCompatible, "gpt-test")
            .with_base_url("http://127.0.0.1:1/v1")
            .with_credential(CredentialRef::memory("openai-key"))
            .with_pin("pin-o"),
        resolver,
    )
    .expect("openai");
    let local = LocalChatModel::from_fn(|_messages| Ok(nano_prebuilt::Message::assistant("local")))
        .with_pin("pin-l");

    let anthropic_identity = AgentDefinitionModel::from_chat_model(&anthropic);
    assert_eq!(
        anthropic_identity,
        AgentDefinitionModel::new("anthropic", "claude-test", Some("pin-a".into()))
    );
    assert_eq!(
        AgentDefinitionModel::from_chat_model(&gemini),
        AgentDefinitionModel::new("gemini", "gemini-test", Some("pin-g".into()))
    );
    assert_eq!(
        AgentDefinitionModel::from_chat_model(&openai),
        AgentDefinitionModel::new("openai-compatible", "gpt-test", Some("pin-o".into()))
    );
    assert_eq!(
        AgentDefinitionModel::from_chat_model(&local),
        AgentDefinitionModel::new("local", "local", Some("pin-l".into()))
    );

    let compile = |identity: AgentDefinitionModel| {
        AgentDefinition::compile(AgentDefinitionInput {
            definition_id: "provider-test".into(),
            definition_version: "1".into(),
            instructions: "test".into(),
            model: identity,
            tools: Vec::new(),
            policy_hash: "policy".into(),
            middleware: Vec::new(),
            runtime_profile_hash: None,
        })
        .expect("compile definition")
    };
    let base = compile(AgentDefinitionModel::new(
        "anthropic",
        "claude-test",
        Some("pin-a".into()),
    ));
    let other_provider = compile(AgentDefinitionModel::new(
        "gemini",
        "claude-test",
        Some("pin-a".into()),
    ));
    let other_model = compile(AgentDefinitionModel::new(
        "anthropic",
        "other-model",
        Some("pin-a".into()),
    ));
    let other_pin = compile(AgentDefinitionModel::new(
        "anthropic",
        "claude-test",
        Some("pin-b".into()),
    ));
    assert_ne!(base.definition_hash, other_provider.definition_hash);
    assert_ne!(base.definition_hash, other_model.definition_hash);
    assert_ne!(base.definition_hash, other_pin.definition_hash);
}
