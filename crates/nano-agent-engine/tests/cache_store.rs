use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use nano_agent_cache::{Cache, MemoryCache};
use nano_agent_channels::{ErasedChannel, LastValue};
use nano_agent_engine::{Engine, NodeContext, NodeError, NodeFn, NodeOutput, NodeResult, NodeSpec};
use nano_agent_store::{MemoryStore, Store};
use nano_agent_types::constants::{END, START};
use nano_agent_types::{CachePolicy, RunnableConfig};
use serde_json::{Value, json};

#[tokio::test]
async fn cache_policy_skips_repeated_node_execution() {
    let runs = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&runs);
    let cache: Arc<dyn Cache> = Arc::new(MemoryCache::new());
    let engine = Engine::builder()
        .add_channel("value", || ErasedChannel::new(LastValue::<i64>::new()))
        .add_node(
            NodeSpec::from_fn("double", move |ctx, _input| {
                counter.fetch_add(1, Ordering::SeqCst);
                let value = ctx.get("value").and_then(Value::as_i64).unwrap_or_default();
                Ok(NodeOutput::update("value", json!(value * 2)))
            })
            .with_cache(CachePolicy::new()),
        )
        .add_edge(START, "double")
        .add_edge("double", END)
        .with_cache(cache)
        .build()
        .expect("valid cached engine");

    let first = engine
        .invoke(json!({ "value": 3 }), &RunnableConfig::new())
        .await
        .expect("first run");
    assert_eq!(first["value"], json!(6));
    assert_eq!(runs.load(Ordering::SeqCst), 1);

    let second = engine
        .invoke(json!({ "value": 3 }), &RunnableConfig::new())
        .await
        .expect("second run");
    assert_eq!(second, first);
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "cached input must not enter the node function"
    );

    let other = engine
        .invoke(json!({ "value": 4 }), &RunnableConfig::new())
        .await
        .expect("different input");
    assert_eq!(other["value"], json!(8));
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn cache_policy_ttl_expires_entries() {
    let runs = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&runs);
    let cache: Arc<dyn Cache> = Arc::new(MemoryCache::new());
    let engine = Engine::builder()
        .add_channel("value", || ErasedChannel::new(LastValue::<i64>::new()))
        .add_node(
            NodeSpec::from_fn("stamp", move |_ctx, _input| {
                let run = counter.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(NodeOutput::update("value", json!(run)))
            })
            .with_cache(CachePolicy::with_ttl(0)),
        )
        .add_edge(START, "stamp")
        .add_edge("stamp", END)
        .with_cache(cache)
        .build()
        .expect("valid ttl engine");

    let first = engine
        .invoke(json!({ "value": 1 }), &RunnableConfig::new())
        .await
        .expect("first run");
    assert_eq!(first["value"], json!(1));
    let second = engine
        .invoke(json!({ "value": 1 }), &RunnableConfig::new())
        .await
        .expect("second run");
    assert_eq!(second["value"], json!(2));
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

struct StoreNode;

#[async_trait]
impl NodeFn for StoreNode {
    type State = Value;
    type Output = NodeOutput;

    async fn call(&self, ctx: &NodeContext, _input: Value) -> NodeResult<NodeOutput> {
        let store = ctx
            .store()
            .ok_or_else(|| NodeError::failed("store is not attached"))?;
        let namespace = vec!["shared".to_owned()];
        let action = ctx
            .state()
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let thread = ctx.config().thread_id.clone().unwrap_or_default();
        let output = match action {
            "write" => {
                store
                    .put(&namespace, "entry", json!({ "writer": thread }), None)
                    .await
                    .map_err(|error| NodeError::failed(error.to_string()))?;
                json!("written")
            }
            "read" => store
                .get(&namespace, "entry")
                .await
                .map_err(|error| NodeError::failed(error.to_string()))?
                .unwrap_or(Value::Null),
            other => return Err(NodeError::failed(format!("unknown action `{other}`"))),
        };
        Ok(NodeOutput::update("result", output))
    }
}

#[tokio::test]
async fn nodes_read_and_write_the_injected_store_across_threads() {
    let store: Arc<dyn Store> = Arc::new(MemoryStore::new());
    let engine = Engine::builder()
        .add_channel("action", || ErasedChannel::new(LastValue::<String>::new()))
        .add_channel("result", || ErasedChannel::new(LastValue::<Value>::new()))
        .add_node(NodeSpec::new("sync", StoreNode))
        .add_edge(START, "sync")
        .add_edge("sync", END)
        .with_store(Arc::clone(&store))
        .build()
        .expect("valid store engine");

    let writer_config = RunnableConfig::new().with_thread_id("thread-a");
    let written = engine
        .invoke(json!({ "action": "write" }), &writer_config)
        .await
        .expect("write run");
    assert_eq!(written["result"], json!("written"));

    let reader_config = RunnableConfig::new().with_thread_id("thread-b");
    let read = engine
        .invoke(json!({ "action": "read" }), &reader_config)
        .await
        .expect("read run");
    assert_eq!(read["result"], json!({ "writer": "thread-a" }));

    let direct = store
        .get(&["shared".to_owned()], "entry")
        .await
        .expect("direct store get");
    assert_eq!(direct, Some(json!({ "writer": "thread-a" })));
    assert!(
        store
            .search(&["shared".to_owned()], nano_agent_store::StoreQuery::new(),)
            .await
            .expect("search")
            .len()
            == 1
    );
}
