use std::collections::BTreeMap;
use std::sync::Arc;

use nano_agent_channels::{ErasedChannel, LastValue, Topic};
use nano_agent_checkpoint::{CheckpointSaver, MemorySaver};
use nano_agent_engine::{Engine, NodeOutput, NodeSpec};
use nano_agent_stream::{StreamMode, StreamPart};
use nano_agent_types::constants::{END, INTERRUPT, START};
use nano_agent_types::{
    Command, ErrorCode, GraphError, GraphTarget, NodeId, Resume, RunnableConfig, Send,
};
use serde_json::{Value, json};

fn build_question_engine(saver: Option<Arc<dyn CheckpointSaver>>) -> Engine {
    let builder = Engine::builder()
        .add_channel("stage", || ErasedChannel::new(LastValue::<String>::new()))
        .add_channel("answer", || ErasedChannel::new(LastValue::<Value>::new()))
        .add_node(NodeSpec::from_fn("ask", |ctx, _input| {
            let answer = ctx.interrupt(json!({ "question": "approve?" }))?;
            Ok(NodeOutput::new()
                .with_update("stage", json!("answered"))
                .with_update("answer", answer))
        }))
        .add_edge(START, "ask")
        .add_edge("ask", END);
    match saver {
        Some(saver) => builder.with_checkpointer(saver),
        None => builder,
    }
    .build()
    .expect("valid question graph")
}

fn interrupt_id(output: &Value) -> String {
    output[INTERRUPT][0]["id"]
        .as_str()
        .expect("interrupt id")
        .to_owned()
}

#[tokio::test]
async fn ctx_interrupt_resumes_with_single_value_and_by_id() {
    let saver: Arc<dyn CheckpointSaver> = Arc::new(MemorySaver::new());
    let engine = build_question_engine(Some(saver));
    let config = RunnableConfig::new().with_thread_id("question-single");

    let paused = engine
        .invoke(json!({}), &config)
        .await
        .expect("first run pauses");
    let interrupts = paused[INTERRUPT].as_array().expect("interrupt array");
    assert_eq!(interrupts.len(), 1);
    assert_eq!(interrupts[0]["value"]["question"], json!("approve?"));
    assert_eq!(interrupt_id(&paused), "0:ask:0:0");

    let snapshot = engine.get_state(&config).await.expect("paused snapshot");
    assert_eq!(snapshot.next, vec![NodeId::new("ask")]);
    assert_eq!(snapshot.interrupts.len(), 1);
    assert_eq!(snapshot.tasks[0].interrupts.len(), 1);

    let resumed = engine
        .invoke(
            Command::resume(Resume::single(json!({ "approved": true }))),
            &config,
        )
        .await
        .expect("resume with single value");
    assert!(resumed.get(INTERRUPT).is_none());
    assert_eq!(resumed["stage"], json!("answered"));
    assert_eq!(resumed["answer"], json!({ "approved": true }));

    let by_id_config = RunnableConfig::new().with_thread_id("question-by-id");
    let paused = engine
        .invoke(json!({}), &by_id_config)
        .await
        .expect("second run pauses");
    let id = interrupt_id(&paused);
    let mut answers = BTreeMap::new();
    answers.insert(id, json!("yes"));
    let resumed = engine
        .invoke(Command::resume(Resume::by_id(answers)), &by_id_config)
        .await
        .expect("resume with id map");
    assert_eq!(resumed["answer"], json!("yes"));

    let unknown_config = RunnableConfig::new().with_thread_id("question-unknown");
    engine
        .invoke(json!({}), &unknown_config)
        .await
        .expect("third run pauses");
    engine
        .invoke(
            Command::resume(Resume::single(json!("done"))),
            &unknown_config,
        )
        .await
        .expect("resume completes");
    let error = engine
        .invoke(
            Command::resume(Resume::single(json!("ignored"))),
            &unknown_config,
        )
        .await
        .expect_err("resume after completion fails");
    assert_eq!(error.error_code(), ErrorCode::UnknownInterrupt);

    let bad_config = RunnableConfig::new().with_thread_id("question-bad-id");
    engine
        .invoke(json!({}), &bad_config)
        .await
        .expect("fourth run pauses");
    let mut bad = BTreeMap::new();
    bad.insert("missing-id".to_owned(), json!("value"));
    let error = engine
        .invoke(Command::resume(Resume::by_id(bad)), &bad_config)
        .await
        .expect_err("unknown interrupt id rejected");
    assert_eq!(error.error_code(), ErrorCode::UnknownInterrupt);
}

#[tokio::test]
async fn ctx_interrupt_requires_checkpointer_and_records_sequential_answers() {
    let no_saver = build_question_engine(None);
    let error = no_saver
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect_err("interrupt without checkpointer rejected");
    assert_eq!(error.error_code(), ErrorCode::InvalidGraph);
    assert!(error.to_string().contains("checkpointer"));

    let resume_error = no_saver
        .invoke(
            Command::resume(Resume::single(json!("yes"))),
            &RunnableConfig::new(),
        )
        .await
        .expect_err("resume without checkpointer rejected");
    assert_eq!(resume_error.error_code(), ErrorCode::InvalidGraph);

    let saver: Arc<dyn CheckpointSaver> = Arc::new(MemorySaver::new());
    let engine = Engine::builder()
        .add_channel("answer", || ErasedChannel::new(LastValue::<Value>::new()))
        .add_node(NodeSpec::from_fn("ask_twice", |ctx, _input| {
            let first = ctx.interrupt(json!("first"))?;
            let second = ctx.interrupt(json!("second"))?;
            Ok(NodeOutput::update("answer", json!([first, second])))
        }))
        .add_edge(START, "ask_twice")
        .add_edge("ask_twice", END)
        .with_checkpointer(saver)
        .build()
        .expect("valid sequential interrupt graph");
    let config = RunnableConfig::new().with_thread_id("ask-twice");

    let paused = engine
        .invoke(json!({}), &config)
        .await
        .expect("first pause");
    assert_eq!(paused[INTERRUPT][0]["value"], json!("first"));
    let second = engine
        .invoke(Command::resume(Resume::single(json!("one"))), &config)
        .await
        .expect("second pause");
    assert_eq!(second[INTERRUPT][0]["value"], json!("second"));
    let done = engine
        .invoke(Command::resume(Resume::single(json!("two"))), &config)
        .await
        .expect("completes");
    assert_eq!(done["answer"], json!(["one", "two"]));
}

#[tokio::test]
async fn parallel_interrupts_require_resume_map() {
    let saver: Arc<dyn CheckpointSaver> = Arc::new(MemorySaver::new());
    let engine = Engine::builder()
        .add_channel("answers", || {
            ErasedChannel::new(Topic::<Value>::with_accumulate(true))
        })
        .add_node(NodeSpec::from_fn("left", |ctx, _input| {
            let answer = ctx.interrupt(json!("left?"))?;
            Ok(NodeOutput::update("answers", answer))
        }))
        .add_node(NodeSpec::from_fn("right", |ctx, _input| {
            let answer = ctx.interrupt(json!("right?"))?;
            Ok(NodeOutput::update("answers", answer))
        }))
        .add_edge(START, "left")
        .add_edge(START, "right")
        .add_edge("left", END)
        .add_edge("right", END)
        .with_checkpointer(saver)
        .build()
        .expect("valid parallel interrupt graph");
    let config = RunnableConfig::new().with_thread_id("parallel-ask");

    let paused = engine
        .invoke(json!({}), &config)
        .await
        .expect("both nodes pause");
    let interrupts = paused[INTERRUPT].as_array().expect("interrupt array");
    assert_eq!(interrupts.len(), 2);

    let error = engine
        .invoke(Command::resume(Resume::single(json!("ambiguous"))), &config)
        .await
        .expect_err("single resume is ambiguous");
    assert_eq!(error.error_code(), ErrorCode::UnknownInterrupt);

    let mut answers = BTreeMap::new();
    for interrupt in interrupts {
        let id = interrupt["id"].as_str().expect("id").to_owned();
        let value = match interrupt["value"].as_str() {
            Some("left?") => json!("L"),
            Some("right?") => json!("R"),
            other => panic!("unexpected interrupt value: {other:?}"),
        };
        answers.insert(id, value);
    }
    let resumed = engine
        .invoke(Command::resume(Resume::by_id(answers)), &config)
        .await
        .expect("id map resumes both nodes");
    assert_eq!(resumed["answers"], json!(["L", "R"]));
}

#[tokio::test]
async fn command_updates_state_routes_and_rejects_parent_target() {
    let engine = Engine::builder()
        .add_channel("value", || ErasedChannel::new(LastValue::<i64>::new()))
        .add_channel("other", || ErasedChannel::new(LastValue::<i64>::new()))
        .add_channel("items", || {
            ErasedChannel::new(Topic::<i64>::with_accumulate(true))
        })
        .add_node(NodeSpec::from_fn("target", |ctx, _input| {
            let value = ctx.get("value").and_then(Value::as_i64).unwrap_or_default();
            Ok(NodeOutput::update("value", json!(value * 10)))
        }))
        .add_node(NodeSpec::from_fn("worker", |ctx, _input| {
            let item = ctx
                .send_arg()
                .and_then(Value::as_i64)
                .ok_or_else(|| nano_agent_engine::NodeError::failed("missing send arg"))?;
            Ok(NodeOutput::update("items", json!(item)))
        }))
        .add_edge("target", END)
        .add_edge("worker", END)
        .build()
        .expect("valid command graph");

    let routed = engine
        .invoke(
            Command::update(json!({ "value": 2, "other": 3 })).goto("target"),
            &RunnableConfig::new(),
        )
        .await
        .expect("command update and goto");
    assert_eq!(routed["value"], json!(20));
    assert_eq!(routed["other"], json!(3));

    let fanned = engine
        .invoke(
            Command::update(json!({ "other": 7 }))
                .goto(Send::new("worker", json!(1)))
                .goto(Send::new("worker", json!(2))),
            &RunnableConfig::new(),
        )
        .await
        .expect("command with sends");
    assert_eq!(fanned["other"], json!(7));
    assert_eq!(fanned["items"], json!([1, 2]));

    let error = engine
        .invoke(
            Command::update(json!({ "value": 1 })).with_graph(GraphTarget::Parent),
            &RunnableConfig::new(),
        )
        .await
        .expect_err("parent command rejected at root");
    assert_eq!(error, GraphError::ParentCommand);

    let error = engine
        .invoke(Command::new(), &RunnableConfig::new())
        .await
        .expect_err("empty command rejected");
    assert_eq!(error.error_code(), ErrorCode::EmptyInput);

    let error = engine
        .invoke(Command::new().goto("ghost"), &RunnableConfig::new())
        .await
        .expect_err("unknown goto target rejected");
    assert_eq!(error.error_code(), ErrorCode::InvalidGraph);
}

#[tokio::test]
async fn stream_pauses_on_interrupt_and_resumes_with_command() {
    let saver: Arc<dyn CheckpointSaver> = Arc::new(MemorySaver::new());
    let engine = build_question_engine(Some(saver));
    let config = RunnableConfig::new().with_thread_id("question-stream");

    let (parts, paused) = engine
        .stream(
            json!({}),
            &config,
            [StreamMode::Values, StreamMode::Updates],
        )
        .await
        .expect("start stream")
        .collect()
        .await
        .expect("collect paused stream");
    assert_eq!(paused[INTERRUPT].as_array().map(Vec::len), Some(1));
    assert!(parts.iter().any(|part| matches!(
        part,
        StreamPart::Values { interrupts, .. } if !interrupts.is_empty()
    )));
    assert!(
        parts
            .iter()
            .all(|part| !matches!(part, StreamPart::Updates { .. })),
        "interrupting node emitted no updates"
    );

    let (parts, done) = engine
        .stream(
            Command::resume(Resume::single(json!("approved"))),
            &config,
            [StreamMode::Values, StreamMode::Updates],
        )
        .await
        .expect("start resume stream")
        .collect()
        .await
        .expect("collect resumed stream");
    assert_eq!(done["answer"], json!("approved"));
    assert!(done.get(INTERRUPT).is_none());
    assert!(parts.iter().any(|part| matches!(
        part,
        StreamPart::Updates { data, .. } if data.contains_key("ask")
    )));
    assert!(parts.iter().any(|part| matches!(
        part,
        StreamPart::Values { data, interrupts, .. }
            if data["answer"] == json!("approved") && interrupts.is_empty()
    )));
}
