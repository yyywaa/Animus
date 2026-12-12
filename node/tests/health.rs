use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

#[tokio::test]
async fn health_endpoint_returns_ok_json() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("read local addr");

    let server = tokio::spawn(async move {
        axum::serve(listener, animus_node::network::build_router())
            .await
            .expect("serve router");
    });

    let mut stream = TcpStream::connect(addr).await.expect("connect to server");
    stream
        .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .expect("send HTTP request");

    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("read HTTP response");

    server.abort();

    assert!(
        response.starts_with("HTTP/1.1 200 OK"),
        "unexpected status line: {response}"
    );
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .expect("HTTP response should contain headers and body");
    let parsed: serde_json::Value = serde_json::from_str(body).expect("valid JSON body");
    assert_eq!(parsed["status"], "ok");
    assert_eq!(parsed["service"], "animus-node");
}

#[tokio::test]
async fn diagnostics_is_guarded_and_includes_budget_without_disclosing_credentials() {
    use animus_node::network::{ApiState, build_api_router};
    use animus_node::runtime::{NodeConfig, PluginRegistry};
    use animus_node::storage::{DataPaths, SqliteStore, StoreHandle};
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;
    let dir = std::env::temp_dir().join(format!("animus-health-{}", uuid::Uuid::new_v4()));
    let paths = DataPaths::from_root(&dir);
    let db = SqliteStore::open_in_data_dir(&paths).unwrap();
    let connection = rusqlite::Connection::open(&paths.ledger_db).unwrap();
    // Model usage is optional; exercise its actual table shape when present.
    connection.execute_batch("CREATE TABLE IF NOT EXISTS model_usage (
        id INTEGER PRIMARY KEY, month TEXT NOT NULL DEFAULT (strftime('%Y-%m','now')),
        requested TEXT NOT NULL,model TEXT NOT NULL,input INTEGER,cached INTEGER,output INTEGER,cost_nanos INTEGER);
        INSERT INTO model_usage(requested,model,input,cached,output,cost_nanos)
            VALUES ('demo','demo',100,50,30,4500),('demo','demo',10,5,3,NULL);").unwrap();
    let store = StoreHandle::spawn(db);
    let corrected = store
        .diagnostics(r#"{"demo":{"input":4,"cached":2,"output":10}}"#.into())
        .await
        .unwrap();
    assert_eq!(corrected["usage"]["cost_nanos"], 4560);
    assert_eq!(corrected["usage"]["unknown"], 0);
    let mut config = NodeConfig::default_for_root(dir.clone());
    config.llm.api_key = "private-key".into();
    let state =
        ApiState::new(paths, store, PluginRegistry::new(), config).with_api_token("secret-token");
    state.health.service("sync", false);
    let app = build_api_router(state);
    let denied = app
        .clone()
        .oneshot(
            Request::get("/api/v1/diagnostics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), 401);
    let reply = app
        .oneshot(
            Request::get("/api/v1/diagnostics")
                .header("Authorization", "Bearer secret-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reply.status(), 200);
    let bytes = to_bytes(reply.into_body(), 4096).await.unwrap();
    let body = std::str::from_utf8(&bytes).unwrap();
    assert!(body.contains("unknown_cost") && body.contains("sync"));
    assert!(!body.contains("private-key") && !body.contains("secret-token"));
    drop(connection);
    let _ = std::fs::remove_dir_all(dir);
}
