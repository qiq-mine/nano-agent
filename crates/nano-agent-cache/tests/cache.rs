use std::time::Duration;

use nano_agent_cache::{Cache, MemoryCache, hash_key};
use serde_json::json;

fn ns(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

#[tokio::test]
async fn put_get_overwrite_and_delete() {
    let cache = MemoryCache::new();
    let first = ns(&["nodes", "compute"]);
    let second = ns(&["nodes", "other"]);
    let key = hash_key(&json!({ "value": 2 })).expect("hash key");

    assert_eq!(cache.get(&first, &key).await.expect("miss"), None);
    cache
        .put(&first, &key, json!({ "result": 4 }), None)
        .await
        .expect("put");
    assert_eq!(
        cache.get(&first, &key).await.expect("hit"),
        Some(json!({ "result": 4 }))
    );
    assert_eq!(
        cache.get(&second, &key).await.expect("namespace miss"),
        None
    );

    cache
        .put(&first, &key, json!({ "result": 8 }), None)
        .await
        .expect("overwrite");
    assert_eq!(
        cache.get(&first, &key).await.expect("overwritten"),
        Some(json!({ "result": 8 }))
    );

    cache.delete(&first, &key).await.expect("delete");
    assert_eq!(cache.get(&first, &key).await.expect("deleted"), None);
    cache
        .delete(&first, &key)
        .await
        .expect("deleting missing is ok");
}

#[tokio::test]
async fn ttl_expires_entries() {
    let cache = MemoryCache::new();
    let namespace = ns(&["nodes", "ttl"]);
    cache
        .put(
            &namespace,
            "key",
            json!("cached"),
            Some(Duration::from_millis(20)),
        )
        .await
        .expect("put ttl");
    assert_eq!(
        cache.get(&namespace, "key").await.expect("before expiry"),
        Some(json!("cached"))
    );
    tokio::time::sleep(Duration::from_millis(45)).await;
    assert_eq!(
        cache.get(&namespace, "key").await.expect("after expiry"),
        None
    );

    cache
        .put(&namespace, "key", json!("zero"), Some(Duration::ZERO))
        .await
        .expect("put zero ttl");
    assert_eq!(cache.get(&namespace, "key").await.expect("zero ttl"), None);

    cache
        .put(&namespace, "persistent", json!("kept"), None)
        .await
        .expect("put persistent");
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(
        cache.get(&namespace, "persistent").await.expect("kept"),
        Some(json!("kept"))
    );
}

#[test]
fn hash_key_is_stable_and_content_sensitive() {
    let left = hash_key(&json!({ "a": 1, "b": [true, null] })).expect("hash left");
    let right = hash_key(&json!({ "b": [true, null], "a": 1 })).expect("hash right");
    let other = hash_key(&json!({ "a": 2, "b": [true, null] })).expect("hash other");
    assert_eq!(left, right);
    assert_ne!(left, other);
    assert_eq!(left.len(), 32);
    assert!(left.chars().all(|ch| ch.is_ascii_hexdigit()));
}
