mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use nano_checkpoint::{
    Checkpoint, CheckpointMetadata, CheckpointSaver, JsonSerializer, Serializer,
};
use nano_checkpoint_postgres::{PostgresSaver, SCHEMA_VERSION as CHECKPOINT_SCHEMA_VERSION};
use nano_runtime::execution_store_postgres::SCHEMA_VERSION as EXECUTION_SCHEMA_VERSION;
use nano_runtime::{ExecutionStore, Grant, GrantScope, PostgresExecutionStore};
use nano_types::RunnableConfig;
use support::{BackendHandle, CommitBackend};
use tokio_postgres::{Client, NoTls};

const DEFAULT_URL: &str = "postgresql://postgres:postgres@127.0.0.1:5432/postgres";

static IDS: AtomicU64 = AtomicU64::new(0);

struct PostgresBackend {
    url: String,
}

struct PostgresToken {
    base_url: String,
    schema: String,
    scoped_url: String,
    session_id: String,
}

fn unique_suffix(label: &str) -> String {
    let id = IDS.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    format!("{label}_{}_{nanos}_{id}", std::process::id())
}

fn scoped_url(base_url: &str, schema: &str) -> String {
    let separator = if base_url.contains('?') { '&' } else { '?' };
    format!("{base_url}{separator}options=-csearch_path%3D{schema}")
}

async fn raw_client(url: &str) -> Client {
    let (client, connection) = tokio_postgres::connect(url, NoTls)
        .await
        .expect("connect postgres");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

async fn backend_or_skip() -> Option<PostgresBackend> {
    let explicit = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok();
    let url = explicit.clone().unwrap_or_else(|| DEFAULT_URL.to_owned());
    match tokio_postgres::connect(&url, NoTls).await {
        Ok((client, connection)) => {
            tokio::spawn(async move {
                let _ = connection.await;
            });
            drop(client);
            Some(PostgresBackend { url })
        }
        Err(error) => {
            if explicit.is_some() {
                panic!("failed to connect to configured postgres url: {error}");
            }
            eprintln!("skipping postgres commit path tests: {error}");
            None
        }
    }
}

impl PostgresBackend {
    async fn create_empty_scope(&self, label: &str) -> (String, String) {
        let schema = format!("nano_rt_{}", unique_suffix(label));
        let admin = raw_client(&self.url).await;
        admin
            .batch_execute(&format!("CREATE SCHEMA \"{schema}\""))
            .await
            .expect("create test schema");
        let url = scoped_url(&self.url, &schema);
        (schema, url)
    }

    async fn drop_scope(&self, schema: &str) {
        let admin = raw_client(&self.url).await;
        let _ = admin
            .batch_execute(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
            .await;
    }
}

#[async_trait]
impl CommitBackend for PostgresBackend {
    type Token = PostgresToken;

    async fn open(&self, label: &str) -> (BackendHandle, Self::Token) {
        let (schema, url) = self.create_empty_scope(label).await;
        let session_id = format!("pg-{}", unique_suffix(label));
        let store = Arc::new(
            PostgresExecutionStore::connect(&url)
                .await
                .expect("connect execution store"),
        );
        let reader = Arc::new(PostgresSaver::connect(&url).await.expect("connect saver"));
        (
            BackendHandle {
                session_id: session_id.clone(),
                store: store as Arc<dyn ExecutionStore>,
                reader,
            },
            PostgresToken {
                base_url: self.url.clone(),
                schema,
                scoped_url: url,
                session_id,
            },
        )
    }

    async fn reopen(&self, token: &Self::Token) -> BackendHandle {
        let store = Arc::new(
            PostgresExecutionStore::connect(&token.scoped_url)
                .await
                .expect("reopen execution store"),
        );
        let reader = Arc::new(
            PostgresSaver::connect(&token.scoped_url)
                .await
                .expect("reopen saver"),
        );
        BackendHandle {
            session_id: token.session_id.clone(),
            store: store as Arc<dyn ExecutionStore>,
            reader,
        }
    }

    async fn cleanup(&self, token: &Self::Token) {
        let backend = PostgresBackend {
            url: token.base_url.clone(),
        };
        backend.drop_scope(&token.schema).await;
    }
}

#[tokio::test]
async fn real_execution_checkpoint_goes_through_execution_store() {
    let Some(backend) = backend_or_skip().await else {
        return;
    };
    support::real_execution_checkpoint_goes_through_execution_store(&backend).await;
}

#[tokio::test]
async fn mixed_batch_commits_and_rolls_back_atomically() {
    let Some(backend) = backend_or_skip().await else {
        return;
    };
    support::mixed_batch_commits_and_rolls_back_atomically(&backend).await;
}

#[tokio::test]
async fn fault_before_checkpoint_commit_recovers_without_rerunning_tool() {
    let Some(backend) = backend_or_skip().await else {
        return;
    };
    support::fault_before_checkpoint_commit_recovers_without_rerunning_tool(&backend).await;
}

#[tokio::test]
async fn fault_after_checkpoint_commit_resolves_committed_and_succeeds() {
    let Some(backend) = backend_or_skip().await else {
        return;
    };
    support::fault_after_checkpoint_commit_resolves_committed_and_succeeds(&backend).await;
}

#[tokio::test]
async fn unknown_without_durable_checkpoint_fails_closed() {
    let Some(backend) = backend_or_skip().await else {
        return;
    };
    support::unknown_without_durable_checkpoint_fails_closed(&backend).await;
}

#[tokio::test]
async fn execution_store_upgrades_unversioned_nano_agent_schema() {
    let Some(backend) = backend_or_skip().await else {
        return;
    };
    let (schema, url) = backend.create_empty_scope("old_agent").await;
    let client = raw_client(&url).await;
    client
        .batch_execute(
            "CREATE TABLE nano_agent_grants (
                grant_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                payload TEXT NOT NULL
            );
            CREATE INDEX nano_agent_grants_session ON nano_agent_grants (session_id);",
        )
        .await
        .expect("create old schema");
    let grant = Grant {
        grant_id: "legacy-grant".into(),
        session_id: "legacy-session".into(),
        tool_name: "count_read".into(),
        args_hash: None,
        scope: GrantScope::default(),
        created_at_ms: 100,
        expires_at_ms: 10_000,
        revoked_at_ms: None,
        created_by: nano_runtime::Principal::default(),
        source_approval_id: None,
        source_execution_id: None,
    };
    let payload = serde_json::to_string(&grant).expect("serialize grant");
    client
        .execute(
            "INSERT INTO nano_agent_grants (grant_id, session_id, tool_name, payload)
             VALUES ($1, $2, $3, $4)",
            &[
                &grant.grant_id,
                &grant.session_id,
                &grant.tool_name,
                &payload,
            ],
        )
        .await
        .expect("insert old grant");

    let store = PostgresExecutionStore::connect(&url)
        .await
        .expect("upgrade old schema");
    assert_eq!(
        store.schema_version().await.expect("schema version"),
        EXECUTION_SCHEMA_VERSION
    );
    let preserved = store
        .get_grant("legacy-grant")
        .await
        .expect("read preserved grant")
        .expect("grant survived migration");
    assert_eq!(preserved.session_id, "legacy-session");
    assert_eq!(preserved.tool_name, "count_read");

    let tables = client
        .query(
            "SELECT table_name FROM information_schema.tables
             WHERE table_schema = current_schema()
               AND table_name LIKE 'nano_agent_%'
             ORDER BY table_name",
            &[],
        )
        .await
        .expect("list tables");
    let tables: Vec<String> = tables.iter().map(|row| row.get(0)).collect();
    for expected in [
        "nano_agent_execution_migrations",
        "nano_agent_grants",
        "nano_agent_pending_interactions",
        "nano_agent_tool_executions",
        "nano_agent_checkpoints",
        "nano_agent_audit_events",
        "nano_agent_skills",
    ] {
        assert!(
            tables.iter().any(|table| table == expected),
            "missing table {expected} in {tables:?}"
        );
    }
    let migration_count: i64 = client
        .query_one("SELECT COUNT(*) FROM nano_agent_execution_migrations", &[])
        .await
        .expect("count migrations")
        .get(0);
    assert_eq!(migration_count, 1);
    drop(client);
    backend.drop_scope(&schema).await;
}

#[tokio::test]
async fn execution_store_migrates_legacy_nano_harness_tables() {
    let Some(backend) = backend_or_skip().await else {
        return;
    };
    let (schema, url) = backend.create_empty_scope("legacy_name").await;
    let client = raw_client(&url).await;
    client
        .batch_execute(
            "CREATE TABLE nano_harness_grants (
                grant_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                payload TEXT NOT NULL
            );
            CREATE INDEX nano_harness_grants_session ON nano_harness_grants (session_id);
            CREATE TABLE nano_harness_checkpoints (
                thread_id TEXT NOT NULL,
                checkpoint_ns TEXT NOT NULL,
                checkpoint_id TEXT NOT NULL,
                parent_checkpoint_id TEXT,
                type_tag TEXT NOT NULL,
                checkpoint BYTEA NOT NULL,
                metadata_type_tag TEXT NOT NULL,
                metadata BYTEA NOT NULL,
                created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id)
            );
            CREATE TABLE nano_harness_checkpoint_blobs (
                thread_id TEXT NOT NULL,
                checkpoint_ns TEXT NOT NULL,
                channel TEXT NOT NULL,
                version BIGINT NOT NULL,
                type_tag TEXT,
                value BYTEA,
                PRIMARY KEY (thread_id, checkpoint_ns, channel, version)
            );
            CREATE TABLE nano_harness_checkpoint_writes (
                thread_id TEXT NOT NULL,
                checkpoint_ns TEXT NOT NULL,
                checkpoint_id TEXT NOT NULL,
                task_id TEXT NOT NULL,
                idx INTEGER NOT NULL,
                channel TEXT NOT NULL,
                type_tag TEXT NOT NULL,
                value BYTEA NOT NULL,
                PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id, task_id, idx)
            );
            CREATE TABLE nano_harness_checkpoint_migrations (
                version INTEGER PRIMARY KEY,
                applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
            );
            INSERT INTO nano_harness_checkpoint_migrations (version) VALUES (1);",
        )
        .await
        .expect("create legacy schema");
    let grant = Grant {
        grant_id: "legacy-harness-grant".into(),
        session_id: "legacy-harness-session".into(),
        tool_name: "count_read".into(),
        args_hash: None,
        scope: GrantScope::default(),
        created_at_ms: 100,
        expires_at_ms: 10_000,
        revoked_at_ms: None,
        created_by: nano_runtime::Principal::default(),
        source_approval_id: None,
        source_execution_id: None,
    };
    let grant_payload = serde_json::to_string(&grant).expect("serialize grant");
    client
        .execute(
            "INSERT INTO nano_harness_grants (grant_id, session_id, tool_name, payload)
             VALUES ($1, $2, $3, $4)",
            &[
                &grant.grant_id,
                &grant.session_id,
                &grant.tool_name,
                &grant_payload,
            ],
        )
        .await
        .expect("insert legacy grant");
    let serializer = JsonSerializer::new();
    let checkpoint = Checkpoint::empty().with_id("legacy-cp");
    let (checkpoint_tag, checkpoint_bytes) = serializer
        .dumps_typed(&checkpoint)
        .expect("serialize legacy checkpoint");
    let metadata = CheckpointMetadata::new();
    let (metadata_tag, metadata_bytes) = serializer
        .dumps_typed(&metadata)
        .expect("serialize legacy metadata");
    client
        .execute(
            "INSERT INTO nano_harness_checkpoints (
                thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id,
                type_tag, checkpoint, metadata_type_tag, metadata
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            &[
                &"legacy-harness-thread".to_owned(),
                &"".to_owned(),
                &"legacy-cp".to_owned(),
                &None::<String>,
                &checkpoint_tag,
                &checkpoint_bytes,
                &metadata_tag,
                &metadata_bytes,
            ],
        )
        .await
        .expect("insert legacy checkpoint");

    let store = PostgresExecutionStore::connect(&url)
        .await
        .expect("migrate legacy execution schema");
    assert_eq!(
        store
            .get_grant("legacy-harness-grant")
            .await
            .expect("read grant")
            .expect("grant preserved")
            .tool_name,
        "count_read"
    );
    let legacy_tables: i64 = client
        .query_one(
            "SELECT COUNT(*) FROM information_schema.tables
             WHERE table_schema = current_schema()
               AND table_name LIKE 'nano_harness_%'",
            &[],
        )
        .await
        .expect("count legacy tables")
        .get(0);
    assert_eq!(legacy_tables, 0);

    let saver = PostgresSaver::connect(&url)
        .await
        .expect("checkpoint saver accepts renamed legacy tables");
    assert_eq!(
        saver
            .schema_version()
            .await
            .expect("checkpoint schema version"),
        CHECKPOINT_SCHEMA_VERSION
    );
    let config = RunnableConfig::new().with_thread_id("legacy-harness-thread");
    let tuple = saver
        .get_tuple(&config)
        .await
        .expect("read legacy checkpoint")
        .expect("legacy checkpoint preserved");
    assert_eq!(tuple.checkpoint.id, "legacy-cp");
    drop(client);
    backend.drop_scope(&schema).await;
}

#[tokio::test]
async fn execution_store_rejects_conflicting_legacy_and_current_tables() {
    let Some(backend) = backend_or_skip().await else {
        return;
    };
    let (schema, url) = backend.create_empty_scope("legacy_conflict").await;
    let client = raw_client(&url).await;
    client
        .batch_execute(
            "CREATE TABLE nano_harness_grants (
                grant_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                payload TEXT NOT NULL
            );
            CREATE TABLE nano_agent_grants (
                grant_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                payload TEXT NOT NULL
            );",
        )
        .await
        .expect("create conflicting schema");
    let error = match PostgresExecutionStore::connect(&url).await {
        Ok(_) => panic!("conflicting schemas must fail closed"),
        Err(error) => error,
    };
    let message = error.to_string();
    assert!(message.contains("both legacy table"), "{message}");
    assert!(
        message.contains("resolve the conflict manually"),
        "{message}"
    );
    drop(client);
    backend.drop_scope(&schema).await;
}

#[tokio::test]
async fn execution_store_migration_is_idempotent_and_serializes_concurrent_connects() {
    let Some(backend) = backend_or_skip().await else {
        return;
    };
    let (schema, url) = backend.create_empty_scope("concurrent_migrate").await;
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let url = url.clone();
        tasks.push(tokio::spawn(async move {
            let store = PostgresExecutionStore::connect(&url).await?;
            store.schema_version().await
        }));
    }
    for task in tasks {
        let version = task
            .await
            .expect("join migration task")
            .expect("concurrent connect");
        assert_eq!(version, EXECUTION_SCHEMA_VERSION);
    }
    let store = PostgresExecutionStore::connect(&url)
        .await
        .expect("reconnect after migration");
    assert_eq!(
        store.schema_version().await.expect("schema version"),
        EXECUTION_SCHEMA_VERSION
    );
    assert_eq!(
        store
            .list_grants("no-session")
            .await
            .expect("read migrated tables")
            .len(),
        0
    );

    let client = raw_client(&url).await;
    let migration_count: i64 = client
        .query_one("SELECT COUNT(*) FROM nano_agent_execution_migrations", &[])
        .await
        .expect("count migrations")
        .get(0);
    assert_eq!(migration_count, 1);
    drop(client);
    backend.drop_scope(&schema).await;
}

#[tokio::test]
async fn execution_store_rejects_newer_schema_version() {
    let Some(backend) = backend_or_skip().await else {
        return;
    };
    let (schema, url) = backend.create_empty_scope("newer_schema").await;
    let client = raw_client(&url).await;
    client
        .batch_execute(
            "CREATE TABLE nano_agent_execution_migrations (
                version INTEGER PRIMARY KEY,
                applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
            );
            INSERT INTO nano_agent_execution_migrations (version) VALUES (999);",
        )
        .await
        .expect("seed newer schema version");
    let error = match PostgresExecutionStore::connect(&url).await {
        Ok(_) => panic!("newer schema version must be rejected"),
        Err(error) => error,
    };
    let message = error.to_string();
    assert!(message.contains("newer than supported"), "{message}");
    drop(client);
    backend.drop_scope(&schema).await;
}
