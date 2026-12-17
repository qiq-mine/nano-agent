//! Demonstrates constructing errors and printing their stable codes.

use nano_agent_types::{ErrorCode, GraphError, TimeoutKind};

fn main() {
    let errors = [
        GraphError::RecursionLimit { limit: 10 },
        GraphError::EmptyChannel {
            channel: "messages".into(),
        },
        GraphError::NodeTimeout {
            node: "worker".into(),
            kind: TimeoutKind::Run,
            elapsed_ms: 2500,
        },
    ];

    for error in &errors {
        let code = error.error_code();
        println!("{:?}: {} ({})", code, code.as_str(), error);
    }

    assert_eq!(errors[0].error_code(), ErrorCode::GraphRecursionLimit);
}
