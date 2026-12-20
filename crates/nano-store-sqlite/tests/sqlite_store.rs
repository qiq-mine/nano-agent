use std::collections::BTreeMap;
use std::time::Duration;

use nano_store::{Store, StoreQuery};
use nano_store_sqlite::SqliteStore;
use serde_json::json;

fn ns(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

#[tokio::test]
async fn sqlite_store_crud_prefix_filter_pagination() {
    let store = SqliteStore::open_in_memory().expect("open");
    let alice = ns(&["users", "alice"]);
    let bob = ns(&["users", "bob"]);
    store
        .put(&alice, "profile", json!({ "role": "admin" }), None)
        .await
        .expect("put");
    store
        .put(&bob, "profile", json!({ "role": "viewer" }), None)
        .await
        .expect("put");
    assert_eq!(
        store.get(&alice, "profile").await.expect("get"),
        Some(json!({ "role": "admin" }))
    );
    let admins = store
        .search(
            &ns(&["users"]),
            StoreQuery::new().with_filter(BTreeMap::from([("role".into(), json!("admin"))])),
        )
        .await
        .expect("search");
    assert_eq!(admins.len(), 1);
    let paged = store
        .search(
            &ns(&["users"]),
            StoreQuery::new().with_offset(1).with_limit(1),
        )
        .await
        .expect("page");
    assert_eq!(paged.len(), 1);
    store.delete(&alice, "profile").await.expect("delete");
    assert_eq!(store.get(&alice, "profile").await.expect("gone"), None);
}

#[tokio::test]
async fn sqlite_store_ttl_expiration_hidden_from_queries() {
    let store = SqliteStore::open_in_memory().expect("open");
    let session = ns(&["sessions", "s1"]);
    store
        .put(
            &session,
            "token",
            json!("secret"),
            Some(Duration::from_millis(50)),
        )
        .await
        .expect("put");
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(store.get(&session, "token").await.expect("get"), None);
    assert!(
        store
            .search(&ns(&["sessions"]), StoreQuery::new())
            .await
            .expect("search")
            .is_empty()
    );
    assert!(
        store
            .list_namespaces(&ns(&["sessions"]))
            .await
            .expect("ns")
            .is_empty()
    );
}

#[tokio::test]
async fn sqlite_store_persists_across_reopen() {
    let path = std::env::temp_dir().join(format!(
        "nano-store-sqlite-{}.db",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    {
        let store = SqliteStore::open(&path).expect("open");
        store
            .put(&ns(&["app"]), "k", json!("v"), None)
            .await
            .expect("put");
    }
    let reopened = SqliteStore::open(&path).expect("reopen");
    assert_eq!(
        reopened.get(&ns(&["app"]), "k").await.expect("get"),
        Some(json!("v"))
    );
}
