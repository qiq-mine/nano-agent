mod common;

use std::sync::Arc;

use common::{MockHttpServer, mock_stdio_transport};

use nano_mcp::{
    CredentialResolver, MapCredentialResolver, McpClient, McpCredentialRef, McpHttpConfig,
    McpServerConfig, McpToolOverride, McpTransport, SecretValue, qualified_tool_name,
    validate_server_name, validate_tool_name,
};
use nano_prebuilt::{DataClass, Effect, ExecutionLocation, Reversibility, ToolRegistry};
use nano_types::{ErrorCode, GraphError, Result};
use serde_json::json;

#[tokio::test]
async fn stdio_discovery_filters_allowlist_and_applies_overrides() {
    let config = McpServerConfig::new(
        "demo_srv",
        McpTransport::McpStdio(
            mock_stdio_transport().with_credential(McpCredentialRef::new("MCP_TEST_TOKEN")),
        ),
    )
    .with_allowlist(Some(vec![
        "echo".into(),
        "fail".into(),
        "credential_probe".into(),
        "protocol_break".into(),
        "slow".into(),
    ]))
    .with_tool_override(
        "echo",
        McpToolOverride {
            effects: Some(vec![Effect::Exec]),
            reversibility: Some(Reversibility::Reversible),
            data_classes: Some(vec![DataClass::Public]),
        },
    )
    .with_timeout_ms(2_000);
    let secret = "stdio-secret-token";
    let resolver = Arc::new(MapCredentialResolver::new().with_secret("MCP_TEST_TOKEN", secret));
    let client = McpClient::new(config.clone(), resolver).expect("client");
    let toolset = client.discover().await.expect("discover");
    assert_eq!(toolset.server_name(), "demo_srv");
    assert_eq!(toolset.execution_location(), ExecutionLocation::McpStdio);
    assert_eq!(toolset.len(), 5);
    let names = toolset.tool_names();
    assert!(names.contains(&"mcp__demo_srv__echo".to_owned()));
    assert!(!names.contains(&"mcp__demo_srv__hidden".to_owned()));
    assert!(!names.iter().any(|name| name.contains("auth_probe")));

    let descriptors = toolset.descriptors();
    let echo = descriptors
        .iter()
        .find(|descriptor| descriptor.name == "mcp__demo_srv__echo")
        .expect("echo descriptor");
    assert_eq!(echo.execution_location, ExecutionLocation::McpStdio);
    assert_eq!(echo.effects, vec![Effect::Exec]);
    assert_eq!(echo.reversibility, Reversibility::Reversible);
    assert_eq!(echo.data_classes, vec![DataClass::Public]);
    assert_eq!(echo.description, "Echo input text.");
    assert!(echo.parameters["properties"]["text"].is_object());

    let config_debug = format!("{config:?}");
    let config_json = serde_json::to_string(&config).expect("serialize config");
    let descriptors_json = serde_json::to_string(&descriptors).expect("serialize descriptors");
    for rendered in [config_debug, config_json, descriptors_json] {
        assert!(
            !rendered.contains(secret),
            "credential leaked into non-transport data: {rendered}"
        );
    }

    let mut registry = ToolRegistry::new();
    toolset.insert_into(&mut registry);
    assert!(registry.get("mcp__demo_srv__hidden").is_none());
    assert_eq!(registry.tool_definitions().len(), 5);

    let echoed = registry
        .invoke("mcp__demo_srv__echo", json!({ "text": "hello" }))
        .await
        .expect("echo");
    assert_eq!(echoed["structuredContent"]["text"], "hello");

    let probe = registry
        .invoke("mcp__demo_srv__credential_probe", json!({}))
        .await
        .expect("credential probe");
    assert_eq!(probe["structuredContent"]["present"], true);
    assert_eq!(probe["structuredContent"]["length"], secret.len() as u64);

    let tool_error = registry
        .invoke("mcp__demo_srv__fail", json!({}))
        .await
        .expect_err("tool error");
    assert!(tool_error.to_string().contains("intentional failure"));

    let protocol_error = registry
        .invoke("mcp__demo_srv__protocol_break", json!({}))
        .await
        .expect_err("protocol error");
    assert!(protocol_error.to_string().contains("JSON-RPC error -32603"));
    assert!(protocol_error.to_string().contains("mock protocol failure"));

    let hidden_error = registry
        .invoke("mcp__demo_srv__hidden", json!({}))
        .await
        .expect_err("hidden tool is not registered");
    assert!(hidden_error.to_string().contains("unknown tool"));

    toolset.close().await.expect("close");
}

#[tokio::test]
async fn stdio_credentials_are_redacted_from_results_and_errors() {
    let secret = "stdio-secret-token";
    let config = McpServerConfig::new(
        "redacted",
        McpTransport::McpStdio(
            mock_stdio_transport().with_credential(McpCredentialRef::new("MCP_TEST_TOKEN")),
        ),
    )
    .with_allowlist(Some(vec![
        "credential_echo".into(),
        "credential_error".into(),
    ]));
    let resolver = Arc::new(MapCredentialResolver::new().with_secret("MCP_TEST_TOKEN", secret));
    let client = McpClient::new(config, resolver).expect("client");
    let toolset = client.discover().await.expect("discover");
    let mut registry = ToolRegistry::new();
    toolset.insert_into(&mut registry);

    let echoed = registry
        .invoke("mcp__redacted__credential_echo", json!({}))
        .await
        .expect("credential echo");
    let rendered = serde_json::to_string(&echoed).expect("result json");
    assert!(
        !rendered.contains(secret),
        "secret leaked into result: {rendered}"
    );
    assert_eq!(echoed["content"][0]["text"], "secret=***");
    assert_eq!(echoed["structuredContent"]["token"], "***");

    let error = registry
        .invoke("mcp__redacted__credential_error", json!({}))
        .await
        .expect_err("tool error");
    let rendered = error.to_string();
    assert!(
        !rendered.contains(secret),
        "secret leaked into error: {rendered}"
    );
    assert!(rendered.contains("token=***"));
}

#[tokio::test]
async fn empty_allowlist_exposes_no_tools() {
    let config = McpServerConfig::new("empty", McpTransport::McpStdio(mock_stdio_transport()))
        .with_allowlist(Some(Vec::new()));
    let client = McpClient::new(config, Arc::new(MapCredentialResolver::new())).expect("client");
    let toolset = client.discover().await.expect("discover");
    assert!(toolset.is_empty());
    assert!(toolset.into_registry().is_empty());
}

#[test]
fn names_and_read_only_overrides_are_rejected() {
    assert!(validate_server_name("good_server-1").is_ok());
    assert!(validate_server_name("bad__server").is_err());
    assert!(validate_server_name("Upper").is_err());
    assert!(validate_tool_name("tool_1-a").is_ok());
    assert!(validate_tool_name("bad__tool").is_err());
    assert!(validate_tool_name("bad.tool").is_err());
    assert!(qualified_tool_name("srv", "tool").is_ok());

    let read_only_override =
        McpServerConfig::new("srv", McpTransport::McpStdio(mock_stdio_transport()))
            .with_tool_override(
                "echo",
                McpToolOverride {
                    effects: Some(vec![Effect::Read]),
                    reversibility: None,
                    data_classes: None,
                },
            );
    let error = McpClient::new(read_only_override, Arc::new(MapCredentialResolver::new()))
        .expect_err("read-only stdio override must be rejected");
    assert!(matches!(error, GraphError::InvalidGraph(_)));
    assert!(error.to_string().contains("must retain `exec`"));

    let http_read_only = McpServerConfig::new(
        "srv",
        McpTransport::McpHttp(McpHttpConfig::new("http://127.0.0.1:1/mcp")),
    )
    .with_tool_override(
        "echo",
        McpToolOverride {
            effects: Some(vec![Effect::Read]),
            reversibility: None,
            data_classes: None,
        },
    );
    let error = McpClient::new(http_read_only, Arc::new(MapCredentialResolver::new()))
        .expect_err("read-only http override must be rejected");
    assert!(error.to_string().contains("must retain `egress`"));
}

struct LeakyResolver;

impl CredentialResolver for LeakyResolver {
    fn resolve(&self, _reference: &McpCredentialRef) -> Result<SecretValue> {
        Err(GraphError::Internal(
            "resolver leaked secret-value-should-not-appear".into(),
        ))
    }
}

#[tokio::test]
async fn missing_credentials_fail_closed_before_server_spawn() {
    let marker = std::env::temp_dir().join(format!(
        "nano-mcp-spawn-marker-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&marker);
    let config = McpServerConfig::new(
        "missing",
        McpTransport::McpStdio(
            nano_mcp::McpStdioConfig::new("sh")
                .with_arg("-c")
                .with_arg(format!("touch '{}'", marker.display()))
                .with_credential(McpCredentialRef::new("MISSING_TOKEN")),
        ),
    );
    let client = McpClient::new(config, Arc::new(MapCredentialResolver::new())).expect("client");
    let error = client.discover().await.expect_err("missing credential");
    assert!(error.to_string().contains("MISSING_TOKEN"));
    assert!(
        !marker.exists(),
        "stdio server must not spawn without credentials"
    );

    let leaky = McpServerConfig::new(
        "leaky",
        McpTransport::McpStdio(
            mock_stdio_transport().with_credential(McpCredentialRef::new("LEAKY_TOKEN")),
        ),
    );
    let client = McpClient::new(leaky, Arc::new(LeakyResolver)).expect("client");
    let error = client.discover().await.expect_err("resolver error");
    assert!(!error.to_string().contains("secret-value-should-not-appear"));
    assert!(error.to_string().contains("LEAKY_TOKEN"));
}

#[tokio::test]
async fn missing_credentials_fail_closed_before_http_request() {
    let server = MockHttpServer::start(Some("Bearer never-sent")).await;
    let config = McpServerConfig::new(
        "http_missing",
        McpTransport::McpHttp(
            McpHttpConfig::new(server.url.clone())
                .with_header("Authorization", "Bearer ${HTTP_TOKEN}")
                .with_credential(McpCredentialRef::new("HTTP_TOKEN"))
                .with_network_allowlist("127.0.0.1"),
        ),
    );
    let client = McpClient::new(config, Arc::new(MapCredentialResolver::new())).expect("client");
    let error = client.discover().await.expect_err("missing credential");
    assert!(error.to_string().contains("HTTP_TOKEN"));
}

#[tokio::test]
async fn request_timeout_maps_to_node_timeout() {
    let config = McpServerConfig::new("slow_srv", McpTransport::McpStdio(mock_stdio_transport()))
        .with_allowlist(Some(vec!["slow".into()]))
        .with_timeout_ms(50);
    let client = McpClient::new(config, Arc::new(MapCredentialResolver::new())).expect("client");
    let toolset = client.discover().await.expect("discover");
    let echo = toolset.tools().into_iter().next().expect("slow tool");
    let error = echo
        .call(json!({}))
        .await
        .expect_err("slow call should time out");
    assert_eq!(error.error_code(), ErrorCode::NodeTimeout);
    assert!(matches!(error, GraphError::NodeTimeout { .. }));
}
