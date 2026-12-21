mod common;

use std::sync::Arc;

use common::MockHttpServer;
use nano_mcp::{
    MapCredentialResolver, McpClient, McpCredentialRef, McpHttpConfig, McpServerConfig,
    McpTransport,
};
use nano_prebuilt::{Effect, ExecutionLocation, ToolRegistry};
use nano_types::GraphError;
use serde_json::json;

#[tokio::test]
async fn http_discovery_filters_allowlist_and_injects_credentials() {
    let secret = "http-secret-token";
    let server = MockHttpServer::start(Some(&format!("Bearer {secret}"))).await;
    let config = McpServerConfig::new(
        "http_srv",
        McpTransport::McpHttp(
            McpHttpConfig::new(server.url.clone())
                .with_header("Authorization", "Bearer ${HTTP_TOKEN}")
                .with_header("X-Mock", "yes")
                .with_credential(McpCredentialRef::new("HTTP_TOKEN"))
                .with_network_allowlist("127.0.0.1"),
        ),
    )
    .with_allowlist(Some(vec![
        "echo".into(),
        "auth_probe".into(),
        "fail".into(),
        "protocol_break".into(),
    ]));
    let resolver = Arc::new(MapCredentialResolver::new().with_secret("HTTP_TOKEN", secret));
    let client = McpClient::new(config.clone(), resolver).expect("client");
    let toolset = client.discover().await.expect("discover");
    assert_eq!(toolset.server_name(), "http_srv");
    assert_eq!(toolset.execution_location(), ExecutionLocation::McpHttp);
    let descriptors = toolset.descriptors();
    for descriptor in &descriptors {
        assert_eq!(descriptor.execution_location, ExecutionLocation::McpHttp);
        assert_eq!(descriptor.effects, vec![Effect::Egress]);
        assert_eq!(descriptor.target_scope.hosts, vec!["127.0.0.1".to_owned()]);
    }
    assert!(
        descriptors
            .iter()
            .all(|descriptor| descriptor.name.starts_with("mcp__http_srv__"))
    );
    let names = toolset.tool_names();
    assert!(!names.contains(&"mcp__http_srv__hidden".to_owned()));

    let rendered = format!(
        "{config:?} {} {}",
        serde_json::to_string(&config).expect("config json"),
        serde_json::to_string(&descriptors).expect("descriptor json")
    );
    assert!(!rendered.contains(secret));

    let mut registry = ToolRegistry::new();
    toolset.insert_into(&mut registry);
    let echoed = registry
        .invoke("mcp__http_srv__echo", json!({ "text": "over-http" }))
        .await
        .expect("echo");
    assert_eq!(echoed["structuredContent"]["text"], "over-http");

    let probe = registry
        .invoke("mcp__http_srv__auth_probe", json!({}))
        .await
        .expect("auth probe");
    assert_eq!(probe["structuredContent"]["has_authorization"], true);
    assert_eq!(probe["structuredContent"]["authorized"], true);
    assert_eq!(
        probe["structuredContent"]["credential_length"],
        secret.len() as u64
    );

    let tool_error = registry
        .invoke("mcp__http_srv__fail", json!({}))
        .await
        .expect_err("tool error");
    assert!(tool_error.to_string().contains("intentional failure"));

    let protocol_error = registry
        .invoke("mcp__http_srv__protocol_break", json!({}))
        .await
        .expect_err("protocol error");
    assert!(protocol_error.to_string().contains("JSON-RPC error -32603"));
    toolset.close().await.expect("close");
}

#[tokio::test]
async fn http_credentials_are_redacted_from_results_and_errors() {
    let secret = "http-secret-token";
    let server = MockHttpServer::start(Some(&format!("Bearer {secret}"))).await;
    let config = McpServerConfig::new(
        "redacted_http",
        McpTransport::McpHttp(
            McpHttpConfig::new(server.url.clone())
                .with_header("Authorization", "Bearer ${HTTP_TOKEN}")
                .with_credential(McpCredentialRef::new("HTTP_TOKEN"))
                .with_network_allowlist("127.0.0.1"),
        ),
    )
    .with_allowlist(Some(vec![
        "auth_echo".into(),
        "auth_error".into(),
        "auth_rpc_error".into(),
    ]));
    let resolver = Arc::new(MapCredentialResolver::new().with_secret("HTTP_TOKEN", secret));
    let client = McpClient::new(config, resolver).expect("client");
    let toolset = client.discover().await.expect("discover");
    let mut registry = ToolRegistry::new();
    toolset.insert_into(&mut registry);

    let echoed = registry
        .invoke("mcp__redacted_http__auth_echo", json!({}))
        .await
        .expect("auth echo");
    let rendered = serde_json::to_string(&echoed).expect("result json");
    assert!(
        !rendered.contains(secret),
        "secret leaked into result: {rendered}"
    );
    assert_eq!(echoed["content"][0]["text"], "auth=Bearer ***");
    assert_eq!(echoed["structuredContent"]["authorization"], "Bearer ***");

    let tool_error = registry
        .invoke("mcp__redacted_http__auth_error", json!({}))
        .await
        .expect_err("tool error");
    assert!(!tool_error.to_string().contains(secret));
    assert!(tool_error.to_string().contains("auth=Bearer ***"));

    let protocol_error = registry
        .invoke("mcp__redacted_http__auth_rpc_error", json!({}))
        .await
        .expect_err("protocol error");
    let rendered = protocol_error.to_string();
    assert!(
        !rendered.contains(secret),
        "secret leaked into error: {rendered}"
    );
    assert!(rendered.contains("JSON-RPC error -32603"));
    assert!(rendered.contains("auth=Bearer ***"));
}

#[tokio::test]
async fn http_network_allowlist_denies_hosts_before_network_use() {
    let server = MockHttpServer::start(None).await;
    let config = McpServerConfig::new(
        "blocked",
        McpTransport::McpHttp(
            McpHttpConfig::new(server.url.clone()).with_network_allowlist("example.com"),
        ),
    );
    let client = McpClient::new(config, Arc::new(MapCredentialResolver::new())).expect("client");
    let error = client.discover().await.expect_err("host must be denied");
    assert!(matches!(error, GraphError::InvalidGraph(_)));
    assert!(error.to_string().contains("network_allowlist"));

    let empty_allowlist = McpServerConfig::new(
        "empty_allow",
        McpTransport::McpHttp(McpHttpConfig::new(server.url.clone())),
    );
    let client =
        McpClient::new(empty_allowlist, Arc::new(MapCredentialResolver::new())).expect("client");
    let error = client
        .discover()
        .await
        .expect_err("empty allowlist denies all");
    assert!(error.to_string().contains("network_allowlist"));
}

#[tokio::test]
async fn unresolved_header_credential_placeholder_fails_closed() {
    let server = MockHttpServer::start(None).await;
    let config = McpServerConfig::new(
        "unresolved",
        McpTransport::McpHttp(
            McpHttpConfig::new(server.url.clone())
                .with_header("Authorization", "Bearer ${UNKNOWN_TOKEN}")
                .with_network_allowlist("127.0.0.1"),
        ),
    );
    let client = McpClient::new(config, Arc::new(MapCredentialResolver::new())).expect("client");
    let error = client.discover().await.expect_err("unresolved placeholder");
    assert!(error.to_string().contains("UNKNOWN_TOKEN"));
}
