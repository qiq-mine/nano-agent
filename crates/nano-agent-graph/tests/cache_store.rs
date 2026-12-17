use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use nano_agent_cache::{Cache, MemoryCache};
use nano_agent_engine::{NodeContext, NodeError, NodeFn, NodeOutput, NodeResult, NodeSpec};
use nano_agent_graph::{CompileOptions, GraphState, StateGraph, StateSchema};
use nano_agent_store::{MemoryStore, Store};
use nano_agent_types::constants::{END, START};
use nano_agent_types::{CachePolicy, RunnableConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct SharedState {
    value: i64,
    visits: i64,
    message: String,
}

impl GraphState for SharedState {
    fn schema() -> StateSchema {
        StateSchema::new()
            .last_value::<i64>("value")
            .last_value::<i64>("visits")
            .last_value::<String>("message")
    }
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
        let namespace = vec!["demo".to_owned()];
        let previous = store
            .get(&namespace, "visits")
            .await
            .map_err(|error| NodeError::failed(error.to_string()))?
            .and_then(|value| value.as_i64())
            .unwrap_or(0);
        let visits = previous + 1;
        store
            .put(&namespace, "visits", json!(visits), None)
            .await
            .map_err(|error| NodeError::failed(error.to_string()))?;
        Ok(NodeOutput::new()
            .with_update("visits", json!(visits))
            .with_update("message", json!(format!("visit {visits}"))))
    }
}

#[tokio::test]
async fn compile_options_inject_cache_and_store() {
    let runs = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&runs);
    let cache: Arc<dyn Cache> = Arc::new(MemoryCache::new());
    let store: Arc<dyn Store> = Arc::new(MemoryStore::new());
    let compiled = StateGraph::<SharedState>::new()
        .add_node_spec(
            NodeSpec::from_fn("double", move |ctx, _input| {
                counter.fetch_add(1, Ordering::SeqCst);
                let value = ctx
                    .state()
                    .get("value")
                    .and_then(Value::as_i64)
                    .unwrap_or_default();
                Ok(NodeOutput::update("value", json!(value * 2)))
            })
            .with_cache(CachePolicy::new()),
        )
        .add_node_spec(NodeSpec::new("remember", StoreNode))
        .add_edge(START, "double")
        .add_edge("double", "remember")
        .add_edge("remember", END)
        .compile(
            CompileOptions::new()
                .with_cache(cache)
                .with_store(Arc::clone(&store)),
        )
        .expect("valid graph with cache and store");

    let first = compiled
        .invoke(json!({ "value": 3 }), &RunnableConfig::new())
        .await
        .expect("first run");
    assert_eq!(first["value"], json!(6));
    assert_eq!(first["visits"], json!(1));
    assert_eq!(first["message"], json!("visit 1"));
    assert_eq!(runs.load(Ordering::SeqCst), 1);

    let second = compiled
        .invoke(json!({ "value": 3 }), &RunnableConfig::new())
        .await
        .expect("second run");
    assert_eq!(second["value"], json!(6));
    assert_eq!(second["visits"], json!(2));
    assert_eq!(second["message"], json!("visit 2"));
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "cached double node must not execute twice"
    );

    let stored = store
        .get(&["demo".to_owned()], "visits")
        .await
        .expect("read store");
    assert_eq!(stored, Some(json!(2)));
}
