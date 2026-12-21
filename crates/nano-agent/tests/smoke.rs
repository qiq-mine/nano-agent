//! Smoke test confirming the facade crate links against all workspace crates.

#[test]
fn facade_exposes_workspace_crates_and_version() {
    #[allow(unused_imports)]
    use nano_agent::{cache, channels, checkpoint, engine, graph, store, stream, types};

    assert_eq!(env!("CARGO_PKG_NAME"), "nano-agent");
    assert_eq!(nano_agent::WORKSPACE_VERSION, "0.2.0");
    assert_eq!(nano_agent::WORKSPACE_VERSION, env!("CARGO_PKG_VERSION"));
}

#[test]
fn facade_exports_graph_error_types() {
    let error = nano_agent::types::GraphError::InvalidGraph("rename".into());
    assert_eq!(
        error.error_code(),
        nano_agent::types::ErrorCode::InvalidGraph
    );
    assert_eq!(
        nano_agent::types::ErrorCode::SessionExecutionMismatch.as_str(),
        "SESSION_EXECUTION_MISMATCH"
    );
}
