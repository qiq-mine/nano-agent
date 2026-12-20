//! Multi-step graph with a Postgres checkpoint. Safe to `kill -9`.
//!
//! Each node appends its name to `--effects` and then sleeps, so a crash
//! during the sleep happens after the side effect and before the super-step
//! checkpoint. Restart with the same `--thread`.
//!
//! `--action start` begins a thread. `--action resume` answers a pending
//! interrupt. `--action continue` resumes a thread that is not waiting on an
//! interrupt. After an interrupt the process prints `PAUSED` and, with
//! `--hold`, sleeps so a test can kill it while it is paused.

use std::fs::OpenOptions;
use std::io::{Write, stdout};
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use nano_harness::checkpoint_postgres::PostgresSaver;
use nano_harness::engine::{GraphInput, NodeOutput};
use nano_harness::graph::{CompileOptions, GraphState, StateGraph, StateSchema};
use nano_harness::types::constants::INTERRUPT;
use nano_harness::types::{Command, END, Resume, RunnableConfig, START};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct RunState {
    log: Vec<String>,
}

impl GraphState for RunState {
    fn schema() -> StateSchema {
        StateSchema::new().topic::<String>("log", true)
    }
}

struct Args {
    effects: PathBuf,
    thread: String,
    action: String,
    scenario: String,
    hold: bool,
    check: bool,
    url: String,
}

fn args() -> Args {
    let mut effects = None;
    let mut thread = None;
    let mut action = "start".to_owned();
    let mut scenario = "chain".to_owned();
    let mut hold = false;
    let mut check = false;
    let mut rest = std::env::args().skip(1);
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--effects" => effects = rest.next().map(PathBuf::from),
            "--thread" => thread = rest.next(),
            "--action" => action = rest.next().unwrap_or_else(|| "start".into()),
            "--scenario" => scenario = rest.next().unwrap_or_else(|| "chain".into()),
            "--hold" => hold = true,
            "--check" => check = true,
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    let url = std::env::var("NANO_HARNESS_TEST_POSTGRES_URL")
        .or_else(|_| std::env::var("NANO_HARNESS_CRASH_POSTGRES_URL"))
        .unwrap_or_else(|_| "postgresql://postgres:postgres@127.0.0.1:5432/postgres".into());
    Args {
        effects: effects.unwrap_or_else(|| PathBuf::from("effects.log")),
        thread: thread.unwrap_or_else(|| "check".into()),
        action,
        scenario,
        hold,
        check,
        url,
    }
}

fn record(path: &std::path::Path, name: &str) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("open effects file");
    writeln!(file, "{name}").expect("write effect");
    file.sync_all().expect("sync effect");
    let delay = std::env::var("CRASH_NODE_DELAY_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(300);
    thread::sleep(Duration::from_millis(delay));
}

fn step(
    name: &'static str,
    path: PathBuf,
) -> impl Fn(
    &nano_harness::engine::NodeContext,
    RunState,
) -> nano_harness::engine::NodeResult<NodeOutput>
+ Send
+ Sync
+ 'static {
    move |_ctx, _state| {
        record(&path, name);
        Ok(NodeOutput::update("log", json!(name)))
    }
}

fn emit(kind: &str, value: &Value) {
    let mut out = stdout().lock();
    writeln!(out, "{kind} {value}").expect("write status");
    out.flush().expect("flush status");
}

#[tokio::main]
async fn main() {
    let args = args();
    let saver = match PostgresSaver::connect(&args.url).await {
        Ok(saver) => std::sync::Arc::new(saver),
        Err(error) => {
            eprintln!("postgres connection failed: {error}");
            std::process::exit(2);
        }
    };
    if args.check {
        println!("OK");
        return;
    }
    let effects = args.effects.clone();
    let mut graph = StateGraph::<RunState>::new();
    if args.scenario == "chain" {
        for name in ["n0", "n1", "n2", "n3", "n4", "n5"] {
            graph = graph.add_node(name, step(name, effects.clone()));
        }
        graph = graph
            .add_edge(START, "n0")
            .add_edge("n0", "n1")
            .add_edge("n1", "n2")
            .add_edge("n2", "n3")
            .add_edge("n3", "n4")
            .add_edge("n4", "n5")
            .add_edge("n5", END);
    } else {
        let pre_path = effects.clone();
        let post_path = effects.clone();
        let ask_path = effects.clone();
        graph = graph
            .add_node("pre", step("pre", pre_path))
            .add_node("ask", move |ctx, _state| {
                let _answer = ctx.interrupt(json!("approve?"))?;
                record(&ask_path, "ask");
                Ok(NodeOutput::update("log", json!("ask")))
            })
            .add_node("post", step("post", post_path))
            .add_edge(START, "pre")
            .add_edge("pre", "ask")
            .add_edge("ask", "post")
            .add_edge("post", END);
    }
    let compiled = graph
        .compile(CompileOptions::new().with_checkpointer(saver))
        .expect("compile crash graph");
    let config = RunnableConfig::new().with_thread_id(&args.thread);
    let input = match args.action.as_str() {
        "start" => GraphInput::from(json!({})),
        "resume" => GraphInput::from(Command::resume(Resume::single(json!(true)))),
        "continue" => GraphInput::from(Value::Null),
        other => {
            eprintln!("unknown action {other}");
            std::process::exit(2);
        }
    };
    let output = match compiled.invoke(input, &config).await {
        Ok(output) => output,
        Err(error) => {
            eprintln!("graph run failed: {error}");
            std::process::exit(1);
        }
    };
    if output.get(INTERRUPT).is_some() {
        emit("PAUSED", &output);
        if args.hold {
            thread::sleep(Duration::from_secs(300));
        }
        return;
    }
    emit("DONE", &output);
}
