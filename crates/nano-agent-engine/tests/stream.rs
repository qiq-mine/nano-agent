use std::collections::BTreeMap;
use std::sync::Arc;

use nano_agent_channels::{ErasedChannel, LastValue, Topic};
use nano_agent_checkpoint::MemorySaver;
use nano_agent_engine::{Engine, NodeError, NodeOutput, NodeSpec};
use nano_agent_stream::{DebugEventKind, StreamMode, StreamPart, TaskStreamEvent};
use nano_agent_types::constants::{END, START};
use nano_agent_types::{ErrorCode, NodeId, RunnableConfig};
use serde_json::{Value, json};

fn build_linear_engine() -> Engine {
    Engine::builder()
        .add_channel("value", || ErasedChannel::new(LastValue::<i64>::new()))
        .add_channel("steps", || {
            ErasedChannel::new(Topic::<String>::with_accumulate(true))
        })
        .add_node(NodeSpec::from_fn("double", |ctx, _input| {
            let value = ctx
                .state()
                .get("value")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            Ok(NodeOutput::new()
                .with_update("value", json!(value * 2))
                .with_update("steps", json!("double")))
        }))
        .add_node(NodeSpec::from_fn("add_one", |ctx, _input| {
            let value = ctx
                .state()
                .get("value")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            Ok(NodeOutput::new()
                .with_update("value", json!(value + 1))
                .with_update("steps", json!("add_one")))
        }))
        .add_edge(START, "double")
        .add_edge("double", "add_one")
        .add_edge("add_one", END)
        .build()
        .expect("valid linear graph")
}

#[tokio::test]
async fn stream_updates_and_values_follow_invoke_result() {
    let engine = build_linear_engine();
    let config = RunnableConfig::new();
    let input = json!({ "value": 3 });

    let invoked = engine
        .invoke(input.clone(), &config)
        .await
        .expect("invoke baseline");
    let handle = engine
        .stream(input, &config, [StreamMode::Updates, StreamMode::Values])
        .await
        .expect("start stream");
    let (parts, final_state) = handle.collect().await.expect("collect stream");
    assert_eq!(final_state, invoked);

    let expected = vec![
        StreamPart::Values {
            ns: Vec::new(),
            data: json!({ "value": 3 }),
            interrupts: Vec::new(),
        },
        StreamPart::Updates {
            ns: Vec::new(),
            data: BTreeMap::from([(
                "double".to_owned(),
                json!({ "value": 6, "steps": "double" }),
            )]),
        },
        StreamPart::Values {
            ns: Vec::new(),
            data: json!({ "value": 6, "steps": ["double"] }),
            interrupts: Vec::new(),
        },
        StreamPart::Updates {
            ns: Vec::new(),
            data: BTreeMap::from([(
                "add_one".to_owned(),
                json!({ "value": 7, "steps": "add_one" }),
            )]),
        },
        StreamPart::Values {
            ns: Vec::new(),
            data: json!({ "value": 7, "steps": ["double", "add_one"] }),
            interrupts: Vec::new(),
        },
    ];
    assert_eq!(parts, expected);
}

fn build_writer_engine() -> Engine {
    Engine::builder()
        .add_channel("value", || ErasedChannel::new(LastValue::<i64>::new()))
        .add_channel("accepted", || ErasedChannel::new(LastValue::<bool>::new()))
        .add_node(NodeSpec::from_fn("emitter", |ctx, _input| {
            let sent = ctx.writer().send(json!({ "progress": 50 }));
            Ok(NodeOutput::new()
                .with_update("value", json!(1))
                .with_update("accepted", json!(sent)))
        }))
        .add_edge(START, "emitter")
        .add_edge("emitter", END)
        .build()
        .expect("valid writer graph")
}

#[tokio::test]
async fn custom_writer_events_respect_custom_mode() {
    let engine = build_writer_engine();
    let config = RunnableConfig::new();

    let handle = engine
        .stream(json!({}), &config, [StreamMode::Custom, StreamMode::Values])
        .await
        .expect("start custom stream");
    let (parts, final_state) = handle.collect().await.expect("collect custom stream");
    assert_eq!(
        parts,
        vec![
            StreamPart::Values {
                ns: Vec::new(),
                data: json!({}),
                interrupts: Vec::new(),
            },
            StreamPart::Custom {
                ns: Vec::new(),
                data: json!({ "progress": 50 }),
            },
            StreamPart::Values {
                ns: Vec::new(),
                data: json!({ "value": 1, "accepted": true }),
                interrupts: Vec::new(),
            },
        ]
    );
    assert_eq!(final_state, json!({ "value": 1, "accepted": true }));

    let handle = engine
        .stream(json!({}), &config, [StreamMode::Values])
        .await
        .expect("start values-only stream");
    let (parts, final_state) = handle.collect().await.expect("collect values-only stream");
    assert_eq!(final_state, json!({ "value": 1, "accepted": false }));
    assert!(parts.iter().all(|part| part.mode() == StreamMode::Values));
    assert_eq!(parts.len(), 2, "initial values plus final values");
}

#[tokio::test]
async fn stream_emits_tasks_checkpoints_and_debug() {
    let saver = Arc::new(MemorySaver::new());
    let engine = Engine::builder()
        .add_channel("value", || ErasedChannel::new(LastValue::<i64>::new()))
        .add_node(NodeSpec::from_fn("work", |_ctx, input| {
            let value = input.get("value").and_then(Value::as_i64).unwrap_or(0);
            Ok(NodeOutput::update("value", json!(value + 1)))
        }))
        .add_edge(START, "work")
        .add_edge("work", END)
        .with_checkpointer(saver)
        .build()
        .expect("valid checkpoint graph");
    let config = RunnableConfig::new().with_thread_id("stream-thread");
    let handle = engine
        .stream(
            json!({ "value": 1 }),
            &config,
            [
                StreamMode::Tasks,
                StreamMode::Checkpoints,
                StreamMode::Debug,
            ],
        )
        .await
        .expect("start checkpoint stream");
    let (parts, final_state) = handle.collect().await.expect("collect checkpoint stream");
    assert_eq!(final_state, json!({ "value": 2 }));

    let mut started = 0;
    let mut finished = 0;
    let mut checkpoints = Vec::new();
    let mut debug_events = Vec::new();
    for part in &parts {
        match part {
            StreamPart::Tasks {
                data: TaskStreamEvent::Started(payload),
                ..
            } => {
                started += 1;
                assert_eq!(payload.name, NodeId::new("work"));
            }
            StreamPart::Tasks {
                data: TaskStreamEvent::Finished(payload),
                ..
            } => {
                finished += 1;
                assert_eq!(payload.name, NodeId::new("work"));
                assert!(payload.error.is_none());
                assert_eq!(payload.result["value"], json!(2));
            }
            StreamPart::Checkpoints { data, .. } => {
                checkpoints.push(data.as_ref().clone());
            }
            StreamPart::Debug { data, .. } => {
                debug_events.push(data.event.clone());
            }
            other => panic!("unexpected stream part: {other:?}"),
        }
    }
    assert_eq!(started, 1);
    assert_eq!(finished, 1);
    assert_eq!(checkpoints.len(), 2, "input and loop checkpoints");

    let input_checkpoint = &checkpoints[0];
    assert!(
        input_checkpoint
            .config
            .as_ref()
            .and_then(|config| config.checkpoint_id.as_deref())
            .is_some()
    );
    assert_eq!(input_checkpoint.metadata["source"], json!("input"));
    assert_eq!(input_checkpoint.metadata["step"], json!(-1));
    assert_eq!(input_checkpoint.values, json!({ "value": 1 }));
    assert_eq!(input_checkpoint.next, vec![NodeId::new("work")]);
    assert_eq!(input_checkpoint.tasks.len(), 1);
    assert_eq!(input_checkpoint.tasks[0].name, NodeId::new("work"));
    assert!(input_checkpoint.parent_config.is_none());

    let loop_checkpoint = &checkpoints[1];
    assert_eq!(loop_checkpoint.metadata["source"], json!("loop"));
    assert_eq!(loop_checkpoint.metadata["step"], json!(0));
    assert_eq!(loop_checkpoint.values, json!({ "value": 2 }));
    assert!(loop_checkpoint.next.is_empty());
    assert!(loop_checkpoint.tasks.is_empty());
    assert!(loop_checkpoint.parent_config.is_some());

    assert_eq!(debug_events.len(), 4);
    assert!(debug_events.iter().any(
        |event| matches!(event, DebugEventKind::Task(payload) if payload.name == NodeId::new("work"))
    ));
    assert!(debug_events.iter().any(
        |event| matches!(event, DebugEventKind::TaskResult(payload) if payload.name == NodeId::new("work"))
    ));
    assert_eq!(
        debug_events
            .iter()
            .filter(|event| matches!(event, DebugEventKind::Checkpoint(_)))
            .count(),
        2
    );
}

#[tokio::test]
async fn stream_propagates_task_errors_and_emits_finished_event() {
    let engine = Engine::builder()
        .add_node(NodeSpec::from_fn("broken", |_ctx, _input| {
            Err(NodeError::failed("boom"))
        }))
        .add_edge(START, "broken")
        .build()
        .expect("valid failing graph");
    let mut handle = engine
        .stream(json!({}), &RunnableConfig::new(), [StreamMode::Tasks])
        .await
        .expect("start failing stream");
    let mut parts = Vec::new();
    while let Some(part) = handle.next().await {
        parts.push(part);
    }
    let error = handle.finish().await.expect_err("run fails");
    assert_eq!(error.error_code(), ErrorCode::Internal);
    let expected = error.to_string();
    assert!(expected.contains("boom"));
    let finished = parts
        .iter()
        .find_map(|part| match part {
            StreamPart::Tasks {
                data: TaskStreamEvent::Finished(payload),
                ..
            } => Some(payload),
            _ => None,
        })
        .expect("finished event");
    assert_eq!(finished.name, NodeId::new("broken"));
    assert_eq!(finished.error.as_deref(), Some(expected.as_str()));
}
