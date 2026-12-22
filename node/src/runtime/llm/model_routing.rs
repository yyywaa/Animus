//! Drive the desktop HTTP routes through the real runtime and both wire codecs.
//! Only the upstream provider is simulated. No API keys or system keychain needed.
use crate::network::{ApiState, build_api_router};
use crate::runtime::{NodeConfig, PluginRegistry, RuntimeStreamEvent, StreamDeltaField};
use crate::storage::{DataPaths, LocalVault, SqliteStore, StoreHandle, VaultUnlockMode};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, Uri, header},
    response::IntoResponse,
    routing::post,
};
use serde_json::{Value, json};
use std::sync::{Arc, RwLock};
use tokio::{net::TcpListener, sync::mpsc};
use tower::ServiceExt;
use uuid::Uuid;

// Keep reqwest's final method, URL, headers and serialized bytes even without sockets.
pub(super) async fn dispatch(router: &Router, req: reqwest::Request) -> reqwest::Response {
    assert_eq!(
        req.url().origin().ascii_serialization(),
        "http://provider.invalid"
    );
    let req: Request<reqwest::Body> = req.try_into().unwrap();
    let resp = router.clone().oneshot(req.map(Body::new)).await.unwrap();
    let (parts, body) = resp.into_parts();
    axum::http::Response::from_parts(parts, to_bytes(body, 1 << 20).await.unwrap()).into()
}

struct Received {
    uri: Uri,
    headers: HeaderMap,
    body: Value,
}

fn provider(tx: mpsc::UnboundedSender<Received>) -> Router {
    Router::new().route("/{provider}/v1/{*endpoint}", post(
        move |uri: Uri, headers: HeaderMap, Json(body): Json<Value>| async move {
            let chat = uri.path().ends_with("/chat/completions");
            let unavailable = body["model"] == "unavailable";
            tx.send(Received { uri, headers, body }).unwrap();
            if unavailable {
                return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            let sse = if chat {
                "data: {\"choices\":[{\"delta\":{\"content\":\"chat-ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
            } else {
                concat!(
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"responses-ok\"}\n\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"responses-ok\"}]}]}}\n\n"
                )
            };
            ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
        }
    ))
}

async fn call(app: &Router, method: &str, path: &str, data: Value) -> String {
    let req = Request::builder()
        .method(method)
        .uri(format!("/api/v1/{path}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(data.to_string()))
        .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let text = String::from_utf8(
        to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(status.is_success(), "{path}: {status} {text}");
    assert!(
        !text.contains("test-key-"),
        "credential returned to desktop"
    );
    text
}

async fn turn(
    app: &Router,
    rx: &mut mpsc::UnboundedReceiver<Received>,
    character: &str,
    key: &str,
    model: &str,
    effort: Option<&str>,
) {
    let marker = format!("{character}-{}", Uuid::new_v4());
    let stream = call(
        app,
        "POST",
        &format!("characters/{character}/messages/stream"),
        json!({"text":marker}),
    )
    .await;
    let req = rx
        .try_recv()
        .unwrap_or_else(|_| panic!("No provider request: {stream}"));
    let req = if model == "backup" {
        assert_eq!(req.body["model"], "unavailable");
        let retry = rx.try_recv().expect("503 should select the local fallback");
        assert_eq!(req.uri, retry.uri);
        assert_eq!(
            req.headers[header::AUTHORIZATION],
            retry.headers[header::AUTHORIZATION]
        );
        assert_eq!(req.body["input"], retry.body["input"]);
        retry
    } else {
        req
    };
    assert!(rx.is_empty(), "duplicate provider call");
    assert_eq!(
        req.headers[header::AUTHORIZATION],
        format!("Bearer test-key-{key}")
    );
    assert_eq!(req.headers[header::CONTENT_TYPE], "application/json");
    let body = req.body;
    assert_eq!(body["model"], model);
    assert_eq!(body["stream"], true);
    assert!(!body.to_string().contains("test-key-"));
    let peer = if character == "endra" {
        "cloudra-"
    } else {
        "endra-"
    };
    assert!(!body.to_string().contains(peer), "cross-character history");
    let (messages, answer) = if key == "chat" {
        assert_eq!(req.uri.path(), "/other/v1/chat/completions");
        assert_eq!(body["reasoning_effort"].as_str(), effort);
        assert!(body.get("input").is_none() && body.get("reasoning").is_none());
        assert_eq!(body["tools"][0]["function"]["name"], "run_js");
        (&body["messages"], "chat-ok")
    } else {
        assert_eq!(req.uri.path(), "/shared/v1/responses");
        assert_eq!(body["reasoning"]["effort"].as_str(), effort);
        assert!(body.get("messages").is_none() && body.get("reasoning_effort").is_none());
        assert_eq!(body["store"], false);
        assert_eq!(body["tools"][0]["name"], "run_js");
        (&body["input"], "responses-ok")
    };
    assert!(
        messages
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "user" && m["content"].to_string().contains(&marker))
    );
    let events: Vec<RuntimeStreamEvent> = stream
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert!(events.iter().any(|e| matches!(e, RuntimeStreamEvent::Delta { field:StreamDeltaField::Message, delta, .. } if delta == answer)), "{stream}");
    assert!(events.iter().any(|e| matches!(e, RuntimeStreamEvent::TurnCompleted { final_message:Some(s), .. } if s == answer)), "{stream}");
}

struct Scratch(std::path::PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn exercise(tcp: bool) {
    let dir = Scratch(std::env::temp_dir().join(format!("animus-wire-{}", Uuid::new_v4())));
    let paths = DataPaths::from_root(&dir.0);
    paths.ensure_dirs().unwrap();
    let vault =
        LocalVault::unlock_or_init(&dir.0.join("vault.enc"), VaultUnlockMode::HexKey([7; 32]))
            .unwrap();
    let db = SqliteStore::open_encrypted(
        &paths.ledger_db,
        vault.db_key(),
        Arc::new(RwLock::new(vault)),
    )
    .unwrap();
    let mut state = ApiState::new(
        paths,
        StoreHandle::spawn(db),
        PluginRegistry::new(),
        NodeConfig::default_for_root(dir.0.clone()),
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    let upstream = provider(tx);
    let origin = if tcp {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        format!("http://{addr}")
    } else {
        state.test_upstream = Some(upstream);
        "http://provider.invalid".into()
    };
    let app = build_api_router(state);
    for id in ["first", "second", "chat"] {
        let (prefix, backend) = if id == "chat" {
            ("other", "chat_completions")
        } else {
            ("shared", "responses")
        };
        call(
            &app,
            "PATCH",
            "config",
            json!({"llm":{"connection":{
                "id":id,"name":id,"backend":backend,"base_url":format!("{origin}/{prefix}/v1"),
                "api_key":format!("test-key-{id}")
            }}}),
        )
        .await;
    }
    call(
        &app,
        "PATCH",
        "config",
        json!({"llm":{"connection_id":"first","default_model":"main","reasoning_effort":"low"}}),
    )
    .await;
    for id in ["endra", "cloudra"] {
        call(
            &app,
            "POST",
            "characters",
            json!({"character_id":id,"display_name":id,
            "base_instructions":"","connection_id":"global","model":"main"}),
        )
        .await;
        turn(&app, &mut rx, id, "first", "main", Some("low")).await;
    }
    // Same URL and model, different credentials. Neither role may reuse the other's auth.
    call(
        &app,
        "PATCH",
        "characters/endra",
        json!({"connection_id":"second","model":"main","reasoning_effort":"high"}),
    )
    .await;
    turn(&app, &mut rx, "endra", "second", "main", Some("high")).await;
    turn(&app, &mut rx, "cloudra", "first", "main", Some("low")).await;
    // Change the global protocol while both runtime caches are warm.
    call(
        &app,
        "PATCH",
        "config",
        json!({"llm":{"connection_id":"chat","default_model":"new","reasoning_effort":"medium"}}),
    )
    .await;
    turn(&app, &mut rx, "cloudra", "chat", "new", Some("medium")).await;
    turn(&app, &mut rx, "endra", "second", "main", Some("high")).await;
    call(
        &app,
        "PATCH",
        "characters/endra",
        json!({"connection_id":"global"}),
    )
    .await;
    turn(&app, &mut rx, "endra", "chat", "new", Some("medium")).await;
    call(
        &app,
        "PATCH",
        "characters/endra",
        json!({"connection_id":"first","model":"solo","reasoning_effort":""}),
    )
    .await;
    turn(&app, &mut rx, "endra", "first", "solo", None).await;
    // Editing only the key must evict the old client even though the model is unchanged.
    call(
        &app,
        "PATCH",
        "config",
        json!({"llm":{"connection":{
            "id":"first", "name":"first", "backend":"responses",
            "base_url":format!("{origin}/shared/v1"), "api_key":"test-key-rotated"
        }}}),
    )
    .await;
    turn(&app, &mut rx, "endra", "rotated", "solo", None).await;
    call(&app, "PATCH", "characters/endra", json!({
        "connection_id":"first","model":"unavailable","fallback":"backup","background":"maintenance"
    })).await;
    turn(&app, &mut rx, "endra", "rotated", "backup", None).await;
    turn(&app, &mut rx, "cloudra", "chat", "new", Some("medium")).await;
}

#[tokio::test]
async fn scoped_model_requests_in_process() {
    tokio::time::timeout(std::time::Duration::from_secs(30), exercise(false))
        .await
        .unwrap();
}

#[tokio::test]
async fn scoped_model_requests_over_http() {
    tokio::time::timeout(std::time::Duration::from_secs(30), exercise(true))
        .await
        .unwrap();
}
