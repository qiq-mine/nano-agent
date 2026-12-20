use nano_openai::{OpenAiChatModel, OpenAiConfig};
use nano_prebuilt::{ChatModel, Message, ModelContext};
use nano_stream::StreamWriter;
use nano_types::NodeId;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct MockServer {
    base_url: String,
    _task: tokio::task::JoinHandle<()>,
}

impl MockServer {
    async fn start(streaming: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock server");
        let addr = listener.local_addr().expect("local addr");
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let _ = handle_connection(stream, streaming).await;
                });
            }
        });
        Self {
            base_url: format!("http://{addr}/v1"),
            _task: task,
        }
    }
}

async fn handle_connection(mut stream: TcpStream, streaming: bool) -> std::io::Result<()> {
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
    let head = String::from_utf8_lossy(&buf[..header_end]);
    let mut content_length = 0usize;
    for line in head.split("\r\n") {
        if let Some((key, value)) = line.split_once(':')
            && key.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }

    if streaming {
        let body = concat!(
            "data: {\"id\":\"chatcmpl-stream\",\"model\":\"gpt-test\",\"choices\":[{\"delta\":{\"content\":\"hello\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n",
            "data: [DONE]\n\n"
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await?;
    } else {
        let payload = json!({
            "id": "chatcmpl-json",
            "model": "gpt-test",
            "choices": [{
                "finish_reason": "stop",
                "message": { "role": "assistant", "content": "hello" }
            }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
        });
        let body = serde_json::to_vec(&payload).expect("serialize");
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(response.as_bytes()).await?;
        stream.write_all(&body).await?;
    }
    stream.shutdown().await?;
    Ok(())
}

fn context<'a>(node: &'a NodeId, writer: &'a StreamWriter) -> ModelContext<'a> {
    ModelContext {
        node,
        tools: &[],
        writer,
    }
}

async fn assert_usage(streaming: bool) {
    let server = MockServer::start(streaming).await;
    let mut model =
        OpenAiChatModel::new(OpenAiConfig::new(&server.base_url).with_model("gpt-test"))
            .expect("model");
    if streaming {
        model = model.with_force_stream(true);
    } else {
        model = model.with_force_stream(false);
    }
    let node = NodeId::from("model");
    let writer = StreamWriter::noop();
    let ctx = context(&node, &writer);
    let output = model
        .invoke_response(&[Message::user("hi")], &ctx)
        .await
        .expect("invoke_response");

    assert_eq!(output.message, Message::assistant("hello"));
    let usage = output.usage.expect("usage");
    assert_eq!(usage.prompt_tokens, 10);
    assert_eq!(usage.completion_tokens, 5);
    assert_eq!(usage.total_tokens, 15);
    assert_eq!(output.finish_reason.as_deref(), Some("stop"));
    assert_eq!(output.model.as_deref(), Some("gpt-test"));
    assert!(output.id.is_some());
}

#[tokio::test]
async fn openai_invoke_response_preserves_usage() {
    assert_usage(false).await;
    assert_usage(true).await;
}
