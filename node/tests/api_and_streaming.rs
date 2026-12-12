use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use animus_node::core::ModelOutputItem;
use animus_node::network::{ApiState, build_api_router};
use animus_node::runtime::{
    BoxFuture, CharacterConfig, LlmProvider, ModelRequest, NodeConfig, PluginRegistry,
    RUN_JS_TOOL_NAME, ResponsesClient, RuntimeStreamEvent, StreamDelta, StreamDeltaField,
    register_coding_tools,
};
use animus_node::storage::{DataPaths, SqliteStore, StoreHandle};
use axum::http::header;
use axum::response::IntoResponse;
use axum::{Router, routing::post};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("animus-{prefix}-{}", Uuid::now_v7()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct StreamingMockLlm {
    turn: AtomicUsize,
}

impl LlmProvider for StreamingMockLlm {
    fn complete<'a>(
        &'a self,
        _request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        Box::pin(async { Ok(vec![]) })
    }

    fn complete_stream<'a>(
        &'a self,
        _request: ModelRequest<'a>,
        delta_tx: mpsc::Sender<StreamDelta>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        let step = self.turn.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if step == 0 {
                let _ = delta_tx
                    .send(StreamDelta {
                        field: StreamDeltaField::ReasoningSummary,
                        item_id: Some("rs_1".into()),
                        call_id: None,
                        delta: "Let's read workspace".into(),
                    })
                    .await;
                let code_json = json!({ "code": "return 7 * 6;" }).to_string();
                let _ = delta_tx
                    .send(StreamDelta {
                        field: StreamDeltaField::ToolArguments,
                        item_id: None,
                        call_id: Some("call_1".into()),
                        delta: code_json.clone(),
                    })
                    .await;
                Ok(vec![
                    ModelOutputItem::Reasoning {
                        item_id: Some("rs_1".into()),
                        summary: vec!["Let's read workspace".into()],
                        encrypted_content: Some("enc_1".into()),
                    },
                    ModelOutputItem::ToolCall {
                        call_id: "call_1".into(),
                        tool_name: RUN_JS_TOOL_NAME.into(),
                        arguments_json: code_json,
                    },
                ])
            } else {
                let _ = delta_tx
                    .send(StreamDelta {
                        field: StreamDeltaField::Message,
                        item_id: None,
                        call_id: None,
                        delta: "Result is ".into(),
                    })
                    .await;
                let _ = delta_tx
                    .send(StreamDelta {
                        field: StreamDeltaField::Message,
                        item_id: None,
                        call_id: None,
                        delta: "42.".into(),
                    })
                    .await;
                Ok(vec![ModelOutputItem::Message {
                    text: "Result is 42.".into(),
                }])
            }
        })
    }
}

#[tokio::test]
async fn api_config_characters_memory_and_field_tagged_sse_stream_work_end_to_end() {
    let dir = TempDir::new("api-sse");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let workspace = dir.path.join("ws");
    fs::create_dir_all(&workspace).unwrap();

    let config = NodeConfig::load_or_create(&paths.root().join("config.json"), workspace.clone())
        .expect("init config");
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let plugins = PluginRegistry::new();
    register_coding_tools(&plugins, workspace, paths.blobs_dir.clone(), None).unwrap();

    let state = ApiState::new(paths.clone(), store, plugins, config).with_llm_override(Arc::new(
        StreamingMockLlm {
            turn: AtomicUsize::new(0),
        },
    ));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, build_api_router(state))
            .await
            .unwrap();
    });

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}");

    // 1. Patch node config & verify api_key redaction + persistence.
    let patched: Value = http
        .patch(format!("{base}/api/v1/config"))
        .json(&json!({
            "llm": { "api_key": "sk-secret", "default_model": "gpt-5.2" },
            "sandbox": { "default_timeout_ms": 90000 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched["llm"]["api_key_set"], json!(true));
    assert_eq!(patched["llm"]["default_model"], json!("gpt-5.2"));
    assert_eq!(patched["sandbox"]["default_timeout_ms"], json!(90000));
    assert!(patched["llm"].get("api_key").is_none());

    // 2. Create character & manually edit Layer 1 Soul.
    let char_cfg = CharacterConfig::new("cloudra", "Cloudra", "Be direct.", "gpt-5.2");
    http.post(format!("{base}/api/v1/characters"))
        .json(&char_cfg)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let mem_put: Value = http
        .put(format!("{base}/api/v1/characters/cloudra/memory/soul"))
        .json(&json!({ "content": "A green dragon wandering across devices." }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mem_put["revision"], json!(1));

    // 3. List tools.
    let tools_res: Value = http
        .get(format!("{base}/api/v1/tools"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(tools_res["tools"].as_array().unwrap().len() >= 6);

    // 4. Stream a multi-step turn over SSE and verify field tags on every delta.
    let sse_text = http
        .post(format!("{base}/api/v1/characters/cloudra/messages/stream"))
        .json(&json!({ "text": "compute 7*6" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();

    let mut events = Vec::new();
    for frame in sse_text.split("\n\n") {
        for line in frame.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                let trimmed = data.trim();
                if !trimmed.is_empty()
                    && let Ok(ev) = serde_json::from_str::<RuntimeStreamEvent>(trimmed)
                {
                    events.push(ev);
                }
            }
        }
    }

    assert!(events
        .iter()
        .any(|e| matches!(e, RuntimeStreamEvent::TurnStarted { .. })));
    assert!(events.iter().any(|e| matches!(
        e,
        RuntimeStreamEvent::Delta {
            field: StreamDeltaField::ReasoningSummary,
            delta,
            ..
        } if delta.contains("workspace")
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        RuntimeStreamEvent::Delta {
            field: StreamDeltaField::ToolArguments,
            ..
        }
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        RuntimeStreamEvent::ToolFinished {
            output,
            is_error: false,
            ..
        } if output.contains("42")
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        RuntimeStreamEvent::Delta {
            field: StreamDeltaField::Message,
            delta,
            ..
        } if delta == "42."
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        RuntimeStreamEvent::TurnCompleted {
            steps_executed: 2,
            final_message: Some(msg),
            ..
        } if msg == "Result is 42."
    )));

    server.abort();
}

#[tokio::test]
async fn responses_client_parses_upstream_sse_stream_with_field_tags() {
    let sse_body = concat!(
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_a\",\"delta\":\"Thinking...\"}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_a\",\"delta\":\"Hello \"}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_a\",\"delta\":\"world\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"reasoning\",\"id\":\"rs_a\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"Thinking...\"}],\"encrypted_content\":\"enc_a\"},{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello world\"}]}]}}\n\n",
    );

    let app = Router::new().route(
        "/v1/responses",
        post(move || async move {
            ([(header::CONTENT_TYPE, "text/event-stream")], sse_body).into_response()
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let client = ResponsesClient::with_http_client(http, format!("http://{addr}/v1"), "sk-test");
    let (tx, mut rx) = mpsc::channel(16);

    let outputs = client
        .complete_stream(
            ModelRequest {
                model: "gpt-5",
                input: &[],
                prompt_cache_key: None,
            },
            tx,
        )
        .await
        .expect("upstream SSE stream");

    server.abort();

    let mut deltas = Vec::new();
    while let Some(d) = rx.recv().await {
        deltas.push(d);
    }
    assert_eq!(deltas.len(), 3);
    assert_eq!(deltas[0].field, StreamDeltaField::ReasoningSummary);
    assert_eq!(deltas[1].field, StreamDeltaField::Message);
    assert_eq!(deltas[2].delta, "world");
    assert_eq!(outputs.len(), 2);
}

struct WakeupRecordingLlm {
    models_seen: std::sync::Mutex<Vec<String>>,
}

impl LlmProvider for WakeupRecordingLlm {
    fn complete<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        self.models_seen
            .lock()
            .unwrap()
            .push(request.model.to_string());

        let last_msg = request
            .input
            .iter()
            .rev()
            .find_map(|item| match item {
                animus_node::core::ContextItem::Message { content, .. } => Some(content.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let has_tool_output = request.input.iter().any(|item| {
            matches!(item, animus_node::core::ContextItem::FunctionCallOutput { output, .. } if output.contains("running"))
        });

        Box::pin(async move {
            if last_msg.contains("[background_task_finished]") {
                return Ok(vec![ModelOutputItem::Message {
                    text: "Proactive wakeup: background job finished!".into(),
                }]);
            }
            if last_msg.contains("start_bg_job") && !has_tool_output {
                return Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "call_bg_1".into(),
                    tool_name: RUN_JS_TOOL_NAME.into(),
                    arguments_json: json!({
                        "code": r#"return await callTool("bash", { command: "sleep 0.15 && echo wake_ok", wait_ms: 40 });"#
                    })
                    .to_string(),
                }]);
            }
            Ok(vec![ModelOutputItem::Message {
                text: "Ack.".into(),
            }])
        })
    }
}

#[tokio::test]
async fn cached_runtime_eviction_and_background_bash_proactive_wakeup_stream() {
    use animus_node::network::ServerPushEvent;
    use futures_util::StreamExt;
    use std::time::Duration;

    let dir = TempDir::new("cached-rt-wakeup");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let workspace = dir.path.join("ws");
    fs::create_dir_all(&workspace).unwrap();

    let cfg = NodeConfig::default_for_root(workspace.clone());
    cfg.save_atomic(&paths.root().join("config.json")).unwrap();

    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let plugins = PluginRegistry::new();
    plugins.register_tool_docs_capability().unwrap();

    let (completion_tx, completion_rx) = mpsc::channel(32);
    register_coding_tools(
        &plugins,
        workspace,
        paths.blobs_dir.clone(),
        Some(completion_tx),
    )
    .unwrap();

    let llm = Arc::new(WakeupRecordingLlm {
        models_seen: std::sync::Mutex::new(Vec::new()),
    });
    let state = ApiState::new(paths, store, plugins, cfg).with_llm_override(llm.clone());
    let worker = state.spawn_task_completion_worker(completion_rx);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, build_api_router(state))
            .await
            .unwrap();
    });

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}");

    // Create character with initial model `model-v1`.
    http.post(format!("{base}/api/v1/characters"))
        .json(&CharacterConfig::new(
            "cloudra",
            "Cloudra",
            "Be concise.",
            "model-v1",
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // 1. First turn uses cached runtime with `model-v1`.
    http.post(format!("{base}/api/v1/characters/cloudra/messages"))
        .json(&json!({ "text": "hello 1" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // 2. Patch model -> evicts cache -> next turn uses `model-v2`.
    http.patch(format!("{base}/api/v1/characters/cloudra"))
        .json(&json!({ "model": "model-v2" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // Subscribe to global proactive SSE stream before launching slow bash job.
    let sse_resp = http
        .get(format!("{base}/api/v1/events/stream"))
        .send()
        .await
        .unwrap();
    assert!(sse_resp.status().is_success());
    let mut sse_stream = sse_resp.bytes_stream();

    // Trigger a turn that starts a slow bash command (moves to background after 40ms).
    http.post(format!("{base}/api/v1/characters/cloudra/messages"))
        .json(&json!({ "text": "start_bg_job" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // Read proactive events from `/api/v1/events/stream` until we see both task finish & proactive wakeup reply.
    let mut saw_task_done = false;
    let mut saw_proactive_reply = false;
    let mut buf = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !(saw_task_done && saw_proactive_reply) {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_secs(2), sse_stream.next()).await
        {
            buf.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(idx) = buf.find("\n\n") {
                let frame = buf[..idx].to_string();
                buf = buf[idx + 2..].to_string();
                for line in frame.lines() {
                    if let Some(json_str) = line.strip_prefix("data:") {
                        if let Ok(ev) = serde_json::from_str::<ServerPushEvent>(json_str.trim()) {
                            match ev {
                                ServerPushEvent::BackgroundTaskFinished {
                                    character_id,
                                    exit_code,
                                    ..
                                } => {
                                    assert_eq!(character_id.as_deref(), Some("cloudra"));
                                    assert_eq!(exit_code, Some(0));
                                    saw_task_done = true;
                                }
                                ServerPushEvent::CharacterStream {
                                    character_id,
                                    event:
                                        RuntimeStreamEvent::TurnCompleted {
                                            final_message: Some(msg),
                                            ..
                                        },
                                } => {
                                    assert_eq!(character_id, "cloudra");
                                    if msg.contains("Proactive wakeup") {
                                        saw_proactive_reply = true;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
    }

    assert!(saw_task_done, "must receive BackgroundTaskFinished over SSE");
    assert!(
        saw_proactive_reply,
        "must receive character's proactive wakeup reply over SSE"
    );

    let seen = llm.models_seen.lock().unwrap().clone();
    assert_eq!(seen.first().map(String::as_str), Some("model-v1"));
    assert!(seen.iter().any(|m| m == "model-v2"));

    worker.abort();
    server.abort();
}

#[tokio::test]
async fn mobile_disconnect_and_retry_runs_one_turn_and_recovers_reply() {
    use animus_node::network::p2p::ClientRpcHandler;
    use animus_node::network::{ANIMUS_RPC_ALPN, P2pNode, PeerScope};
    use iroh::{Endpoint, RelayMode, endpoint::presets};
    use std::time::Duration;
    use tokio::io::AsyncBufReadExt;

    struct LongReply {
        disconnected: tokio::sync::Notify,
        calls: AtomicUsize,
    }

    impl LlmProvider for LongReply {
        fn complete<'a>(&'a self, _: ModelRequest<'a>) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
            unreachable!("mobile chat requests streaming")
        }

        fn complete_stream<'a>(&'a self, _: ModelRequest<'a>, tx: mpsc::Sender<StreamDelta>)
            -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.disconnected.notified().await;
                // More than the combined forwarding buffers: a stranded receiver
                // would prevent the engine from ever committing the final step.
                for _ in 0..512 {
                    tx.send(StreamDelta {
                        field: StreamDeltaField::Message, item_id: None, call_id: None,
                        delta: "x".into(),
                    }).await.unwrap();
                }
                Ok(vec![ModelOutputItem::Message { text: "saved reply".into() }])
            })
        }
    }

    let dir = TempDir::new("mobile-recovery");
    let paths = DataPaths::from_root(&dir.path);
    let cfg = NodeConfig::default_for_root(dir.path.clone());
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let plugins = PluginRegistry::new();
    let model = Arc::new(LongReply { disconnected: tokio::sync::Notify::new(), calls: AtomicUsize::new(0) });
    let state = ApiState::new(paths.clone(), store.clone(), plugins.clone(), cfg)
        .with_llm_override(model.clone());
    state.save_character(&CharacterConfig::new("test", "Test", "Say hello", "mock")).unwrap();
    let host = P2pNode::start("mac", &paths.device_key, state.peers.clone(), store, plugins, None, false).await.unwrap();
    host.set_client_handler(Arc::new(state.clone()));
    let phone = Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled).bind().await.unwrap();
    // Capabilities alone is not enough to open ClientChatStream.
    state.peers.upsert_peer(&phone.id().to_string(), "phone", [PeerScope::Capabilities]).unwrap();
    {
        let conn = phone.connect(host.endpoint_addr(), ANIMUS_RPC_ALPN).await.unwrap();
        let (mut tx, rx) = conn.open_bi().await.unwrap();
        let frame = json!({"type": "client_chat_stream_v2", "character_id": "test", "content": "denied"});
        tx.write_all(frame.to_string().as_bytes()).await.unwrap();
        tx.finish().unwrap();
        let mut reader = tokio::io::BufReader::new(rx);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let err: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(err["type"], "error");
        assert!(err["message"].as_str().unwrap_or("").contains("forbidden"));
        conn.close(0u32.into(), b"done");
    }

    state.peers.upsert_peer(&phone.id().to_string(), "phone", [PeerScope::ClientChat]).unwrap();
    let id = Uuid::new_v4();
    let payload = json!({"request_id": id, "character_id":"test", "content":"hello"});
    let conn = phone.connect(host.endpoint_addr(), ANIMUS_RPC_ALPN).await.unwrap();
    let (mut tx, rx) = conn.open_bi().await.unwrap();
    let mut frame = payload.clone();
    frame["type"] = json!("client_chat_stream_v2");
    tx.write_all(frame.to_string().as_bytes()).await.unwrap();
    tx.finish().unwrap();
    let mut reader = tokio::io::BufReader::new(rx);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let receipt: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(receipt["type"], "turn_started");
    conn.close(0u32.into(), b"app killed");
    drop(reader);
    model.disconnected.notify_one();

    // An independent scheduled delivery can race the dying foreground stream.
    let recovered = tokio::time::timeout(Duration::from_secs(10),
        state.handle_call("accept_mobile_chat", &payload.to_string())).await.unwrap().unwrap();
    let recovered: Value = serde_json::from_str(&recovered).unwrap();
    assert_eq!(recovered["experience_id"], receipt["experience_id"]);
    let history = json!({"character_id":"test", "experience_id":receipt["experience_id"]});
    let history: Value = serde_json::from_str(&state.handle_call("get_active_stream", &history.to_string()).await.unwrap()).unwrap();
    let messages = history["messages"].as_array().unwrap();
    assert_eq!(messages.iter().filter(|item| item["role"] == "user").count(), 1);
    assert_eq!(messages[0]["id"], id.to_string());
    assert_eq!(messages.last().unwrap()["content"], "saved reply");
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn model_routes_account_for_streams_cache_and_prevent_concurrent_budget_overrun() {
    use animus_node::runtime::usage::{ModelPolicy, Rates};
    let dir = TempDir::new("rates");
    let paths = DataPaths::from_root(&dir.path);
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let app = Router::new().route("/responses", post(move |axum::Json(body): axum::Json<Value>| {
        count.fetch_add(1, Ordering::SeqCst);
        async move {
            if body["model"] == "main" {
                return axum::http::StatusCode::TOO_MANY_REQUESTS.into_response();
            }
            let data = json!({"output":[], "usage":{
                "input_tokens":100, "input_tokens_details":{"cached_tokens":60}, "output_tokens":5
            }});
            if body["stream"] == true {
                assert_eq!(body["model"], "fallback");
                let frame = json!({"type":"response.completed", "response":data});
                format!("data: {frame}\n\n").into_response()
            } else {
                assert_eq!(body["model"], "small");
                axum::Json(data).into_response()
            }
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let rates = Rates { input: 1000, cached: 100, output: 2000 };
    let policy = ModelPolicy {
        background: "small".into(), fallback: "fallback".into(),
        monthly_budget_nanos: 112_000, monthly_tokens: 0,
        rates: ["main", "fallback", "small"].into_iter().map(|s| (s.into(), rates.clone())).collect(),
    };
    let client = ResponsesClient::with_http_client(
        reqwest::Client::builder().no_proxy().build().unwrap(), base, "test",
    ).metered(policy, store.clone(), Arc::default());
    let chat = || ModelRequest { model:"main", input:&[], prompt_cache_key:Some("node:user") };
    let background = || ModelRequest { model:"main", input:&[], prompt_cache_key:None };
    let (tx, _rx) = mpsc::channel(2);
    client.complete_stream(chat(), tx).await.unwrap();
    let (a, b) = tokio::join!(client.complete(background()), client.complete(background()));
    assert_ne!(a.is_ok(), b.is_ok());
    assert!(client.complete(background()).await.unwrap_err().contains("budget"));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    let reopened = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let totals = reopened.usage(None).await.unwrap();
    assert_eq!(totals.len(), 2);
    for model in totals {
        assert_eq!(model.calls, 1);
        assert_eq!(model.redirected, 1);
        assert_eq!(model.cached, 60);
        assert_eq!(model.cost_nanos, 56_000);
    }
    server.abort();
}

#[tokio::test]
async fn adding_a_rate_fills_missing_prices_but_does_not_reprice_old_calls() {
    use animus_node::runtime::usage::{ModelPolicy, Rates, Usage};
    let dir = TempDir::new("pricing");
    let paths = DataPaths::from_root(&dir.path);
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    for cost in [Some(71), None] {
        store.usage(Some(Usage {
            model: "standard".into(), requested: "standard".into(),
            input: Some(20), cached: Some(10), output: Some(5), cost_nanos: cost,
        })).await.unwrap();
    }
    let mut policy = ModelPolicy::default();
    assert_eq!(policy.totals(&store).await.unwrap()[0].unpriced, 1);
    policy.rates.insert("standard".into(), Rates { input: 2, cached: 1, output: 3 });
    let rows = policy.totals(&store).await.unwrap();
    assert_eq!(rows[0].cost_nanos, 71 + 20 + 10 + 15);
    assert_eq!(rows[0].unpriced, 0);
}
