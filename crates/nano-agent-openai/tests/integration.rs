use std::sync::{Arc, Mutex};
use std::time::Duration;

use nano_agent_graph::CompileOptions;
use nano_agent_openai::{
    ChatDelta, ChatRequest, EmbeddingsRequest, OpenAiChatModel, OpenAiClient, OpenAiConfig,
    OpenAiError,
};
use nano_agent_prebuilt::{
    ChatLoop, ChatState, FnTool, Message, ToolCall, ToolDefinition, ToolRegistry,
};
use nano_agent_stream::{StreamMode, StreamPart};
use nano_agent_types::RunnableConfig;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

#[derive(Clone, Debug)]
struct MockResponse {
    status: u16,
    reason: &'static str,
    headers: Vec<(&'static str, String)>,
    chunks: Vec<Vec<u8>>,
    delay_before_send: Duration,
}

impl MockResponse {
    fn json(status: u16, payload: Value) -> Self {
        let reason = match status {
            200 => "OK",
            302 => "Found",
            401 => "Unauthorized",
            500 => "Internal Server Error",
            _ => "Status",
        };
        Self {
            status,
            reason,
            headers: vec![("Content-Type", "application/json".into())],
            chunks: vec![serde_json::to_vec(&payload).expect("serialize mock json")],
            delay_before_send: Duration::ZERO,
        }
    }

    fn sse(chunks: Vec<Vec<u8>>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![
                ("Content-Type", "text/event-stream".into()),
                ("Cache-Control", "no-cache".into()),
            ],
            chunks,
            delay_before_send: Duration::ZERO,
        }
    }

    fn redirect(location: impl Into<String>) -> Self {
        Self {
            status: 302,
            reason: "Found",
            headers: vec![("Location", location.into())],
            chunks: Vec::new(),
            delay_before_send: Duration::ZERO,
        }
    }

    fn delayed(mut self, delay: Duration) -> Self {
        self.delay_before_send = delay;
        self
    }
}

struct MockServer {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    _task: tokio::task::JoinHandle<()>,
}

impl MockServer {
    async fn start<F>(handler: F) -> Self
    where
        F: Fn(usize, &RecordedRequest) -> MockResponse + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock server");
        let addr = listener.local_addr().expect("local addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reqs_bg = Arc::clone(&requests);
        let handler = Arc::new(handler);

        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let reqs_conn = Arc::clone(&reqs_bg);
                let handler_conn = Arc::clone(&handler);
                tokio::spawn(async move {
                    let _ = handle_connection(stream, reqs_conn, handler_conn).await;
                });
            }
        });

        Self {
            base_url: format!("http://{addr}/v1"),
            requests,
            _task: task,
        }
    }

    fn recorded(&self) -> Vec<RecordedRequest> {
        self.requests.lock().expect("lock requests").clone()
    }
}

async fn handle_connection<F>(
    mut stream: TcpStream,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    handler: Arc<F>,
) -> std::io::Result<()>
where
    F: Fn(usize, &RecordedRequest) -> MockResponse + Send + Sync + 'static,
{
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };

    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();

    let mut headers = Vec::new();
    let mut content_length = 0usize;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            if key == "content-length" {
                content_length = val.parse().unwrap_or(0);
            }
            headers.push((key, val));
        }
    }

    while buf.len() < header_end + content_length {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body =
        String::from_utf8_lossy(&buf[header_end..buf.len().min(header_end + content_length)])
            .into_owned();

    let recorded = RecordedRequest {
        method,
        path,
        headers,
        body,
    };
    let idx = {
        let mut guard = requests.lock().expect("lock requests");
        let idx = guard.len();
        guard.push(recorded.clone());
        idx
    };

    let resp = handler(idx, &recorded);
    if !resp.delay_before_send.is_zero() {
        tokio::time::sleep(resp.delay_before_send).await;
    }

    let total_len: usize = resp.chunks.iter().map(Vec::len).sum();
    let mut head_out = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {total_len}\r\nConnection: close\r\n",
        resp.status, resp.reason
    );
    for (k, v) in resp.headers {
        head_out.push_str(&format!("{k}: {v}\r\n"));
    }
    head_out.push_str("\r\n");
    stream.write_all(head_out.as_bytes()).await?;
    for chunk in resp.chunks {
        stream.write_all(&chunk).await?;
        stream.flush().await?;
    }
    stream.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn chat_completion_roundtrips_reasoning_tools_and_malformed_args() {
    let server = MockServer::start(|idx, _req| {
        if idx == 0 {
            MockResponse::json(
                200,
                json!({
                    "id": "chatcmpl-1",
                    "model": "deepseek-reasoner",
                    "choices": [{
                        "finish_reason": "tool_calls",
                        "message": {
                            "role": "assistant",
                            "content": null,
                            "reasoning_content": "Let me check the weather.",
                            "tool_calls": [{
                                "id": "call_1",
                                "type": "function",
                                "function": {
                                    "name": "get_weather",
                                    "arguments": "{not valid json"
                                }
                            }]
                        }
                    }],
                    "usage": {
                        "prompt_tokens": 10,
                        "completion_tokens": 20,
                        "total_tokens": 30
                    }
                }),
            )
        } else {
            MockResponse::json(401, json!({ "error": { "message": "invalid api key" } }))
        }
    })
    .await;

    let mut extra = Map::new();
    extra.insert("top_p".into(), json!(0.8));
    extra.insert("stream".into(), json!(true)); // must NOT override internal stream=false

    let client = OpenAiClient::new(
        OpenAiConfig::new(&server.base_url)
            .with_api_key("sk-test")
            .with_extra_body(extra),
    )
    .expect("build client");

    let req = ChatRequest::new(
        "deepseek-reasoner",
        vec![
            Message::user("Weather?"),
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCall::new("prev_1", "ping", json!({"x": 1}))],
            )
            .with_reasoning_content("prior thought"),
            Message::tool("prev_1", "ping", json!("pong")),
        ],
    )
    .with_tools(vec![ToolDefinition {
        name: "get_weather".into(),
        description: "Get weather".into(),
        parameters: json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"]
        }),
    }]);

    let resp = client.chat_completion(&req).await.expect("chat completion");
    assert_eq!(resp.id.as_deref(), Some("chatcmpl-1"));
    assert_eq!(resp.finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(
        resp.message.reasoning_content(),
        Some("Let me check the weather.")
    );
    assert_eq!(resp.message.tool_calls().len(), 1);
    assert_eq!(
        resp.message.tool_calls()[0].arguments,
        Value::String("{not valid json".into())
    );
    assert_eq!(resp.usage.expect("usage").total_tokens, 30);

    let recorded = server.recorded();
    assert_eq!(recorded[0].method, "POST");
    let sent_body: Value = serde_json::from_str(&recorded[0].body).expect("request json");
    assert_eq!(sent_body["stream"], json!(false));
    assert_eq!(sent_body["top_p"], json!(0.8));
    assert_eq!(
        sent_body["messages"][1]["reasoning_content"],
        json!("prior thought")
    );
    assert_eq!(sent_body["messages"][2]["content"], json!("pong"));
    assert_eq!(
        sent_body["tools"][0]["function"]["parameters"]["required"],
        json!(["city"])
    );
    assert!(
        recorded[0]
            .headers
            .iter()
            .any(|(k, v)| k == "authorization" && v == "Bearer sk-test")
    );

    let err = client.chat_completion(&req).await.expect_err("401 error");
    assert!(err.is_auth_error());
    assert!(!err.is_retryable());
}

#[tokio::test]
async fn chat_completion_stream_deduplicates_usage_and_joins_tool_calls() {
    let server = MockServer::start(|idx, _req| {
        if idx == 0 {
            let chinese_chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"你好\"}}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\n".as_bytes();
            let split_at = chinese_chunk
                .iter()
                .position(|&b| b >= 0x80)
                .expect("utf8 byte")
                + 1;
            MockResponse::sse(vec![
                b"data: {\"id\":\"s-1\",\"model\":\"m\",\"choices\":[{\"delta\":{\"reasoning_content\":\"think \"}}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1,\"total_tokens\":6}}\n\n".to_vec(),
                chinese_chunk[..split_at].to_vec(),
                chinese_chunk[split_at..].to_vec(),
                b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_\",\"function\":{\"name\":\"add\",\"arguments\":\"{\\\"a\\\":19,\"}}]}}]}\n\n".to_vec(),
                b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"1\",\"function\":{\"arguments\":\"\\\"b\\\":23}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":12,\"total_tokens\":17}}\n\n".to_vec(),
                b"data: [DONE]\n\n".to_vec(),
            ])
        } else {
            MockResponse::sse(vec![
                b"data: {\"error\":{\"code\":429,\"message\":\"rate limited\"}}\n\n".to_vec(),
            ])
        }
    })
    .await;

    let client = OpenAiClient::new(OpenAiConfig::new(&server.base_url)).expect("client");
    let req = ChatRequest::new("m", vec![Message::user("hi")]);
    let mut deltas = Vec::new();
    let resp = client
        .chat_completion_stream(&req, |delta| deltas.push(delta))
        .await
        .expect("stream response");

    assert_eq!(resp.message.text(), Some("你好"));
    assert_eq!(resp.message.reasoning_content(), Some("think "));
    assert_eq!(
        resp.message.tool_calls(),
        &[ToolCall::new("call_1", "add", json!({"a": 19, "b": 23}))]
    );
    assert_eq!(resp.finish_reason.as_deref(), Some("tool_calls"));
    let usage = resp.usage.expect("deduplicated usage");
    assert_eq!(usage.prompt_tokens, 5);
    assert_eq!(usage.completion_tokens, 12);
    assert_eq!(usage.total_tokens, 17);
    assert!(
        deltas
            .iter()
            .any(|d| matches!(d, ChatDelta::Reasoning(r) if r == "think "))
    );
    assert!(
        deltas
            .iter()
            .any(|d| matches!(d, ChatDelta::Text(t) if t == "你好"))
    );

    let sent: Value = serde_json::from_str(&server.recorded()[0].body).expect("req json");
    assert_eq!(sent["stream"], json!(true));
    assert_eq!(sent["stream_options"], json!({ "include_usage": true }));

    let req_no_usage = req.with_stream_usage(false);
    let err = client
        .chat_completion_stream(&req_no_usage, |_| {})
        .await
        .expect_err("in-stream error");
    assert!(err.is_retryable());
    assert!(matches!(err, OpenAiError::Http { status: 429, .. }));
    let sent2: Value = serde_json::from_str(&server.recorded()[1].body).expect("req2 json");
    assert!(sent2.get("stream_options").is_none());
}

#[tokio::test]
async fn chat_loop_streams_tokens_and_sends_tool_schemas() {
    let server = MockServer::start(|idx, _req| {
        if idx == 0 {
            MockResponse::sse(vec![
                b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"add\",\"arguments\":\"{\\\"a\\\":2,\\\"b\\\":3}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n".to_vec(),
                b"data: [DONE]\n\n".to_vec(),
            ])
        } else {
            MockResponse::sse(vec![
                b"data: {\"choices\":[{\"delta\":{\"content\":\"Answer is \"}}]}\n\n".to_vec(),
                b"data: {\"choices\":[{\"delta\":{\"content\":\"5\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":8,\"completion_tokens\":3,\"total_tokens\":11}}\n\n".to_vec(),
                b"data: [DONE]\n\n".to_vec(),
            ])
        }
    })
    .await;

    let model = OpenAiChatModel::new(OpenAiConfig::new(&server.base_url).with_model("gpt-4o-mini"))
        .expect("model");
    let tools = ToolRegistry::new().with_tool(
        FnTool::new("add", "Adds two integers", |args: Value| {
            let a = args["a"].as_i64().unwrap_or_default();
            let b = args["b"].as_i64().unwrap_or_default();
            Ok(json!(a + b))
        })
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "a": { "type": "integer" },
                "b": { "type": "integer" }
            },
            "required": ["a", "b"]
        })),
    );

    let compiled = ChatLoop::new(model, tools)
        .compile(CompileOptions::new())
        .expect("compile");
    let mut handle = compiled
        .stream(
            json!({ "messages": [Message::user("2+3?")] }),
            &RunnableConfig::new(),
            [StreamMode::Messages, StreamMode::Updates],
        )
        .await
        .expect("stream start");

    let mut message_deltas = Vec::new();
    let mut saw_usage = false;
    while let Some(part) = handle.next().await {
        if let StreamPart::Messages {
            data: (chunk, meta),
            ..
        } = part
        {
            assert_eq!(meta["model"], json!("gpt-4o-mini"));
            if let Some(d) = chunk.get("delta").and_then(Value::as_str) {
                message_deltas.push(d.to_owned());
            }
            if chunk.get("usage").is_some() {
                saw_usage = true;
            }
        }
    }
    let output = handle.finish().await.expect("finish");
    let state: ChatState = serde_json::from_value(output).expect("decode state");
    assert_eq!(state.messages.len(), 4);
    assert_eq!(state.messages[3].text(), Some("Answer is 5"));
    assert_eq!(message_deltas.concat(), "Answer is 5");
    assert!(saw_usage);

    let first_req: Value = serde_json::from_str(&server.recorded()[0].body).expect("req0");
    assert_eq!(first_req["tools"][0]["function"]["name"], json!("add"));
    assert_eq!(
        first_req["tools"][0]["function"]["parameters"]["required"],
        json!(["a", "b"])
    );
}

#[tokio::test]
async fn embeddings_batches_reorders_and_sums_usage() {
    let server = MockServer::start(|_idx, req| {
        let body: Value = serde_json::from_str(&req.body).expect("embed req json");
        let inputs = body["input"].as_array().expect("input array");
        // Emit entries in reverse index order to verify reordering.
        let mut data = Vec::new();
        for (i, item) in inputs.iter().enumerate().rev() {
            let n = item.as_str().unwrap().parse::<f32>().unwrap();
            data.push(json!({ "index": i, "embedding": [n, n + 0.5] }));
        }
        MockResponse::json(
            200,
            json!({
                "model": "text-embedding-3-small",
                "data": data,
                "usage": {
                    "prompt_tokens": inputs.len(),
                    "total_tokens": inputs.len()
                }
            }),
        )
    })
    .await;

    let client = OpenAiClient::new(OpenAiConfig::new(&server.base_url)).expect("client");

    let empty = client
        .embeddings(&EmbeddingsRequest::new("text-embedding-3-small", vec![]))
        .await
        .expect("empty embeddings");
    assert!(empty.embeddings.is_empty());
    assert!(server.recorded().is_empty());

    let bad = client
        .embeddings(&EmbeddingsRequest::new("m", vec!["1".into()]).with_batch_size(0))
        .await
        .expect_err("zero batch size");
    assert!(matches!(bad, OpenAiError::InvalidConfig(_)));

    let inputs: Vec<String> = (0..35).map(|i| i.to_string()).collect();
    let resp = client
        .embeddings(&EmbeddingsRequest::new("text-embedding-3-small", inputs))
        .await
        .expect("batched embeddings");

    assert_eq!(server.recorded().len(), 2); // 32 + 3
    assert_eq!(resp.embeddings.len(), 35);
    assert_eq!(resp.embeddings[0], vec![0.0, 0.5]);
    assert_eq!(resp.embeddings[34], vec![34.0, 34.5]);
    let usage = resp.usage.expect("summed usage");
    assert_eq!(usage.prompt_tokens, 35);
    assert_eq!(usage.total_tokens, 35);
}

#[tokio::test]
async fn models_list_and_probe_handle_status_and_timeout() {
    let server = MockServer::start(|idx, _req| match idx {
        0 => MockResponse::json(200, json!({ "data": [{ "id": "m1" }, { "id": "m1" }] })),
        1 => MockResponse::json(200, json!({ "models": [{ "name": "models/gemini-x" }] })),
        2 => MockResponse::json(200, json!(["plain-a", "plain-b"])),
        3 => MockResponse::json(200, json!({ "data": [] })),
        4 => MockResponse::json(401, json!({ "error": "bad key" })),
        _ => MockResponse::json(200, json!({ "data": [] })).delayed(Duration::from_millis(300)),
    })
    .await;

    let client = OpenAiClient::new(
        OpenAiConfig::new(&server.base_url)
            .with_api_key("sk-do-not-leak")
            .with_probe_timeout(Duration::from_millis(100)),
    )
    .expect("client");

    let list1 = client.list_models().await.expect("openai shape");
    assert_eq!(server.recorded()[0].method, "GET");
    assert_eq!(list1.len(), 1);
    assert_eq!(list1[0].id, "m1");

    let list2 = client.list_models().await.expect("gemini shape");
    assert_eq!(list2[0].id, "gemini-x");

    let list3 = client.list_models().await.expect("plain shape");
    assert_eq!(list3.len(), 2);

    let ok_probe = client.probe().await;
    assert!(ok_probe.ok);
    assert_eq!(ok_probe.status, Some(200));

    let auth_probe = client.probe().await;
    assert!(!auth_probe.ok);
    assert_eq!(auth_probe.status, Some(401));
    let err_msg = auth_probe.error.expect("auth msg");
    assert!(err_msg.contains("authentication"));
    assert!(!err_msg.contains("sk-do-not-leak"));

    let timeout_probe = client.probe().await;
    assert!(!timeout_probe.ok);
    assert_eq!(timeout_probe.status, None);
}

#[tokio::test]
async fn ssrf_and_redirect_guards_block_forbidden_targets() {
    let err = OpenAiClient::new(OpenAiConfig::new("http://169.254.169.254/v1"))
        .expect_err("link-local blocked");
    assert!(matches!(err, OpenAiError::ForbiddenAddress(_)));

    let server = MockServer::start(|_idx, req| {
        if req.path.starts_with("/v1/metadata") {
            MockResponse::redirect("http://169.254.169.254/latest/meta-data/")
        } else {
            MockResponse::redirect("/v1/loop")
        }
    })
    .await;

    let metadata_client =
        OpenAiClient::new(OpenAiConfig::new(format!("{}/metadata", server.base_url)))
            .expect("client");
    let err = metadata_client
        .list_models()
        .await
        .expect_err("redirect blocked");
    assert!(matches!(err, OpenAiError::ForbiddenAddress(_)));

    let loop_client =
        OpenAiClient::new(OpenAiConfig::new(format!("{}/loop", server.base_url))).expect("client");
    let err = loop_client
        .list_models()
        .await
        .expect_err("too many redirects");
    assert!(matches!(err, OpenAiError::ForbiddenAddress(_)));
}
