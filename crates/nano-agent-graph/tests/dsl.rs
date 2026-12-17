use std::sync::Arc;

use nano_agent_channels::{BinaryOpAggregate, ErasedChannel, LastValue, Topic};
use nano_agent_checkpoint::{ListOpts, MemorySaver};
use nano_agent_engine::{Engine, NodeOutput, NodeSpec};
use nano_agent_graph::{CompileOptions, GraphState, Next, StateGraph, StateSchema};
use nano_agent_types::constants::{END, START};
use nano_agent_types::{ErrorCode, Goto, NodeId, RunnableConfig, Send as SendMessage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct PipelineState {
    seed: i64,
    skip_beta: bool,
    sum: i64,
    log: Vec<String>,
    joined_total: i64,
}

impl GraphState for PipelineState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<i64>("seed")
            .last_value::<bool>("skip_beta")
            .aggregate::<i64, _>("sum", |a, b| a + b, 0)
            .topic::<String>("log", true)
            .last_value::<i64>("joined_total")
    }
}

fn build_pipeline_dsl() -> StateGraph<PipelineState> {
    StateGraph::<PipelineState>::new()
        .add_node("alpha", |_ctx, state| {
            Ok(NodeOutput::new()
                .with_update("sum", json!(state.seed))
                .with_update("log", json!("alpha")))
        })
        .add_node("beta", |_ctx, state| {
            Ok(NodeOutput::new()
                .with_update("sum", json!(state.seed))
                .with_update("log", json!("beta")))
        })
        .add_node("join", |_ctx, state| {
            Ok(NodeOutput::new().with_update("joined_total", json!(state.sum)))
        })
        .add_conditional_edges(START, |state| {
            if state.skip_beta {
                Next::node("alpha")
            } else {
                Next::nodes(["alpha", "beta"])
            }
        })
        .add_edge("alpha", "join")
        .add_edge("beta", "join")
        .add_edge("join", END)
}

fn build_pipeline_engine() -> Engine {
    Engine::builder()
        .add_channel("seed", || ErasedChannel::new(LastValue::<i64>::new()))
        .add_channel("skip_beta", || ErasedChannel::new(LastValue::<bool>::new()))
        .add_channel("sum", || {
            ErasedChannel::new(BinaryOpAggregate::<i64>::with_initial(|a, b| a + b, 0))
        })
        .add_channel("log", || {
            ErasedChannel::new(Topic::<String>::with_accumulate(true))
        })
        .add_channel("joined_total", || {
            ErasedChannel::new(LastValue::<i64>::new())
        })
        .add_node(NodeSpec::from_fn("alpha", |ctx, _input| {
            let seed = ctx.state().get("seed").and_then(Value::as_i64).unwrap_or(0);
            Ok(NodeOutput::new()
                .with_update("sum", json!(seed))
                .with_update("log", json!("alpha")))
        }))
        .add_node(NodeSpec::from_fn("beta", |ctx, _input| {
            let seed = ctx.state().get("seed").and_then(Value::as_i64).unwrap_or(0);
            Ok(NodeOutput::new()
                .with_update("sum", json!(seed))
                .with_update("log", json!("beta")))
        }))
        .add_node(NodeSpec::from_fn("join", |ctx, _input| {
            let total = ctx.state().get("sum").and_then(Value::as_i64).unwrap_or(0);
            Ok(NodeOutput::new().with_update("joined_total", json!(total)))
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
        .add_edge("join", END)
        .build()
        .expect("valid hand-written graph")
}

#[tokio::test]
async fn dsl_matches_hand_written_engine() {
    let compiled = build_pipeline_dsl()
        .compile(CompileOptions::new())
        .expect("compiled DSL graph");
    let hand_written = build_pipeline_engine();

    for skip_beta in [false, true] {
        let input = json!({ "seed": 5, "skip_beta": skip_beta });
        let dsl_output = compiled
            .invoke(input.clone(), &RunnableConfig::new())
            .await
            .expect("DSL invoke");
        let engine_output = hand_written
            .invoke(input, &RunnableConfig::new())
            .await
            .expect("engine invoke");
        assert_eq!(dsl_output, engine_output);
        if skip_beta {
            assert_eq!(dsl_output["sum"], json!(5));
            assert_eq!(dsl_output["log"], json!(["alpha"]));
        } else {
            assert_eq!(dsl_output["sum"], json!(10));
            assert_eq!(dsl_output["log"], json!(["alpha", "beta"]));
        }
        assert_eq!(dsl_output["joined_total"], dsl_output["sum"]);
    }

    let typed_input = PipelineState {
        seed: 4,
        skip_beta: true,
        ..PipelineState::default()
    };
    let typed_output = compiled
        .invoke_state(&typed_input, &RunnableConfig::new())
        .await
        .expect("typed invoke");
    assert_eq!(typed_output["sum"], json!(4));
    assert_eq!(typed_output["log"], json!(["alpha"]));
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct RouteState {
    route: String,
    results: Vec<i64>,
    log: Vec<String>,
}

impl GraphState for RouteState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<String>("route")
            .topic::<i64>("results", true)
            .topic::<String>("log", true)
    }
}

#[tokio::test]
async fn conditional_routes_support_sends_and_parallel_nodes() {
    let compiled = StateGraph::<RouteState>::new()
        .add_node("router", |_ctx, _state| {
            Ok(NodeOutput::update("log", json!("router")))
        })
        .add_node("left", |_ctx, _state| {
            Ok(NodeOutput::update("log", json!("left")))
        })
        .add_node("right", |_ctx, _state| {
            Ok(NodeOutput::update("log", json!("right")))
        })
        .add_node("worker", |ctx, _state| {
            let value = ctx
                .send_arg()
                .and_then(Value::as_i64)
                .ok_or_else(|| nano_agent_engine::NodeError::failed("missing send arg"))?;
            Ok(NodeOutput::update("results", json!(value)))
        })
        .add_edge(START, "router")
        .add_conditional_edges("router", |state| match state.route.as_str() {
            "fan" => Next::sends([
                SendMessage::new("worker", json!(1)),
                SendMessage::new("worker", json!(2)),
            ]),
            "both" => Next::nodes(["left", "right"]),
            _ => Next::end(),
        })
        .add_edge("left", END)
        .add_edge("right", END)
        .add_edge("worker", END)
        .compile(CompileOptions::new())
        .expect("valid routing graph");

    let fan = compiled
        .invoke(json!({ "route": "fan" }), &RunnableConfig::new())
        .await
        .expect("fan route");
    assert_eq!(fan["results"], json!([1, 2]));
    assert_eq!(fan["log"], json!(["router"]));

    let both = compiled
        .invoke(json!({ "route": "both" }), &RunnableConfig::new())
        .await
        .expect("parallel route");
    assert_eq!(both["log"], json!(["router", "left", "right"]));
    assert!(both.get("results").is_none());

    let stop = compiled
        .invoke(json!({ "route": "stop" }), &RunnableConfig::new())
        .await
        .expect("stopping route");
    assert_eq!(stop["log"], json!(["router"]));
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct CounterState {
    value: i64,
    steps: Vec<String>,
}

impl GraphState for CounterState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<i64>("value")
            .topic::<String>("steps", true)
    }
}

#[tokio::test]
async fn compile_with_checkpointer_exposes_history_and_state_ops() {
    let saver = Arc::new(MemorySaver::new());
    let compiled = StateGraph::<CounterState>::new()
        .add_node("double", |_ctx, state| {
            Ok(NodeOutput::new()
                .with_update("value", json!(state.value * 2))
                .with_update("steps", json!("double")))
        })
        .add_node("add_one", |_ctx, state| {
            Ok(NodeOutput::new()
                .with_update("value", json!(state.value + 1))
                .with_update("steps", json!("add_one")))
        })
        .add_sequence(["double", "add_one"])
        .set_entry_point("double")
        .set_finish_point("add_one")
        .compile(
            CompileOptions::new()
                .with_checkpointer(saver)
                .with_max_concurrency(2),
        )
        .expect("valid checkpointed graph");

    let config = RunnableConfig::new().with_thread_id("dsl-thread");
    let output = compiled
        .invoke(json!({ "value": 3 }), &config)
        .await
        .expect("invoke");
    assert_eq!(output["value"], json!(7));
    assert_eq!(output["steps"], json!(["double", "add_one"]));

    let history = compiled
        .get_state_history(&config, ListOpts::new())
        .await
        .expect("history");
    assert_eq!(history.len(), 3);

    let updated_config = compiled
        .update_state(&config, json!({ "value": 10 }))
        .await
        .expect("update state");
    let snapshot = compiled
        .get_state(&updated_config)
        .await
        .expect("snapshot after update");
    assert_eq!(snapshot.values["value"], json!(10));
    assert_eq!(snapshot.values["steps"], json!(["double", "add_one"]));
}

fn assert_invalid<T>(result: nano_agent_types::Result<T>, needle: &str) {
    match result {
        Ok(_) => panic!("expected invalid graph error containing `{needle}`"),
        Err(error) => {
            assert_eq!(error.error_code(), ErrorCode::InvalidGraph);
            assert!(
                error.to_string().contains(needle),
                "unexpected error `{error}`; expected `{needle}`"
            );
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct TinyState {
    x: i64,
}

impl GraphState for TinyState {
    fn schema() -> StateSchema {
        StateSchema::new().last_value::<i64>("x")
    }
}

fn noop_node()
-> impl Fn(&nano_agent_engine::NodeContext, TinyState) -> nano_agent_engine::NodeResult<NodeOutput>
+ Send
+ Sync
+ 'static {
    |_ctx, _state| Ok(NodeOutput::new())
}

#[test]
fn validate_reports_invalid_graphs() {
    let empty = StateGraph::<TinyState>::new();
    assert_invalid(empty.validate(), "at least one node");

    let unknown_target = StateGraph::<TinyState>::new()
        .add_node("a", noop_node())
        .add_edge(START, "a")
        .add_edge("a", "missing")
        .add_edge("a", END);
    assert_invalid(unknown_target.validate(), "unknown target node");

    let missing_entry = StateGraph::<TinyState>::new()
        .add_node("a", noop_node())
        .add_edge("a", END);
    assert_invalid(missing_entry.validate(), "no entry point");

    let no_end = StateGraph::<TinyState>::new()
        .add_node("a", noop_node())
        .add_node("b", noop_node())
        .add_edge(START, "a")
        .add_edge("a", "b");
    assert_invalid(no_end.validate(), "no reachable end node");

    let unreachable = StateGraph::<TinyState>::new()
        .add_node("a", noop_node())
        .add_node("b", noop_node())
        .add_edge(START, "a")
        .add_edge("a", END);
    assert_invalid(unreachable.validate(), "unreachable from the start node");

    let duplicate = StateGraph::<TinyState>::new()
        .add_node("a", noop_node())
        .add_node("a", noop_node())
        .add_edge(START, "a")
        .add_edge("a", END);
    assert_invalid(duplicate.validate(), "duplicate node");

    let bad_conditional = StateGraph::<TinyState>::new()
        .add_node("a", noop_node())
        .add_edge(START, "a")
        .add_edge("a", END)
        .add_conditional_edges("ghost", |_state| Next::end());
    assert_invalid(bad_conditional.validate(), "unknown source node");

    let bad_source = StateGraph::<TinyState>::new()
        .add_node("a", noop_node())
        .add_edge(START, "a")
        .add_edge("a", END)
        .add_edge(END, "a");
    assert_invalid(bad_source.validate(), "cannot originate from the end node");

    let bad_channel = StateGraph::<TinyState>::new()
        .add_node_spec(
            NodeSpec::from_fn("a", |_ctx, _input| Ok(NodeOutput::new())).with_writes(["missing"]),
        )
        .add_edge(START, "a")
        .add_edge("a", END);
    assert_invalid(bad_channel.validate(), "unknown channel");
}
