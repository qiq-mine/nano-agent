use std::sync::atomic::{AtomicU64, Ordering};

use nano_checkpoint::JsonSerializer;
use nano_checkpoint::conformance;
use nano_checkpoint_postgres::{PostgresSaver, SCHEMA_VERSION};
use tokio_postgres::NoTls;

const DEFAULT_URL: &str = "postgresql://postgres:postgres@127.0.0.1:5432/postgres";

fn unique_prefix(label: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "postgres-{label}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

async fn connect_or_skip() -> Option<(String, PostgresSaver)> {
    let explicit = std::env::var("NANO_AGENT_TEST_POSTGRES_URL").ok();
    let url = explicit.clone().unwrap_or_else(|| DEFAULT_URL.to_owned());
    match PostgresSaver::connect(&url).await {
        Ok(saver) => Some((url, saver)),
        Err(error) => {
            if explicit.is_some() {
                panic!("failed to connect to configured postgres url: {error}");
            }
            eprintln!("skipping postgres checkpoint tests: {error}");
            None
        }
    }
}

#[tokio::test]
async fn postgres_saver_passes_conformance_suite() {
    let Some((_url, saver)) = connect_or_skip().await else {
        return;
    };
    assert_eq!(
        saver.schema_version().await.expect("schema version"),
        SCHEMA_VERSION
    );
    conformance::run_all(&saver, &unique_prefix("suite")).await;
}

#[tokio::test]
async fn postgres_saver_migrates_and_exposes_schema() {
    let Some((url, _saver)) = connect_or_skip().await else {
        return;
    };

    let (first, second) = tokio::join!(PostgresSaver::connect(&url), PostgresSaver::connect(&url));
    let first = first.expect("connect first postgres saver");
    let second = second.expect("connect second postgres saver");
    assert_eq!(
        first.schema_version().await.expect("first schema version"),
        SCHEMA_VERSION
    );
    assert_eq!(
        second
            .schema_version()
            .await
            .expect("second schema version"),
        SCHEMA_VERSION
    );
    assert_eq!(
        PostgresSaver::<JsonSerializer>::latest_schema_version(),
        SCHEMA_VERSION
    );

    let (client, connection) = tokio_postgres::connect(&url, NoTls)
        .await
        .expect("connect raw postgres client");
    let driver = tokio::spawn(async move {
        let _ = connection.await;
    });
    let rows = client
        .query(
            "SELECT table_name FROM information_schema.tables
             WHERE table_schema = current_schema()
               AND table_name LIKE 'nano_agent_checkpoint%'
             ORDER BY table_name",
            &[],
        )
        .await
        .expect("query checkpoint tables");
    let tables = rows
        .iter()
        .map(|row| row.get::<_, String>(0))
        .collect::<Vec<_>>();
    assert_eq!(
        tables,
        vec![
            "nano_agent_checkpoint_blobs".to_owned(),
            "nano_agent_checkpoint_migrations".to_owned(),
            "nano_agent_checkpoint_writes".to_owned(),
            "nano_agent_checkpoints".to_owned(),
        ]
    );
    let leftover = client
        .query(
            "SELECT table_name FROM information_schema.tables
             WHERE table_schema = current_schema()
               AND table_name LIKE 'nano_harness_%'",
            &[],
        )
        .await
        .expect("query leftover nano_harness tables");
    assert!(leftover.is_empty());

    let columns = client
        .query(
            "SELECT column_name FROM information_schema.columns
             WHERE table_schema = current_schema()
               AND table_name = 'nano_agent_checkpoints'
             ORDER BY ordinal_position",
            &[],
        )
        .await
        .expect("query checkpoint columns");
    let columns = columns
        .iter()
        .map(|row| row.get::<_, String>(0))
        .collect::<Vec<_>>();
    assert_eq!(
        columns,
        vec![
            "thread_id",
            "checkpoint_ns",
            "checkpoint_id",
            "parent_checkpoint_id",
            "type_tag",
            "checkpoint",
            "metadata_type_tag",
            "metadata",
            "created_at",
        ]
    );

    let migrations = client
        .query_one("SELECT COUNT(*) FROM nano_agent_checkpoint_migrations", &[])
        .await
        .expect("count migrations");
    let count: i64 = migrations.get(0);
    assert_eq!(count, 1);

    drop(client);
    driver.await.expect("join postgres connection driver");
}
