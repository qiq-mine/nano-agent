#!/usr/bin/env python3
"""Wall-clock measurements for langgraph 1.3.4. Prints one JSON object."""

import json
import os
import statistics
import time
import uuid
from typing import Any, TypedDict

from langgraph.checkpoint.base import empty_checkpoint
from langgraph.checkpoint.memory import InMemorySaver
from langgraph.checkpoint.postgres import PostgresSaver
from langgraph.checkpoint.sqlite import SqliteSaver
from langgraph.graph import END, START, StateGraph
from langgraph.types import Command, interrupt

WARMUP = 20
SAMPLES = 50
CHAIN_NODES = 32
RECURSION_LIMIT = 40
NOTE = "bench-payload-000000000000000000000000000000000000000000000000000000000000"


class CountState(TypedDict):
    n: int


def median(values: list[float]) -> float:
    return float(statistics.median(values))


def stat(samples: list[float]) -> dict[str, Any]:
    return {"median_us": median(samples), "samples_us": samples}


def add_step(graph: StateGraph, name: str) -> None:
    def step(state: CountState, _name: str = name) -> dict[str, int]:
        return {"n": state["n"] + 1}

    graph.add_node(name, step)


def chain(length: int):
    graph = StateGraph(CountState)
    for index in range(length):
        add_step(graph, f"n{index}")
    graph.add_edge(START, "n0")
    for index in range(length - 1):
        graph.add_edge(f"n{index}", f"n{index + 1}")
    graph.add_edge(f"n{length - 1}", END)
    return graph.compile()


def one_node():
    graph = StateGraph(CountState)
    add_step(graph, "only")
    graph.add_edge(START, "only")
    graph.add_edge("only", END)
    return graph.compile()


def interrupt_graph():
    def ask(_state: CountState) -> dict[str, int]:
        interrupt("approve?")
        return {"n": 1}

    graph = StateGraph(CountState)
    graph.add_node("ask", ask)
    graph.add_edge(START, "ask")
    graph.add_edge("ask", END)
    return graph.compile(checkpointer=InMemorySaver())


def invoke_samples(graph) -> list[float]:
    config = {"recursion_limit": RECURSION_LIMIT}
    for _ in range(WARMUP):
        graph.invoke({"n": 0}, config)
    samples = []
    for _ in range(SAMPLES):
        started = time.perf_counter()
        graph.invoke({"n": 0}, config)
        samples.append((time.perf_counter() - started) * 1e6)
    return samples


def sample_checkpoint() -> dict[str, Any]:
    checkpoint = empty_checkpoint()
    checkpoint["channel_values"] = {"n": 1, "note": NOTE}
    return checkpoint


def time_puts(saver, label: str) -> list[float]:
    config: dict[str, Any] = {
        "configurable": {"thread_id": f"bench-{label}", "checkpoint_ns": ""}
    }
    metadata = {"source": "loop", "step": 0, "writes": None, "parents": {}}
    versions = {"n": 1}
    for step in range(WARMUP):
        metadata["step"] = step
        config = saver.put(config, sample_checkpoint(), metadata, versions)
    samples = []
    for offset in range(SAMPLES):
        metadata["step"] = WARMUP + offset
        started = time.perf_counter()
        config = saver.put(config, sample_checkpoint(), metadata, versions)
        samples.append((time.perf_counter() - started) * 1e6)
    return samples


def interrupt_samples(graph) -> tuple[list[float], list[float], list[float]]:
    for index in range(WARMUP):
        config = {"configurable": {"thread_id": f"warm-{index}"}}
        graph.invoke({}, config)
        graph.invoke(Command(resume=True), config)
    pauses, resumes, roundtrips = [], [], []
    for index in range(SAMPLES):
        config = {"configurable": {"thread_id": f"sample-{index}-{uuid.uuid4().hex}"}}
        started = time.perf_counter()
        graph.invoke({}, config)
        paused = time.perf_counter()
        graph.invoke(Command(resume=True), config)
        finished = time.perf_counter()
        pauses.append((paused - started) * 1e6)
        resumes.append((finished - paused) * 1e6)
        roundtrips.append((finished - started) * 1e6)
    return pauses, resumes, roundtrips


def main() -> None:
    url = os.environ.get("NANO_HARNESS_BENCH_POSTGRES_URL")
    if not url:
        raise SystemExit("NANO_HARNESS_BENCH_POSTGRES_URL is required")
    throughput = invoke_samples(chain(CHAIN_NODES))
    schedule = invoke_samples(one_node())
    memory_puts = time_puts(InMemorySaver(), "memory")
    sqlite_path = "/tmp/langgraph-bench.sqlite"
    if os.path.exists(sqlite_path):
        os.remove(sqlite_path)
    with SqliteSaver.from_conn_string(sqlite_path) as sqlite:
        sqlite.setup()
        sqlite_puts = time_puts(sqlite, "sqlite")
    with PostgresSaver.from_conn_string(url) as postgres:
        postgres.setup()
        postgres_puts = time_puts(postgres, "postgres")
    pauses, resumes, roundtrips = interrupt_samples(interrupt_graph())
    throughput_median = median(throughput)
    report = {
        "library": "langgraph",
        "version": "1.3.4",
        "warmup": WARMUP,
        "samples": SAMPLES,
        "chain_nodes": CHAIN_NODES,
        "checkpoint_note_bytes": len(NOTE),
        "checkpoint_packages": {
            "langgraph-checkpoint-sqlite": "3.2.0",
            "langgraph-checkpoint-postgres": "3.3.0",
        },
        "throughput": {
            "median_us": throughput_median,
            "nodes_per_sec": CHAIN_NODES * 1e6 / throughput_median,
            "samples_us": throughput,
        },
        "schedule_one_node": stat(schedule),
        "checkpoint_put": {
            "memory": stat(memory_puts),
            "sqlite": stat(sqlite_puts),
            "postgres": stat(postgres_puts),
        },
        "interrupt_roundtrip": {
            "pause": stat(pauses),
            "resume": stat(resumes),
            "roundtrip": stat(roundtrips),
        },
    }
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
