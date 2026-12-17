use std::collections::BTreeMap;

use nano_agent_channels::{ErasedChannel, LastValue};
use nano_agent_checkpoint::{
    CHECKPOINT_VERSION, Checkpoint, CheckpointMetadata, CheckpointSaver, CheckpointSource,
    CheckpointTuple, DEFAULT_TYPE_TAG, JsonSerializer, ListOpts, MemorySaver, PendingWrite,
    Serializer, next_checkpoint_id, now_iso8601,
};
use nano_agent_types::{ErrorCode, GraphError, RunnableConfig, Send as GraphSend};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const GOLDEN: &str = include_str!("fixtures/checkpoint_golden.json");

fn base_config() -> RunnableConfig {
    RunnableConfig::new().with_thread_id("thread-1")
}

fn joined_ids(tuples: &[CheckpointTuple]) -> String {
    tuples
        .iter()
        .map(|tuple| tuple.checkpoint.id.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

async fn put_simple(saver: &MemorySaver, config: &RunnableConfig, id: &str) -> RunnableConfig {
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

#[test]
fn checkpoint_json_golden_roundtrip() {
    let golden: Value = serde_json::from_str(GOLDEN).expect("parse golden json");
    let checkpoint: Checkpoint = serde_json::from_str(GOLDEN).expect("decode golden checkpoint");
    assert_eq!(checkpoint.v, CHECKPOINT_VERSION);
    assert_eq!(checkpoint.id, "0000000000000001");
    assert_eq!(checkpoint.ts, "2026-01-02T03:04:05.000006Z");
    assert_eq!(
        checkpoint.channel_values.get("messages"),
        Some(&json!(["hello", "world"]))
    );
    assert_eq!(
        checkpoint.channel_values.get("status"),
        Some(&json!({"phase": "running"}))
    );
    assert_eq!(checkpoint.channel_versions.get("messages"), Some(&2));
    assert_eq!(checkpoint.channel_versions.get("status"), Some(&1));
    assert_eq!(
        checkpoint
            .versions_seen
            .get("alpha")
            .and_then(|seen| seen.get("messages")),
        Some(&1)
    );
    assert_eq!(
        checkpoint.pending_sends,
        [GraphSend::new("worker", json!({"item": 7}))]
    );
    let updated = checkpoint
        .updated_channels
        .as_ref()
        .expect("updated channels");
    assert_eq!(
        updated.iter().map(String::as_str).collect::<Vec<_>>(),
        ["messages", "status"]
    );

    let encoded = serde_json::to_value(&checkpoint).expect("encode golden checkpoint");
    assert_eq!(encoded, golden);
    let decoded: Checkpoint = serde_json::from_value(encoded).expect("roundtrip checkpoint");
    assert_eq!(decoded, checkpoint);
}

#[test]
fn checkpoint_defaults_and_metadata_roundtrip() {
    let minimal = json!({
        "v": 1,
        "id": "minimal",
        "ts": "2026-01-02T03:04:05.000006Z",
        "channel_values": {},
        "channel_versions": {},
        "versions_seen": {}
    });
    let checkpoint: Checkpoint = serde_json::from_value(minimal).expect("minimal checkpoint");
    assert!(checkpoint.pending_sends.is_empty());
    assert_eq!(checkpoint.updated_channels, None);

    let metadata = CheckpointMetadata::new()
        .with_source(CheckpointSource::Update)
        .with_step(3)
        .with_run_id("run-1")
        .with_parent("", "0001")
        .with_extra("tag", json!("checkpoint"));
    let value = serde_json::to_value(&metadata).expect("serialize metadata");
    assert_eq!(value.get("source"), Some(&json!("update")));
    assert_eq!(value.get("step"), Some(&json!(3)));
    assert_eq!(value.get("run_id"), Some(&json!("run-1")));
    assert_eq!(value.get("parents"), Some(&json!({"": "0001"})));
    assert_eq!(value.get("tag"), Some(&json!("checkpoint")));
    let decoded: CheckpointMetadata = serde_json::from_value(value).expect("decode metadata");
    assert_eq!(decoded, metadata);

    assert_eq!(CheckpointSource::Loop.to_string(), "loop");
    assert_eq!(
        "fork".parse::<CheckpointSource>().expect("parse fork"),
        CheckpointSource::Fork
    );
    assert!("bogus".parse::<CheckpointSource>().is_err());
}

#[test]
fn checkpoint_ids_and_timestamps_have_stable_shape() {
    let first = next_checkpoint_id();
    let second = next_checkpoint_id();
    assert_eq!(first.len(), 16);
    assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert!(first < second);

    let timestamp = now_iso8601();
    assert_eq!(timestamp.len(), 27);
    assert!(timestamp.ends_with('Z'));
    assert_eq!(&timestamp[4..5], "-");
    assert_eq!(&timestamp[7..8], "-");
    assert_eq!(&timestamp[10..11], "T");
    assert_eq!(&timestamp[13..14], ":");
    assert_eq!(&timestamp[16..17], ":");
    assert_eq!(&timestamp[19..20], ".");
}

#[tokio::test]
async fn memory_saver_put_get_latest_and_history() {
    let saver = MemorySaver::new();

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
        .put(
            &base_config(),
            checkpoint1.clone(),
            metadata1.clone(),
            versions1,
        )
        .await
        .expect("put first checkpoint");
    assert_eq!(config1.thread_id.as_deref(), Some("thread-1"));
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
    let put2_config = base_config().with_checkpoint_id("0001");
    let config2 = saver
        .put(&put2_config, checkpoint2, metadata2.clone(), new_versions2)
        .await
        .expect("put second checkpoint");
    assert_eq!(config2.checkpoint_id.as_deref(), Some("0002"));

    let latest = saver
        .get_tuple(&base_config())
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
        Some(base_config().with_checkpoint_id("0001"))
    );
    assert_eq!(latest.config.checkpoint_id.as_deref(), Some("0002"));
    assert!(latest.pending_writes.is_empty());

    let first = saver
        .get_tuple(&base_config().with_checkpoint_id("0001"))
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
            .get_tuple(&base_config().with_checkpoint_id("missing"))
            .await
            .expect("lookup missing")
            .is_none()
    );
    assert!(
        saver
            .get_tuple(&RunnableConfig::new())
            .await
            .expect("lookup missing thread")
            .is_none()
    );
}

#[tokio::test]
async fn memory_saver_list_orders_and_filters() {
    let saver = MemorySaver::new();
    let base = base_config();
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

#[tokio::test]
async fn memory_saver_isolates_namespaces_and_lists_scopes() {
    let saver = MemorySaver::new();
    let root = base_config();
    let sub_config = base_config().with_checkpoint_ns("sub");

    let root_put = put_simple(&saver, &root, "r1").await;
    assert_eq!(root_put.checkpoint_ns, None);
    assert_eq!(root_put.checkpoint_id.as_deref(), Some("r1"));

    let sub_put = put_simple(&saver, &sub_config, "s1").await;
    assert_eq!(sub_put.checkpoint_ns.as_deref(), Some("sub"));
    assert_eq!(sub_put.checkpoint_id.as_deref(), Some("s1"));

    let child_config = sub_config.clone().with_checkpoint_id("s1");
    let child_put = put_simple(&saver, &child_config, "s2").await;
    assert_eq!(child_put.checkpoint_ns.as_deref(), Some("sub"));
    assert_eq!(child_put.checkpoint_id.as_deref(), Some("s2"));

    let other_thread = RunnableConfig::new().with_thread_id("thread-2");
    put_simple(&saver, &other_thread, "r2").await;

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
    assert_eq!(sub_latest.config.checkpoint_ns.as_deref(), Some("sub"));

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

    let all_scopes = saver
        .list(&RunnableConfig::new(), ListOpts::new())
        .await
        .expect("list all scopes");
    assert_eq!(joined_ids(&all_scopes), "r1,s2,s1,r2");

    let only_sub = saver
        .list(
            &RunnableConfig::new().with_checkpoint_ns("sub"),
            ListOpts::new(),
        )
        .await
        .expect("list only sub");
    assert_eq!(joined_ids(&only_sub), "s2,s1");

    let only_thread_two = saver
        .list(&other_thread, ListOpts::new())
        .await
        .expect("list thread two");
    assert_eq!(joined_ids(&only_thread_two), "r2");
}

#[tokio::test]
async fn memory_saver_replays_pending_writes_idempotently() {
    let saver = MemorySaver::new();
    let base = base_config();
    let first_config = put_simple(&saver, &base, "c1").await;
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

    put_simple(&saver, &base, "c2").await;
    let other = saver
        .get_tuple(&base.clone().with_checkpoint_id("c2"))
        .await
        .expect("get other checkpoint")
        .expect("other checkpoint exists");
    assert!(other.pending_writes.is_empty());
}

#[tokio::test]
async fn memory_saver_persists_erased_channel_checkpoint() {
    let saver = MemorySaver::new();
    let mut channel = ErasedChannel::new(LastValue::<i64>::new());
    channel
        .update(&[json!(41)])
        .expect("apply first channel update");
    channel
        .update(&[json!(42)])
        .expect("apply second channel update");
    let channel_state = channel.checkpoint().expect("channel checkpoint");
    assert_eq!(channel_state.get("state"), Some(&json!("value")));

    let mut values = BTreeMap::new();
    values.insert("counter".to_owned(), channel_state);
    let mut versions = BTreeMap::new();
    versions.insert("counter".to_owned(), 1);
    let checkpoint = Checkpoint::new(values, versions.clone()).with_id("ckpt-channel");
    let config = base_config();
    saver
        .put(
            &config,
            checkpoint,
            CheckpointMetadata::new().with_source(CheckpointSource::Update),
            versions,
        )
        .await
        .expect("put channel checkpoint");

    let tuple = saver
        .get_tuple(&config)
        .await
        .expect("get channel checkpoint")
        .expect("channel checkpoint exists");
    let stored_state = tuple
        .checkpoint
        .channel_values
        .get("counter")
        .expect("counter value")
        .clone();
    let restored = channel.restore(stored_state).expect("restore channel");
    assert_eq!(restored.get().expect("restored value"), json!(42));
}

#[tokio::test]
async fn memory_saver_validates_config_and_generates_ids() {
    let saver = MemorySaver::new();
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
    let config = base_config();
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Note {
    text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Other {
    count: u32,
}

#[test]
fn json_serializer_registers_types_and_rejects_unknown_tags() {
    let mut serializer = JsonSerializer::new();
    assert_eq!(serializer.tag_for::<Value>(), DEFAULT_TYPE_TAG);
    let (tag, bytes) = serializer
        .dumps_typed(&json!({"a": [1, 2]}))
        .expect("serialize default type");
    assert_eq!(tag, DEFAULT_TYPE_TAG);
    let decoded: Value = serializer
        .loads_typed(&(tag, bytes))
        .expect("deserialize default type");
    assert_eq!(decoded, json!({"a": [1, 2]}));

    serializer
        .register::<Note>("note")
        .expect("register custom type");
    assert_eq!(serializer.tag_for::<Note>(), "note");
    let note = Note {
        text: "hello".to_owned(),
    };
    let typed = serializer.dumps_typed(&note).expect("serialize note");
    assert_eq!(typed.0, "note");
    let loaded: Note = serializer.loads_typed(&typed).expect("deserialize note");
    assert_eq!(loaded, note);

    let unknown = serializer
        .loads_typed::<Note>(&("mystery".to_owned(), b"{}".to_vec()))
        .expect_err("unknown tag must fail");
    assert_eq!(unknown.error_code(), ErrorCode::Serialization);
    assert!(matches!(unknown, GraphError::Serialization(_)));
    assert!(unknown.to_string().contains("unknown type tag"));

    let mismatch = serializer
        .loads_typed::<Value>(&("note".to_owned(), b"{}".to_vec()))
        .expect_err("tag mismatch must fail");
    assert!(mismatch.to_string().contains("type tag mismatch"));

    let default_to_custom = serializer
        .loads_typed::<Note>(&(DEFAULT_TYPE_TAG.to_owned(), br#"{"text":"x"}"#.to_vec()))
        .expect_err("default tag for registered type must mismatch");
    assert!(default_to_custom.to_string().contains("type tag mismatch"));

    let malformed = serializer
        .loads_typed::<Value>(&(DEFAULT_TYPE_TAG.to_owned(), b"not json".to_vec()))
        .expect_err("malformed json must fail");
    assert!(malformed.to_string().contains("failed to deserialize"));

    assert!(serializer.register::<Note>("note").is_ok());
    let reserved = serializer
        .register::<Other>("json")
        .expect_err("default tag is reserved");
    assert!(reserved.to_string().contains("invalid type tag"));
    let empty = serializer
        .register::<Other>("")
        .expect_err("empty tag is invalid");
    assert!(empty.to_string().contains("invalid type tag"));
    let taken = serializer
        .register::<Other>("note")
        .expect_err("tag already owned");
    assert!(taken.to_string().contains("already registered"));
    let re_tagged = serializer
        .register::<Note>("another-note")
        .expect_err("type already registered");
    assert!(re_tagged.to_string().contains("already registered"));
}
