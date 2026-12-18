//! Pure task preparation and write-application helpers for the super-step loop.

use std::collections::BTreeMap;

use nano_agent_channels::ErasedChannel;
use nano_agent_types::{Goto, GraphError, NodeId, Result, Send as SendMessage};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::node::{NodeOutput, NodeSpec};

/// Prefix of internal channels that route execution between nodes.
pub const BRANCH_CHANNEL_PREFIX: &str = "__branch__:";

/// Returns the internal routing channel name for a node.
pub fn branch_channel_name(node: &NodeId) -> String {
    format!("{BRANCH_CHANNEL_PREFIX}{node}")
}

/// Returns `true` when a channel name is reserved for engine bookkeeping.
pub fn is_internal_channel(name: &str) -> bool {
    name.starts_with(BRANCH_CHANNEL_PREFIX)
}

/// Extracts the target node name from an internal branch channel name.
pub(crate) fn internal_node_name(channel: &str) -> Option<&str> {
    channel.strip_prefix(BRANCH_CHANNEL_PREFIX)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum BranchPayload {
    Node,
    Send { arg: Value },
}

pub(crate) fn node_branch_payload() -> Result<Value> {
    serde_json::to_value(BranchPayload::Node).map_err(GraphError::from)
}

pub(crate) fn send_branch_payload(arg: &Value) -> Result<Value> {
    serde_json::to_value(BranchPayload::Send { arg: arg.clone() }).map_err(GraphError::from)
}

/// One task prepared for execution in a super-step.
#[derive(Clone, Debug, PartialEq)]
pub struct PreparedTask {
    /// Deterministic task identifier within the run.
    pub id: String,
    /// Node scheduled for execution.
    pub node: NodeId,
    /// JSON input passed to the node function.
    pub input: Value,
    /// Channels or routing events that triggered the task.
    pub triggers: Vec<String>,
    /// Custom payload when triggered by a dynamic send.
    pub send_arg: Option<Value>,
    /// Whether this task re-runs a node after resuming an interrupt.
    pub resumed: bool,
}

/// Projects the readable state subset configured for a node.
pub(crate) fn project_state_input(
    spec: &NodeSpec,
    channels: &BTreeMap<String, ErasedChannel>,
) -> Result<Value> {
    let mut object = serde_json::Map::new();
    if spec.reads.is_empty() {
        for (name, channel) in channels {
            if is_internal_channel(name) || !channel.is_available() {
                continue;
            }
            let value = channel
                .get()
                .map_err(|error| error.into_graph_error(name.clone()))?;
            object.insert(name.clone(), value);
        }
    } else {
        for name in &spec.reads {
            let channel = channels.get(name).ok_or_else(|| {
                GraphError::InvalidUpdate(format!(
                    "node `{}` reads unknown channel `{name}`",
                    spec.name
                ))
            })?;
            if !channel.is_available() {
                continue;
            }
            let value = channel
                .get()
                .map_err(|error| error.into_graph_error(name.clone()))?;
            object.insert(name.clone(), value);
        }
    }
    Ok(Value::Object(object))
}

/// Selects nodes to run for one super-step from channel versions and pending
/// sends.
///
/// A node becomes ready when any of its trigger channels (including its
/// internal branch channel) has a version greater than the version that node
/// has already seen.
pub fn prepare_next_tasks(
    step: usize,
    nodes: &BTreeMap<NodeId, NodeSpec>,
    channels: &BTreeMap<String, ErasedChannel>,
    channel_versions: &BTreeMap<String, u64>,
    versions_seen: &BTreeMap<String, BTreeMap<String, u64>>,
    pending_sends: &[SendMessage],
) -> Result<Vec<PreparedTask>> {
    let mut tasks = Vec::new();
    let mut counter = 0usize;

    for (node_id, spec) in nodes {
        let branch_name = branch_channel_name(node_id);
        let mut changed_triggers = Vec::new();
        let trigger_names = spec
            .triggers
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(branch_name.as_str()));
        for trigger in trigger_names {
            let current = channel_versions.get(trigger).copied().unwrap_or(0);
            let seen = versions_seen
                .get(node_id.as_str())
                .and_then(|seen| seen.get(trigger))
                .copied()
                .unwrap_or(0);
            if current > seen {
                changed_triggers.push(trigger.to_owned());
            }
        }
        if changed_triggers.is_empty() {
            continue;
        }

        let branch_changed = changed_triggers.iter().any(|name| name == &branch_name);
        let other_trigger_changed = changed_triggers.iter().any(|name| name != &branch_name);
        let mut wants_state = other_trigger_changed || !branch_changed;
        let mut send_args = Vec::new();
        if branch_changed
            && let Some(branch) = channels.get(&branch_name)
            && branch.is_available()
        {
            let value = branch
                .get()
                .map_err(|error| error.into_graph_error(branch_name.clone()))?;
            let payloads = match value {
                Value::Array(payloads) => payloads,
                Value::Null => Vec::new(),
                other => vec![other],
            };
            for raw in payloads {
                if raw.is_null() {
                    continue;
                }
                let payload: BranchPayload = serde_json::from_value(raw).map_err(|error| {
                    GraphError::Serialization(format!(
                        "invalid branch payload for node `{node_id}`: {error}"
                    ))
                })?;
                match payload {
                    BranchPayload::Node => wants_state = true,
                    BranchPayload::Send { arg } => send_args.push(arg),
                }
            }
            if !wants_state && send_args.is_empty() {
                wants_state = true;
            }
        } else if branch_changed {
            wants_state = true;
        }

        if wants_state {
            let input = project_state_input(spec, channels)?;
            tasks.push(PreparedTask {
                id: format!("{step}:{node_id}:{counter}"),
                node: node_id.clone(),
                input,
                triggers: changed_triggers.clone(),
                send_arg: None,
                resumed: false,
            });
            counter += 1;
        }
        for arg in send_args {
            tasks.push(PreparedTask {
                id: format!("{step}:{node_id}:{counter}"),
                node: node_id.clone(),
                input: arg.clone(),
                triggers: changed_triggers.clone(),
                send_arg: Some(arg),
                resumed: false,
            });
            counter += 1;
        }
    }

    for send in pending_sends {
        if send.node.is_end() {
            continue;
        }
        if !nodes.contains_key(&send.node) {
            return Err(GraphError::TaskNotFound(send.node.to_string()));
        }
        tasks.push(PreparedTask {
            id: format!("{step}:{}:{counter}", send.node),
            node: send.node.clone(),
            input: send.arg.clone(),
            triggers: vec!["send".to_owned()],
            send_arg: Some(send.arg.clone()),
            resumed: false,
        });
        counter += 1;
    }

    Ok(tasks)
}

/// Applies node outputs to every channel and bumps versions of changed
/// channels.
///
/// Channels without writes receive an empty update slice so per-step channels
/// can expire. Unknown target channels are rejected before any update runs.
pub fn apply_writes(
    channels: &mut BTreeMap<String, ErasedChannel>,
    writes: &BTreeMap<String, Vec<Value>>,
    channel_versions: &mut BTreeMap<String, u64>,
) -> Result<BTreeMap<String, u64>> {
    for name in writes.keys() {
        if !channels.contains_key(name) {
            return Err(GraphError::InvalidUpdate(format!(
                "unknown channel `{name}`"
            )));
        }
    }
    apply_updates_in_place(channels, writes, channel_versions)
}

fn apply_updates_in_place(
    channels: &mut BTreeMap<String, ErasedChannel>,
    writes: &BTreeMap<String, Vec<Value>>,
    channel_versions: &mut BTreeMap<String, u64>,
) -> Result<BTreeMap<String, u64>> {
    let mut changed = BTreeMap::new();
    for (name, channel) in channels.iter_mut() {
        let updates = writes.get(name).map(Vec::as_slice).unwrap_or(&[]);
        let updated = channel
            .update(updates)
            .map_err(|error| error.into_graph_error(name.clone()))?;
        if updated {
            let next = bump_version(channel_versions, name)?;
            changed.insert(name.clone(), next);
        }
    }
    Ok(changed)
}

/// Applies routing payloads to internal branch channels.
pub(crate) fn apply_branch_writes(
    channels: &mut BTreeMap<String, ErasedChannel>,
    branch_writes: &BTreeMap<String, Vec<Value>>,
    channel_versions: &mut BTreeMap<String, u64>,
) -> Result<BTreeMap<String, u64>> {
    apply_branch_writes_inner(channels, branch_writes, channel_versions)
}

/// Applies user-channel writes and leaves internal branch channels untouched.
///
/// A resumed super-step must not expire routing payloads written by tasks
/// that were not part of the resume set. Those payloads stay pending until a
/// later, non-resumed super-step consumes them.
pub(crate) fn apply_user_writes(
    channels: &mut BTreeMap<String, ErasedChannel>,
    writes: &BTreeMap<String, Vec<Value>>,
    channel_versions: &mut BTreeMap<String, u64>,
) -> Result<BTreeMap<String, u64>> {
    for name in writes.keys() {
        if !channels.contains_key(name) {
            return Err(GraphError::InvalidUpdate(format!(
                "unknown channel `{name}`"
            )));
        }
    }
    let mut changed = BTreeMap::new();
    for (name, channel) in channels.iter_mut() {
        if is_internal_channel(name) {
            continue;
        }
        let updates = writes.get(name).map(Vec::as_slice).unwrap_or(&[]);
        let updated = channel
            .update(updates)
            .map_err(|error| error.into_graph_error(name.clone()))?;
        if updated {
            let next = bump_version(channel_versions, name)?;
            changed.insert(name.clone(), next);
        }
    }
    Ok(changed)
}

/// Applies branch writes without dropping payloads already waiting on the channel.
///
/// Non-accumulating branch topics replace their contents on every update. On a
/// resumed super-step the previous payloads belong to tasks that have not run
/// yet, so a new route has to be merged with them.
pub(crate) fn apply_branch_writes_preserving(
    channels: &mut BTreeMap<String, ErasedChannel>,
    branch_writes: &BTreeMap<String, Vec<Value>>,
    channel_versions: &mut BTreeMap<String, u64>,
) -> Result<BTreeMap<String, u64>> {
    let mut merged = BTreeMap::new();
    for (name, updates) in branch_writes {
        if !is_internal_channel(name) {
            return Err(GraphError::InvalidUpdate(format!(
                "`{name}` is not an internal branch channel"
            )));
        }
        let mut combined = Vec::new();
        if let Some(channel) = channels.get(name)
            && channel.is_available()
        {
            let value = channel
                .get()
                .map_err(|error| error.into_graph_error(name.clone()))?;
            match value {
                Value::Array(existing) => combined.extend(existing),
                Value::Null => {}
                other => combined.push(other),
            }
        }
        combined.extend(updates.iter().cloned());
        merged.insert(name.clone(), combined);
    }
    apply_branch_writes_inner(channels, &merged, channel_versions)
}

fn apply_branch_writes_inner(
    channels: &mut BTreeMap<String, ErasedChannel>,
    branch_writes: &BTreeMap<String, Vec<Value>>,
    channel_versions: &mut BTreeMap<String, u64>,
) -> Result<BTreeMap<String, u64>> {
    let mut changed = BTreeMap::new();
    for (name, updates) in branch_writes {
        if !is_internal_channel(name) {
            return Err(GraphError::InvalidUpdate(format!(
                "`{name}` is not an internal branch channel"
            )));
        }
        if updates.is_empty() {
            continue;
        }
        let channel = channels
            .get_mut(name)
            .ok_or_else(|| GraphError::InvalidUpdate(format!("unknown channel `{name}`")))?;
        let updated = channel
            .update(updates)
            .map_err(|error| error.into_graph_error(name.clone()))?;
        if updated {
            let next = bump_version(channel_versions, name)?;
            changed.insert(name.clone(), next);
        }
    }
    Ok(changed)
}

fn bump_version(versions: &mut BTreeMap<String, u64>, name: &str) -> Result<u64> {
    let current = versions.get(name).copied().unwrap_or(0);
    let next = current
        .checked_add(1)
        .ok_or_else(|| GraphError::Internal(format!("channel version overflow for `{name}`")))?;
    versions.insert(name.to_owned(), next);
    Ok(next)
}

/// Applies an external JSON object to state channels.
pub fn apply_input_values(
    channels: &mut BTreeMap<String, ErasedChannel>,
    channel_versions: &mut BTreeMap<String, u64>,
    input: Value,
) -> Result<BTreeMap<String, u64>> {
    let Value::Object(map) = input else {
        return Err(GraphError::InvalidUpdate(
            "graph input must be a JSON object".into(),
        ));
    };
    for name in map.keys() {
        if is_internal_channel(name) {
            return Err(GraphError::InvalidUpdate(format!(
                "input cannot target internal channel `{name}`"
            )));
        }
        if !channels.contains_key(name) {
            return Err(GraphError::InvalidUpdate(format!(
                "unknown channel `{name}`"
            )));
        }
    }
    let writes = map
        .into_iter()
        .map(|(name, value)| (name, vec![value]))
        .collect();
    apply_updates_in_place(channels, &writes, channel_versions)
}

/// Collects readable user-state channel values as a sorted map.
pub fn collect_state_values(
    channels: &BTreeMap<String, ErasedChannel>,
) -> Result<BTreeMap<String, Value>> {
    let mut values = BTreeMap::new();
    for (name, channel) in channels {
        if is_internal_channel(name) || !channel.is_available() {
            continue;
        }
        let value = channel
            .get()
            .map_err(|error| error.into_graph_error(name.clone()))?;
        values.insert(name.clone(), value);
    }
    Ok(values)
}

pub(crate) fn append_route_writes(
    target_map: &mut BTreeMap<String, Vec<Value>>,
    route: Goto,
) -> Result<()> {
    let (target, payload) = match route {
        Goto::Node(node) => (node, node_branch_payload()?),
        Goto::Send(send) => (send.node.clone(), send_branch_payload(&send.arg)?),
    };
    if target.is_end() {
        return Ok(());
    }
    if target.is_start() {
        return Err(GraphError::InvalidGraph(
            "route target cannot be the start node".into(),
        ));
    }
    target_map
        .entry(branch_channel_name(&target))
        .or_default()
        .push(payload);
    Ok(())
}

pub(crate) fn evaluate_edges(
    edges: &BTreeMap<NodeId, Vec<NodeId>>,
    conditional_edges: &BTreeMap<NodeId, Vec<crate::engine::RouterFn>>,
    source: &NodeId,
    output: Option<&NodeOutput>,
    state: &BTreeMap<String, Value>,
) -> Result<Vec<Goto>> {
    let mut routes = Vec::new();
    let override_edges = output.is_some_and(|output| !output.goto.is_empty());
    if override_edges {
        if let Some(output) = output {
            routes.extend(output.goto.iter().cloned());
        }
    } else {
        if let Some(targets) = edges.get(source) {
            for target in targets {
                routes.push(Goto::Node(target.clone()));
            }
        }
        if let Some(routers) = conditional_edges.get(source) {
            for router in routers {
                routes.extend(router(state)?);
            }
        }
    }
    if let Some(output) = output {
        for send in &output.sends {
            routes.push(Goto::Send(send.clone()));
        }
    }
    Ok(routes)
}
