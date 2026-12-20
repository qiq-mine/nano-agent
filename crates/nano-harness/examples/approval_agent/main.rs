//! Tool-calling agent with a human approval interrupt and a Postgres checkpoint.
//!
//! The model is any OpenAI-compatible `POST /chat/completions` endpoint.
//! Secrets are read from the environment. A missing key or database URL exits
//! with a message instead of panicking.

use std::process::ExitCode;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use nano_harness::checkpoint::ListOpts;
use nano_harness::checkpoint_postgres::PostgresSaver;
use nano_harness::engine::{GraphInput, NodeOutput};
use nano_harness::graph::{CompileOptions, Next, StateGraph};
use nano_harness::prebuilt::{ChatState, FnTool, Message, ToolCall, ToolNode};
use nano_harness::stream::StreamPart;
use nano_harness::types::constants::INTERRUPT;
use nano_harness::types::{Command, END, Resume, RunnableConfig, START, StreamMode};
use serde_json::{Value, json};

const TOOL_NAME: &str = "current_time";

#[derive(Clone)]
struct Settings {
    base_url: String,
    api_key: String,
    model: String,
}

fn require_env(name: &str) -> Result<String, String> {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(value),
        _ => Err(format!(
            "{name} is not set. Copy crates/nano-harness/examples/.env.example and export the variables."
        )),
    }
}

fn settings() -> Result<Settings, String> {
    let base_url =
        std::env::var("OPENAI_BASE_URL").unwrap_or_else(|_| "https://api.openai.com/v1".to_owned());
    Ok(Settings {
        base_url: base_url.trim_end_matches('/').to_owned(),
        api_key: require_env("OPENAI_API_KEY")?,
        model: std::env::var("OPENAI_MODEL").unwrap_or_else(|_| "gpt-4o-mini".to_owned()),
    })
}

fn openai_message(message: &Message) -> Value {
    match message {
        Message::System { content } => json!({"role": "system", "content": content}),
        Message::User { content } => json!({"role": "user", "content": content}),
        Message::Assistant {
            content,
            tool_calls,
            ..
        } => {
            let mut value = json!({"role": "assistant", "content": content});
            if !tool_calls.is_empty() {
                value["tool_calls"] = json!(
                    tool_calls
                        .iter()
                        .map(|call| json!({
                            "id": call.id,
                            "type": "function",
                            "function": {
                                "name": call.name,
                                "arguments": call.arguments.to_string(),
                            }
                        }))
                        .collect::<Vec<_>>()
                );
            }
            value
        }
        Message::Tool {
            tool_call_id,
            content,
            ..
        } => json!({
            "role": "tool",
            "tool_call_id": tool_call_id,
            "content": content.to_string(),
        }),
    }
}

fn assistant_from_api(message: &Value) -> Result<Message, String> {
    let content = match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let mut calls = Vec::new();
    if let Some(raw_calls) = message["tool_calls"].as_array() {
        for raw in raw_calls {
            let id = raw["id"].as_str().unwrap_or("call").to_owned();
            let name = raw["function"]["name"]
                .as_str()
                .ok_or_else(|| "tool call is missing a function name".to_owned())?
                .to_owned();
            let arguments = match raw["function"]["arguments"].as_str() {
                Some(text) => serde_json::from_str(text).unwrap_or_else(|_| json!(text)),
                None => raw["function"]["arguments"].clone(),
            };
            calls.push(ToolCall::new(id, name, arguments));
        }
    }
    Ok(if calls.is_empty() {
        Message::assistant(content)
    } else {
        Message::assistant_with_tool_calls(content, calls)
    })
}

async fn complete(settings: &Settings, messages: &[Message]) -> Result<Message, String> {
    let body = json!({
        "model": settings.model,
        "messages": messages.iter().map(openai_message).collect::<Vec<_>>(),
        "tools": [{
            "type": "function",
            "function": {
                "name": TOOL_NAME,
                "description": "Return the current Unix time in seconds. Use this when the user asks for the time.",
                "parameters": {"type": "object", "properties": {}}
            }
        }]
    });
    let response = reqwest::Client::new()
        .post(format!("{}/chat/completions", settings.base_url))
        .bearer_auth(&settings.api_key)
        .json(&body)
        .send()
        .await
        .map_err(|error| format!("model request failed: {error}"))?;
    let status = response.status();
    let payload: Value = response
        .json()
        .await
        .map_err(|error| format!("model response was not JSON: {error}"))?;
    if !status.is_success() {
        return Err(format!("model returned HTTP {status}: {payload}"));
    }
    let message = payload["choices"]
        .get(0)
        .and_then(|choice| choice.get("message"))
        .ok_or_else(|| format!("model response has no choices: {payload}"))?;
    assistant_from_api(message)
}

fn print_part(part: &StreamPart) {
    match part {
        StreamPart::Updates { data, .. } => {
            println!("update {}", serde_json::to_string(data).unwrap_or_default());
        }
        StreamPart::Values {
            data, interrupts, ..
        } => {
            let messages = data["messages"].as_array().map(Vec::len).unwrap_or(0);
            println!("values messages={messages} interrupts={}", interrupts.len());
        }
        StreamPart::Custom { data, .. } => {
            println!("custom {}", serde_json::to_string(data).unwrap_or_default());
        }
        _ => {}
    }
}

async fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut thread = "approval-demo".to_owned();
    let mut resume: Option<bool> = None;
    let mut history = false;
    let mut prompt = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--thread" => {
                thread = args
                    .next()
                    .ok_or_else(|| "--thread needs a value".to_owned())?;
            }
            "--resume" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--resume needs true or false".to_owned())?;
                resume = Some(match value.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => return Err("--resume needs true or false".into()),
                });
            }
            "--history" => history = true,
            "--help" => {
                println!(
                    "usage: approval_agent [--thread ID] [--history] [--resume true|false] [prompt]"
                );
                return Ok(());
            }
            other if other.starts_with('-') => return Err(format!("unknown argument {other}")),
            other => prompt = Some(other.to_owned()),
        }
    }

    let database_url = require_env("DATABASE_URL")?;
    let settings = if history { None } else { Some(settings()?) };
    let saver = PostgresSaver::connect(&database_url)
        .await
        .map_err(|error| format!("postgres connection failed: {error}"))?;
    let registry = Arc::new(
        nano_harness::prebuilt::ToolRegistry::new().with_tool(FnTool::new(
            TOOL_NAME,
            "Return the current Unix time in seconds.",
            |_arguments| {
                let seconds = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|error| nano_harness::types::GraphError::Internal(error.to_string()))?
                    .as_secs();
                Ok(json!({"unix_seconds": seconds}))
            },
        )),
    );
    let model_settings = settings.clone();
    let graph = StateGraph::<ChatState>::new()
        .add_async_node("model", move |ctx, state| {
            let settings = model_settings.clone().expect("model settings");
            let ctx = ctx.clone();
            async move {
                let message = complete(&settings, &state.messages)
                    .await
                    .map_err(nano_harness::engine::NodeError::failed)?;
                ctx.writer().send(json!({
                    "role": "assistant",
                    "text": message.text().unwrap_or(""),
                    "tool": message.tool_calls().first().map(|call| call.name.clone()),
                }));
                Ok(NodeOutput::update("messages", json!(message)))
            }
        })
        .add_node("approve", |ctx, state| {
            let Some(call) = state.tool_calls().first().cloned() else {
                return Ok(NodeOutput::new());
            };
            let answer = ctx.interrupt(json!({
                "kind": "approval",
                "tool": call.name,
                "arguments": call.arguments,
            }))?;
            let approved = answer.as_bool().ok_or_else(|| {
                nano_harness::engine::NodeError::failed("resume value must be true or false")
            })?;
            if approved {
                Ok(NodeOutput::new().with_goto("tools"))
            } else {
                Ok(NodeOutput::update(
                    "messages",
                    json!(Message::tool(
                        call.id,
                        call.name,
                        json!({"error": "denied"})
                    )),
                )
                .with_goto("model"))
            }
        })
        .add_node_spec(ToolNode::from_shared(registry).into_spec("tools"))
        .add_edge(START, "model")
        .add_conditional_edges("model", |state| {
            if state.has_tool_calls() {
                Next::node("approve")
            } else {
                Next::node(END)
            }
        })
        .add_edge("tools", "model");
    let compiled = graph
        .compile(CompileOptions::new().with_checkpointer(Arc::new(saver)))
        .map_err(|error| format!("failed to compile the agent: {error}"))?;
    let config = RunnableConfig::new().with_thread_id(thread);

    if history {
        let snapshots = compiled
            .get_state_history(&config, ListOpts::new())
            .await
            .map_err(|error| format!("failed to read checkpoint history: {error}"))?;
        if snapshots.is_empty() {
            println!("no checkpoints for this thread");
            return Ok(());
        }
        for snapshot in snapshots {
            let step = snapshot
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("step"))
                .and_then(Value::as_i64)
                .unwrap_or(-1);
            let checkpoint_id = snapshot
                .config
                .checkpoint_id
                .clone()
                .unwrap_or_else(|| "-".into());
            let messages = snapshot.values["messages"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(0);
            println!("{checkpoint_id} step={step} messages={messages}");
        }
        return Ok(());
    }

    let input: GraphInput = if let Some(approved) = resume {
        Command::resume(Resume::single(json!(approved))).into()
    } else {
        let prompt = prompt.ok_or_else(|| "pass a prompt, --resume, or --history".to_owned())?;
        json!({
            "messages": [
                Message::system(
                    "You are a clock assistant. When the user asks for the time, call current_time. Do not invent a timestamp."
                ),
                Message::user(prompt),
            ]
        })
        .into()
    };

    let mut handle = compiled
        .stream(
            input,
            &config,
            [StreamMode::Updates, StreamMode::Values, StreamMode::Custom],
        )
        .await
        .map_err(|error| format!("failed to start the run: {error}"))?;
    while let Some(part) = handle.next().await {
        print_part(&part);
    }
    let output = handle
        .finish()
        .await
        .map_err(|error| format!("the run failed: {error}"))?;
    if output.get(INTERRUPT).is_some() {
        println!("paused {}", output[INTERRUPT]);
        println!(
            "resume with: approval_agent --thread {} --resume true",
            config.thread_id.clone().unwrap_or_default()
        );
        return Ok(());
    }
    if let Some(messages) = output["messages"].as_array()
        && let Some(last) = messages.last()
    {
        println!("final {}", serde_json::to_string(last).unwrap_or_default());
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}
