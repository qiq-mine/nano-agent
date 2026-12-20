//! Smoke test confirming the facade crate links against all workspace crates.

#[test]
fn facade_exposes_workspace_crates_and_version() {
    #[allow(unused_imports)]
    use nano_harness::{cache, channels, checkpoint, engine, graph, store, stream, types};

    assert_eq!(nano_harness::WORKSPACE_VERSION, "0.1.0");
    assert_eq!(nano_harness::WORKSPACE_VERSION, env!("CARGO_PKG_VERSION"));
}
