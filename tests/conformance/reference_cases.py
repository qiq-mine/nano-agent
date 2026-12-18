#!/usr/bin/env python3
"""Run the pinned reference library and print a conformance report as JSON."""

import json
import operator
from typing import Annotated, Any, TypedDict

from langgraph.checkpoint.memory import MemorySaver
from langgraph.graph import END, START, StateGraph
from langgraph.types import Command, RetryPolicy, Send, interrupt


class S(TypedDict, total=False):
    count: int
    log: Annotated[list, operator.add]
    route: str
    taken: Annotated[list, operator.add]
    joined: int
    nums: Annotated[list, operator.add]
    item: int
    answer: Any
    extra: bool
    n: int
    ok: bool
    attempts: int
    value: int

VERSION = "1.3.4"


def _steps_from_debug(events: list[Any]) -> list[list[str]]:
    grouped: dict[int, list[str]] = {}
    for event in events:
        payload = event
        if isinstance(event, tuple) and len(event) == 2 and isinstance(event[1], dict):
            payload = event[1]
        if not isinstance(payload, dict):
            continue
        step = payload.get("step")
        kind = payload.get("type")
        body = payload.get("payload") or {}
        name = None
        if isinstance(body, dict):
            name = body.get("name")
        if kind == "task" and isinstance(step, int) and isinstance(name, str):
            grouped.setdefault(step, []).append(name)
    return [sorted(grouped[step]) for step in sorted(grouped)]


def _interrupt_values(result: Any) -> list[Any]:
    if not isinstance(result, dict):
        return []
    raw = result.get("__interrupt__") or []
    values = []
    for item in raw:
        value = getattr(item, "value", None)
        if value is None and isinstance(item, dict):
            value = item.get("value")
        values.append(value)
    return values


def _public_state(result: Any) -> dict[str, Any]:
    if not isinstance(result, dict):
        return {"_raw": result}
    return {key: value for key, value in result.items() if not str(key).startswith("__")}


def _run(graph, payload, config=None) -> dict[str, Any]:
    events = []
    final = None
    for mode, chunk in graph.stream(payload, config, stream_mode=["debug", "values"]):
        if mode == "debug":
            events.append(chunk)
        elif mode == "values":
            final = chunk
    if final is None:
        final = {}
    observed = {
        "final": _public_state(final),
        "steps": _steps_from_debug(events),
        "interrupts": _interrupt_values(final),
    }
    if config is not None:
        snapshot = graph.get_state(config)
        observed["interrupts"] = _interrupt_values(
            {"__interrupt__": getattr(snapshot, "interrupts", None) or []}
        ) or observed["interrupts"]
    return observed


def case_linear() -> dict[str, Any]:
    class State(dict):
        pass

    def inc(state):
        return {"count": state["count"] + 1, "log": ["inc"]}

    def double(state):
        return {"count": state["count"] * 2, "log": ["double"]}

    graph = StateGraph(S)
    graph.add_node("inc", inc)
    graph.add_node("double", double)
    graph.add_edge(START, "inc")
    graph.add_edge("inc", "double")
    graph.add_edge("double", END)
    observed = _run(graph.compile(), {"count": 3, "log": []})
    return {"name": "linear", **observed}


def case_conditional() -> dict[str, Any]:
    def left(_state):
        return {"taken": ["left"]}

    def right(_state):
        return {"taken": ["right"]}

    def route(state):
        return "left" if state["route"] == "left" else "right"

    graph = StateGraph(S)
    graph.add_node("left", left)
    graph.add_node("right", right)
    graph.add_conditional_edges(START, route, ["left", "right"])
    graph.add_edge("left", END)
    graph.add_edge("right", END)
    observed = _run(graph.compile(), {"route": "right", "taken": []})
    return {"name": "conditional", **observed}


def case_parallel() -> dict[str, Any]:
    def branch(name):
        def run(_state):
            return {"log": [name]}

        return run

    def join(state):
        return {"log": ["join"], "joined": len(state["log"])}

    graph = StateGraph(S)
    graph.add_node("left", branch("left"))
    graph.add_node("right", branch("right"))
    graph.add_node("join", join)
    graph.add_edge(START, "left")
    graph.add_edge(START, "right")
    graph.add_edge("left", "join")
    graph.add_edge("right", "join")
    graph.add_edge("join", END)
    observed = _run(graph.compile(), {"log": []})
    return {"name": "parallel", **observed}


def case_send() -> dict[str, Any]:
    def fan(_state):
        return [Send("worker", {"item": 1}), Send("worker", {"item": 2})]

    def worker(state):
        return {"nums": [state["item"]]}

    graph = StateGraph(S)
    graph.add_node("fan", lambda _state: {})
    graph.add_node("worker", worker)
    graph.add_conditional_edges("fan", fan, ["worker"])
    graph.add_edge(START, "fan")
    graph.add_edge("worker", END)
    observed = _run(graph.compile(), {})
    nums = observed["final"].get("nums") or []
    observed["final"]["nums"] = sorted(nums)
    return {"name": "send", **observed}


def case_interrupt() -> dict[str, Any]:
    def ask(_state):
        answer = interrupt("approve?")
        return {"answer": answer, "log": ["ask"]}

    graph = StateGraph(S)
    graph.add_node("ask", ask)
    graph.add_edge(START, "ask")
    graph.add_edge("ask", END)
    app = graph.compile(checkpointer=MemorySaver())
    config = {"configurable": {"thread_id": "interrupt"}}
    paused = _run(app, {}, config)
    resumed = _run(app, Command(resume=True), config)
    return {
        "name": "interrupt",
        "final": resumed["final"],
        "steps": paused["steps"] + resumed["steps"],
        "interrupts": paused["interrupts"],
    }


def case_goto() -> dict[str, Any]:
    def ask(_state):
        answer = interrupt("go?")
        return {"answer": answer, "log": ["ask"]}

    def extra(_state):
        return {"extra": True, "log": ["extra"]}

    graph = StateGraph(S)
    graph.add_node("ask", ask)
    graph.add_node("extra", extra)
    graph.add_edge(START, "ask")
    graph.add_edge("ask", END)
    graph.add_edge("extra", END)
    app = graph.compile(checkpointer=MemorySaver())
    config = {"configurable": {"thread_id": "goto"}}
    paused = _run(app, {}, config)
    resumed = _run(app, Command(resume=True, goto="extra"), config)
    return {
        "name": "command_goto",
        "known_difference": "goto runs in the same super-step as the resumed node in the reference library, and in the next super-step here",
        "issue": "https://github.com/qiq-mine/nano-agent/issues/30",
        "ignore": ["steps"],
        "final": resumed["final"],
        "steps": paused["steps"] + resumed["steps"],
        "interrupts": paused["interrupts"],
    }


def case_subgraph() -> dict[str, Any]:
    def bump(state):
        return {"n": state["n"] + 1, "log": ["bump"]}

    child = StateGraph(S)
    child.add_node("bump", bump)
    child.add_edge(START, "bump")
    child.add_edge("bump", END)
    parent = StateGraph(S)
    parent.add_node("child", child.compile())
    parent.add_edge(START, "child")
    parent.add_edge("child", END)
    observed = _run(parent.compile(), {"n": 1, "log": []})
    return {
        "name": "subgraph",
        "known_difference": "nano-agent has no subgraph node",
        "issue": "https://github.com/qiq-mine/nano-agent/issues/29",
        "ignore": ["final", "steps", "interrupts"],
        **observed,
    }


def case_retry() -> dict[str, Any]:
    attempts = {"n": 0}

    def flaky(_state):
        attempts["n"] += 1
        if attempts["n"] < 3:
            raise RuntimeError(f"fail {attempts['n']}")
        return {"ok": True, "attempts": attempts["n"]}

    graph = StateGraph(S)
    graph.add_node(
        "flaky",
        flaky,
        retry_policy=RetryPolicy(
            max_attempts=3,
            initial_interval=0.0,
            backoff_factor=1.0,
            max_interval=0.01,
            jitter=False,
            # The reference default refuses RuntimeError. Opt in so this case
            # compares retry-until-success, not the default exception filter.
            retry_on=lambda exc: isinstance(exc, RuntimeError),
        ),
    )
    graph.add_edge(START, "flaky")
    graph.add_edge("flaky", END)
    observed = _run(graph.compile(), {})
    return {"name": "retry", **observed}


def case_stream() -> dict[str, Any]:
    def inc(state):
        return {"count": state["count"] + 1}

    def double(state):
        return {"count": state["count"] * 2}

    graph = StateGraph(S)
    graph.add_node("inc", inc)
    graph.add_node("double", double)
    graph.add_edge(START, "inc")
    graph.add_edge("inc", "double")
    graph.add_edge("double", END)
    app = graph.compile()
    modes = []
    for item in app.stream({"count": 3}, stream_mode=["updates", "values"]):
        mode, chunk = item
        if mode == "updates":
            modes.append({"updates": sorted(chunk)})
        elif mode == "values":
            modes.append({"values": chunk.get("count")})
    final = app.invoke({"count": 3})
    return {
        "name": "stream",
        "final": _public_state(final),
        "steps": [["inc"], ["double"]],
        "interrupts": [],
        "stream": modes,
    }


def case_checkpoint_history() -> dict[str, Any]:
    def prepare(state):
        return {"value": state.get("value", 0) + 1, "log": ["prepare"]}

    def gated(state):
        return {"value": state["value"] * 2, "log": ["gated"]}

    graph = StateGraph(S)
    graph.add_node("prepare", prepare)
    graph.add_node("gated", gated)
    graph.add_edge(START, "prepare")
    graph.add_edge("prepare", "gated")
    graph.add_edge("gated", END)
    app = graph.compile(checkpointer=MemorySaver(), interrupt_before=["gated"])
    config = {"configurable": {"thread_id": "history"}}
    paused = app.invoke({"value": 1, "log": []}, config)
    app.update_state(config, {"value": 10})
    history = list(app.get_state_history(config))
    resumed = _run(app, None, config)
    resumed["final"]["history_len"] = len(history)
    return {
        "name": "checkpoint_history",
        "known_difference": "interrupt_before surfaces a synthetic interrupt payload here and only sets next in the reference library",
        "issue": "https://github.com/qiq-mine/nano-agent/issues/31",
        "ignore": ["interrupts"],
        "final": resumed["final"],
        "steps": [["prepare"], ["gated"]],
        "interrupts": _interrupt_values(paused),
    }


KEYS = {
    "linear": ["count", "log"],
    "conditional": ["route", "taken"],
    "parallel": ["log", "joined"],
    "send": ["nums"],
    "interrupt": ["answer", "log"],
    "command_goto": ["answer", "extra", "log"],
    "subgraph": ["n", "log"],
    "retry": ["ok", "attempts"],
    "stream": ["count"],
    "checkpoint_history": ["value", "log", "history_len"],
}


def main() -> None:
    cases = [
        case_linear(),
        case_conditional(),
        case_parallel(),
        case_send(),
        case_interrupt(),
        case_goto(),
        case_subgraph(),
        case_retry(),
        case_stream(),
        case_checkpoint_history(),
    ]
    for case in cases:
        final = case.get("final") or {}
        keep = KEYS[case["name"]]
        case["final"] = {key: final.get(key) for key in keep}
    # log lists are order-sensitive across parallel writers; sort those fields.
    for case in cases:
        final = case.get("final") or {}
        if isinstance(final.get("log"), list):
            # Keep linear order. Parallel logs are sorted inside the case when needed.
            pass
        if case["name"] == "parallel" and isinstance(final.get("log"), list):
            head = sorted(item for item in final["log"] if item != "join")
            tail = ["join"] if "join" in final["log"] else []
            final["log"] = head + tail
    report = {"library": "langgraph", "version": VERSION, "cases": cases}
    json.dump(report, fp=__import__("sys").stdout, ensure_ascii=False, indent=2, default=str)
    print()


if __name__ == "__main__":
    main()
