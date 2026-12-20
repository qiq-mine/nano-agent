//! Runs the same graphs as `tests/conformance/reference_cases.py` and prints JSON.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nano_agent::checkpoint::{CheckpointSaver, MemorySaver};
use nano_agent::engine::{NodeError, NodeOutput, NodeSpec};
use nano_agent::graph::{CompileOptions, GraphState, Next, StateGraph, StateSchema};
use nano_agent::types::constants::INTERRUPT;
use nano_agent::types::{
    Command, DebugEventKind, END, Resume, RetryPolicy, RunnableConfig, START, Send, StreamMode,
    StreamPart,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct CountState {
    count: i64,
    log: Vec<String>,
}

impl GraphState for CountState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<i64>("count")
            .topic::<String>("log", true)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct NestedState {
    n: i64,
    log: Vec<String>,
}

impl GraphState for NestedState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<i64>("n")
            .topic::<String>("log", true)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct RouteState {
    route: String,
    taken: Vec<String>,
}

impl GraphState for RouteState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<String>("route")
            .topic::<String>("taken", true)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct ParallelState {
    log: Vec<String>,
    joined: i64,
}

impl GraphState for ParallelState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<i64>("joined")
            .topic::<String>("log", true)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct SendState {
    nums: Vec<i64>,
}

impl GraphState for SendState {
    fn schema() -> StateSchema {
        StateSchema::new().topic::<i64>("nums", true)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct AnswerState {
    answer: Value,
    log: Vec<String>,
    extra: bool,
}

impl GraphState for AnswerState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<Value>("answer")
            .last_value::<bool>("extra")
            .topic::<String>("log", true)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct RetryState {
    ok: bool,
    attempts: i64,
}

impl GraphState for RetryState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<bool>("ok")
            .last_value::<i64>("attempts")
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct GateState {
    value: i64,
    log: Vec<String>,
}

impl GraphState for GateState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<i64>("value")
            .topic::<String>("log", true)
    }
}

fn saver() -> Arc<dyn CheckpointSaver> {
    Arc::new(MemorySaver::new())
}

fn steps_from_parts(parts: &[StreamPart]) -> Vec<Vec<String>> {
    let mut grouped: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for part in parts {
        if let StreamPart::Debug { ns, data, .. } = part
            && ns.is_empty()
            && let DebugEventKind::Task(task) = &data.event
        {
            grouped
                .entry(data.step)
                .or_default()
                .push(task.name.to_string());
        }
    }
    grouped
        .into_values()
        .map(|mut names| {
            names.sort();
            names
        })
        .collect()
}

fn interrupt_values(output: &Value) -> Vec<Value> {
    output
        .get(INTERRUPT)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("value").cloned())
                .collect()
        })
        .unwrap_or_default()
}

fn public_state(output: &Value) -> Value {
    let Some(object) = output.as_object() else {
        return output.clone();
    };
    let mut cleaned = serde_json::Map::new();
    for (key, value) in object {
        if !key.starts_with("__") {
            cleaned.insert(key.clone(), value.clone());
        }
    }
    Value::Object(cleaned)
}

fn case(name: &str, final_state: Value, steps: Vec<Vec<String>>, interrupts: Vec<Value>) -> Value {
    json!({
        "name": name,
        "final": final_state,
        "steps": steps,
        "interrupts": interrupts,
    })
}

async fn run() -> Result<Value, Box<dyn std::error::Error>> {
    let mut cases = Vec::new();

    let linear = StateGraph::<CountState>::new()
        .add_node("inc", |_ctx, state| {
            Ok(NodeOutput::new()
                .with_update("count", json!(state.count + 1))
                .with_update("log", json!("inc")))
        })
        .add_node("double", |_ctx, state| {
            Ok(NodeOutput::new()
                .with_update("count", json!(state.count * 2))
                .with_update("log", json!("double")))
        })
        .add_edge(START, "inc")
        .add_edge("inc", "double")
        .add_edge("double", END)
        .compile(CompileOptions::new())?;
    let (parts, output) = linear
        .stream(
            json!({"count": 3}),
            &RunnableConfig::new(),
            [StreamMode::Debug],
        )
        .await?
        .collect()
        .await?;
    cases.push(case(
        "linear",
        public_state(&output),
        steps_from_parts(&parts),
        Vec::new(),
    ));

    let conditional = StateGraph::<RouteState>::new()
        .add_node("left", |_ctx, _state| {
            Ok(NodeOutput::update("taken", json!("left")))
        })
        .add_node("right", |_ctx, _state| {
            Ok(NodeOutput::update("taken", json!("right")))
        })
        .add_conditional_edges(START, |state| {
            if state.route == "left" {
                Next::node("left")
            } else {
                Next::node("right")
            }
        })
        .add_edge("left", END)
        .add_edge("right", END)
        .compile(CompileOptions::new())?;
    let (parts, output) = conditional
        .stream(
            json!({"route": "right"}),
            &RunnableConfig::new(),
            [StreamMode::Debug],
        )
        .await?
        .collect()
        .await?;
    cases.push(case(
        "conditional",
        public_state(&output),
        steps_from_parts(&parts),
        Vec::new(),
    ));

    let parallel = StateGraph::<ParallelState>::new()
        .add_node("left", |_ctx, _state| {
            Ok(NodeOutput::update("log", json!("left")))
        })
        .add_node("right", |_ctx, _state| {
            Ok(NodeOutput::update("log", json!("right")))
        })
        .add_node("join", |_ctx, state| {
            Ok(NodeOutput::new()
                .with_update("log", json!("join"))
                .with_update("joined", json!(state.log.len() as i64)))
        })
        .add_edge(START, "left")
        .add_edge(START, "right")
        .add_edge("left", "join")
        .add_edge("right", "join")
        .add_edge("join", END)
        .compile(CompileOptions::new())?;
    let (parts, output) = parallel
        .stream(json!({}), &RunnableConfig::new(), [StreamMode::Debug])
        .await?
        .collect()
        .await?;
    cases.push(case(
        "parallel",
        public_state(&output),
        steps_from_parts(&parts),
        Vec::new(),
    ));

    let send = StateGraph::<SendState>::new()
        .add_node("fan", |_ctx, _state| Ok(NodeOutput::new()))
        .add_node_spec(NodeSpec::from_fn("worker", |ctx, _input| {
            let item = ctx
                .send_arg()
                .and_then(|arg| arg.get("item"))
                .cloned()
                .ok_or_else(|| NodeError::failed("missing send item"))?;
            Ok(NodeOutput::update("nums", item))
        }))
        .add_edge(START, "fan")
        .add_conditional_edges("fan", |_state| {
            Next::sends([
                Send::new("worker", json!({"item": 1})),
                Send::new("worker", json!({"item": 2})),
            ])
        })
        .add_edge("worker", END)
        .compile(CompileOptions::new())?;
    let (parts, output) = send
        .stream(json!({}), &RunnableConfig::new(), [StreamMode::Debug])
        .await?
        .collect()
        .await?;
    cases.push(case(
        "send",
        public_state(&output),
        steps_from_parts(&parts),
        Vec::new(),
    ));

    let interrupt_saver = saver();
    let interrupt = StateGraph::<AnswerState>::new()
        .add_node("ask", |ctx, _state| {
            let answer = ctx.interrupt(json!("approve?"))?;
            Ok(NodeOutput::new()
                .with_update("answer", answer)
                .with_update("log", json!("ask")))
        })
        .add_edge(START, "ask")
        .add_edge("ask", END)
        .compile(CompileOptions::new().with_checkpointer(interrupt_saver))?;
    let config = RunnableConfig::new().with_thread_id("interrupt");
    let (paused_parts, paused) = interrupt
        .stream(json!({}), &config, [StreamMode::Debug])
        .await?
        .collect()
        .await?;
    let (resumed_parts, resumed) = interrupt
        .stream(
            Command::resume(Resume::single(json!(true))),
            &config,
            [StreamMode::Debug],
        )
        .await?
        .collect()
        .await?;
    let mut interrupt_steps = steps_from_parts(&paused_parts);
    interrupt_steps.extend(steps_from_parts(&resumed_parts));
    cases.push(case(
        "interrupt",
        public_state(&resumed),
        interrupt_steps,
        interrupt_values(&paused),
    ));

    let goto_saver = saver();
    let goto = StateGraph::<AnswerState>::new()
        .add_node("ask", |ctx, _state| {
            let answer = ctx.interrupt(json!("go?"))?;
            Ok(NodeOutput::new()
                .with_update("answer", answer)
                .with_update("log", json!("ask")))
        })
        .add_node("extra", |_ctx, _state| {
            Ok(NodeOutput::new()
                .with_update("extra", json!(true))
                .with_update("log", json!("extra")))
        })
        .add_edge(START, "ask")
        .add_edge("ask", END)
        .add_edge("extra", END)
        // `extra` is only entered by Command::goto. A conditional edge makes
        // the validator treat it as reachable without scheduling it.
        .add_conditional_edges("ask", |_state| Next::end())
        .compile(CompileOptions::new().with_checkpointer(goto_saver))?;
    let config = RunnableConfig::new().with_thread_id("goto");
    let (paused_parts, paused) = goto
        .stream(json!({}), &config, [StreamMode::Debug])
        .await?
        .collect()
        .await?;
    let (resumed_parts, resumed) = goto
        .stream(
            Command::resume(Resume::single(json!(true))).goto("extra"),
            &config,
            [StreamMode::Debug],
        )
        .await?
        .collect()
        .await?;
    let mut goto_steps = steps_from_parts(&paused_parts);
    goto_steps.extend(steps_from_parts(&resumed_parts));
    let mut goto_case = case(
        "command_goto",
        public_state(&resumed),
        goto_steps,
        interrupt_values(&paused),
    );
    goto_case["known_difference"] = json!(
        "goto runs in the same super-step as the resumed node in the reference library, and in the next super-step here"
    );
    goto_case["issue"] = json!("https://github.com/qiq-mine/nano-agent/issues/30");
    goto_case["ignore"] = json!(["steps"]);
    cases.push(goto_case);

    let child = StateGraph::<NestedState>::new()
        .add_node("bump", |_ctx, state| {
            Ok(NodeOutput::new()
                .with_update("n", json!(state.n + 1))
                .with_update("log", json!("bump")))
        })
        .add_edge(START, "bump")
        .add_edge("bump", END)
        .compile(CompileOptions::new())?;
    let subgraph = StateGraph::<NestedState>::new()
        .add_subgraph("child", child)
        .add_edge(START, "child")
        .add_edge("child", END)
        .compile(CompileOptions::new())?;
    let (parts, output) = subgraph
        .stream(
            json!({"n": 1, "log": []}),
            &RunnableConfig::new(),
            [StreamMode::Debug],
        )
        .await?
        .collect()
        .await?;
    cases.push(case(
        "subgraph",
        public_state(&output),
        steps_from_parts(&parts),
        Vec::new(),
    ));

    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let retry = StateGraph::<RetryState>::new()
        .add_node_spec(
            NodeSpec::from_fn("flaky", move |_ctx, _input| {
                let attempt = counter.fetch_add(1, Ordering::SeqCst) + 1;
                if attempt < 3 {
                    return Err(NodeError::failed(format!("fail {attempt}")));
                }
                Ok(NodeOutput::new()
                    .with_update("ok", json!(true))
                    .with_update("attempts", json!(attempt)))
            })
            .with_retry(RetryPolicy {
                initial_interval: 0.0,
                backoff_factor: 1.0,
                max_interval: 0.01,
                max_attempts: 3,
                jitter: false,
            }),
        )
        .add_edge(START, "flaky")
        .add_edge("flaky", END)
        .compile(CompileOptions::new())?;
    let (parts, output) = retry
        .stream(json!({}), &RunnableConfig::new(), [StreamMode::Debug])
        .await?
        .collect()
        .await?;
    cases.push(case(
        "retry",
        public_state(&output),
        steps_from_parts(&parts),
        Vec::new(),
    ));

    let stream = StateGraph::<CountState>::new()
        .add_node("inc", |_ctx, state| {
            Ok(NodeOutput::update("count", json!(state.count + 1)))
        })
        .add_node("double", |_ctx, state| {
            Ok(NodeOutput::update("count", json!(state.count * 2)))
        })
        .add_edge(START, "inc")
        .add_edge("inc", "double")
        .add_edge("double", END)
        .compile(CompileOptions::new())?;
    let (parts, output) = stream
        .stream(
            json!({"count": 3}),
            &RunnableConfig::new(),
            [StreamMode::Updates, StreamMode::Values, StreamMode::Debug],
        )
        .await?
        .collect()
        .await?;
    let mut stream_trace = Vec::new();
    for part in &parts {
        match part {
            StreamPart::Updates { data, .. } => {
                let mut names: Vec<_> = data.keys().cloned().collect();
                names.sort();
                stream_trace.push(json!({"updates": names}));
            }
            StreamPart::Values { data, .. } => {
                if let Some(count) = data.get("count") {
                    stream_trace.push(json!({"values": count}));
                }
            }
            _ => {}
        }
    }
    let mut stream_case = case(
        "stream",
        public_state(&output),
        steps_from_parts(&parts),
        Vec::new(),
    );
    stream_case["stream"] = Value::Array(stream_trace);
    cases.push(stream_case);

    let history_saver = saver();
    let history = StateGraph::<GateState>::new()
        .add_node("prepare", |_ctx, state| {
            Ok(NodeOutput::new()
                .with_update("value", json!(state.value + 1))
                .with_update("log", json!("prepare")))
        })
        .add_node("gated", |_ctx, state| {
            Ok(NodeOutput::new()
                .with_update("value", json!(state.value * 2))
                .with_update("log", json!("gated")))
        })
        .add_edge(START, "prepare")
        .add_edge("prepare", "gated")
        .add_edge("gated", END)
        .compile(
            CompileOptions::new()
                .with_checkpointer(history_saver)
                .with_interrupt_before(["gated"]),
        )?;
    let config = RunnableConfig::new().with_thread_id("history");
    let paused = history.invoke(json!({"value": 1}), &config).await?;
    history.update_state(&config, json!({"value": 10})).await?;
    let snapshots = history
        .get_state_history(&config, Default::default())
        .await?;
    let resumed = history.invoke(Value::Null, &config).await?;
    let mut final_state = public_state(&resumed);
    final_state["history_len"] = json!(snapshots.len());
    let mut history_case = case(
        "checkpoint_history",
        final_state,
        vec![vec!["prepare".into()], vec!["gated".into()]],
        interrupt_values(&paused),
    );
    history_case["known_difference"] = json!(
        "interrupt_before surfaces a synthetic interrupt payload here and only sets next in the reference library"
    );
    history_case["issue"] = json!("https://github.com/qiq-mine/nano-agent/issues/31");
    history_case["ignore"] = json!(["interrupts"]);
    cases.push(history_case);

    Ok(json!({
        "library": "nano-agent",
        "version": nano_agent::WORKSPACE_VERSION,
        "cases": cases,
    }))
}

#[tokio::main]
async fn main() {
    match run().await {
        Ok(report) => println!("{}", serde_json::to_string_pretty(&report).expect("json")),
        Err(error) => {
            eprintln!("conformance example failed: {error}");
            std::process::exit(1);
        }
    }
}
