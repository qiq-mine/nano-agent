//! Integration tests exercising the public exports of `nano-agent-types`.

use std::collections::BTreeMap;

use nano_agent_types::{
    CachePolicy, Command, DebugEvent, DebugEventKind, ErrorCode, Goto, GraphError, GraphTarget,
    Interrupt, NodeId, RefreshOn, Resume, RetryPolicy, RunnableConfig, Send, StateSnapshot,
    StreamMode, StreamPart, TaskSnapshot, TimeoutKind, TimeoutPolicy, ToolStreamEvent,
};
use serde_json::json;

fn assert_json_roundtrip<T>(value: &T)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let json = serde_json::to_string(value).expect("serialize");
    let decoded: T = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(&decoded, value, "roundtrip failed for {json}");
}

#[test]
fn command_with_every_field_roundtrips() {
    let mut by_id = BTreeMap::new();
    by_id.insert("int-1".to_owned(), json!({ "answer": true }));
    let command = Command::resume(Resume::by_id(by_id))
        .with_graph(GraphTarget::Parent)
        .goto(Goto::from(NodeId::new("planner")))
        .goto(Goto::from(Send::new("worker", json!({ "item": 1 }))));
    assert_json_roundtrip(&command);
}

#[test]
fn snapshot_with_tasks_and_interrupts_roundtrips() {
    let snapshot = StateSnapshot {
        values: json!({ "messages": ["hi"] }),
        next: vec![NodeId::new("worker")],
        config: RunnableConfig::new()
            .with_thread_id("t-1")
            .with_checkpoint_ns("sub|leaf")
            .with_checkpoint_id("c-2"),
        metadata: Some(json!({ "step": 2, "source": "loop" })),
        created_at: Some("2026-01-01T00:00:00Z".into()),
        parent_config: Some(RunnableConfig::new().with_checkpoint_id("c-1")),
        tasks: vec![TaskSnapshot {
            id: "task-1".into(),
            name: NodeId::new("worker"),
            path: Vec::new(),
            error: None,
            interrupts: vec![Interrupt::new(json!("need input")).with_id("int-1")],
            state: None,
            result: None,
        }],
        interrupts: vec![Interrupt::new(json!("need input")).with_id("int-1")],
    };
    assert_json_roundtrip(&snapshot);
}

#[test]
fn stream_modes_and_parts_roundtrip() {
    for mode in StreamMode::ALL {
        assert_json_roundtrip(&mode);
    }

    let parts = vec![
        StreamPart::Values {
            ns: Vec::new(),
            data: json!({ "counter": 1 }),
            interrupts: Vec::new(),
        },
        StreamPart::Updates {
            ns: vec!["sub".into()],
            data: BTreeMap::from([("node".to_owned(), json!(true))]),
        },
        StreamPart::Custom {
            ns: Vec::new(),
            data: json!({ "progress": 10 }),
        },
        StreamPart::Debug {
            ns: Vec::new(),
            data: DebugEvent {
                step: 0,
                timestamp: "2026-01-01T00:00:00Z".into(),
                event: DebugEventKind::Task(nano_agent_types::TaskPayload {
                    id: "t-1".into(),
                    name: NodeId::new("worker"),
                    input: json!(null),
                    triggers: Vec::new(),
                }),
            },
        },
        StreamPart::Tools {
            ns: Vec::new(),
            data: ToolStreamEvent::ToolError {
                tool_call_id: "c-1".into(),
                message: "failed".into(),
            },
        },
    ];
    for part in &parts {
        assert_json_roundtrip(part);
    }
}

#[test]
fn policies_and_errors_roundtrip() {
    assert_json_roundtrip(&RetryPolicy::default());
    assert_json_roundtrip(&TimeoutPolicy::run(2.0).with_refresh_on(RefreshOn::Auto));
    assert_json_roundtrip(&CachePolicy::with_ttl(30));
    assert_json_roundtrip(&ErrorCode::InvalidPolicy);

    let error = GraphError::NodeTimeout {
        node: "worker".into(),
        kind: TimeoutKind::Run,
        elapsed_ms: 100,
    };
    assert_json_roundtrip(&error);
    assert_eq!(error.error_code(), ErrorCode::NodeTimeout);
}
