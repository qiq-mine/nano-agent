//! Wall-clock measurements for the v0.2 comparison table.
//!
//! Prints one JSON object. Warmup iterations are discarded. The reported
//! value is the median of the remaining samples. Checkpoint figures are
//! `CheckpointSaver::put` only, not a full graph invocation.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use nano_harness::checkpoint::{
    Checkpoint, CheckpointMetadata, CheckpointSaver, CheckpointSource, MemorySaver,
};
use nano_harness::checkpoint_postgres::PostgresSaver;
use nano_harness::checkpoint_sqlite::SqliteSaver;
use nano_harness::engine::NodeOutput;
use nano_harness::graph::{CompileOptions, CompiledGraph, GraphState, StateGraph, StateSchema};
use nano_harness::types::{Command, END, Resume, RunnableConfig, START};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const WARMUP: usize = 20;
const SAMPLES: usize = 50;
const CHAIN_NODES: usize = 32;
const RECURSION_LIMIT: usize = 40;
const NOTE: &str = "bench-payload-000000000000000000000000000000000000000000000000000000000000";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct CountState {
    n: i64,
}

impl GraphState for CountState {
    fn schema() -> StateSchema {
        StateSchema::new().last_value::<i64>("n")
    }
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(|left, right| left.partial_cmp(right).expect("finite duration"));
    let mid = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[mid - 1] + values[mid]) / 2.0
    } else {
        values[mid]
    }
}

fn chain(len: usize) -> CompiledGraph<CountState> {
    let mut graph = StateGraph::<CountState>::new();
    for index in 0..len {
        graph = graph.add_node(format!("n{index}"), |_ctx, state| {
            Ok(NodeOutput::update("n", json!(state.n + 1)))
        });
    }
    graph = graph.add_edge(START, "n0");
    for index in 0..len - 1 {
        graph = graph.add_edge(format!("n{index}"), format!("n{}", index + 1));
    }
    graph = graph.add_edge(format!("n{}", len - 1), END);
    graph
        .compile(CompileOptions::new())
        .expect("chain compiles")
}

fn one_node() -> CompiledGraph<CountState> {
    StateGraph::<CountState>::new()
        .add_node("only", |_ctx, state| {
            Ok(NodeOutput::update("n", json!(state.n + 1)))
        })
        .add_edge(START, "only")
        .add_edge("only", END)
        .compile(CompileOptions::new())
        .expect("one-node graph compiles")
}

fn interrupt_graph() -> CompiledGraph<CountState> {
    let saver: Arc<dyn CheckpointSaver> = Arc::new(MemorySaver::new());
    StateGraph::<CountState>::new()
        .add_node("ask", |ctx, _state| {
            let _answer = ctx.interrupt(json!("approve?"))?;
            Ok(NodeOutput::update("n", json!(1)))
        })
        .add_edge(START, "ask")
        .add_edge("ask", END)
        .compile(CompileOptions::new().with_checkpointer(saver))
        .expect("interrupt graph compiles")
}

fn sample_checkpoint(step: i64) -> (Checkpoint, BTreeMap<String, u64>) {
    let mut values = BTreeMap::new();
    values.insert("n".to_owned(), json!(step));
    values.insert("note".to_owned(), json!(NOTE));
    let mut versions = BTreeMap::new();
    versions.insert("n".to_owned(), step.max(0) as u64 + 1);
    let checkpoint = Checkpoint::new(values, versions.clone());
    (checkpoint, versions)
}

async fn time_puts(saver: &dyn CheckpointSaver, label: &str) -> Vec<f64> {
    let mut config = RunnableConfig::new().with_thread_id(format!("bench-{label}"));
    for step in 0..WARMUP {
        let (checkpoint, versions) = sample_checkpoint(step as i64);
        config = saver
            .put(
                &config,
                checkpoint,
                CheckpointMetadata::new()
                    .with_source(CheckpointSource::Loop)
                    .with_step(step as i64),
                versions,
            )
            .await
            .expect("warmup put");
    }
    let mut samples = Vec::with_capacity(SAMPLES);
    for offset in 0..SAMPLES {
        let step = (WARMUP + offset) as i64;
        let (checkpoint, versions) = sample_checkpoint(step);
        let started = Instant::now();
        config = saver
            .put(
                &config,
                checkpoint,
                CheckpointMetadata::new()
                    .with_source(CheckpointSource::Loop)
                    .with_step(step),
                versions,
            )
            .await
            .expect("sample put");
        samples.push(started.elapsed().as_secs_f64() * 1e6);
    }
    samples
}

async fn invoke_samples(graph: &CompiledGraph<CountState>) -> Vec<f64> {
    let config = RunnableConfig::new().with_recursion_limit(RECURSION_LIMIT);
    for _ in 0..WARMUP {
        graph
            .invoke(json!({"n": 0}), &config)
            .await
            .expect("warmup invoke");
    }
    let mut samples = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let started = Instant::now();
        graph
            .invoke(json!({"n": 0}), &config)
            .await
            .expect("sample invoke");
        samples.push(started.elapsed().as_secs_f64() * 1e6);
    }
    samples
}

async fn interrupt_samples(graph: &CompiledGraph<CountState>) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    for index in 0..WARMUP {
        let config = RunnableConfig::new().with_thread_id(format!("warm-{index}"));
        graph
            .invoke(json!({}), &config)
            .await
            .expect("warmup pause");
        graph
            .invoke(Command::resume(Resume::single(json!(true))), &config)
            .await
            .expect("warmup resume");
    }
    let mut pauses = Vec::with_capacity(SAMPLES);
    let mut resumes = Vec::with_capacity(SAMPLES);
    let mut roundtrips = Vec::with_capacity(SAMPLES);
    for index in 0..SAMPLES {
        let config = RunnableConfig::new().with_thread_id(format!("sample-{index}"));
        let started = Instant::now();
        graph
            .invoke(json!({}), &config)
            .await
            .expect("sample pause");
        let paused = started.elapsed();
        graph
            .invoke(Command::resume(Resume::single(json!(true))), &config)
            .await
            .expect("sample resume");
        let total = started.elapsed();
        pauses.push(paused.as_secs_f64() * 1e6);
        resumes.push((total - paused).as_secs_f64() * 1e6);
        roundtrips.push(total.as_secs_f64() * 1e6);
    }
    (pauses, resumes, roundtrips)
}

fn stat(samples: &[f64]) -> Value {
    let mut copy = samples.to_vec();
    json!({
        "median_us": median(&mut copy),
        "samples_us": samples,
    })
}

#[tokio::main]
async fn main() {
    let url = std::env::var("NANO_HARNESS_BENCH_POSTGRES_URL").unwrap_or_else(|_| {
        eprintln!("NANO_HARNESS_BENCH_POSTGRES_URL is required");
        std::process::exit(2);
    });
    let chain = chain(CHAIN_NODES);
    let single = one_node();
    let interrupted = interrupt_graph();
    let throughput = invoke_samples(&chain).await;
    let schedule = invoke_samples(&single).await;
    let memory = Arc::new(MemorySaver::new());
    let memory_puts = time_puts(memory.as_ref(), "memory").await;
    let sqlite_path = std::env::temp_dir().join("nano-bench.sqlite");
    let _ = std::fs::remove_file(&sqlite_path);
    let sqlite = SqliteSaver::open(&sqlite_path).expect("open sqlite bench db");
    let sqlite_puts = time_puts(&sqlite, "sqlite").await;
    let postgres = PostgresSaver::connect(&url)
        .await
        .expect("connect postgres bench db");
    let postgres_puts = time_puts(&postgres, "postgres").await;
    let (pauses, resumes, roundtrips) = interrupt_samples(&interrupted).await;

    let mut throughput_copy = throughput.clone();
    let throughput_median_us = median(&mut throughput_copy);
    let report = json!({
        "library": "nano-harness",
        "version": nano_harness::WORKSPACE_VERSION,
        "warmup": WARMUP,
        "samples": SAMPLES,
        "chain_nodes": CHAIN_NODES,
        "checkpoint_note_bytes": NOTE.len(),
        "throughput": {
            "median_us": throughput_median_us,
            "nodes_per_sec": (CHAIN_NODES as f64) * 1e6 / throughput_median_us,
            "samples_us": throughput,
        },
        "schedule_one_node": stat(&schedule),
        "checkpoint_put": {
            "memory": stat(&memory_puts),
            "sqlite": stat(&sqlite_puts),
            "postgres": stat(&postgres_puts),
        },
        "interrupt_roundtrip": {
            "pause": stat(&pauses),
            "resume": stat(&resumes),
            "roundtrip": stat(&roundtrips),
        }
    });
    println!("{}", serde_json::to_string_pretty(&report).expect("json"));
}
