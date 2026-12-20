//! Kill -9 a Postgres-checkpointed run and continue from the last super-step.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static THREADS: AtomicU64 = AtomicU64::new(0);

fn postgres_available(bin: &Path) -> bool {
    let output = Command::new(bin)
        .arg("--check")
        .output()
        .expect("run postgres check");
    if output.status.success() {
        return true;
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if std::env::var_os("NANO_HARNESS_TEST_POSTGRES_URL").is_some() {
        panic!("NANO_HARNESS_TEST_POSTGRES_URL is set but Postgres is unreachable: {stderr}");
    }
    eprintln!("skipping crash recovery: {stderr}");
    false
}

fn example_bin() -> PathBuf {
    let status = Command::new(env!("CARGO"))
        .args([
            "build",
            "-p",
            "nano-harness",
            "--example",
            "crash_resume",
            "--quiet",
        ])
        .status()
        .expect("build crash_resume");
    assert!(status.success(), "crash_resume failed to build");
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/examples/crash_resume")
}

fn thread_id(label: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    format!(
        "crash-{label}-{}-{}-{}",
        std::process::id(),
        nanos,
        THREADS.fetch_add(1, Ordering::Relaxed)
    )
}

fn counts(path: &Path) -> BTreeMap<String, usize> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut counts = BTreeMap::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        *counts.entry(line.to_owned()).or_default() += 1;
    }
    counts
}

fn spawn(bin: &Path, args: &[&str]) -> std::process::Child {
    Command::new(bin)
        .args(args)
        .env("CRASH_NODE_DELAY_MS", "400")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn crash_resume")
}

fn kill9(child: &std::process::Child) {
    let status = Command::new("kill")
        .args(["-9", &child.id().to_string()])
        .status()
        .expect("kill -9");
    assert!(status.success(), "kill -9 failed");
}

fn wait_for_line(path: &Path, wanted: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .any(|line| line == wanted)
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn read_status(child: &mut std::process::Child) -> (String, String) {
    let stdout = child.stdout.take().expect("stdout");
    let mut line = String::new();
    BufReader::new(stdout)
        .read_line(&mut line)
        .expect("read status");
    let mut parts = line.splitn(2, ' ');
    let kind = parts.next().unwrap_or("").trim().to_owned();
    let payload = parts.next().unwrap_or("").trim().to_owned();
    (kind, payload)
}

fn finish(child: &mut std::process::Child) -> (String, String) {
    let (kind, payload) = read_status(child);
    let status = child.wait().expect("wait");
    assert!(status.success(), "child failed: {status}");
    (kind, payload)
}

#[test]
fn kill_during_superstep_does_not_rerun_finished_nodes() {
    let bin = example_bin();
    if !postgres_available(&bin) {
        return;
    }
    let dir = std::env::temp_dir().join(thread_id("chain-dir"));
    fs::create_dir_all(&dir).expect("temp dir");
    let effects = dir.join("effects");
    let thread = thread_id("chain");
    let mut child = spawn(
        &bin,
        &[
            "--effects",
            effects.to_str().unwrap(),
            "--thread",
            &thread,
            "--scenario",
            "chain",
            "--action",
            "start",
        ],
    );
    assert!(
        wait_for_line(&effects, "n1"),
        "n1 did not start; stderr may show a postgres connection failure"
    );
    kill9(&child);
    let _ = child.wait();
    let after_kill = counts(&effects);
    assert_eq!(
        after_kill.get("n0"),
        Some(&1),
        "finished n0 was restarted early"
    );
    assert_eq!(after_kill.get("n1"), Some(&1));

    let mut child = spawn(
        &bin,
        &[
            "--effects",
            effects.to_str().unwrap(),
            "--thread",
            &thread,
            "--scenario",
            "chain",
            "--action",
            "continue",
        ],
    );
    let (kind, payload) = finish(&mut child);
    assert_eq!(kind, "DONE");
    let output: serde_json::Value = serde_json::from_str(&payload).expect("done json");
    assert_eq!(
        output["log"],
        serde_json::json!(["n0", "n1", "n2", "n3", "n4", "n5"])
    );
    let counts = counts(&effects);
    assert_eq!(counts.get("n0"), Some(&1), "checkpointed n0 ran again");
    assert_eq!(
        counts.get("n1"),
        Some(&2),
        "in-progress n1 should rerun once"
    );
    for name in ["n2", "n3", "n4", "n5"] {
        assert_eq!(
            counts.get(name),
            Some(&1),
            "{name} ran an unexpected number of times"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn kill_while_interrupt_is_paused_then_resume() {
    let bin = example_bin();
    if !postgres_available(&bin) {
        return;
    }
    let dir = std::env::temp_dir().join(thread_id("pause-dir"));
    fs::create_dir_all(&dir).expect("temp dir");
    let effects = dir.join("effects");
    let thread = thread_id("pause");
    let mut child = spawn(
        &bin,
        &[
            "--effects",
            effects.to_str().unwrap(),
            "--thread",
            &thread,
            "--scenario",
            "interrupt",
            "--action",
            "start",
            "--hold",
        ],
    );
    let (kind, _) = read_status(&mut child);
    assert_eq!(kind, "PAUSED", "interrupt did not pause");
    kill9(&child);
    let _ = child.wait();
    assert_eq!(counts(&effects).get("pre"), Some(&1));
    assert!(!counts(&effects).contains_key("ask"));

    let mut child = spawn(
        &bin,
        &[
            "--effects",
            effects.to_str().unwrap(),
            "--thread",
            &thread,
            "--scenario",
            "interrupt",
            "--action",
            "resume",
        ],
    );
    let (kind, payload) = finish(&mut child);
    assert_eq!(kind, "DONE");
    let output: serde_json::Value = serde_json::from_str(&payload).expect("done json");
    assert_eq!(output["log"], serde_json::json!(["pre", "ask", "post"]));
    let counts = counts(&effects);
    assert_eq!(counts.get("pre"), Some(&1));
    assert_eq!(counts.get("ask"), Some(&1));
    assert_eq!(counts.get("post"), Some(&1));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn kill_after_resume_does_not_rerun_the_resumed_node() {
    let bin = example_bin();
    if !postgres_available(&bin) {
        return;
    }
    let dir = std::env::temp_dir().join(thread_id("after-dir"));
    fs::create_dir_all(&dir).expect("temp dir");
    let effects = dir.join("effects");
    let thread = thread_id("after");
    let mut child = spawn(
        &bin,
        &[
            "--effects",
            effects.to_str().unwrap(),
            "--thread",
            &thread,
            "--scenario",
            "interrupt",
            "--action",
            "start",
        ],
    );
    let (kind, _) = finish(&mut child);
    assert_eq!(kind, "PAUSED");

    let mut child = spawn(
        &bin,
        &[
            "--effects",
            effects.to_str().unwrap(),
            "--thread",
            &thread,
            "--scenario",
            "interrupt",
            "--action",
            "resume",
        ],
    );
    assert!(wait_for_line(&effects, "post"), "post did not start");
    kill9(&child);
    let _ = child.wait();

    let mut child = spawn(
        &bin,
        &[
            "--effects",
            effects.to_str().unwrap(),
            "--thread",
            &thread,
            "--scenario",
            "interrupt",
            "--action",
            "continue",
        ],
    );
    let (kind, payload) = finish(&mut child);
    assert_eq!(kind, "DONE");
    let output: serde_json::Value = serde_json::from_str(&payload).expect("done json");
    assert_eq!(output["log"], serde_json::json!(["pre", "ask", "post"]));
    let counts = counts(&effects);
    assert_eq!(counts.get("pre"), Some(&1));
    assert_eq!(counts.get("ask"), Some(&1), "resumed ask ran again");
    assert_eq!(
        counts.get("post"),
        Some(&2),
        "in-progress post should rerun once"
    );
    let _ = fs::remove_dir_all(&dir);
}
