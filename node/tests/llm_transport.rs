use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use animus_node::core::ModelOutputItem;
use animus_node::runtime::{LlmProvider, ModelRequest, ResponsesClient};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const OK_BODY: &str =
    r#"{"output":[{"type":"message","content":[{"type":"output_text","text":"recovered"}]}]}"#;

fn request<'a>(model: &'a str) -> ModelRequest<'a> {
    ModelRequest {
        model,
        input: &[],
        prompt_cache_key: None,
        reasoning_effort: None,
    }
}

async fn spawn_server(
    connections: Arc<AtomicUsize>,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let attempt = connections.fetch_add(1, Ordering::SeqCst);
            if attempt == 0 {
                // Drop the connection before any response headers are sent.
                drop(socket);
                continue;
            }
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                OK_BODY.len(),
                OK_BODY
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
            return;
        }
    });
    (addr, server)
}

fn client(addr: std::net::SocketAddr) -> ResponsesClient {
    let http = reqwest::Client::builder()
        .no_proxy()
        .http1_only()
        .build()
        .unwrap();
    ResponsesClient::with_http_client(http, format!("http://{addr}/v1"), "sk-test")
}

#[tokio::test]
async fn responses_client_retries_send_failure_before_response() {
    let connections = Arc::new(AtomicUsize::new(0));
    let (addr, server) = spawn_server(connections.clone()).await;
    let client = client(addr);

    let completion = client
        .complete_with_usage(request("test-model"))
        .await
        .expect("a transient send failure before any response should be retried");
    assert_eq!(
        completion.items,
        vec![ModelOutputItem::Message {
            text: "recovered".into()
        }]
    );
    assert_eq!(connections.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn responses_client_bounds_retries_and_keeps_the_cause() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let seen = connections.clone();
    let server = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            seen.fetch_add(1, Ordering::SeqCst);
            drop(socket);
        }
    });
    let client = client(addr);

    let error = client
        .complete_with_usage(request("test-model"))
        .await
        .expect_err("all attempts should fail");
    assert_eq!(connections.load(Ordering::SeqCst), 3);
    assert!(error.contains("(attempt 3)"), "unexpected error: {error}");
    assert!(
        error.contains(": "),
        "error should keep the underlying transport cause: {error}"
    );
    server.abort();
}
