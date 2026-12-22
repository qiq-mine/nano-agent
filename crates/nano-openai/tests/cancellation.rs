//! Cooperative cancellation for OpenAI HTTP requests, SSE streams, and models.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use nano_prebuilt::{ChatModel, Message, ModelContext};
use nano_stream::{CancellationToken, StreamWriter};
use nano_types::{ErrorCode, NodeId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

async fn read_request_headers(stream: &mut TcpStream) {
    let mut buffer = Vec::new();
    loop {
        let mut chunk = [0u8; 1024];
        let read = stream.read(&mut chunk).await.expect("read request");
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
}

#[tokio::test]
async fn chat_completion_with_cancel_stops_stalled_request() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let accepted = Arc::new(Notify::new());
    let notify = Arc::clone(&accepted);
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        read_request_headers(&mut stream).await;
        notify.notify_one();
        std::future::pending::<()>().await;
    });
    let client = nano_openai::OpenAiClient::new(
        nano_openai::OpenAiConfig::new(format!("http://{addr}")).with_model("m"),
    )
    .expect("client");
    let request = nano_openai::ChatRequest::new("m", vec![Message::user("hi")]);
    let token = CancellationToken::new();
    let call = {
        let token = token.clone();
        tokio::spawn(async move { client.chat_completion_with_cancel(&request, &token).await })
    };
    tokio::time::timeout(Duration::from_secs(2), accepted.notified())
        .await
        .expect("request reached server");
    token.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), call)
        .await
        .expect("cancel returns promptly")
        .expect("join")
        .expect_err("cancelled");
    assert!(matches!(error, nano_openai::OpenAiError::Cancelled));
    server.abort();
}

#[tokio::test]
async fn chat_completion_stream_with_cancel_stops_mid_stream() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let deltas = Arc::new(AtomicUsize::new(0));
    let delta_counter = Arc::clone(&deltas);
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        read_request_headers(&mut stream).await;
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .await
            .expect("headers");
        let payload = b"data: {\"id\":\"c1\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n";
        let chunk = format!("{:x}\r\n", payload.len());
        stream
            .write_all(chunk.as_bytes())
            .await
            .expect("chunk size");
        stream.write_all(payload).await.expect("chunk body");
        stream.write_all(b"\r\n").await.expect("chunk end");
        stream.flush().await.expect("flush");
        std::future::pending::<()>().await;
    });
    let client = nano_openai::OpenAiClient::new(
        nano_openai::OpenAiConfig::new(format!("http://{addr}")).with_model("m"),
    )
    .expect("client");
    let request = nano_openai::ChatRequest::new("m", vec![Message::user("hi")]);
    let token = CancellationToken::new();
    let call = {
        let token = token.clone();
        let deltas = Arc::clone(&deltas);
        tokio::spawn(async move {
            client
                .chat_completion_stream_with_cancel(&request, &token, |_delta| {
                    deltas.fetch_add(1, Ordering::SeqCst);
                })
                .await
        })
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while delta_counter.load(Ordering::SeqCst) == 0 {
        assert!(tokio::time::Instant::now() < deadline, "no delta received");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    token.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), call)
        .await
        .expect("cancel returns promptly")
        .expect("join")
        .expect_err("cancelled stream");
    assert!(matches!(error, nano_openai::OpenAiError::Cancelled));
    server.abort();
}

#[tokio::test]
async fn openai_chat_model_observes_model_context_cancel_token() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let accepted = Arc::new(Notify::new());
    let notify = Arc::clone(&accepted);
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        read_request_headers(&mut stream).await;
        notify.notify_one();
        std::future::pending::<()>().await;
    });
    let model = nano_openai::OpenAiChatModel::new(
        nano_openai::OpenAiConfig::new(format!("http://{addr}"))
            .with_model("m")
            .with_read_timeout(Duration::from_secs(30)),
    )
    .expect("model");
    let token = CancellationToken::new();
    let writer = StreamWriter::noop().with_cancel_token(token.clone());
    let node = NodeId::new("model");
    let call = tokio::spawn(async move {
        let messages = [Message::user("hi")];
        let ctx = ModelContext {
            node: &node,
            tools: &[],
            writer: &writer,
        };
        model.invoke_response(&messages, &ctx).await
    });
    tokio::time::timeout(Duration::from_secs(2), accepted.notified())
        .await
        .expect("request reached server");
    token.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), call)
        .await
        .expect("cancel returns promptly")
        .expect("join")
        .expect_err("cancelled model");
    assert_eq!(error.error_code(), ErrorCode::NodeCancelled);
    server.abort();
}
