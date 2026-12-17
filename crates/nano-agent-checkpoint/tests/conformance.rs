use std::sync::atomic::{AtomicU64, Ordering};

use nano_agent_checkpoint::{MemorySaver, conformance};

fn unique_prefix(label: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "memory-{label}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

#[tokio::test]
async fn memory_saver_passes_conformance_suite() {
    let saver = MemorySaver::new();
    conformance::run_all(&saver, &unique_prefix("suite")).await;
}
