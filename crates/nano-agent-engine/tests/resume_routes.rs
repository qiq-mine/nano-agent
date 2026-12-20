//! Resume must keep routing that belongs to tasks other than the one resumed.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_agent_channels::{ErasedChannel, LastValue, Topic};
use nano_agent_checkpoint::{CheckpointSaver, MemorySaver};
use nano_agent_engine::{Engine, NodeError, NodeOutput, NodeSpec};
use nano_agent_types::constants::{END, INTERRUPT, START};
use nano_agent_types::{Command, ErrorCode, NodeId, Resume, RunnableConfig, Send};
use serde_json::{Value, json};

fn saver() -> Arc<dyn CheckpointSaver> {
    Arc::new(MemorySaver::new())
}

fn config(thread: &str) -> RunnableConfig {
    RunnableConfig::new().with_thread_id(thread)
}

#[tokio::test]
async fn parallel_interrupt_runs_downstream_once_after_resume() {
    let downstream_runs = Arc::new(AtomicUsize::new(0));
    let side_runs = Arc::new(AtomicUsize::new(0));
    let downstream_counter = Arc::clone(&downstream_runs);
    let side_counter = Arc::clone(&side_runs);
    let engine = Engine::builder()
        .add_channel("log", || {
            ErasedChannel::new(Topic::<String>::with_accumulate(true))
        })
        .add_node(NodeSpec::from_fn("ask", |ctx, _input| {
            let _answer = ctx.interrupt(json!("approve?"))?;
            Ok(NodeOutput::update("log", json!("ask")))
        }))
        .add_node(NodeSpec::from_fn("side", move |_ctx, _input| {
            side_counter.fetch_add(1, Ordering::SeqCst);
            Ok(NodeOutput::update("log", json!("side")))
        }))
        .add_node(NodeSpec::from_fn("downstream", move |_ctx, _input| {
            downstream_counter.fetch_add(1, Ordering::SeqCst);
            Ok(NodeOutput::update("log", json!("downstream")))
        }))
        .add_edge(START, "ask")
        .add_edge(START, "side")
        .add_edge("ask", END)
        .add_edge("side", "downstream")
        .add_edge("downstream", END)
        .with_checkpointer(saver())
        .build()
        .expect("valid parallel interrupt graph");
    let config = config("parallel-downstream");

    let paused = engine.invoke(json!({}), &config).await.expect("ask pauses");
    assert_eq!(paused[INTERRUPT].as_array().map(Vec::len), Some(1));
    assert_eq!(side_runs.load(Ordering::SeqCst), 1);
    assert_eq!(downstream_runs.load(Ordering::SeqCst), 0);

    let done = engine
        .invoke(Command::resume(Resume::single(json!(true))), &config)
        .await
        .expect("resume");
    assert!(done.get(INTERRUPT).is_none());
    assert_eq!(downstream_runs.load(Ordering::SeqCst), 1);
    assert_eq!(side_runs.load(Ordering::SeqCst), 1);
    assert_eq!(done["log"], json!(["side", "ask", "downstream"]));
}

#[tokio::test]
async fn resume_does_not_schedule_historical_downstream_in_the_same_step() {
    let engine = Engine::builder()
        .add_channel("log", || {
            ErasedChannel::new(Topic::<String>::with_accumulate(true))
        })
        .add_node(NodeSpec::from_fn("ask", |ctx, _input| {
            let _answer = ctx.interrupt(json!("approve?"))?;
            Ok(NodeOutput::update("log", json!("ask")))
        }))
        .add_node(NodeSpec::from_fn("side", |_ctx, _input| {
            Ok(NodeOutput::update("log", json!("side")))
        }))
        .add_node(NodeSpec::from_fn("downstream", |_ctx, _input| {
            Ok(NodeOutput::update("log", json!("downstream")))
        }))
        .add_edge(START, "ask")
        .add_edge(START, "side")
        .add_edge("ask", END)
        .add_edge("side", "downstream")
        .add_edge("downstream", END)
        .with_checkpointer(saver())
        .build()
        .expect("valid parallel interrupt graph");
    let config = config("resume-no-early-downstream");
    engine.invoke(json!({}), &config).await.expect("ask pauses");
    let (parts, _) = engine
        .stream(
            Command::resume(Resume::single(json!(true))),
            &config,
            [nano_agent_types::StreamMode::Debug],
        )
        .await
        .expect("resume stream")
        .collect()
        .await
        .expect("collect resume stream");
    let mut grouped = std::collections::BTreeMap::<usize, Vec<String>>::new();
    for part in parts {
        if let nano_agent_types::StreamPart::Debug { data, .. } = part
            && let nano_agent_types::DebugEventKind::Task(task) = data.event
        {
            grouped
                .entry(data.step)
                .or_default()
                .push(task.name.to_string());
        }
    }
    let steps: Vec<Vec<String>> = grouped
        .into_values()
        .map(|mut names| {
            names.sort();
            names
        })
        .collect();
    assert_eq!(
        steps,
        vec![vec!["ask".to_owned()], vec!["downstream".to_owned()]]
    );
}

#[tokio::test]
async fn resume_goto_interrupt_before_keeps_the_resumed_task() {
    let engine = Engine::builder()
        .add_channel("log", || {
            ErasedChannel::new(Topic::<String>::with_accumulate(true))
        })
        .add_node(NodeSpec::from_fn("ask", |ctx, _input| {
            let _answer = ctx.interrupt(json!("go?"))?;
            Ok(NodeOutput::update("log", json!("ask")))
        }))
        .add_node(NodeSpec::from_fn("extra", |_ctx, _input| {
            Ok(NodeOutput::update("log", json!("extra")))
        }))
        .add_edge(START, "ask")
        .add_edge("ask", END)
        .add_edge("extra", END)
        .with_interrupt_before(["extra"])
        .with_checkpointer(saver())
        .build()
        .expect("valid goto interrupt_before graph");
    let config = config("resume-goto-before");
    engine.invoke(json!({}), &config).await.expect("ask pauses");
    let paused = engine
        .invoke(
            Command::resume(Resume::single(json!(true))).goto("extra"),
            &config,
        )
        .await
        .expect("resume pauses before extra");
    assert!(paused.get(INTERRUPT).is_none());
    let snapshot = engine.get_state(&config).await.expect("paused snapshot");
    assert!(snapshot.next.contains(&NodeId::new("ask")));
    assert!(snapshot.next.contains(&NodeId::new("extra")));

    let done = engine
        .invoke(Value::Null, &config)
        .await
        .expect("continue after interrupt_before");
    assert_eq!(done["log"], json!(["ask", "extra"]));
}

#[tokio::test]
async fn interrupt_before_resume_runs_parallel_sibling() {
    let sibling_runs = Arc::new(AtomicUsize::new(0));
    let gated_runs = Arc::new(AtomicUsize::new(0));
    let sibling_counter = Arc::clone(&sibling_runs);
    let gated_counter = Arc::clone(&gated_runs);
    let engine = Engine::builder()
        .add_channel("log", || {
            ErasedChannel::new(Topic::<String>::with_accumulate(true))
        })
        .add_node(NodeSpec::from_fn("gated", move |_ctx, _input| {
            gated_counter.fetch_add(1, Ordering::SeqCst);
            Ok(NodeOutput::update("log", json!("gated")))
        }))
        .add_node(NodeSpec::from_fn("sibling", move |_ctx, _input| {
            sibling_counter.fetch_add(1, Ordering::SeqCst);
            Ok(NodeOutput::update("log", json!("sibling")))
        }))
        .add_edge(START, "gated")
        .add_edge(START, "sibling")
        .add_edge("gated", END)
        .add_edge("sibling", END)
        .with_interrupt_before(["gated"])
        .with_checkpointer(saver())
        .build()
        .expect("valid interrupt_before graph");
    let config = config("before-sibling");

    let paused = engine
        .invoke(json!({}), &config)
        .await
        .expect("pauses before gated");
    assert!(paused.get(INTERRUPT).is_none());
    let snapshot = engine.get_state(&config).await.expect("paused snapshot");
    assert!(snapshot.next.contains(&NodeId::new("gated")));
    assert!(snapshot.interrupts.is_empty());
    assert_eq!(gated_runs.load(Ordering::SeqCst), 0);
    assert_eq!(sibling_runs.load(Ordering::SeqCst), 0);

    let done = engine
        .invoke(Value::Null, &config)
        .await
        .expect("resume runs gated and sibling");
    assert!(done.get(INTERRUPT).is_none());
    assert_eq!(gated_runs.load(Ordering::SeqCst), 1);
    assert_eq!(sibling_runs.load(Ordering::SeqCst), 1);
    let log = done["log"].as_array().expect("log array");
    assert_eq!(log.len(), 2);
    assert!(log.contains(&json!("gated")));
    assert!(log.contains(&json!("sibling")));
}

#[tokio::test]
async fn resume_command_goto_target_runs() {
    let extra_runs = Arc::new(AtomicUsize::new(0));
    let extra_counter = Arc::clone(&extra_runs);
    let engine = Engine::builder()
        .add_channel("stage", || ErasedChannel::new(LastValue::<String>::new()))
        .add_channel("extra", || ErasedChannel::new(LastValue::<bool>::new()))
        .add_node(NodeSpec::from_fn("ask", |ctx, _input| {
            let _answer = ctx.interrupt(json!("go?"))?;
            Ok(NodeOutput::update("stage", json!("asked")))
        }))
        .add_node(NodeSpec::from_fn("extra", move |_ctx, _input| {
            extra_counter.fetch_add(1, Ordering::SeqCst);
            Ok(NodeOutput::update("extra", json!(true)))
        }))
        .add_edge(START, "ask")
        .add_edge("ask", END)
        .add_edge("extra", END)
        .with_checkpointer(saver())
        .build()
        .expect("valid goto resume graph");
    let config = config("resume-goto");

    let paused = engine.invoke(json!({}), &config).await.expect("ask pauses");
    assert_eq!(paused[INTERRUPT].as_array().map(Vec::len), Some(1));
    assert_eq!(extra_runs.load(Ordering::SeqCst), 0);

    let done = engine
        .invoke(
            Command::resume(Resume::single(json!(true))).goto("extra"),
            &config,
        )
        .await
        .expect("resume with goto");
    assert!(done.get(INTERRUPT).is_none());
    assert_eq!(done["stage"], json!("asked"));
    assert_eq!(done["extra"], json!(true));
    assert_eq!(extra_runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn resume_command_goto_runs_in_the_same_superstep() {
    let engine = Engine::builder()
        .add_channel("answer", || {
            ErasedChannel::new(LastValue::<serde_json::Value>::new())
        })
        .add_channel("extra", || ErasedChannel::new(LastValue::<bool>::new()))
        .add_channel("log", || {
            ErasedChannel::new(Topic::<String>::with_accumulate(true))
        })
        .add_node(NodeSpec::from_fn("ask", |ctx, _input| {
            let answer = ctx.interrupt(json!("go?"))?;
            Ok(NodeOutput::new()
                .with_update("answer", answer)
                .with_update("log", json!("ask")))
        }))
        .add_node(NodeSpec::from_fn("extra", |_ctx, _input| {
            Ok(NodeOutput::new()
                .with_update("extra", json!(true))
                .with_update("log", json!("extra")))
        }))
        .add_edge(START, "ask")
        .add_edge("ask", END)
        .add_edge("extra", END)
        .with_checkpointer(saver())
        .build()
        .expect("valid goto resume graph");
    let config = config("resume-goto-step");
    engine.invoke(json!({}), &config).await.expect("ask pauses");
    let (parts, _) = engine
        .stream(
            Command::resume(Resume::single(json!(true))).goto("extra"),
            &config,
            [nano_agent_types::StreamMode::Debug],
        )
        .await
        .expect("resume stream")
        .collect()
        .await
        .expect("collect resume stream");
    let mut grouped = std::collections::BTreeMap::<usize, Vec<String>>::new();
    for part in parts {
        if let nano_agent_types::StreamPart::Debug { data, .. } = part
            && let nano_agent_types::DebugEventKind::Task(task) = data.event
        {
            grouped
                .entry(data.step)
                .or_default()
                .push(task.name.to_string());
        }
    }
    let steps: Vec<Vec<String>> = grouped
        .into_values()
        .map(|mut names| {
            names.sort();
            names
        })
        .collect();
    assert_eq!(steps, vec![vec!["ask".to_owned(), "extra".to_owned()]]);
}

#[tokio::test]
async fn one_of_three_sends_resumes_with_its_original_arg() {
    let engine = Engine::builder()
        .add_channel("results", || {
            ErasedChannel::new(Topic::<i64>::with_accumulate(true))
        })
        .add_node(NodeSpec::from_fn("producer", |_ctx, _input| {
            Ok(NodeOutput::new()
                .with_send(Send::new("worker", json!(1)))
                .with_send(Send::new("worker", json!(2)))
                .with_send(Send::new("worker", json!(3))))
        }))
        .add_node(NodeSpec::from_fn("worker", |ctx, _input| {
            let arg = ctx
                .send_arg()
                .and_then(Value::as_i64)
                .ok_or_else(|| NodeError::failed("missing send arg"))?;
            if arg == 2 {
                let _answer = ctx.interrupt(json!({ "arg": 2 }))?;
            }
            Ok(NodeOutput::update("results", json!(arg)))
        }))
        .add_edge(START, "producer")
        .add_edge("worker", END)
        .with_checkpointer(saver())
        .build()
        .expect("valid multi-send graph");
    let config = config("three-sends-one-interrupt");

    let paused = engine
        .invoke(json!({}), &config)
        .await
        .expect("one worker pauses");
    assert_eq!(paused[INTERRUPT].as_array().map(Vec::len), Some(1));
    assert_eq!(paused["results"], json!([1, 3]));

    let snapshot = engine.get_state(&config).await.expect("paused snapshot");
    assert_eq!(snapshot.tasks.len(), 1);
    assert_eq!(snapshot.tasks[0].name, NodeId::new("worker"));
    assert_eq!(snapshot.tasks[0].state, Some(json!(2)));
    assert_eq!(snapshot.tasks[0].interrupts.len(), 1);

    let done = engine
        .invoke(Command::resume(Resume::single(json!(true))), &config)
        .await
        .expect("resume the interrupted send");
    assert!(done.get(INTERRUPT).is_none());
    assert_eq!(done["results"], json!([1, 3, 2]));
}

#[tokio::test]
async fn parallel_sends_interrupt_by_id_without_crosstalk() {
    let engine = Engine::builder()
        .add_channel("pairs", || {
            ErasedChannel::new(Topic::<Value>::with_accumulate(true))
        })
        .add_node(NodeSpec::from_fn("producer", |_ctx, _input| {
            Ok(NodeOutput::new()
                .with_send(Send::new("worker", json!("a")))
                .with_send(Send::new("worker", json!("b")))
                .with_send(Send::new("worker", json!("c"))))
        }))
        .add_node(NodeSpec::from_fn("worker", |ctx, _input| {
            let arg = ctx
                .send_arg()
                .cloned()
                .ok_or_else(|| NodeError::failed("missing send arg"))?;
            let answer = ctx.interrupt(json!({ "arg": arg }))?;
            Ok(NodeOutput::update(
                "pairs",
                json!({ "arg": arg, "answer": answer }),
            ))
        }))
        .add_edge(START, "producer")
        .add_edge("worker", END)
        .with_checkpointer(saver())
        .build()
        .expect("valid multi-interrupt send graph");
    let config = config("three-sends-all-interrupt");

    let paused = engine
        .invoke(json!({}), &config)
        .await
        .expect("every send pauses");
    let interrupts = paused[INTERRUPT].as_array().expect("interrupt array");
    assert_eq!(interrupts.len(), 3);
    let mut ids = interrupts
        .iter()
        .map(|interrupt| interrupt["id"].as_str().expect("id").to_owned())
        .collect::<Vec<_>>();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 3, "interrupt ids must distinguish tasks");

    let error = engine
        .invoke(Command::resume(Resume::single(json!("ambiguous"))), &config)
        .await
        .expect_err("single resume is ambiguous");
    assert_eq!(error.error_code(), ErrorCode::UnknownInterrupt);
    assert!(
        error.to_string().contains("ambiguous"),
        "expected an ambiguity error, got {error}"
    );

    let mut answers = std::collections::BTreeMap::new();
    for interrupt in interrupts {
        let id = interrupt["id"].as_str().expect("id").to_owned();
        let arg = interrupt["value"]["arg"].as_str().expect("arg");
        let answer = match arg {
            "a" => "A",
            "b" => "B",
            "c" => "C",
            other => panic!("unexpected arg {other}"),
        };
        answers.insert(id, json!(answer));
    }
    let done = engine
        .invoke(Command::resume(Resume::by_id(answers)), &config)
        .await
        .expect("by-id resume");
    let pairs = done["pairs"].as_array().expect("pairs");
    assert_eq!(pairs.len(), 3);
    for pair in pairs {
        let arg = pair["arg"].as_str().expect("arg");
        let answer = pair["answer"].as_str().expect("answer");
        let expected = match arg {
            "a" => "A",
            "b" => "B",
            "c" => "C",
            other => panic!("unexpected arg {other}"),
        };
        assert_eq!(
            answer, expected,
            "answer for {arg} crossed with another task"
        );
    }
}
