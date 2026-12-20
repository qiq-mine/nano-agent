#!/usr/bin/env python3
"""Run both benchmark programs and write the raw JSON under benches/results."""

import json
import os
import platform
import subprocess
import sys
from datetime import date
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
RESULTS = Path(__file__).resolve().parent / "results"
URL = os.environ.get(
    "NANO_HARNESS_BENCH_POSTGRES_URL",
    "postgresql://postgres:postgres@127.0.0.1:54329/postgres",
)


def cpu_model() -> str:
    completed = subprocess.run(
        ["lscpu"], text=True, capture_output=True, check=False
    )
    model = ""
    mhz = ""
    for line in completed.stdout.splitlines():
        if line.startswith("Model name:"):
            model = line.split(":", 1)[1].strip()
        elif line.startswith("BIOS Model name:"):
            mhz = line.split(":", 1)[1].strip()
    if model and mhz:
        return f"{model} ({mhz})"
    return model or platform.machine()


def run(command: list[str], env: dict[str, str]) -> dict:
    completed = subprocess.run(
        command,
        cwd=ROOT,
        env=env,
        check=True,
        text=True,
        capture_output=True,
    )
    return json.loads(completed.stdout)


def main() -> None:
    env = os.environ.copy()
    env["NANO_HARNESS_BENCH_POSTGRES_URL"] = URL
    python = os.environ.get("BENCH_PYTHON", sys.executable)
    ours = run(
        [
            "cargo",
            "run",
            "-p",
            "nano-harness",
            "--example",
            "bench",
            "--release",
            "--quiet",
            "--locked",
        ],
        env,
    )
    reference = run([python, "benches/reference_bench.py"], env)
    machine = {
        "date": date.today().isoformat(),
        "arch": platform.machine(),
        "cpu": cpu_model(),
        "cpu_count": os.cpu_count(),
        "python": platform.python_version(),
        "system": platform.platform(),
    }
    rustc = subprocess.run(
        ["rustc", "--version"], check=True, text=True, capture_output=True
    ).stdout.strip()
    machine["rustc"] = rustc
    report = {"machine": machine, "postgres_url_host": URL.split("@")[-1], "nano_harness": ours, "langgraph": reference}
    RESULTS.mkdir(parents=True, exist_ok=True)
    stamped = RESULTS / f"{machine['date']}.json"
    latest = RESULTS / "latest.json"
    text = json.dumps(report, indent=2)
    stamped.write_text(text + "\n", encoding="utf-8")
    latest.write_text(text + "\n", encoding="utf-8")
    print(f"wrote {stamped}")
    print(f"wrote {latest}")


if __name__ == "__main__":
    main()
