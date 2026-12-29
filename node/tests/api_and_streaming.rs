mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use animus_node::core::{
    ChannelAction, EventEnvelope, EventPayload, MemberApprovalKind, ModelOutputItem, PhoneAction,
    participant_user,
};
use animus_node::network::{ApiState, build_api_router};
use animus_node::runtime::{
    BoxFuture, CharacterConfig, LlmProvider, ModelRequest, NodeConfig, PluginRegistry,
    RUN_JS_TOOL_NAME, ResponsesClient, RuntimeStreamEvent, StreamDelta, StreamDeltaField,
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
    common::register_coding_tools_for_test(&plugins, workspace, paths.blobs_dir.clone(), None).unwrap();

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
            "llm": { "connection": { "id":"openai", "name":"OpenAI", "backend":"responses",
                "base_url":"https://api.openai.com/v1", "api_key":"sk-secret" },
                "connection_id":"openai", "default_model": "gpt-5.2" },
            "sandbox": { "default_timeout_ms": 90000 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched["llm"]["connections"][0]["api_key_set"], json!(true));
    assert_eq!(patched["llm"]["default_model"], json!("gpt-5.2"));
    assert_eq!(patched["sandbox"]["default_timeout_ms"], json!(90000));
    assert!(!patched.to_string().contains("sk-secret"));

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
                reasoning_effort: None,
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
    common::register_coding_tools_for_test(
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

    // A newly connected subscriber must reconcile even when the node is idle.
    let mut initial = String::new();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !initial.contains("\n\n") {
            let chunk = sse_stream.next().await.unwrap().unwrap();
            initial.push_str(&String::from_utf8_lossy(&chunk));
        }
    })
    .await
    .unwrap();
    assert!(initial.contains(r#""type":"state_changed""#));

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
    use std::time::Duration;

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
                let step = self.calls.fetch_add(1, Ordering::SeqCst);
                if step < 2 {
                    self.disconnected.notified().await;
                }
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
    paths.ensure_dirs().unwrap();
    let cfg = NodeConfig::default_for_root(dir.path.clone());
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let vault = store.vault().await.unwrap();
    let plugins = PluginRegistry::new();
    let model = Arc::new(LongReply {
        disconnected: tokio::sync::Notify::new(),
        calls: AtomicUsize::new(0),
    });
    let state = ApiState::new(paths.clone(), store.clone(), plugins.clone(), cfg)
        .with_llm_override(model.clone());
    let char_cfg = CharacterConfig::new_with_uuid(Uuid::now_v7(), "Test", "Say hello", "mock");
    let char_uuid = char_cfg.character_uuid;
    state.save_character(&char_cfg).unwrap();

    // Bootstrap owner identity, DEK & initial CharacterPolicy.
    let (owner_user_id, owner_pk, dek_ver) = {
        let mut v = vault.write().unwrap();
        let (dek_ver, _) = v.ensure_character_dek(char_uuid).unwrap();
        let sk = v.user_signing_key().expect("vault has root key");
        (sk.user_id(), sk.verify_key().clone(), dek_ver)
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    state
        .users
        .upsert_verified("Owner", owner_pk.clone(), now_ms)
        .unwrap();
    let policy_env = animus_node::core::EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        now_ms,
        "local-host",
        animus_node::core::EventPayload::CharacterPolicyUpdated {
            policy: animus_node::core::CharacterPolicy {
                owner_user_id: owner_user_id.clone(),
                direct_chat_users: Default::default(),
                group_members: Default::default(),
                share_owner_private_memory_externally: false,
                sync_device_ids: Default::default(),
                territory_grants: Default::default(),
                revoked_device_ids: Default::default(),
                active_dek_version: dek_ver,
            },
            base_revision: 0,
            auth_claim: None,
        },
    )
    .unwrap();
    store.append_local(policy_env).await.unwrap();

    // Verify mobile recovery directly via ClientRpcHandler with owner CallerIdentity.
    use animus_crypto::DeviceTrustTier;
    use animus_node::network::CallerIdentity;
    let caller = CallerIdentity {
        user_id: owner_user_id.clone(),
        device_id: "phone-device".to_string(),
        tier: DeviceTrustTier::StandardDevice,
    };

    let id = Uuid::new_v4();
    let payload = json!({
        "request_id": id,
        "character_uuid": char_uuid,
        "character_id": char_uuid.to_string(),
        "content": "hello"
    });
    let (tx, mut rx) = mpsc::channel::<RuntimeStreamEvent>(16);
    let state_bg = state.clone();
    let caller_bg = caller.clone();
    let stream_task = tokio::spawn(async move {
        state_bg
            .handle_chat_stream(&caller_bg, char_uuid, None, "hello", Some(id), tx)
            .await
    });
    let first_event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let experience_id = match first_event {
        RuntimeStreamEvent::TurnStarted { experience_id, .. } => experience_id,
        other => panic!("expected TurnStarted, got {other:?}"),
    };
    // Simulate client disconnect by dropping receiver before model finishes.
    drop(rx);
    model.disconnected.notify_one();
    let _ = stream_task.await;

    // An independent scheduled delivery can race/recover without duplicating user input.
    let recovered = tokio::time::timeout(
        Duration::from_secs(10),
        state.handle_call(&caller, "accept_mobile_chat", &payload.to_string()),
    )
    .await
    .unwrap()
    .unwrap();
    let recovered: Value = serde_json::from_str(&recovered).unwrap();
    assert_eq!(recovered["experience_id"], json!(experience_id));
    let history = json!({
        "character_uuid": char_uuid,
        "character_id": char_uuid.to_string(),
        "experience_id": experience_id
    });
    let history: Value = serde_json::from_str(
        &state
            .handle_call(&caller, "get_active_stream", &history.to_string())
            .await
            .unwrap(),
    )
    .unwrap();
    let messages = history["messages"].as_array().unwrap();
    assert_eq!(messages.iter().filter(|item| item["role"] == "user").count(), 1);
    assert_eq!(messages[0]["id"], id.to_string());
    assert_eq!(messages.last().unwrap()["content"], "saved reply");
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);

    // A phone can steer the next running turn without waiting for its model call.
    let (tx, mut rx) = mpsc::channel(1024);
    let host = state.clone();
    let phone = caller.clone();
    let running = tokio::spawn(async move {
        host.handle_chat_stream(&phone, char_uuid, None, "start", Some(Uuid::new_v4()), tx).await
    });
    assert!(matches!(rx.recv().await, Some(RuntimeStreamEvent::TurnStarted { .. })));
    let steer_id = Uuid::new_v4();
    let (tx, mut receipt) = mpsc::channel(8);
    let host = state.clone();
    let phone = caller.clone();
    let steering = tokio::spawn(async move {
        host.handle_chat_stream(&phone, char_uuid, None, "change plan", Some(steer_id), tx).await
    });
    let queued = tokio::time::timeout(Duration::from_secs(2), receipt.recv()).await.unwrap();
    assert!(matches!(queued, Some(RuntimeStreamEvent::InputQueued { .. })));
    model.disconnected.notify_one();
    let mut injected = Vec::new();
    while let Some(event) = rx.recv().await {
        if let RuntimeStreamEvent::InputInjected { event_id, .. } = event {
            injected.push(event_id);
        }
    }
    running.await.unwrap().unwrap();
    steering.await.unwrap().unwrap();
    assert_eq!(injected, vec![steer_id]);
    assert!(matches!(receipt.recv().await, Some(RuntimeStreamEvent::InputAlreadyRecorded { .. })));
    assert_eq!(model.calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn api_users_delegation_policy_memory_slots_experiences_and_bilateral_grants() {
    use animus_crypto::{
        CharacterAuthClaim, DeviceDelegation, DeviceTrustTier, HybridSigningKey, PeerScope,
        XWingSecretKey, compute_user_id,
    };
    use animus_node::core::{ExperienceKind, GroupAccessRole, MemorySlot};

    let dir = TempDir::new("api-pqc-trust");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let workspace = dir.path.join("ws");
    fs::create_dir_all(&workspace).unwrap();

    let config = NodeConfig::load_or_create(&paths.root().join("config.json"), workspace.clone())
        .expect("init config");
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let plugins = PluginRegistry::new();
    let state = ApiState::new(paths.clone(), store.clone(), plugins, config);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, build_api_router(state))
            .await
            .unwrap();
    });

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}");

    // 1. Identity card endpoint returns root user_id & hybrid public key.
    let identity: Value = http
        .get(format!("{base}/api/v1/identity"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(identity["has_root_key"], json!(true));
    let owner_user_id = identity["user_id"].as_str().unwrap().to_string();
    assert!(owner_user_id.starts_with("u1:"));
    let owner_pk: animus_crypto::HybridVerifyKey =
        serde_json::from_value(identity["public_key"].clone()).unwrap();
    assert_eq!(compute_user_id(&owner_pk), owner_user_id);

    // 2. Trusted user CRUD + fingerprint verification.
    let alice_sk = HybridSigningKey::generate().unwrap();
    let alice_pk = alice_sk.verify_key().clone();
    let alice_uid = alice_sk.user_id();

    let created_user: Value = http
        .post(format!("{base}/api/v1/users"))
        .json(&json!({
            "label": "Alice",
            "public_key": alice_pk,
            "verified": false,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created_user["user_id"], json!(alice_uid));
    assert!(created_user["verified_at"].is_null());

    let verified_user: Value = http
        .post(format!("{base}/api/v1/users/{alice_uid}/verify"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(verified_user["verified_at"].as_i64().is_some());

    let listed_users: Value = http
        .get(format!("{base}/api/v1/users"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        listed_users["users"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["user_id"] == json!(alice_uid))
    );

    // 3. Offline DeviceDelegation signing endpoint.
    let phone_sig = HybridSigningKey::generate().unwrap();
    let phone_kem = XWingSecretKey::generate().unwrap();
    let del_resp: Value = http
        .post(format!("{base}/api/v1/identity/delegate-device"))
        .json(&json!({
            "device_id": "my-pixel-9",
            "device_sig_pk": phone_sig.verify_key(),
            "device_kem_pk": phone_kem.public_key(),
            "tier": DeviceTrustTier::StandardDevice,
            "ttl_ms": 86_400_000i64,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let delegation: DeviceDelegation =
        serde_json::from_value(del_resp["delegation"].clone()).unwrap();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    delegation
        .verify_for_device(&owner_pk, "my-pixel-9", now_ms)
        .expect("offline delegation must verify with owner public key");

    // 4. Create character by UUID & update CharacterPolicy + signed CharacterAuthClaim.
    let char_uuid = Uuid::now_v7();
    let char_cfg = CharacterConfig::new_with_uuid(char_uuid, "Cloudra", "Be direct.", "gpt-5.2");
    http.post(format!("{base}/api/v1/characters"))
        .json(&char_cfg)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // A repeated desktop upsert must not emit another revision-zero policy.
    http.post(format!("{base}/api/v1/characters"))
        .json(&char_cfg)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let initial: Value = http
        .get(format!("{base}/api/v1/characters/{char_uuid}/policy"))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(initial["policy_revision"], 1);
    assert_eq!(initial["policy"]["owner_user_id"], owner_user_id);
    let claim: CharacterAuthClaim = serde_json::from_value(initial["auth_claim"].clone()).unwrap();
    claim.verify(&owner_pk, now_ms).unwrap();

    let policy_resp: Value = http
        .put(format!("{base}/api/v1/characters/{char_uuid}/policy"))
        .json(&json!({
            "direct_chat_users": [alice_uid],
            "group_members": { (alice_uid.clone()): GroupAccessRole::Chat },
            "share_owner_private_memory_externally": true,
            "sync_device_ids": ["local-mac", "vps-node"],
            "territory_grants": {
                "work-pc": [PeerScope::Capabilities, PeerScope::RpcTool, PeerScope::RpcShell]
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(policy_resp["policy_revision"], json!(2));
    assert_eq!(
        policy_resp["policy"]["share_owner_private_memory_externally"],
        json!(true)
    );
    let auth_claim: CharacterAuthClaim =
        serde_json::from_value(policy_resp["auth_claim"].clone()).unwrap();
    auth_claim
        .verify(&owner_pk, now_ms)
        .expect("CharacterAuthClaim must verify against owner public key");

    // 5. MemorySlot CRUD (Soul, Relationship, PrivateLongTerm, PrivateRecent).
    for (slot, content) in [
        (MemorySlot::Soul, "A direct green dragon."),
        (
            MemorySlot::Relationship {
                user_id: alice_uid.clone(),
            },
            "Alice is a chemist.",
        ),
        (
            MemorySlot::PrivateLongTerm {
                user_id: owner_user_id.clone(),
            },
            "Owner private long-term fact.",
        ),
        (
            MemorySlot::PrivateRecent {
                user_id: owner_user_id.clone(),
            },
            "Owner private recent mood.",
        ),
    ] {
        let put_res: Value = http
            .put(format!("{base}/api/v1/characters/{char_uuid}/memory/slot"))
            .json(&json!({ "slot": slot, "content": content }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(put_res["revision"], json!(1));
    }

    let mem_snap: Value = http
        .get(format!("{base}/api/v1/characters/{char_uuid}/memory"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mem_snap["soul"]["content"], json!("A direct green dragon."));
    assert_eq!(
        mem_snap["slots"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["slot"]["kind"] == "relationship")
            .count(),
        1
    );

    // 6. Direct vs Group experience creation & participant mutation guard.
    let direct_exp: Value = http
        .post(format!("{base}/api/v1/characters/{char_uuid}/experiences"))
        .json(&json!({
            "title": "1:1 with Alice",
            "kind": ExperienceKind::Direct { peer_user_id: alice_uid.clone() },
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let direct_exp_id = direct_exp["experience_id"].as_str().unwrap();

    // Direct experience cannot have participants modified.
    let direct_mut_status = http
        .put(format!(
            "{base}/api/v1/characters/{char_uuid}/experiences/{direct_exp_id}/participants"
        ))
        .json(&json!({ "participants": [owner_user_id, alice_uid] }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(direct_mut_status, reqwest::StatusCode::BAD_REQUEST);

    let group_exp: Value = http
        .post(format!("{base}/api/v1/characters/{char_uuid}/experiences"))
        .json(&json!({
            "title": "Lab Group",
            "kind": ExperienceKind::Group,
            "participants": [owner_user_id],
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let group_exp_id = group_exp["experience_id"].as_str().unwrap();

    let updated_group: Value = http
        .put(format!(
            "{base}/api/v1/characters/{char_uuid}/experiences/{group_exp_id}/participants"
        ))
        .json(&json!({ "participants": [owner_user_id, alice_uid] }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_group["participants"].as_array().unwrap().len(), 2);

    // 7. Bilateral device grants: landlord rule ∩ CharacterPolicy.territory_grants.
    let rule_resp: Value = http
        .post(format!("{base}/api/v1/network/territory/rules"))
        .json(&json!({
            "user_id": owner_user_id,
            "device_id": "work-pc",
            "target": { "kind": "character", "character_uuid": char_uuid },
            "scopes": [PeerScope::Capabilities, PeerScope::RpcTool],
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let rule_id = rule_resp["rule_id"].as_str().unwrap();

    let grants_resp: Value = http
        .get(format!("{base}/api/v1/characters/{char_uuid}/device-grants"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let work_grant = grants_resp["grants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["device_id"] == json!("work-pc"))
        .expect("work-pc grant entry");
    let effective: Vec<&str> = work_grant["effective_scopes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(effective.contains(&"capabilities"));
    assert!(effective.contains(&"rpc_tool"));
    // RpcShell was granted by CharacterPolicy, NOT by landlord rule -> excluded by intersection!
    assert!(!effective.contains(&"rpc_shell"));

    // Delete landlord rule and verify effective_scopes becomes empty.
    http.delete(format!("{base}/api/v1/network/territory/rules/{rule_id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let grants_after: Value = http
        .get(format!("{base}/api/v1/characters/{char_uuid}/device-grants"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let work_grant_after = grants_after["grants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["device_id"] == json!("work-pc"))
        .expect("work-pc grant entry");
    assert!(
        work_grant_after["effective_scopes"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Delete trusted user.
    let del_user: Value = http
        .delete(format!("{base}/api/v1/users/{alice_uid}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del_user["removed"], json!(true));

    server.abort();
}

#[tokio::test]
async fn interrupted_create_recovers_only_the_committed_policy_on_retry() {
    let dir = TempDir::new("api-create-retry");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let state = ApiState::new(
        paths.clone(),
        store.clone(),
        PluginRegistry::new(),
        NodeConfig::default_for_root(dir.path.clone()),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/v1/characters", listener.local_addr().unwrap());
    let router = build_api_router(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut cfg = CharacterConfig::new("cloudra", "Cloudra", "Be direct.", "mock");
    cfg.character_uuid = Uuid::nil();
    let create = || http.post(&url).json(&cfg).send();
    let saved: CharacterConfig = create().await.unwrap().error_for_status().unwrap()
        .json().await.unwrap();
    let uuid = saved.resolved_uuid();
    let events = store.load_events(uuid).await.unwrap();
    assert_eq!(events.len(), 1);

    // Recreate the disk state between SQLite commit and the final rename.
    let dest = CharacterConfig::default_config_path(paths.root(), "cloudra");
    let pending = dest.with_file_name(format!("{}.pending", events[0].event_id));
    fs::rename(&dest, &pending).unwrap();
    assert!(state.list_characters().unwrap().is_empty());
    let retry: CharacterConfig = create().await.unwrap().error_for_status().unwrap()
        .json().await.unwrap();
    assert_eq!(retry.resolved_uuid(), uuid);
    assert_eq!(store.load_events(uuid).await.unwrap().len(), 1);
    assert!(!pending.exists());

    // A different event ID never committed, even though this ledger has a policy.
    let uncommitted = dest.with_file_name(format!("{}.pending", Uuid::now_v7()));
    fs::rename(&dest, &uncommitted).unwrap();
    state.recover_character_creations().await.unwrap();
    assert!(!uncommitted.exists());
    assert!(!dest.exists());
    server.abort();
}

struct MidTurnSteeringMockLlm {
    step: AtomicUsize,
    step0_started: Arc<tokio::sync::Notify>,
    allow_step0_finish: Arc<tokio::sync::Notify>,
    step1_saw_injected: Arc<std::sync::atomic::AtomicBool>,
}

impl LlmProvider for MidTurnSteeringMockLlm {
    fn complete<'a>(
        &'a self,
        _request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        Box::pin(async { Ok(vec![]) })
    }

    fn complete_stream<'a>(
        &'a self,
        request: ModelRequest<'a>,
        delta_tx: mpsc::Sender<StreamDelta>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        let step = self.step.fetch_add(1, Ordering::SeqCst);
        let step0_started = Arc::clone(&self.step0_started);
        let allow_step0_finish = Arc::clone(&self.allow_step0_finish);
        let step1_saw_injected = Arc::clone(&self.step1_saw_injected);
        let saw_steering = request.input.iter().any(|item| {
            serde_json::to_string(item)
                .map(|s| s.contains("change plan: return 99"))
                .unwrap_or(false)
        });
        Box::pin(async move {
            if step == 0 {
                let _ = delta_tx
                    .send(StreamDelta {
                        field: StreamDeltaField::ReasoningSummary,
                        item_id: Some("rs_mid".into()),
                        call_id: None,
                        delta: "Running step 0".into(),
                    })
                    .await;
                step0_started.notify_one();
                allow_step0_finish.notified().await;
                let code_json = json!({ "code": "return 7 * 6;" }).to_string();
                Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "call_mid_0".into(),
                    tool_name: RUN_JS_TOOL_NAME.into(),
                    arguments_json: code_json,
                }])
            } else {
                step1_saw_injected.store(saw_steering, Ordering::SeqCst);
                let reply = if saw_steering {
                    "Adjusted to 99."
                } else {
                    "Missed steering."
                };
                let _ = delta_tx
                    .send(StreamDelta {
                        field: StreamDeltaField::Message,
                        item_id: None,
                        call_id: None,
                        delta: reply.into(),
                    })
                    .await;
                Ok(vec![ModelOutputItem::Message {
                    text: reply.into(),
                }])
            }
        })
    }
}

#[tokio::test]
async fn mid_turn_message_is_injected_before_next_step_and_broadcast_live() {
    let dir = TempDir::new("api-mid-turn");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let workspace = dir.path.join("ws");
    fs::create_dir_all(&workspace).unwrap();

    let config = NodeConfig::load_or_create(&paths.root().join("config.json"), workspace.clone())
        .expect("init config");
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let plugins = PluginRegistry::new();
    common::register_coding_tools_for_test(&plugins, workspace, paths.blobs_dir.clone(), None).unwrap();

    let step0_started = Arc::new(tokio::sync::Notify::new());
    let allow_step0_finish = Arc::new(tokio::sync::Notify::new());
    let step1_saw_injected = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let state = ApiState::new(paths.clone(), store, plugins, config).with_llm_override(Arc::new(
        MidTurnSteeringMockLlm {
            step: AtomicUsize::new(0),
            step0_started: Arc::clone(&step0_started),
            allow_step0_finish: Arc::clone(&allow_step0_finish),
            step1_saw_injected: Arc::clone(&step1_saw_injected),
        },
    ));
    let mut broadcast_rx = state.subscribe_events();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, build_api_router(state))
            .await
            .unwrap();
    });

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}");

    let char_cfg = CharacterConfig::new("cloudra", "Cloudra", "Be direct.", "gpt-5.2");
    http.post(format!("{base}/api/v1/characters"))
        .json(&char_cfg)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // Start turn 1 in the background.
    let http_turn1 = http.clone();
    let base_turn1 = base.clone();
    let turn1_task = tokio::spawn(async move {
        http_turn1
            .post(format!("{base_turn1}/api/v1/characters/cloudra/messages/stream"))
            .json(&json!({ "text": "start long task" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap()
    });

    // Wait until step 0 is actively executing inside the LLM call.
    tokio::time::timeout(std::time::Duration::from_secs(5), step0_started.notified())
        .await
        .expect("step 0 should start");

    // Verify active-stream reports active_turn = true while running.
    let mid_stream: Value = http
        .get(format!("{base}/api/v1/characters/cloudra/active-stream"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mid_stream["active_turn"], json!(true));

    // Send a mid-turn steering message while turn 1 is still running; it must NOT block.
    let queued_sse = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        async {
            http.post(format!("{base}/api/v1/characters/cloudra/messages/stream"))
                .json(&json!({ "text": "change plan: return 99" }))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .text()
                .await
                .unwrap()
        },
    )
    .await
    .expect("mid-turn message must return immediately without blocking on runtime mutex");

    assert!(
        queued_sse.contains("\"type\":\"input_queued\""),
        "expected input_queued frame, got: {queued_sse}"
    );

    // Let step 0 finish so the loop commits step 0, injects the queued message, and runs step 1.
    allow_step0_finish.notify_one();

    let turn1_sse = tokio::time::timeout(std::time::Duration::from_secs(5), turn1_task)
        .await
        .expect("turn 1 should finish")
        .unwrap();

    assert!(
        turn1_sse.contains("\"type\":\"input_injected\""),
        "turn 1 SSE should emit input_injected, got: {turn1_sse}"
    );
    assert!(
        turn1_sse.contains("Adjusted to 99."),
        "step 1 should observe mid-turn steering before finishing, got: {turn1_sse}"
    );
    assert!(
        step1_saw_injected.load(Ordering::SeqCst),
        "step 1 model input must contain the mid-turn user message"
    );

    // Global broadcast stream should also have received live character_stream events.
    let mut saw_broadcast_injected = false;
    let mut saw_broadcast_step = false;
    while let Ok(ev) = broadcast_rx.try_recv() {
        if let animus_node::network::ServerPushEvent::CharacterStream { event, .. } = ev {
            if matches!(event, RuntimeStreamEvent::InputInjected { .. }) {
                saw_broadcast_injected = true;
            }
            if matches!(event, RuntimeStreamEvent::StepCommitted { .. }) {
                saw_broadcast_step = true;
            }
        }
    }
    assert!(saw_broadcast_step, "broadcast should include StepCommitted");
    assert!(
        saw_broadcast_injected,
        "broadcast should include InputInjected"
    );

    // Final active-stream should contain both user inputs and active_turn = false.
    let final_stream: Value = http
        .get(format!("{base}/api/v1/characters/cloudra/active-stream"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(final_stream["active_turn"], json!(false));
    let events_arr = final_stream["events"].as_array().unwrap();
    let user_texts: Vec<&str> = events_arr
        .iter()
        .filter(|e| e["payload"]["type"] == "input_recorded")
        .filter_map(|e| e["payload"]["content"].as_str())
        .collect();
    assert_eq!(user_texts, vec!["start long task", "change plan: return 99"]);

    server.abort();
}

struct HangingMockLlm {
    call_count: AtomicUsize,
    entered: Arc<tokio::sync::Notify>,
}

impl LlmProvider for HangingMockLlm {
    fn complete<'a>(
        &'a self,
        _request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        Box::pin(async { Ok(vec![]) })
    }

    fn complete_stream<'a>(
        &'a self,
        _request: ModelRequest<'a>,
        _delta_tx: mpsc::Sender<StreamDelta>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        let idx = self.call_count.fetch_add(1, Ordering::SeqCst);
        let entered = Arc::clone(&self.entered);
        Box::pin(async move {
            if idx == 0 {
                entered.notify_one();
                std::future::pending::<Result<Vec<ModelOutputItem>, String>>().await
            } else {
                Ok(vec![ModelOutputItem::Message {
                    text: "Fresh turn after stop.".into(),
                }])
            }
        })
    }
}

#[tokio::test]
async fn stop_endpoint_cancels_running_turn_and_releases_runtime_immediately() {
    let dir = TempDir::new("api-stop-turn");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let workspace = dir.path.join("ws");
    fs::create_dir_all(&workspace).unwrap();

    let config = NodeConfig::load_or_create(&paths.root().join("config.json"), workspace.clone())
        .expect("init config");
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let plugins = PluginRegistry::new();
    let entered = Arc::new(tokio::sync::Notify::new());

    let state = ApiState::new(paths.clone(), store, plugins, config).with_llm_override(Arc::new(
        HangingMockLlm {
            call_count: AtomicUsize::new(0),
            entered: Arc::clone(&entered),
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

    let char_cfg = CharacterConfig::new("cloudra", "Cloudra", "Be direct.", "gpt-5.2");
    http.post(format!("{base}/api/v1/characters"))
        .json(&char_cfg)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let http_hang = http.clone();
    let base_hang = base.clone();
    let hang_task = tokio::spawn(async move {
        http_hang
            .post(format!("{base_hang}/api/v1/characters/cloudra/messages/stream"))
            .json(&json!({ "text": "hang forever" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap()
    });

    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("hanging turn should enter LLM");

    let stop_res: Value = http
        .post(format!("{base}/api/v1/characters/cloudra/stop"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stop_res["stopped"], json!(true));

    let hang_sse = tokio::time::timeout(std::time::Duration::from_secs(3), hang_task)
        .await
        .expect("stopped turn must terminate promptly")
        .unwrap();
    assert!(
        hang_sse.contains("\"type\":\"turn_cancelled\""),
        "expected turn_cancelled frame, got: {hang_sse}"
    );

    // Subsequent message should run immediately because the mutex was released.
    let next_sse = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        async {
            http.post(format!("{base}/api/v1/characters/cloudra/messages/stream"))
                .json(&json!({ "text": "next message" }))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .text()
                .await
                .unwrap()
        },
    )
    .await
    .expect("follow-up turn after stop must not block");
    assert!(next_sse.contains("Fresh turn after stop."));

    server.abort();
}

#[tokio::test]
async fn model_connections_are_scoped_and_switch_on_the_next_cached_turn() {
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;

    async fn patch(app: &Router, path: &str, body: Value, expected: u16) -> Value {
        let req = Request::patch(format!("/api/v1/{path}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())).unwrap();
        let response = app.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        assert_eq!(status.as_u16(), expected, "{bytes:?}");
        assert!(!String::from_utf8_lossy(&bytes).contains("secret-"));
        serde_json::from_slice(&bytes).unwrap()
    }

    let dir = TempDir::new("model-connections");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    let mut endra = CharacterConfig::new("endra", "Endra", "", "gpt-5");
    endra.connection_id = Some("global".into());
    let cloudra = CharacterConfig::new("cloudra", "Cloudra", "", "gpt-5");
    for ch in [&endra, &cloudra] {
        sqlite.vault().write().unwrap().ensure_character_dek(ch.resolved_uuid()).unwrap();
    }
    let recorder = Arc::new(WakeupRecordingLlm { models_seen: Default::default() });
    let state = ApiState::new(paths, StoreHandle::spawn(sqlite), PluginRegistry::new(),
        NodeConfig::default_for_root(dir.path.clone())).with_llm_override(recorder.clone());
    state.save_character(&endra).unwrap();
    state.save_character(&cloudra).unwrap();
    let app = build_api_router(state.clone());
    for id in ["first", "second", "acp"] {
        let connection = if id == "acp" {
            json!({"id":id,"name":id,"backend":"agy","base_url":"acp://agy"})
        } else {
            json!({"id":id,"name":id,"backend":"responses","base_url":"https://example.com/v1",
                "api_key":format!("secret-{id}")})
        };
        patch(&app, "config", json!({"llm":{"connection":connection}}), 200).await;
    }
    patch(&app, "config", json!({"llm":{"connection_id":"first","default_model":"main","max_steps":14,"auto_compact_threshold_tokens":96000}}), 200).await;
    let rt = state.get_or_load_runtime("endra").await.unwrap();
    rt.lock().await.handle_user_input("one").await.unwrap();
    let local = patch(&app, "characters/endra", json!({"connection_id":"second","model":"local","max_steps":7,"reasoning_effort":"high"}), 200).await;
    assert_eq!(local["max_steps"], 7);
    let unlimited = patch(&app, "characters/endra", json!({"max_steps":0,"auto_compact_threshold_tokens":0}), 200).await;
    assert_eq!(unlimited["max_steps"], 0);
    assert_eq!(state.load_character("endra").unwrap().auto_compact_threshold_tokens, 0);
    assert_eq!(state.load_character("cloudra").unwrap().model, "main");
    patch(&app, "config", json!({"llm":{"delete_connection":"second"}}), 400).await;
    let mut resolved = state.config_snapshot().llm;
    resolved.select_for_character(&mut state.load_character("endra").unwrap());
    assert_eq!(resolved.connections[&resolved.connection_id].api_key, "secret-second");
    assert_eq!(state.config_snapshot().llm.connection_id, "first");
    patch(&app, "config", json!({"llm":{"connection_id":"acp","default_model":"auto"}}), 200).await;
    let warm = state.get_or_load_runtime("endra").await.unwrap();
    assert!(Arc::ptr_eq(&rt, &warm));
    warm.lock().await.handle_user_input("two").await.unwrap();
    assert_eq!(state.load_character("cloudra").unwrap().model, "auto");
    assert_eq!(state.load_character("endra").unwrap().connection_id.as_deref(), Some("second"));
    let inherited = patch(&app, "characters/endra", json!({"connection_id":"global"}), 200).await;
    assert_eq!(inherited["max_steps"], 14);
    assert_eq!(inherited["auto_compact_threshold_tokens"], 96000);
    assert_eq!(inherited["model"], "auto");
    assert!(inherited["reasoning_effort"].is_null());
    state.get_or_load_runtime("endra").await.unwrap().lock().await.handle_user_input("three").await.unwrap();
    assert_eq!(*recorder.models_seen.lock().unwrap(), ["main", "local", "auto"]);
    let stored = NodeConfig::load_or_create(&state.config_file_path(), dir.path.clone()).unwrap();
    assert_eq!(stored.llm.auto_compact_threshold_tokens, 96000);
    assert_eq!(stored.llm.connections["first"].api_key, "secret-first");
    assert_eq!(stored.llm.connections["second"].api_key, "secret-second");
    patch(&app, "config", json!({"llm":{"delete_connection":"second"}}), 200).await;
}

struct PhoneNoReplyLlm;

impl LlmProvider for PhoneNoReplyLlm {
    fn complete<'a>(
        &'a self,
        _request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        Box::pin(async {
            Ok(vec![ModelOutputItem::Message {
                text: "[NO_REPLY]".to_string(),
            }])
        })
    }
}

fn phone_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[tokio::test]
async fn phone_group_lifecycle_and_approval_idempotency() {
    let dir = TempDir::new("phone-api");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let mut config = NodeConfig::default_for_root(dir.path.join("workspace"));
    config.device_id = "mac".to_string();
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let state = ApiState::new(paths.clone(), store.clone(), PluginRegistry::new(), config)
        .with_llm_override(Arc::new(PhoneNoReplyLlm));
    let alice = CharacterConfig::new("alice", "Alice", "Be helpful.", "gpt-5");
    let bob = CharacterConfig::new("bob", "Bob", "Be helpful.", "gpt-5");
    state.save_character(&alice).unwrap();
    state.save_character(&bob).unwrap();
    {
        let vault = store.vault().await.unwrap();
        let mut guard = vault.write().unwrap();
        guard.ensure_character_dek(alice.character_uuid).unwrap();
        guard.ensure_character_dek(bob.character_uuid).unwrap();
    }
    let owner_uid = {
        let vault = store.vault().await.unwrap();
        let guard = vault.read().unwrap();
        guard.user_id().unwrap()
    };

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_state = state.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, build_api_router(server_state))
            .await
            .unwrap();
    });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}");

    // Human creates a group, which is immediate (the UI already showed the privacy warning).
    let created: Value = http
        .post(format!("{base}/api/v1/phone/groups"))
        .json(&json!({
            "name": "Team",
            "members": ["character:alice"],
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let channel_id = Uuid::parse_str(created["channel_id"].as_str().unwrap()).unwrap();

    let chats: Value = http
        .get(format!("{base}/api/v1/phone/chats"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let team = chats
        .as_array()
        .unwrap()
        .iter()
        .find(|chat| chat["channel_id"] == json!(channel_id))
        .expect("new group appears in human chat list");
    assert_eq!(team["name"], json!("Team"));
    assert_eq!(team["is_admin"], json!(true));
    assert_eq!(team["policy"], json!("normal"));
    assert_eq!(team["unread_count"], json!(0));

    // Human message is idempotent by client UUID.
    let message_id = Uuid::now_v7();
    let send_body = json!({
        "id": message_id,
        "text": "hello @alice",
    });
    let sent: Value = http
        .post(format!(
            "{base}/api/v1/phone/chats/{channel_id}/messages"
        ))
        .json(&send_body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sent["accepted"], json!(true));
    let resent: Value = http
        .post(format!(
            "{base}/api/v1/phone/chats/{channel_id}/messages"
        ))
        .json(&send_body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resent["accepted"], json!(false));

    let chat: Value = http
        .get(format!("{base}/api/v1/phone/chats/{channel_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(chat["is_admin"], json!(true));
    assert_eq!(chat["policy"], json!("normal"));
    let timeline = chat["timeline"].as_array().unwrap();
    let human_message = timeline
        .iter()
        .find(|entry| entry["type"] == json!("message") && entry["text"] == json!("hello @alice"))
        .expect("message is in the timeline");
    assert_eq!(human_message["mentions"], json!(["character:alice"]));

    // A reply from alice arrives through the channel stream and becomes unread for the human.
    let alice_message_id = Uuid::now_v7();
    let alice_occurred_at = phone_now_ms() + 1;
    let alice_event = EventEnvelope::new(
        alice_message_id,
        channel_id,
        alice_occurred_at,
        "mac",
        EventPayload::Channel {
            action: ChannelAction::MessagePosted {
                sender: "character:alice".into(),
                text: "hi owner".into(),
                mentions: vec![],
                mention_all: false,
                attachments: vec![],
            },
        },
    )
    .unwrap();
    store.append_local(alice_event).await.unwrap();
    let chats: Value = http
        .get(format!("{base}/api/v1/phone/chats"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let team = chats
        .as_array()
        .unwrap()
        .iter()
        .find(|chat| chat["channel_id"] == json!(channel_id))
        .unwrap();
    assert_eq!(team["unread_count"], json!(1));
    let read: Value = http
        .post(format!("{base}/api/v1/phone/chats/{channel_id}/read"))
        .json(&json!({
            "last_read_event_id": alice_message_id,
            "last_read_at": alice_occurred_at,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(read["ok"], json!(true));
    let chats: Value = http
        .get(format!("{base}/api/v1/phone/chats"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let team = chats
        .as_array()
        .unwrap()
        .iter()
        .find(|chat| chat["channel_id"] == json!(channel_id))
        .unwrap();
    assert_eq!(team["unread_count"], json!(0));

    // Policy, rename, add/remove member, admin transfer.
    let policy: Value = http
        .patch(format!(
            "{base}/api/v1/phone/chats/{channel_id}/policy"
        ))
        .json(&json!({ "policy": "do_not_disturb" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(policy["ok"], json!(true));
    let rename: Value = http
        .patch(format!("{base}/api/v1/phone/groups/{channel_id}"))
        .json(&json!({ "name": "Renamed Team" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rename["ok"], json!(true));
    let add: Value = http
        .post(format!(
            "{base}/api/v1/phone/groups/{channel_id}/members"
        ))
        .json(&json!({ "member": "character:bob" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(add["ok"], json!(true));
    let bob_phone = store.load_phone_state(bob.character_uuid).await.unwrap();
    assert!(bob_phone.tracked.contains_key(&channel_id));
    let remove = http
        .delete(format!(
            "{base}/api/v1/phone/groups/{channel_id}/members/character%3Abob"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(remove.status(), 200);
    let bob_phone = store.load_phone_state(bob.character_uuid).await.unwrap();
    assert!(!bob_phone.tracked.contains_key(&channel_id));
    let transfer: Value = http
        .post(format!(
            "{base}/api/v1/phone/groups/{channel_id}/admin"
        ))
        .json(&json!({ "new_admin": "character:alice" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(transfer["ok"], json!(true));
    let forbidden_rename = http
        .patch(format!("{base}/api/v1/phone/groups/{channel_id}"))
        .json(&json!({ "name": "Not allowed" }))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_rename.status(), 403);

    // A human admin can dissolve a group; it remains visible as dissolved.
    let dissolve_group: Value = http
        .post(format!("{base}/api/v1/phone/groups"))
        .json(&json!({ "name": "Bye", "members": ["character:alice"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dissolve_id = Uuid::parse_str(dissolve_group["channel_id"].as_str().unwrap()).unwrap();
    let dissolved = http
        .delete(format!("{base}/api/v1/phone/groups/{dissolve_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(dissolved.status(), 200);
    let chats: Value = http
        .get(format!("{base}/api/v1/phone/chats"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bye = chats
        .as_array()
        .unwrap()
        .iter()
        .find(|chat| chat["channel_id"] == json!(dissolve_id))
        .unwrap();
    assert_eq!(bye["dissolved"], json!(true));

    // Admin leave requires a next_admin and removes the human from their chat list.
    let leave_group: Value = http
        .post(format!("{base}/api/v1/phone/groups"))
        .json(&json!({
            "name": "Leave Town",
            "members": ["character:alice", "character:bob"],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let leave_id = Uuid::parse_str(leave_group["channel_id"].as_str().unwrap()).unwrap();
    let human_participant = participant_user(&owner_uid);
    let human_path = human_participant.replace(':', "%3A");
    let lost: Value = http
        .delete(format!(
            "{base}/api/v1/phone/groups/{leave_id}/members/{human_path}?next_admin=character%3Aalice"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(lost["ok"], json!(true));
    let chats: Value = http
        .get(format!("{base}/api/v1/phone/chats"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !chats
            .as_array()
            .unwrap()
            .iter()
            .any(|chat| chat["channel_id"] == json!(leave_id)),
        "human left the group"
    );

    // Agent-requested approval: two concurrent clicks must produce one 200 and one 409.
    let request_id = Uuid::now_v7();
    let approval_event = EventEnvelope::new(
        Uuid::now_v7(),
        alice.character_uuid,
        phone_now_ms(),
        "mac",
        EventPayload::Phone {
            action: PhoneAction::MemberApprovalRequested {
                request_id,
                action: MemberApprovalKind::CreateGroup,
                channel_id: None,
                group_name: "Club".into(),
                target_members: vec!["character:bob".into()],
                reason: Some("weekly reading".into()),
            },
        },
    )
    .unwrap();
    store.append_local(approval_event).await.unwrap();
    let approvals: Value = http
        .get(format!(
            "{base}/api/v1/phone/approvals?character_id=alice"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pending = approvals
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["request_id"] == json!(request_id))
        .expect("pending approval is listed");
    assert_eq!(pending["status"], json!("pending"));
    assert_eq!(pending["target_members"], json!(["character:bob"]));
    let url = format!("{base}/api/v1/phone/approvals/{request_id}");
    let (first, second) = tokio::join!(
        http.post(&url).json(&json!({ "approved": true })).send(),
        http.post(&url).json(&json!({ "approved": true })).send(),
    );
    let mut statuses = vec![
        first.unwrap().status().as_u16(),
        second.unwrap().status().as_u16(),
    ];
    statuses.sort_unstable();
    assert_eq!(statuses, vec![200, 409]);
    let chats: Value = http
        .get(format!("{base}/api/v1/phone/chats"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let clubs: Vec<_> = chats
        .as_array()
        .unwrap()
        .iter()
        .filter(|chat| chat["name"] == json!("Club"))
        .collect();
    assert_eq!(clubs.len(), 1, "approval resolution must create exactly one group");
    let club_id = Uuid::parse_str(clubs[0]["channel_id"].as_str().unwrap()).unwrap();
    let club: Value = http
        .get(format!("{base}/api/v1/phone/chats/{club_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(club["admin"], json!("character:alice"));
    let members = club["members"].as_array().unwrap();
    assert!(members.contains(&json!(human_participant)));
    assert!(members.contains(&json!("character:bob")));
    let approvals: Value = http
        .get(format!(
            "{base}/api/v1/phone/approvals?character_id=alice"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let resolved = approvals
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["request_id"] == json!(request_id))
        .unwrap();
    assert_eq!(resolved["status"], json!("approved"));
    assert_eq!(resolved["resolved_channel_id"], json!(club_id));

    server.abort();
}
