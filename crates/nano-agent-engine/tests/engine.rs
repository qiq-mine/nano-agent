use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use nano_agent_channels::{BinaryOpAggregate, ErasedChannel, LastValue, Topic};
use nano_agent_checkpoint::{CheckpointSaver, ListOpts, MemorySaver};
use nano_agent_engine::{
    Engine, NodeContext, NodeError, NodeFn, NodeOutput, NodeResult, NodeSpec, apply_writes,
    branch_channel_name, prepare_next_tasks,
};
use nano_agent_types::constants::INTERRUPT;
use nano_agent_types::{
    END, ErrorCode, Goto, GraphError, Interrupt, NodeId, RetryPolicy, RunnableConfig, START,
    TimeoutKind, TimeoutPolicy,
};
use serde_json::{Value, json};

fn build_pipeline(saver: Option<Arc<dyn CheckpointSaver>>) -> Engine {
    let builder = Engine::builder()
        .add_channel("seed", || ErasedChannel::new(LastValue::<i64>::new()))
        .add_channel("skip_beta", || ErasedChannel::new(LastValue::<bool>::new()))
        .add_channel("sum", || {
            ErasedChannel::new(BinaryOpAggregate::<i64>::with_initial(|a, b| a + b, 0))
        })
        .add_channel("log", || {
            ErasedChannel::new(Topic::<String>::with_accumulate(true))
        })
        .add_channel("joined", || ErasedChannel::new(LastValue::<bool>::new()))
        .add_channel("joined_total", || {
            ErasedChannel::new(LastValue::<i64>::new())
        })
        .add_node(NodeSpec::from_fn("alpha", |_ctx, input| {
            let seed = input.get("seed").and_then(Value::as_i64).unwrap_or(0);
            Ok(NodeOutput::new()
                .with_update("sum", json!(seed))
                .with_update("log", json!("alpha")))
        }))
        .add_node(NodeSpec::from_fn("beta", |_ctx, input| {
            let seed = input.get("seed").and_then(Value::as_i64).unwrap_or(0);
            Ok(NodeOutput::new()
                .with_update("sum", json!(seed))
                .with_update("log", json!("beta")))
        }))
        .add_node(NodeSpec::from_fn("join", |_ctx, input| {
            let total = input.get("sum").and_then(Value::as_i64).unwrap_or(0);
            Ok(NodeOutput::new()
                .with_update("joined", json!(true))
                .with_update("joined_total", json!(total)))
        }))
        .add_conditional_edges(START, |state| {
            let skip_beta = state
                .get("skip_beta")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut routes = vec![Goto::Node(NodeId::new("alpha"))];
            if !skip_beta {
                routes.push(Goto::Node(NodeId::new("beta")));
            }
            Ok(routes)
        })
        .add_edge("alpha", "join")
        .add_edge("beta", "join")
        .add_edge("join", END);
    match saver {
        Some(saver) => builder.with_checkpointer(saver),
        None => builder,
    }
    .build()
    .expect("valid pipeline graph")
}

#[tokio::test]
async fn three_node_graph_fans_out_fans_in_and_skips() {
    let saver = Arc::new(MemorySaver::new());
    let engine = build_pipeline(Some(saver.clone()));
    let config = RunnableConfig::new().with_thread_id("fanout");

    let output = engine
        .invoke(json!({ "seed": 5, "skip_beta": false }), &config)
        .await
        .expect("pipeline invocation");
    assert_eq!(output["seed"], json!(5));
    assert_eq!(output["sum"], json!(10));
    assert_eq!(output["log"], json!(["alpha", "beta"]));
    assert_eq!(output["joined"], json!(true));
    assert_eq!(output["joined_total"], json!(10));

    let history = engine
        .get_state_history(&config, ListOpts::new())
        .await
        .expect("history");
    assert_eq!(history.len(), 3, "input plus two loop super-steps");
    let steps: Vec<i64> = history
        .iter()
        .map(|snapshot| {
            snapshot
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("step"))
                .and_then(Value::as_i64)
                .expect("checkpoint step")
        })
        .collect();
    assert_eq!(steps, vec![1, 0, -1]);
    assert_eq!(history[0].values["sum"], json!(10));
    assert!(history[0].next.is_empty());

    let skip_saver = Arc::new(MemorySaver::new());
    let skip_engine = build_pipeline(Some(skip_saver));
    let skip_config = RunnableConfig::new().with_thread_id("skip");
    let skipped = skip_engine
        .invoke(json!({ "seed": 5, "skip_beta": true }), &skip_config)
        .await
        .expect("pipeline invocation with skip");
    assert_eq!(skipped["sum"], json!(5));
    assert_eq!(skipped["log"], json!(["alpha"]));
    assert_eq!(skipped["joined_total"], json!(5));
    let skip_history = skip_engine
        .get_state_history(&skip_config, ListOpts::new())
        .await
        .expect("skip history");
    assert_eq!(skip_history.len(), 3);
}

fn build_interrupt_graph(saver: Arc<dyn CheckpointSaver>, interrupt_first: bool) -> Engine {
    Engine::builder()
        .add_channel("stage", || ErasedChannel::new(LastValue::<String>::new()))
        .add_channel("answer", || ErasedChannel::new(LastValue::<i64>::new()))
        .add_node(NodeSpec::from_fn("prepare", |_ctx, _input| {
            Ok(NodeOutput::new().with_update("stage", json!("prepared")))
        }))
        .add_node(NodeSpec::from_fn("pause", move |ctx, input| {
            let stage = input.get("stage").and_then(Value::as_str).unwrap_or("");
            if interrupt_first && !ctx.resumed() && stage == "prepared" {
                return Ok(NodeOutput::new()
                    .with_update("stage", json!("paused"))
                    .with_interrupt(
                        Interrupt::new(json!({ "question": "continue?" })).with_id("pause-1"),
                    ));
            }
            if interrupt_first {
                assert!(ctx.resumed());
                assert_eq!(stage, "paused");
            }
            Ok(NodeOutput::new().with_update("stage", json!("resumed")))
        }))
        .add_node(NodeSpec::from_fn("finish", |_ctx, _input| {
            Ok(NodeOutput::new()
                .with_update("stage", json!("complete"))
                .with_update("answer", json!(42)))
        }))
        .add_edge(START, "prepare")
        .add_edge("prepare", "pause")
        .add_edge("pause", "finish")
        .add_edge("finish", END)
        .with_checkpointer(saver)
        .build()
        .expect("valid interrupt graph")
}

#[tokio::test]
async fn interrupt_pauses_and_resumes_from_checkpoint() {
    let saver: Arc<dyn CheckpointSaver> = Arc::new(MemorySaver::new());
    let config = RunnableConfig::new().with_thread_id("interrupt-thread");

    let first_engine = build_interrupt_graph(saver.clone(), true);
    let paused = first_engine
        .invoke(json!({}), &config)
        .await
        .expect("paused run");
    assert_eq!(paused["stage"], json!("paused"));
    let interrupts = paused[INTERRUPT].as_array().expect("interrupt array");
    assert_eq!(interrupts.len(), 1);
    assert_eq!(interrupts[0]["id"], json!("pause-1"));

    let snapshot = first_engine.get_state(&config).await.expect("paused state");
    assert_eq!(snapshot.interrupts.len(), 1);
    assert_eq!(snapshot.next, vec![NodeId::new("pause")]);
    drop(first_engine);

    let resumed_engine = build_interrupt_graph(saver, true);
    let resumed = resumed_engine
        .invoke(Value::Null, &config)
        .await
        .expect("resumed run");
    assert!(resumed.get(INTERRUPT).is_none());
    assert_eq!(resumed["stage"], json!("complete"));
    assert_eq!(resumed["answer"], json!(42));

    let baseline_engine = build_interrupt_graph(Arc::new(MemorySaver::new()), false);
    let baseline_config = RunnableConfig::new().with_thread_id("baseline-thread");
    let baseline = baseline_engine
        .invoke(json!({}), &baseline_config)
        .await
        .expect("baseline run");
    assert_eq!(resumed, baseline);
}

#[tokio::test]
async fn multiple_sends_to_same_node_fan_out() {
    let engine = Engine::builder()
        .add_channel("results", || {
            ErasedChannel::new(Topic::<i64>::with_accumulate(true))
        })
        .add_node(NodeSpec::from_fn("producer", |_ctx, _input| {
            Ok(NodeOutput::new()
                .with_send(nano_agent_types::Send::new("worker", json!(1)))
                .with_send(nano_agent_types::Send::new("worker", json!(2))))
        }))
        .add_node(NodeSpec::from_fn("worker", |ctx, _input| {
            let value = ctx
                .send_arg()
                .and_then(Value::as_i64)
                .ok_or_else(|| NodeError::failed("missing send argument"))?;
            Ok(NodeOutput::update("results", json!(value)))
        }))
        .add_edge(START, "producer")
        .add_edge("worker", END)
        .build()
        .expect("valid fan-out graph");
    let output = engine
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect("fan-out run");
    assert_eq!(output["results"], json!([1, 2]));
}

#[tokio::test]
async fn retry_policy_retries_failures() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let engine = Engine::builder()
        .add_channel("ok", || ErasedChannel::new(LastValue::<bool>::new()))
        .add_node(
            NodeSpec::from_fn("flaky", move |_ctx, _input| {
                let attempt = counter.fetch_add(1, Ordering::SeqCst) + 1;
                if attempt < 3 {
                    Err(NodeError::failed(format!("failure {attempt}")))
                } else {
                    Ok(NodeOutput::update("ok", json!(true)))
                }
            })
            .with_retry(RetryPolicy {
                initial_interval: 0.05,
                backoff_factor: 2.0,
                max_interval: 0.05,
                max_attempts: 3,
                jitter: false,
            }),
        )
        .add_edge(START, "flaky")
        .add_edge("flaky", END)
        .build()
        .expect("valid retry graph");

    let started = Instant::now();
    let output = engine
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect("eventually succeeds");
    let elapsed = started.elapsed();
    assert_eq!(output["ok"], json!(true));
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert!(
        elapsed >= Duration::from_millis(90),
        "expected two capped retry delays, took {elapsed:?}"
    );
}

#[tokio::test]
async fn retry_policy_exhausts_attempts() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let engine = Engine::builder()
        .add_channel("ok", || ErasedChannel::new(LastValue::<bool>::new()))
        .add_node(
            NodeSpec::from_fn("always_fails", move |_ctx, _input| {
                counter.fetch_add(1, Ordering::SeqCst);
                Err(NodeError::failed("still broken"))
            })
            .with_retry(RetryPolicy {
                initial_interval: 0.0,
                backoff_factor: 1.0,
                max_interval: 0.05,
                max_attempts: 2,
                jitter: false,
            }),
        )
        .add_edge(START, "always_fails")
        .add_edge("always_fails", END)
        .build()
        .expect("valid retry graph");

    let error = engine
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect_err("fails after retries");
    assert_eq!(error.error_code(), ErrorCode::Internal);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

struct SlowNode;

#[async_trait]
impl NodeFn for SlowNode {
    type State = Value;
    type Output = NodeOutput;

    async fn call(&self, _ctx: &NodeContext, _input: Value) -> NodeResult<NodeOutput> {
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok(NodeOutput::new())
    }
}

struct HeartbeatNode;

#[async_trait]
impl NodeFn for HeartbeatNode {
    type State = Value;
    type Output = NodeOutput;

    async fn call(&self, ctx: &NodeContext, _input: Value) -> NodeResult<NodeOutput> {
        for _ in 0..8 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            ctx.heartbeat();
        }
        Ok(NodeOutput::update("ok", json!(true)))
    }
}

#[tokio::test]
async fn run_timeout_fails_attempt() {
    let engine = Engine::builder()
        .add_node(NodeSpec::new("slow", SlowNode).with_timeout(TimeoutPolicy::run(0.02)))
        .add_edge(START, "slow")
        .build()
        .expect("valid timeout graph");
    let error = engine
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect_err("times out");
    match error {
        GraphError::NodeTimeout {
            node,
            kind,
            elapsed_ms,
        } => {
            assert_eq!(node, "slow");
            assert_eq!(kind, TimeoutKind::Run);
            assert!(elapsed_ms >= 15, "elapsed {elapsed_ms} ms");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn idle_timeout_refreshes_on_heartbeat() {
    let engine = Engine::builder()
        .add_channel("ok", || ErasedChannel::new(LastValue::<bool>::new()))
        .add_node(NodeSpec::new("heartbeat", HeartbeatNode).with_timeout(TimeoutPolicy::idle(0.08)))
        .add_edge(START, "heartbeat")
        .add_edge("heartbeat", END)
        .build()
        .expect("valid heartbeat graph");
    let output = engine
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect("heartbeats keep the attempt alive");
    assert_eq!(output["ok"], json!(true));

    let idle_engine = Engine::builder()
        .add_node(NodeSpec::new("slow", SlowNode).with_timeout(TimeoutPolicy::idle(0.02)))
        .add_edge(START, "slow")
        .build()
        .expect("valid idle timeout graph");
    let error = idle_engine
        .invoke(json!({}), &RunnableConfig::new())
        .await
        .expect_err("silent node times out");
    assert!(matches!(
        error,
        GraphError::NodeTimeout {
            kind: TimeoutKind::Idle,
            ..
        }
    ));
}

#[test]
fn prepare_next_tasks_and_apply_writes_are_pure() {
    let mut nodes = BTreeMap::new();
    nodes.insert(
        NodeId::new("alpha"),
        NodeSpec::from_fn("alpha", |_ctx, _input| Ok(NodeOutput::new())),
    );
    let mut channels = BTreeMap::new();
    channels.insert(
        "seed".to_owned(),
        ErasedChannel::new(LastValue::<i64>::new()),
    );
    let branch = branch_channel_name(&NodeId::new("alpha"));
    channels.insert(branch.clone(), ErasedChannel::new(Topic::<Value>::new()));
    channels
        .get_mut("seed")
        .expect("seed channel")
        .update(&[json!(7)])
        .expect("seed write");
    channels
        .get_mut(&branch)
        .expect("branch channel")
        .update(&[json!({ "kind": "send", "arg": { "item": 3 } })])
        .expect("branch write");

    let mut versions = BTreeMap::from([("seed".to_owned(), 1u64), (branch.clone(), 1u64)]);
    let mut seen = BTreeMap::new();
    let tasks =
        prepare_next_tasks(0, &nodes, &channels, &versions, &seen, &[]).expect("prepare tasks");
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].node, NodeId::new("alpha"));
    assert_eq!(tasks[0].input, json!({ "item": 3 }));
    assert_eq!(tasks[0].send_arg, Some(json!({ "item": 3 })));
    assert!(tasks[0].triggers.contains(&branch));

    seen.insert("alpha".to_owned(), BTreeMap::from([(branch.clone(), 1u64)]));
    let none = prepare_next_tasks(1, &nodes, &channels, &versions, &seen, &[])
        .expect("no tasks after seen");
    assert!(none.is_empty());

    let mut writes = BTreeMap::new();
    writes.insert("seed".to_owned(), vec![json!(9)]);
    let changed = apply_writes(&mut channels, &writes, &mut versions).expect("apply writes");
    assert_eq!(versions["seed"], 2);
    assert_eq!(changed.get("seed"), Some(&2));
    assert_eq!(
        channels["seed"].get().expect("seed value"),
        json!(9),
        "apply_writes updates the channel value"
    );
    assert_eq!(versions[&branch], 2, "branch expired at step boundary");
    assert!(!channels[&branch].is_available());
}
