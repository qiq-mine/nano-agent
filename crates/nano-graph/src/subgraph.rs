//! Nested compiled-graph execution for [`crate::StateGraph::add_subgraph`].

use std::collections::{BTreeMap, BTreeSet};

use nano_engine::{Engine, GraphInput, NodeContext, NodeError, NodeOutput, NodeSpec};
use nano_types::constants::{INTERRUPT, NS_END, NS_SEP};
use nano_types::{Command, GraphError, Interrupt, NodeId, Resume, RunnableConfig};
use serde_json::{Map, Value};

/// Builds a parent-graph node that runs `child` in a nested checkpoint namespace.
pub(crate) fn subgraph_spec(
    name: NodeId,
    child: Engine,
    parent_channels: BTreeSet<String>,
    accumulating_topics: BTreeSet<String>,
) -> NodeSpec {
    let child_channels: BTreeSet<String> = child.channel_names().map(str::to_owned).collect();
    let node_name = name.clone();
    NodeSpec::from_async_fn(name, move |ctx: &NodeContext, _input: Value| {
        let child = child.clone();
        let ctx = ctx.clone();
        let parent_channels = parent_channels.clone();
        let child_channels = child_channels.clone();
        let accumulating_topics = accumulating_topics.clone();
        let node_name = node_name.clone();
        async move {
            run_subgraph(
                &child,
                &ctx,
                &node_name,
                &parent_channels,
                &child_channels,
                &accumulating_topics,
            )
            .await
        }
    })
    .with_nested()
}

async fn run_subgraph(
    child: &Engine,
    ctx: &NodeContext,
    node_name: &NodeId,
    parent_channels: &BTreeSet<String>,
    child_channels: &BTreeSet<String>,
    accumulating_topics: &BTreeSet<String>,
) -> nano_engine::NodeResult<NodeOutput> {
    let mut config = ctx.config().clone();
    config.checkpoint_ns = Some(subgraph_namespace(
        ctx.config().checkpoint_ns(),
        node_name.as_str(),
        ctx.task_id(),
    ));
    config.checkpoint_id = None;

    let writer = ctx.writer().with_namespace(node_name.to_string());
    let child = child.with_runtime(ctx.checkpointer(), ctx.store_shared(), ctx.cache());
    let input = if ctx.resumed() {
        resume_input(&child, ctx, &config).await?
    } else {
        GraphInput::Values(project_child_input(ctx.state(), child_channels))
    };

    let output = child
        .invoke_with_writer(input, &config, &writer)
        .await
        .map_err(node_error_from_graph)?;

    if let Some(interrupts) = output.get(INTERRUPT) {
        return interrupt_output(interrupts, ctx.task_id());
    }

    Ok(NodeOutput {
        updates: parent_updates(ctx.state(), &output, parent_channels, accumulating_topics),
        ..NodeOutput::new()
    })
}

fn node_error_from_graph(error: GraphError) -> NodeError {
    match error {
        GraphError::NodeCancelled { .. } => NodeError::Cancelled,
        other => NodeError::failed(other.to_string()),
    }
}

fn subgraph_namespace(parent_ns: &str, node: &str, task_id: &str) -> String {
    let segment = format!("{node}{NS_END}{task_id}");
    if parent_ns.is_empty() {
        segment
    } else {
        format!("{parent_ns}{NS_SEP}{segment}")
    }
}

fn project_child_input(
    state: &BTreeMap<String, Value>,
    child_channels: &BTreeSet<String>,
) -> Value {
    let mut object = Map::new();
    for (name, value) in state {
        if child_channels.contains(name) {
            object.insert(name.clone(), value.clone());
        }
    }
    Value::Object(object)
}

async fn resume_input(
    child: &Engine,
    ctx: &NodeContext,
    config: &RunnableConfig,
) -> nano_engine::NodeResult<GraphInput> {
    if ctx.resume_values().is_empty() {
        return Ok(GraphInput::Values(Value::Null));
    }
    let snapshot = child
        .get_state(config)
        .await
        .map_err(node_error_from_graph)?;
    let needed = snapshot.interrupts.len().max(1);
    let answers = latest_resume_values(ctx.resume_values(), needed)?;
    if snapshot.interrupts.len() <= 1 {
        let value = answers.first().cloned().unwrap_or(Value::Null);
        return Ok(GraphInput::Command(Command::resume(Resume::single(value))));
    }
    let mut mapped = BTreeMap::new();
    for (interrupt, value) in snapshot.interrupts.iter().zip(answers.iter()) {
        mapped.insert(interrupt.id.clone(), value.clone());
    }
    Ok(GraphInput::Command(Command::resume(Resume::by_id(mapped))))
}

fn latest_resume_values(values: &[Value], needed: usize) -> nano_engine::NodeResult<&[Value]> {
    if values.len() < needed {
        return Err(NodeError::failed(format!(
            "subgraph resume needs {needed} answer(s), got {}",
            values.len()
        )));
    }
    Ok(&values[values.len() - needed..])
}

fn interrupt_output(interrupts: &Value, task_id: &str) -> nano_engine::NodeResult<NodeOutput> {
    let items = interrupts.as_array().ok_or_else(|| {
        NodeError::failed("subgraph interrupt payload must be an array".to_owned())
    })?;
    let mut output = NodeOutput::new();
    for item in items {
        let mut interrupt: Interrupt = serde_json::from_value(item.clone())
            .map_err(|error| NodeError::failed(error.to_string()))?;
        interrupt.id = format!("{task_id}{NS_SEP}{}", interrupt.id);
        output = output.with_interrupt(interrupt);
    }
    Ok(output)
}

fn parent_updates(
    before: &BTreeMap<String, Value>,
    after: &Value,
    parent_channels: &BTreeSet<String>,
    accumulating_topics: &BTreeSet<String>,
) -> BTreeMap<String, Value> {
    let Some(object) = after.as_object() else {
        return BTreeMap::new();
    };
    let mut updates = BTreeMap::new();
    for (name, child_value) in object {
        if name == INTERRUPT || !parent_channels.contains(name) {
            continue;
        }
        let previous = before.get(name);
        if previous == Some(child_value) {
            continue;
        }
        updates.insert(
            name.clone(),
            channel_update(name, previous, child_value, accumulating_topics),
        );
    }
    updates
}

fn channel_update(
    name: &str,
    previous: Option<&Value>,
    child_value: &Value,
    accumulating_topics: &BTreeSet<String>,
) -> Value {
    if accumulating_topics.contains(name)
        && let (Some(Value::Array(before)), Value::Array(after)) = (previous, child_value)
        && after.starts_with(before)
    {
        return Value::Array(after[before.len()..].to_vec());
    }
    child_value.clone()
}
