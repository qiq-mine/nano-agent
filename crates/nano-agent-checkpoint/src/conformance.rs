//! Shared conformance checks for [`CheckpointSaver`] implementations.
//!
//! Backend crates call [`run_all`] (or individual checks) with a unique
//! `prefix` so the same behavioral suite exercises every saver.

use std::collections::BTreeMap;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::Poll;

use nano_agent_types::{ErrorCode, RunnableConfig, Send as GraphSend};
use serde_json::json;

use crate::checkpoint::{
    CHECKPOINT_VERSION, Checkpoint, CheckpointMetadata, CheckpointSource, CheckpointTuple,
    ListOpts, PendingWrite,
};
use crate::saver::CheckpointSaver;

async fn join_all<F, T>(futures: Vec<F>) -> Vec<T>
where
    F: Future<Output = T>,
{
    let mut slots: Vec<Option<Pin<Box<F>>>> = futures
        .into_iter()
        .map(|future| Some(Box::pin(future)))
        .collect();
    let mut results: Vec<Option<T>> = slots.iter().map(|_| None).collect();
    poll_fn(|cx| {
        let mut complete = true;
        for (slot, result) in slots.iter_mut().zip(results.iter_mut()) {
            if let Some(future) = slot {
                match future.as_mut().poll(cx) {
                    Poll::Ready(value) => {
                        *result = Some(value);
                        *slot = None;
                    }
                    Poll::Pending => complete = false,
                }
            }
        }
        if complete {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    results
        .into_iter()
        .map(|result| result.expect("completed future"))
        .collect()
}

fn base_config(prefix: &str, suffix: &str) -> RunnableConfig {
    RunnableConfig::new().with_thread_id(format!("{prefix}-{suffix}"))
}

fn joined_ids(tuples: &[CheckpointTuple]) -> String {
    tuples
        .iter()
        .map(|tuple| tuple.checkpoint.id.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

async fn put_simple(
    saver: &dyn CheckpointSaver,
    config: &RunnableConfig,
    id: &str,
) -> RunnableConfig {
    let version = id.bytes().map(u64::from).sum::<u64>().max(1);
    let mut versions = BTreeMap::new();
    versions.insert("status".to_owned(), version);
    let mut values = BTreeMap::new();
    values.insert("status".to_owned(), json!(id));
    let checkpoint = Checkpoint::new(values, versions.clone()).with_id(id);
    saver
        .put(config, checkpoint, CheckpointMetadata::new(), versions)
        .await
        .expect("put simple checkpoint")
}

/// Runs the complete checkpoint saver conformance suite.
pub async fn run_all(saver: &dyn CheckpointSaver, prefix: &str) {
    put_get_latest_and_history(saver, prefix).await;
    list_orders_and_filters(saver, prefix).await;
    isolates_namespaces_and_lists_scopes(saver, prefix).await;
    replays_pending_writes_idempotently(saver, prefix).await;
    validates_config_and_generates_ids(saver, prefix).await;
    concurrent_puts_and_writes(saver, prefix).await;
}

/// Verifies checkpoint persistence, channel blob reuse, history, and parents.
pub async fn put_get_latest_and_history(saver: &dyn CheckpointSaver, prefix: &str) {
    let base = base_config(prefix, "history");

    let mut versions1 = BTreeMap::new();
    versions1.insert("messages".to_owned(), 1);
    versions1.insert("status".to_owned(), 1);
    let mut values1 = BTreeMap::new();
    values1.insert("messages".to_owned(), json!(["hello"]));
    values1.insert("status".to_owned(), json!("queued"));
    let mut seen = BTreeMap::new();
    seen.insert(
        "node-a".to_owned(),
        BTreeMap::from([("messages".to_owned(), 1)]),
    );
    let checkpoint1 = Checkpoint::new(values1, versions1.clone())
        .with_id("0001")
        .with_ts("2026-01-01T00:00:00.000001Z")
        .with_versions_seen(seen)
        .with_pending_sends(vec![GraphSend::new("worker", json!({"item": 7}))])
        .with_updated_channels(["messages", "status"]);
    let metadata1 = CheckpointMetadata::new()
        .with_source(CheckpointSource::Input)
        .with_step(-1)
        .with_extra("tag", json!("start"));
    let config1 = saver
        .put(&base, checkpoint1.clone(), metadata1.clone(), versions1)
        .await
        .expect("put first checkpoint");
    assert_eq!(config1.thread_id.as_deref(), base.thread_id.as_deref());
    assert_eq!(config1.checkpoint_ns, None);
    assert_eq!(config1.checkpoint_id.as_deref(), Some("0001"));

    let mut versions2 = BTreeMap::new();
    versions2.insert("messages".to_owned(), 1);
    versions2.insert("status".to_owned(), 2);
    let mut values2 = BTreeMap::new();
    values2.insert("status".to_owned(), json!("done"));
    let mut new_versions2 = BTreeMap::new();
    new_versions2.insert("status".to_owned(), 2);
    let checkpoint2 = Checkpoint::new(values2, versions2)
        .with_id("0002")
        .with_ts("2026-01-01T00:00:01.000002Z");
    let metadata2 = CheckpointMetadata::new()
        .with_source(CheckpointSource::Loop)
        .with_step(0)
        .with_extra("tag", json!("next"));
    let put2_config = base.clone().with_checkpoint_id("0001");
    let config2 = saver
        .put(&put2_config, checkpoint2, metadata2.clone(), new_versions2)
        .await
        .expect("put second checkpoint");
    assert_eq!(config2.checkpoint_id.as_deref(), Some("0002"));

    let latest = saver
        .get_tuple(&base)
        .await
        .expect("get latest")
        .expect("latest exists");
    assert_eq!(latest.checkpoint.id, "0002");
    assert_eq!(
        latest.checkpoint.channel_values.get("messages"),
        Some(&json!(["hello"]))
    );
    assert_eq!(
        latest.checkpoint.channel_values.get("status"),
        Some(&json!("done"))
    );
    assert_eq!(latest.checkpoint.channel_versions.get("messages"), Some(&1));
    assert_eq!(latest.checkpoint.channel_versions.get("status"), Some(&2));
    assert_eq!(latest.metadata, metadata2);
    assert_eq!(
        latest.parent_config,
        Some(base.clone().with_checkpoint_id("0001"))
    );
    assert_eq!(latest.config.checkpoint_id.as_deref(), Some("0002"));
    assert!(latest.pending_writes.is_empty());

    let first = saver
        .get_tuple(&base.clone().with_checkpoint_id("0001"))
        .await
        .expect("get first")
        .expect("first exists");
    assert_eq!(first.checkpoint.id, "0001");
    assert_eq!(
        first.checkpoint.channel_values.get("messages"),
        Some(&json!(["hello"]))
    );
    assert_eq!(
        first.checkpoint.channel_values.get("status"),
        Some(&json!("queued"))
    );
    assert_eq!(first.checkpoint.versions_seen, checkpoint1.versions_seen);
    assert_eq!(first.checkpoint.pending_sends, checkpoint1.pending_sends);
    assert_eq!(
        first.checkpoint.updated_channels,
        checkpoint1.updated_channels
    );
    assert_eq!(first.metadata, metadata1);
    assert_eq!(first.parent_config, None);

    assert!(
        saver
            .get_tuple(&base.clone().with_checkpoint_id("missing"))
            .await
            .expect("lookup missing")
            .is_none()
    );
    assert!(
        saver
            .get_tuple(&RunnableConfig::new().with_thread_id(format!("{prefix}-absent")))
            .await
            .expect("lookup missing thread")
            .is_none()
    );
}

/// Verifies newest-first ordering, limits, before cursors, and metadata filters.
pub async fn list_orders_and_filters(saver: &dyn CheckpointSaver, prefix: &str) {
    let base = base_config(prefix, "list");
    for (id, step, tag) in [
        ("0001", 0_i64, "odd"),
        ("0002", 1, "even"),
        ("0003", 2, "odd"),
        ("0004", 3, "even"),
    ] {
        let version = u64::try_from(step + 1).expect("non-negative version");
        let mut versions = BTreeMap::new();
        versions.insert("status".to_owned(), version);
        let mut values = BTreeMap::new();
        values.insert("status".to_owned(), json!(id));
        let checkpoint = Checkpoint::new(values, versions.clone()).with_id(id);
        let metadata = CheckpointMetadata::new()
            .with_step(step)
            .with_extra("tag", json!(tag));
        saver
            .put(&base, checkpoint, metadata, versions)
            .await
            .expect("put listed checkpoint");
    }

    let all = saver.list(&base, ListOpts::new()).await.expect("list all");
    assert_eq!(joined_ids(&all), "0004,0003,0002,0001");

    let limited = saver
        .list(&base, ListOpts::new().with_limit(2))
        .await
        .expect("list limited");
    assert_eq!(joined_ids(&limited), "0004,0003");

    let before = saver
        .list(
            &base,
            ListOpts::new().with_before(base.clone().with_checkpoint_id("0003")),
        )
        .await
        .expect("list before");
    assert_eq!(joined_ids(&before), "0002,0001");

    let by_step = saver
        .list(&base, ListOpts::new().filter_entry("step", json!(1)))
        .await
        .expect("list by step");
    assert_eq!(joined_ids(&by_step), "0002");

    let by_tag = saver
        .list(&base, ListOpts::new().filter_entry("tag", json!("even")))
        .await
        .expect("list by tag");
    assert_eq!(joined_ids(&by_tag), "0004,0002");

    let absent = saver
        .list(&base, ListOpts::new().filter_entry("absent", json!(true)))
        .await
        .expect("list absent filter");
    assert!(absent.is_empty());

    let zero = saver
        .list(&base, ListOpts::new().with_limit(0))
        .await
        .expect("list zero limit");
    assert!(zero.is_empty());

    let specific = saver
        .list(&base.clone().with_checkpoint_id("0002"), ListOpts::new())
        .await
        .expect("list specific");
    assert_eq!(joined_ids(&specific), "0002");
}

/// Verifies namespace isolation and cross-thread namespace listing order.
pub async fn isolates_namespaces_and_lists_scopes(saver: &dyn CheckpointSaver, prefix: &str) {
    let root = base_config(prefix, "root");
    let namespace = format!("{prefix}-sub");
    let sub_config = root.clone().with_checkpoint_ns(namespace.clone());

    let root_put = put_simple(saver, &root, "r1").await;
    assert_eq!(root_put.checkpoint_ns, None);
    assert_eq!(root_put.checkpoint_id.as_deref(), Some("r1"));

    let sub_put = put_simple(saver, &sub_config, "s1").await;
    assert_eq!(sub_put.checkpoint_ns.as_deref(), Some(namespace.as_str()));
    assert_eq!(sub_put.checkpoint_id.as_deref(), Some("s1"));

    let child_config = sub_config.clone().with_checkpoint_id("s1");
    let child_put = put_simple(saver, &child_config, "s2").await;
    assert_eq!(child_put.checkpoint_ns.as_deref(), Some(namespace.as_str()));
    assert_eq!(child_put.checkpoint_id.as_deref(), Some("s2"));

    let other_thread = base_config(prefix, "other");
    put_simple(saver, &other_thread, "r2").await;

    let root_latest = saver
        .get_tuple(&root)
        .await
        .expect("get root")
        .expect("root exists");
    assert_eq!(root_latest.checkpoint.id, "r1");

    let sub_latest = saver
        .get_tuple(&sub_config)
        .await
        .expect("get sub")
        .expect("sub exists");
    assert_eq!(sub_latest.checkpoint.id, "s2");
    assert_eq!(
        sub_latest.parent_config,
        Some(sub_config.clone().with_checkpoint_id("s1"))
    );
    assert_eq!(
        sub_latest.config.checkpoint_ns.as_deref(),
        Some(namespace.as_str())
    );

    let sub_first = saver
        .get_tuple(&sub_config.clone().with_checkpoint_id("s1"))
        .await
        .expect("get sub first")
        .expect("sub first exists");
    assert_eq!(sub_first.parent_config, None);

    let root_list = saver.list(&root, ListOpts::new()).await.expect("list root");
    assert_eq!(joined_ids(&root_list), "r1");

    let sub_list = saver
        .list(&sub_config, ListOpts::new())
        .await
        .expect("list sub");
    assert_eq!(joined_ids(&sub_list), "s2,s1");

    let only_namespace = saver
        .list(
            &RunnableConfig::new().with_checkpoint_ns(namespace),
            ListOpts::new(),
        )
        .await
        .expect("list namespace");
    assert_eq!(joined_ids(&only_namespace), "s2,s1");

    let only_other = saver
        .list(&other_thread, ListOpts::new())
        .await
        .expect("list other thread");
    assert_eq!(joined_ids(&only_other), "r2");
}

/// Verifies pending write replay ordering and idempotent duplicate writes.
pub async fn replays_pending_writes_idempotently(saver: &dyn CheckpointSaver, prefix: &str) {
    let base = base_config(prefix, "writes");
    let first_config = put_simple(saver, &base, "c1").await;
    assert_eq!(first_config.checkpoint_id.as_deref(), Some("c1"));

    saver
        .put_writes(
            &first_config,
            &[
                PendingWrite::new("messages", json!("b0")),
                PendingWrite::new("status", json!("b1")),
            ],
            "task-b",
        )
        .await
        .expect("put task-b writes");

    saver
        .put_writes(
            &first_config,
            &[
                PendingWrite::new("messages", json!("a0")).with_task_id("ignored"),
                PendingWrite::new("status", json!("a1")),
            ],
            "task-a",
        )
        .await
        .expect("put task-a writes");

    saver
        .put_writes(
            &first_config,
            &[
                PendingWrite::new("messages", json!("changed")),
                PendingWrite::new("status", json!("changed")),
            ],
            "task-b",
        )
        .await
        .expect("repeat task-b writes");

    let tuple = saver
        .get_tuple(&base.clone().with_checkpoint_id("c1"))
        .await
        .expect("get with writes")
        .expect("checkpoint exists");
    let expected = [
        PendingWrite::new("messages", json!("a0")).with_task_id("task-a"),
        PendingWrite::new("status", json!("a1")).with_task_id("task-a"),
        PendingWrite::new("messages", json!("b0")).with_task_id("task-b"),
        PendingWrite::new("status", json!("b1")).with_task_id("task-b"),
    ];
    let expected_slice: &[PendingWrite] = &expected;
    assert_eq!(tuple.pending_writes.as_slice(), expected_slice);

    put_simple(saver, &base, "c2").await;
    let other = saver
        .get_tuple(&base.clone().with_checkpoint_id("c2"))
        .await
        .expect("get other checkpoint")
        .expect("other checkpoint exists");
    assert!(other.pending_writes.is_empty());
}

/// Verifies invalid configurations fail and generated ids/timestamps are valid.
pub async fn validates_config_and_generates_ids(saver: &dyn CheckpointSaver, prefix: &str) {
    let missing_thread = saver
        .put(
            &RunnableConfig::new(),
            Checkpoint::empty(),
            CheckpointMetadata::new(),
            BTreeMap::new(),
        )
        .await
        .expect_err("missing thread id must fail");
    assert_eq!(missing_thread.error_code(), ErrorCode::InvalidUpdate);

    let mut empty = Checkpoint::empty();
    empty.id.clear();
    empty.ts.clear();
    let config = base_config(prefix, "generated");
    let returned = saver
        .put(&config, empty, CheckpointMetadata::new(), BTreeMap::new())
        .await
        .expect("put generated checkpoint");
    let generated_id = returned.checkpoint_id.expect("generated checkpoint id");
    assert_eq!(generated_id.len(), 16);
    assert!(generated_id.bytes().all(|byte| byte.is_ascii_hexdigit()));

    let tuple = saver
        .get_tuple(&config)
        .await
        .expect("get generated checkpoint")
        .expect("generated checkpoint exists");
    assert_eq!(tuple.checkpoint.id, generated_id);
    assert_eq!(tuple.checkpoint.v, CHECKPOINT_VERSION);
    assert!(!tuple.checkpoint.ts.is_empty());

    let missing_checkpoint_id = saver
        .put_writes(
            &config,
            &[PendingWrite::new("status", json!("x"))],
            "task-1",
        )
        .await
        .expect_err("missing checkpoint id must fail");
    assert_eq!(missing_checkpoint_id.error_code(), ErrorCode::InvalidUpdate);

    let missing_write_thread = saver
        .put_writes(
            &RunnableConfig::new().with_checkpoint_id("cp"),
            &[],
            "task-1",
        )
        .await
        .expect_err("missing thread id must fail");
    assert_eq!(missing_write_thread.error_code(), ErrorCode::InvalidUpdate);
}

/// Verifies concurrent checkpoint and pending-write operations stay consistent.
pub async fn concurrent_puts_and_writes(saver: &dyn CheckpointSaver, prefix: &str) {
    let base = base_config(prefix, "concurrent");
    let base_ref = &base;
    let mut puts = Vec::new();
    for index in 0..8_u64 {
        let id = format!("c-{index:02}");
        let expected_id = id.clone();
        puts.push(async move {
            let mut versions = BTreeMap::new();
            versions.insert("status".to_owned(), index + 1);
            let mut values = BTreeMap::new();
            values.insert("status".to_owned(), json!(id));
            let checkpoint = Checkpoint::new(values, versions.clone()).with_id(id);
            let metadata = CheckpointMetadata::new().with_step(i64::try_from(index).expect("step"));
            let config = saver
                .put(base_ref, checkpoint, metadata, versions)
                .await
                .expect("concurrent put");
            assert_eq!(config.checkpoint_id.as_deref(), Some(expected_id.as_str()));
            config
        });
    }
    let configs = join_all(puts).await;

    let listed = saver
        .list(&base, ListOpts::new())
        .await
        .expect("list concurrent");
    assert_eq!(
        joined_ids(&listed),
        "c-07,c-06,c-05,c-04,c-03,c-02,c-01,c-00"
    );

    let mut writes = Vec::new();
    for (index, config) in configs.iter().enumerate() {
        let value = u64::try_from(index).expect("index");
        for task_id in ["task-a", "task-b"] {
            let config = config.clone();
            writes.push(async move {
                saver
                    .put_writes(
                        &config,
                        &[PendingWrite::new("status", json!(value))],
                        task_id,
                    )
                    .await
                    .expect("concurrent write");
            });
        }
    }
    join_all(writes).await;

    for (index, config) in configs.iter().enumerate() {
        let tuple = saver
            .get_tuple(config)
            .await
            .expect("get concurrent")
            .expect("concurrent checkpoint exists");
        let expected_value = json!(u64::try_from(index).expect("index"));
        assert_eq!(tuple.pending_writes.len(), 2);
        assert_eq!(tuple.pending_writes[0].task_id, "task-a");
        assert_eq!(tuple.pending_writes[0].channel, "status");
        assert_eq!(tuple.pending_writes[0].value, expected_value);
        assert_eq!(tuple.pending_writes[1].task_id, "task-b");
        assert_eq!(tuple.pending_writes[1].value, expected_value);
    }
}
