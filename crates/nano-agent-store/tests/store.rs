use std::collections::BTreeMap;
use std::time::Duration;

use nano_agent_store::{MemoryStore, Store, StoreItem, StoreQuery};
use serde_json::json;

fn ns(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

#[tokio::test]
async fn put_get_delete_and_namespace_isolation() {
    let store = MemoryStore::new();
    let alice = ns(&["users", "alice"]);
    let bob = ns(&["users", "bob"]);

    assert_eq!(store.get(&alice, "profile").await.expect("get"), None);

    store
        .put(&alice, "profile", json!({ "name": "Alice" }), None)
        .await
        .expect("put");
    store
        .put(&bob, "profile", json!({ "name": "Bob" }), None)
        .await
        .expect("put");
    assert_eq!(
        store.get(&alice, "profile").await.expect("get"),
        Some(json!({ "name": "Alice" }))
    );
    assert_eq!(
        store.get(&bob, "profile").await.expect("get"),
        Some(json!({ "name": "Bob" }))
    );

    store
        .put(&alice, "profile", json!({ "name": "Alice v2" }), None)
        .await
        .expect("overwrite");
    assert_eq!(
        store.get(&alice, "profile").await.expect("get"),
        Some(json!({ "name": "Alice v2" }))
    );

    store.delete(&alice, "profile").await.expect("delete");
    assert_eq!(store.get(&alice, "profile").await.expect("get"), None);
    assert_eq!(
        store.get(&bob, "profile").await.expect("get"),
        Some(json!({ "name": "Bob" }))
    );
}

#[tokio::test]
async fn search_filters_by_namespace_prefix_and_fields() {
    let store = MemoryStore::new();
    let users = ns(&["users"]);
    let alice = ns(&["users", "alice"]);
    let bob = ns(&["users", "bob"]);
    let settings = ns(&["settings"]);

    store
        .put(
            &alice,
            "profile",
            json!({ "name": "Alice", "role": "admin" }),
            None,
        )
        .await
        .expect("put");
    store
        .put(
            &alice,
            "prefs",
            json!({ "name": "Alice", "role": "viewer" }),
            None,
        )
        .await
        .expect("put");
    store
        .put(
            &bob,
            "profile",
            json!({ "name": "Bob", "role": "admin" }),
            None,
        )
        .await
        .expect("put");
    store
        .put(&settings, "theme", json!({ "role": "admin" }), None)
        .await
        .expect("put");

    let all = store
        .search(&users, StoreQuery::new())
        .await
        .expect("search all");
    assert_eq!(all.len(), 3);
    assert_eq!(
        all,
        vec![
            StoreItem {
                namespace: alice.clone(),
                key: "prefs".to_owned(),
                value: json!({ "name": "Alice", "role": "viewer" }),
            },
            StoreItem {
                namespace: alice.clone(),
                key: "profile".to_owned(),
                value: json!({ "name": "Alice", "role": "admin" }),
            },
            StoreItem {
                namespace: bob.clone(),
                key: "profile".to_owned(),
                value: json!({ "name": "Bob", "role": "admin" }),
            },
        ]
    );

    let admins = store
        .search(
            &users,
            StoreQuery::new().with_filter(BTreeMap::from([("role".to_owned(), json!("admin"))])),
        )
        .await
        .expect("search admins");
    assert_eq!(admins.len(), 2);
    assert_eq!(admins[0].namespace, alice);
    assert_eq!(admins[1].namespace, bob);

    let paged = store
        .search(&users, StoreQuery::new().with_offset(1).with_limit(1))
        .await
        .expect("search paged");
    assert_eq!(paged.len(), 1);
    assert_eq!(paged[0].key, "profile");
    assert_eq!(paged[0].value["name"], json!("Alice"));
}

#[tokio::test]
async fn list_namespaces_returns_sorted_distinct_prefix_matches() {
    let store = MemoryStore::new();
    let alice = ns(&["users", "alice"]);
    let bob = ns(&["users", "bob"]);
    let settings = ns(&["settings"]);

    assert!(
        store
            .list_namespaces(&[])
            .await
            .expect("empty namespaces")
            .is_empty()
    );

    store
        .put(&alice, "profile", json!({ "name": "Alice" }), None)
        .await
        .expect("put");
    store
        .put(&alice, "prefs", json!({ "theme": "dark" }), None)
        .await
        .expect("put");
    store
        .put(&bob, "profile", json!({ "name": "Bob" }), None)
        .await
        .expect("put");
    store
        .put(&settings, "theme", json!({ "theme": "light" }), None)
        .await
        .expect("put");

    assert_eq!(
        store.list_namespaces(&[]).await.expect("all namespaces"),
        vec![settings.clone(), alice.clone(), bob.clone()]
    );
    assert_eq!(
        store
            .list_namespaces(&ns(&["users"]))
            .await
            .expect("user namespaces"),
        vec![alice.clone(), bob.clone()]
    );

    store.delete(&bob, "profile").await.expect("delete");
    assert_eq!(
        store
            .list_namespaces(&ns(&["users"]))
            .await
            .expect("remaining user namespaces"),
        vec![alice.clone()]
    );

    store.delete(&alice, "profile").await.expect("delete");
    store.delete(&alice, "prefs").await.expect("delete");
    assert_eq!(
        store
            .list_namespaces(&ns(&["users"]))
            .await
            .expect("no user namespaces"),
        Vec::<Vec<String>>::new()
    );
}

#[tokio::test]
async fn ttl_expires_entries_across_get_search_and_namespaces() {
    let store = MemoryStore::new();
    let session = ns(&["sessions", "s1"]);
    let ttl = Some(Duration::from_millis(20));

    store
        .put(&session, "token", json!("secret"), ttl)
        .await
        .expect("put ttl");
    assert_eq!(
        store
            .get(&session, "token")
            .await
            .expect("get before expiry"),
        Some(json!("secret"))
    );

    tokio::time::sleep(Duration::from_millis(45)).await;
    assert_eq!(
        store
            .get(&session, "token")
            .await
            .expect("get after expiry"),
        None
    );
    assert!(
        store
            .search(&ns(&["sessions"]), StoreQuery::new())
            .await
            .expect("search after expiry")
            .is_empty()
    );
    assert!(
        store
            .list_namespaces(&[session[0].clone()])
            .await
            .expect("namespaces after expiry")
            .is_empty()
    );
    assert!(
        store
            .list_namespaces(&[])
            .await
            .expect("all namespaces after expiry")
            .is_empty()
    );

    store
        .put(&session, "token", json!("fresh"), None)
        .await
        .expect("put persistent");
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(
        store.get(&session, "token").await.expect("persistent get"),
        Some(json!("fresh"))
    );
}
