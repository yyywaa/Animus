use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use animus_node::core::{
    ApprovalStatus, ChannelAction, ChannelKind, ContextItem, EventEnvelope, EventPayload,
    MemberApprovalKind, ModelOutputItem, NotifyPolicy,
};
use animus_node::runtime::{
    BoxFuture, CapabilitySpec, CharacterConfig, CharacterRuntime, HostCapability, JsSandbox,
    LlmProvider, ModelCompletion, ModelRequest, PhoneEventCallback, PhoneRuntimeNotice,
    PluginRegistry, RUN_JS_TOOL_NAME, ResponsesClient, RuntimeStreamEvent, SandboxConfig,
    StreamDelta, register_phone_tools_for_uuid_with_display_names,
};
use animus_node::storage::{DataPaths, SqliteStore, StoreHandle};
use axum::extract::State;
use axum::{Json, Router, routing::post};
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

struct MathAddCapability;

impl HostCapability for MathAddCapability {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "math.add".into(),
            signature: "{ a: number, b: number } -> { sum: number }".into(),
            description: "Adds two numbers.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            let a = args
                .get("a")
                .and_then(Value::as_i64)
                .ok_or_else(|| "missing integer `a`".to_string())?;
            let b = args
                .get("b")
                .and_then(Value::as_i64)
                .ok_or_else(|| "missing integer `b`".to_string())?;
            Ok(json!({ "sum": a + b }))
        })
    }
}

#[tokio::test]
async fn js_sandbox_enforces_timeout_and_hot_pluggable_tools() {
    let plugins = PluginRegistry::new();
    let sandbox = JsSandbox::new(SandboxConfig {
        memory_limit_bytes: 16 * 1024 * 1024,
        default_timeout: Duration::from_millis(200),
        max_timeout: Some(Duration::from_secs(5)),
    });

    // Infinite loop must be interrupted cleanly without hanging the runtime.
    let loop_err = sandbox
        .execute("while (true) {}", plugins.clone(), None)
        .await
        .expect_err("infinite loop should fail");
    assert!(
        loop_err.contains("interrupted") || loop_err.contains("timed out"),
        "unexpected error: {loop_err}"
    );

    // Hot-register a plugin and call it from QuickJS via `await callTool(...)`.
    plugins
        .register_plugin("math-plugin", None, vec![Arc::new(MathAddCapability)])
        .expect("register plugin");

    let out = sandbox
        .execute(
            r#"
            console.log("calling math.add");
            const r = await callTool("math.add", { a: 19, b: 23 });
            return { doubled: r.sum * 2 };
            "#,
            plugins.clone(),
            None,
        )
        .await
        .expect("sandbox execution should succeed");
    assert_eq!(out.logs, vec!["calling math.add"]);
    assert_eq!(out.value_json, r#"{"doubled":84}"#);

    // Hot-unregister disposes the capability immediately.
    let removed = plugins
        .unregister_plugin("math-plugin", None)
        .expect("unregister plugin");
    assert_eq!(removed, vec!["math.add"]);

    let after_unload = sandbox
        .execute(
            r#"return await callTool("math.add", { a: 1, b: 2 });"#,
            plugins,
            None,
        )
        .await
        .expect_err("unloaded tool must fail");
    assert!(
        after_unload.contains("unknown or unloaded tool `math.add`"),
        "unexpected error: {after_unload}"
    );
}

#[tokio::test]
async fn responses_client_sends_stateless_request_and_parses_reasoning_and_tool_call() {
    let captured: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let app = Router::new()
        .route(
            "/v1/responses",
            post(
                |State(slot): State<Arc<Mutex<Option<Value>>>>, Json(body): Json<Value>| async move {
                    *slot.lock().unwrap() = Some(body);
                    Json(json!({
                        "id": "resp_test_1",
                        "output": [
                            {
                                "type": "reasoning",
                                "id": "rs_9",
                                "summary": [{ "type": "summary_text", "text": "Compute via JS" }],
                                "encrypted_content": "enc_secret_9"
                            },
                            {
                                "type": "function_call",
                                "call_id": "call_9",
                                "name": "run_js",
                                "arguments": "{\"code\":\"return 42;\"}"
                            }
                        ]
                    }))
                },
            ),
        )
        .with_state(Arc::clone(&captured));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let client = ResponsesClient::with_http_client(http, format!("http://{addr}/v1"), "sk-test");
    let items = vec![ContextItem::Message {
        role: animus_node::core::ContextRole::User,
        content: "hi".into(),
    }];
    let outputs = client
        .complete(ModelRequest {
            model: "gpt-5",
            input: &items,
            prompt_cache_key: Some("mac:cloudra"),
            reasoning_effort: None,
        })
        .await
        .expect("responses client call");

    server.abort();

    let sent = captured.lock().unwrap().clone().expect("captured request");
    assert_eq!(sent["store"], json!(false));
    assert_eq!(sent["model"], json!("gpt-5"));
    assert_eq!(sent["prompt_cache_key"], json!("mac:cloudra"));
    assert_eq!(sent["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(sent["tools"][0]["name"], json!(RUN_JS_TOOL_NAME));

    assert_eq!(outputs.len(), 2);
    assert!(matches!(
        &outputs[0],
        ModelOutputItem::Reasoning {
            encrypted_content: Some(enc),
            ..
        } if enc == "enc_secret_9"
    ));
    assert!(matches!(
        &outputs[1],
        ModelOutputItem::ToolCall {
            call_id,
            tool_name,
            ..
        } if call_id == "call_9" && tool_name == RUN_JS_TOOL_NAME
    ));
}

struct ScriptedLongTurnLlm {
    turn: AtomicUsize,
}

impl LlmProvider for ScriptedLongTurnLlm {
    fn complete<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        let step = self.turn.fetch_add(1, Ordering::SeqCst);
        let saw_tool_output = request.input.iter().any(|item| {
            matches!(item, ContextItem::FunctionCallOutput { call_id, output, .. } if call_id == "call_js_11" && output.contains("42"))
        });

        Box::pin(async move {
            if step < 12 {
                Ok(vec![
                    ModelOutputItem::Reasoning {
                        item_id: Some(format!("rs_tool_{step}")),
                        summary: vec!["Use math.add inside QuickJS".into()],
                        encrypted_content: Some("enc_step1".into()),
                    },
                    ModelOutputItem::ToolCall {
                        call_id: format!("call_js_{step}"),
                        tool_name: RUN_JS_TOOL_NAME.into(),
                        arguments_json: json!({
                            "code": r#"const r = await callTool("math.add", { a: 20, b: 22 }); return r.sum;"#
                        })
                        .to_string(),
                    },
                ])
            } else {
                assert!(
                    saw_tool_output,
                    "step 13 must receive the twelfth tool result"
                );
                Ok(vec![
                    ModelOutputItem::Reasoning {
                        item_id: Some("rs_step2".into()),
                        summary: vec!["Got 42 from sandbox".into()],
                        encrypted_content: Some("enc_step2".into()),
                    },
                    ModelOutputItem::Message {
                        text: "The answer is 42.".into(),
                    },
                ])
            }
        })
    }
}

#[tokio::test]
async fn event_centric_runtime_loop_runs_js_tool_and_survives_restart() {
    let dir = TempDir::new("runtime-loop");
    let paths = DataPaths::from_root(&dir.path);

    let config = CharacterConfig::new(
        "cloudra",
        "Cloudra",
        "You are a concise, logical companion.",
        "gpt-5",
    );
    let cfg_path = CharacterConfig::default_config_path(paths.root(), "cloudra");
    config.save_to_file(&cfg_path).expect("save character config");
    // A limit saved by an older node must no longer interrupt tool calls.
    let mut legacy: serde_json::Value = serde_json::from_slice(&std::fs::read(&cfg_path).unwrap()).unwrap();
    legacy["max_steps"] = json!(1);
    std::fs::write(&cfg_path, legacy.to_string()).unwrap();
    let loaded_config = CharacterConfig::load_from_file(&cfg_path).expect("load character config");
    assert_eq!(loaded_config, config);

    let sqlite = SqliteStore::open_in_data_dir(&paths).expect("open store");
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(config.character_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    let plugins = PluginRegistry::new();
    plugins
        .register_plugin("math", None, vec![Arc::new(MathAddCapability)])
        .unwrap();

    let llm = Arc::new(ScriptedLongTurnLlm {
        turn: AtomicUsize::new(0),
    });
    let sandbox = JsSandbox::new(SandboxConfig::default());

    let mut runtime = CharacterRuntime::load(
        loaded_config.clone(),
        "mac",
        store.clone(),
        llm.clone(),
        plugins.clone(),
        sandbox.clone(),
    )
    .await
    .expect("load runtime");

    let outcome = runtime
        .handle_user_input("What is 20 + 22?")
        .await
        .expect("run user turn");
    assert_eq!(outcome.steps_executed, 13);
    assert_eq!(outcome.final_message.as_deref(), Some("The answer is 42."));

    // Hot-plug notice appends at the tail without mutating the existing prefix.
    let prefix_before = runtime.context().expect("active context").items().to_vec();
    runtime
        .notify_plugin_change("Loaded plugin `whiteboard`: whiteboard.read, whiteboard.post")
        .await
        .expect("notify plugin change");
    assert_eq!(
        runtime.context().expect("active context").items()[..prefix_before.len()],
        prefix_before[..]
    );

    let state_before_restart = runtime.state().clone();
    let exp_id = outcome.experience_id;
    drop(runtime);

    // Reload from SQLite and verify exact state replay with zero side-effect replay.
    let reloaded = CharacterRuntime::load(loaded_config, "mac", store, llm.clone(), plugins, sandbox)
        .await
        .expect("reload runtime from SQLite");
    assert_eq!(reloaded.state(), &state_before_restart);
    assert_eq!(reloaded.state().resolve_target_experience(), Some(exp_id));

    let ctx_json = serde_json::to_string(reloaded.context().expect("active context").items()).unwrap();
    assert!(ctx_json.contains("The answer is 42."));
    assert!(ctx_json.contains("whiteboard.read"));

    assert_eq!(llm.turn.load(Ordering::SeqCst), 13);
}

struct ImageInspectLlm {
    turn: AtomicUsize,
}

impl LlmProvider for ImageInspectLlm {
    fn complete<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        use animus_node::core::{FunctionCallOutputContent, InputContentPart};

        let step = self.turn.fetch_add(1, Ordering::SeqCst);
        let saw_image = request.input.iter().any(|item| {
            matches!(
                item,
                ContextItem::FunctionCallOutput {
                    output: FunctionCallOutputContent::Parts(parts),
                    ..
                } if parts.iter().any(|p| matches!(
                    p,
                    InputContentPart::InputImage { image_url }
                        if image_url.starts_with("data:image/png;base64,")
                ))
            )
        });

        Box::pin(async move {
            if step == 0 {
                Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "call_img_1".into(),
                    tool_name: RUN_JS_TOOL_NAME.into(),
                    arguments_json: json!({
                        "code": r#"return await callTool("read", { path: "diagram.png" });"#
                    })
                    .to_string(),
                }])
            } else {
                assert!(saw_image, "second turn must receive InputImage part");
                Ok(vec![ModelOutputItem::Message {
                    text: "Saw the PNG diagram.".into(),
                }])
            }
        })
    }
}

#[tokio::test]
async fn runtime_read_image_delivers_input_image_and_hydrates_or_falls_back_on_reload() {
    use animus_node::core::{FunctionCallOutputContent, InputContentPart};
    use animus_node::runtime::tools::fs::ReadTool;

    let dir = TempDir::new("runtime-read-img");
    let paths = DataPaths::from_root(&dir.path);
    let img_path = dir.path.join("diagram.png");
    let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0xde, 0xad];
    std::fs::write(&img_path, png).unwrap();

    let config = CharacterConfig::new("cloudra", "Cloudra", "Be concise.", "gpt-5");
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(config.character_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    let plugins = PluginRegistry::new();
    struct LocalOnlyRouter;
    impl animus_node::runtime::RemoteToolRouter for LocalOnlyRouter {
        fn local_device_id(&self) -> &str {
            "mac"
        }
        fn local_endpoint_id(&self) -> &str {
            "ep-mac-local"
        }
        fn invoke_remote<'a>(
            &'a self,
            device_ref: &'a str,
            _tool_name: &'a str,
            _args: serde_json::Value,
            _cid_from_runtime: Option<String>,
        ) -> BoxFuture<'a, Result<serde_json::Value, String>> {
            let dev = device_ref.to_string();
            Box::pin(async move { Err(format!("unexpected remote call to {dev}")) })
        }
    }
    plugins.set_remote_router(Arc::new(LocalOnlyRouter));
    plugins
        .register_plugin("fs", None, vec![Arc::new(ReadTool::new(dir.path.clone()))])
        .unwrap();
    let sandbox = JsSandbox::new(SandboxConfig::default());
    let llm = Arc::new(ImageInspectLlm {
        turn: AtomicUsize::new(0),
    });

    let mut runtime = CharacterRuntime::load(
        config.clone(),
        "mac",
        store.clone(),
        llm.clone(),
        plugins.clone(),
        sandbox.clone(),
    )
    .await
    .unwrap();

    let outcome = runtime
        .handle_user_input("Look at diagram.png")
        .await
        .expect("image turn");
    assert_eq!(outcome.final_message.as_deref(), Some("Saw the PNG diagram."));
    drop(runtime);

    // Reload while local image file still exists -> hydrated back into InputImage.
    let reloaded_ok = CharacterRuntime::load(
        config.clone(),
        "mac",
        store.clone(),
        llm.clone(),
        plugins.clone(),
        sandbox.clone(),
    )
    .await
    .unwrap();
    let has_hydrated_image = reloaded_ok.context().expect("active context").items().iter().any(|item| {
        matches!(
            item,
            ContextItem::FunctionCallOutput {
                output: FunctionCallOutputContent::Parts(parts),
                ..
            } if parts.iter().any(|p| matches!(
                p,
                InputContentPart::InputImage { image_url }
                    if image_url.starts_with("data:image/png;base64,")
            ))
        )
    });
    assert!(
        has_hydrated_image,
        "reloaded local context must hydrate existing local image"
    );
    drop(reloaded_ok);

    // Delete image file and reload -> graceful fallback to [image_unavailable: ...].
    std::fs::remove_file(&img_path).unwrap();
    let reloaded_missing = CharacterRuntime::load(
        config,
        "mac",
        store,
        llm,
        plugins,
        sandbox,
    )
    .await
    .unwrap();
    let fallback_ok = reloaded_missing.context().expect("active context").items().iter().any(|item| {
        matches!(
            item,
            ContextItem::FunctionCallOutput {
                output: FunctionCallOutputContent::Parts(parts),
                ..
            } if parts.len() == 1
                && matches!(
                    &parts[0],
                    InputContentPart::InputText { text } if text.contains("[image_unavailable:")
                )
        )
    });
    assert!(
        fallback_ok,
        "reloaded context after image deletion must fall back to [image_unavailable:]"
    );
}

#[tokio::test]
async fn runtime_read_image_normalizes_self_device_casing_for_reload_hydration() {
    use animus_node::core::{FunctionCallOutputContent, InputContentPart};
    use animus_node::runtime::tools::fs::ReadTool;

    struct SelfDeviceImageLlm {
        turn: AtomicUsize,
    }

    impl LlmProvider for SelfDeviceImageLlm {
        fn complete<'a>(
            &'a self,
            _request: ModelRequest<'a>,
        ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
            let step = self.turn.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if step == 0 {
                    Ok(vec![ModelOutputItem::ToolCall {
                        call_id: "call_self_case".into(),
                        tool_name: RUN_JS_TOOL_NAME.into(),
                        arguments_json: json!({
                            "code": r#"return await callTool("read", { path: "self.png", device: "MAC" });"#
                        })
                        .to_string(),
                    }])
                } else {
                    Ok(vec![ModelOutputItem::Message {
                        text: "ok".into(),
                    }])
                }
            })
        }
    }

    let dir = TempDir::new("runtime-self-case-img");
    let paths = DataPaths::from_root(&dir.path);
    let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x01, 0x02];
    std::fs::write(dir.path.join("self.png"), png).unwrap();

    let config = CharacterConfig::new("cloudra", "Cloudra", "Be concise.", "gpt-5");
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(config.character_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    let plugins = PluginRegistry::new();
    struct LocalOnlyRouter;
    impl animus_node::runtime::RemoteToolRouter for LocalOnlyRouter {
        fn local_device_id(&self) -> &str {
            "mac"
        }
        fn local_endpoint_id(&self) -> &str {
            "ep-mac-local"
        }
        fn invoke_remote<'a>(
            &'a self,
            device_ref: &'a str,
            _tool_name: &'a str,
            _args: serde_json::Value,
            _cid_from_runtime: Option<String>,
        ) -> BoxFuture<'a, Result<serde_json::Value, String>> {
            let dev = device_ref.to_string();
            Box::pin(async move { Err(format!("unexpected remote call to {dev}")) })
        }
    }
    plugins.set_remote_router(Arc::new(LocalOnlyRouter));
    plugins
        .register_plugin("fs", None, vec![Arc::new(ReadTool::new(dir.path.clone()))])
        .unwrap();
    let sandbox = JsSandbox::new(SandboxConfig::default());
    let llm = Arc::new(SelfDeviceImageLlm {
        turn: AtomicUsize::new(0),
    });

    let mut runtime = CharacterRuntime::load(
        config.clone(),
        "mac",
        store.clone(),
        llm.clone(),
        plugins.clone(),
        sandbox.clone(),
    )
    .await
    .unwrap();

    runtime
        .handle_user_input("read self.png on MAC")
        .await
        .expect("turn");
    drop(runtime);

    let reloaded = CharacterRuntime::load(config, "mac", store, llm, plugins, sandbox)
        .await
        .unwrap();
    let hydrated = reloaded.context().expect("active context").items().iter().any(|item| {
        matches!(
            item,
            ContextItem::FunctionCallOutput {
                output: FunctionCallOutputContent::Parts(parts),
                ..
            } if parts.iter().any(|p| matches!(
                p,
                InputContentPart::InputImage { image_url }
                    if image_url.starts_with("data:image/png;base64,")
            ))
        )
    });
    assert!(
        hydrated,
        "self-targeted device with different casing must normalize to local device_id and hydrate on reload"
    );
}

struct HallucinatingJobLlm {
    calls: AtomicUsize,
    seen_tool_counts: Mutex<Vec<usize>>,
}

impl LlmProvider for HallucinatingJobLlm {
    fn complete<'a>(
        &'a self,
        _request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        Box::pin(async { Err("tool-disabled job must call complete_with_tools(&[])".into()) })
    }

    fn complete_with_tools<'a>(
        &'a self,
        request: ModelRequest<'a>,
        tools: &'a [Value],
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        self.seen_tool_counts.lock().unwrap().push(tools.len());
        let step = self.calls.fetch_add(1, Ordering::SeqCst);
        let saw_disabled_error = request.input.iter().any(|item| {
            matches!(
                item,
                ContextItem::FunctionCallOutput { output, .. }
                    if output.contains("[tool_error] Tools are disabled for this job step")
            )
        });
        Box::pin(async move {
            if step == 0 {
                Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "call_hallucinated".into(),
                    tool_name: RUN_JS_TOOL_NAME.into(),
                    arguments_json: json!({ "code": "return 1;" }).to_string(),
                }])
            } else {
                assert!(
                    saw_disabled_error,
                    "second turn must see an error output for the hallucinated tool call"
                );
                Ok(vec![ModelOutputItem::Message {
                    text: "disabled tool rejected".into(),
                }])
            }
        })
    }
}

#[tokio::test]
async fn tool_disabled_job_sends_empty_tools_and_rejects_hallucinated_tool_call() {
    let dir = TempDir::new("job-no-tools");
    let paths = DataPaths::from_root(&dir.path);
    let config = CharacterConfig::new("cloudra", "Cloudra", "Be direct.", "gpt-5");
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(config.character_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    let llm = Arc::new(HallucinatingJobLlm {
        calls: AtomicUsize::new(0),
        seen_tool_counts: Mutex::new(Vec::new()),
    });
    let llm_dyn: Arc<dyn LlmProvider> = llm.clone();
    let mut runtime = CharacterRuntime::load(
        config.clone(),
        "mac",
        store.clone(),
        llm_dyn,
        PluginRegistry::new(),
        JsSandbox::new(SandboxConfig::default()),
    )
    .await
    .unwrap();

    let (tx, _rx) = tokio::sync::mpsc::channel(32);
    let experience_id = Uuid::now_v7();
    let outcome = runtime
        .handle_job_step_stream(
            experience_id,
            "Analysis job".into(),
            "Analyze something".into(),
            false,
            false,
            tx,
        )
        .await
        .unwrap();
    assert_eq!(outcome.final_message.as_deref(), Some("disabled tool rejected"));
    assert_eq!(outcome.steps_executed, 2);
    assert_eq!(
        llm.seen_tool_counts.lock().unwrap().as_slice(),
        &[0, 0],
        "allow_tools=false must pass an explicit empty tool schema"
    );

    let events = store.load_events(config.character_uuid).await.unwrap();
    let tool_results = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::AgentStepCompleted { tool_results, .. }
                if !tool_results.is_empty() =>
            {
                Some(tool_results.clone())
            }
            _ => None,
        })
        .expect("hallucinated tool result must be recorded");
    assert_eq!(tool_results.len(), 1);
    assert_eq!(tool_results[0].call_id, "call_hallucinated");
    assert!(tool_results[0].is_error);
    assert!(
        tool_results[0]
            .output
            .contains("Tools are disabled for this job step")
    );
}

struct SlowStreamingLlm {
    started: Arc<tokio::sync::Notify>,
    dropped: Arc<tokio::sync::Notify>,
}

impl LlmProvider for SlowStreamingLlm {
    fn complete<'a>(
        &'a self,
        _request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        Box::pin(async { Err("streaming path should call complete_stream_with_usage".into()) })
    }

    fn complete_stream_with_usage<'a>(
        &'a self,
        _request: ModelRequest<'a>,
        _tx: tokio::sync::mpsc::Sender<StreamDelta>,
    ) -> BoxFuture<'a, Result<ModelCompletion, String>> {
        let started = self.started.clone();
        let dropped = self.dropped.clone();
        Box::pin(async move {
            struct DropNotify(Arc<tokio::sync::Notify>);
            impl Drop for DropNotify {
                fn drop(&mut self) {
                    self.0.notify_one();
                }
            }
            let _guard = DropNotify(dropped);
            started.notify_one();
            std::future::pending::<Result<ModelCompletion, String>>().await
        })
    }
}

#[tokio::test]
async fn streaming_cancellation_drops_inflight_model_await_without_committing_a_step() {
    let dir = TempDir::new("stream-cancel");
    let paths = DataPaths::from_root(&dir.path);
    let config = CharacterConfig::new("cloudra", "Cloudra", "Be direct.", "gpt-5");
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(config.character_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    let started = Arc::new(tokio::sync::Notify::new());
    let dropped = Arc::new(tokio::sync::Notify::new());
    let llm: Arc<dyn LlmProvider> = Arc::new(SlowStreamingLlm {
        started: started.clone(),
        dropped: dropped.clone(),
    });
    let mut runtime = CharacterRuntime::load(
        config.clone(),
        "mac",
        store.clone(),
        llm,
        PluginRegistry::new(),
        JsSandbox::new(SandboxConfig::default()),
    )
    .await
    .unwrap();
    let control = runtime.turn_control();
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let task = tokio::spawn(async move { runtime.handle_user_input_stream("cancel me", tx).await });

    tokio::time::timeout(Duration::from_secs(3), started.notified())
        .await
        .expect("model stream should start");
    assert!(control.cancel(), "active turn should be cancellable");
    tokio::time::timeout(Duration::from_secs(3), dropped.notified())
        .await
        .expect("cancellation must drop the in-flight streaming await");
    let outcome = tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .expect("turn should finish promptly after cancellation")
        .unwrap()
        .unwrap();
    assert_eq!(outcome.steps_executed, 0);
    assert!(outcome.final_message.is_none());

    let mut saw_cancelled = false;
    let mut saw_step_committed = false;
    while let Ok(event) = rx.try_recv() {
        match event {
            RuntimeStreamEvent::TurnCancelled { .. } => saw_cancelled = true,
            RuntimeStreamEvent::StepCommitted { .. } => saw_step_committed = true,
            _ => {}
        }
    }
    assert!(saw_cancelled, "cancellation should emit TurnCancelled");
    assert!(!saw_step_committed, "cancelled turn must not commit a step");
    let events = store.load_events(config.character_uuid).await.unwrap();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::AgentStepCompleted { .. })),
        "cancelled turn must persist no AgentStepCompleted"
    );
}

struct ToolErrorLlm {
    step: AtomicUsize,
}

impl LlmProvider for ToolErrorLlm {
    fn complete<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        let step = self.step.fetch_add(1, Ordering::SeqCst);
        let saw_tool_error = request.input.iter().any(|item| {
            matches!(
                item,
                ContextItem::FunctionCallOutput { output, .. }
                    if output.contains("[tool_error]") && output.contains("boom")
            )
        });
        Box::pin(async move {
            if step == 0 {
                Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "call_js_err".into(),
                    tool_name: RUN_JS_TOOL_NAME.into(),
                    arguments_json: json!({ "code": "throw new Error('boom');" }).to_string(),
                }])
            } else {
                assert!(
                    saw_tool_error,
                    "second step must receive the paired [tool_error] FunctionCallOutput"
                );
                Ok(vec![ModelOutputItem::Message {
                    text: "Recovered after tool error.".into(),
                }])
            }
        })
    }
}

#[tokio::test]
async fn tool_errors_are_paired_into_history_and_recovered_in_next_step() {
    let dir = TempDir::new("tool-error");
    let paths = DataPaths::from_root(&dir.path);
    let config = CharacterConfig::new("cloudra", "Cloudra", "Be direct.", "gpt-5");
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(config.character_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    let llm: Arc<dyn LlmProvider> = Arc::new(ToolErrorLlm {
        step: AtomicUsize::new(0),
    });
    let mut runtime = CharacterRuntime::load(
        config.clone(),
        "mac",
        store.clone(),
        llm,
        PluginRegistry::new(),
        JsSandbox::new(SandboxConfig::default()),
    )
    .await
    .unwrap();

    let outcome = runtime.handle_user_input("run a failing tool").await.unwrap();
    assert_eq!(outcome.steps_executed, 2);
    assert_eq!(outcome.final_message.as_deref(), Some("Recovered after tool error."));

    let events = store.load_events(config.character_uuid).await.unwrap();
    let failed_result = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::AgentStepCompleted { tool_results, .. } => tool_results
                .iter()
                .find(|result| result.call_id == "call_js_err"),
            _ => None,
        })
        .expect("failing tool result must be recorded");
    assert!(failed_result.is_error);
    assert!(failed_result.output.contains("boom"), "{failed_result:?}");
}

struct ScriptedProactiveLlm {
    turn: AtomicUsize,
}

impl LlmProvider for ScriptedProactiveLlm {
    fn complete<'a>(
        &'a self,
        _request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        let turn = self.turn.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok(vec![ModelOutputItem::Message {
                text: if turn == 0 {
                    "[NO_REPLY]".to_string()
                } else {
                    "Visible report to the owner.".to_string()
                },
            }])
        })
    }
}

#[tokio::test]
async fn proactive_no_reply_skips_inbox_receipt() {
    let dir = TempDir::new("phone-no-reply");
    let paths = DataPaths::from_root(&dir.path);
    let config = CharacterConfig::new("quiet", "Quiet", "Be brief.", "gpt-5");
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(config.character_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    let llm = Arc::new(ScriptedProactiveLlm {
        turn: AtomicUsize::new(0),
    });
    let mut runtime = CharacterRuntime::load(
        config.clone(),
        "mac",
        store.clone(),
        llm,
        PluginRegistry::new(),
        JsSandbox::new(SandboxConfig::default()),
    )
    .await
    .unwrap();

    let (tx, _rx) = mpsc::channel(64);
    let first = runtime
        .handle_phone_push_stream("phone push one".into(), tx.clone())
        .await
        .unwrap()
        .expect("first push runs a turn");
    let second = runtime
        .handle_phone_push_stream("phone push two".into(), tx)
        .await
        .unwrap()
        .expect("second push runs a turn");
    assert_eq!(
        first.experience_id, second.experience_id,
        "phone pushes stay in the same owner direct experience"
    );

    let events = store.load_events(config.character_uuid).await.unwrap();
    let steps: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::AgentStepCompleted { outputs, .. } => Some((event.event_id, outputs)),
            _ => None,
        })
        .collect();
    assert_eq!(steps.len(), 2);
    assert!(steps[0].1.iter().any(|item| {
        matches!(item, ModelOutputItem::Message { text } if text == "[NO_REPLY]")
    }));
    let receipts: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::InboxReceipt { message_id, .. } => Some(*message_id),
            _ => None,
        })
        .collect();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0], steps[1].0);
}

#[tokio::test]
async fn phone_tools_list_read_send_direct_policy_and_approval_gate() {
    let dir = TempDir::new("phone-tools");
    let paths = DataPaths::from_root(&dir.path);
    let alice = CharacterConfig::new("alice", "Alice", "Be helpful.", "gpt-5");
    let bob = CharacterConfig::new("bob", "Bob", "Be helpful.", "gpt-5");
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    {
        let vault = sqlite.vault();
        let mut guard = vault.write().unwrap();
        guard.ensure_character_dek(alice.character_uuid).unwrap();
        guard.ensure_character_dek(bob.character_uuid).unwrap();
    }
    let store = StoreHandle::spawn(sqlite);
    let plugins = PluginRegistry::new();
    let notices: Arc<Mutex<Vec<PhoneRuntimeNotice>>> = Arc::new(Mutex::new(Vec::new()));
    let callback: PhoneEventCallback = Arc::new({
        let notices = Arc::clone(&notices);
        move |notice| notices.lock().unwrap().push(notice)
    });
    register_phone_tools_for_uuid_with_display_names(
        &plugins,
        alice.character_uuid,
        "alice",
        "mac",
        store.clone(),
        Some(callback.clone()),
        None,
        None,
        Some(dir.path.join("media")),
    )
    .unwrap();
    register_phone_tools_for_uuid_with_display_names(
        &plugins,
        bob.character_uuid,
        "bob",
        "mac",
        store.clone(),
        Some(callback),
        None,
        None,
        Some(dir.path.join("media")),
    )
    .unwrap();

    let direct = plugins
        .invoke(
            "phone.start_direct",
            json!({
                "peer_character_id": "bob",
                "initial_text": "hello @bob",
            }),
            Some("alice".into()),
        )
        .await
        .unwrap();
    let channel_id = Uuid::parse_str(direct["channel_id"].as_str().unwrap()).unwrap();

    let alice_state = store.load_phone_state(alice.character_uuid).await.unwrap();
    assert_eq!(
        alice_state.tracked.get(&channel_id).unwrap().policy,
        NotifyPolicy::SpecialCare
    );
    let bob_state = store.load_phone_state(bob.character_uuid).await.unwrap();
    assert_eq!(
        bob_state.tracked.get(&channel_id).unwrap().policy,
        NotifyPolicy::SpecialCare
    );
    let channel = store
        .load_channel_state(channel_id)
        .await
        .unwrap()
        .expect("direct channel exists");
    assert_eq!(channel.kind, ChannelKind::Direct);
    assert_eq!(channel.messages.len(), 1);
    assert_eq!(channel.messages[0].mentions, vec!["character:bob".to_string()]);
    assert!(notices.lock().unwrap().iter().any(|notice| {
        matches!(notice, PhoneRuntimeNotice::MessagePosted { channel_id: cid, .. } if *cid == channel_id)
    }));

    let bob_chats = plugins
        .invoke("phone.list_chats", json!({}), Some("bob".into()))
        .await
        .unwrap();
    assert_eq!(bob_chats["chats"][0]["unread_count"].as_u64(), Some(1));
    assert_eq!(bob_chats["chats"][0]["kind"].as_str(), Some("direct"));

    let read = plugins
        .invoke(
            "phone.read_messages",
            json!({ "channel_id": channel_id }),
            Some("bob".into()),
        )
        .await
        .unwrap();
    assert_eq!(read["messages"].as_array().unwrap().len(), 1);
    assert_eq!(read["has_more"].as_bool(), Some(false));
    let first_message_id =
        Uuid::parse_str(read["messages"][0]["event_id"].as_str().unwrap()).unwrap();
    let bob_after_read = store.load_phone_state(bob.character_uuid).await.unwrap();
    assert_eq!(
        bob_after_read.tracked.get(&channel_id).unwrap().last_read_event_id,
        Some(first_message_id)
    );
    let bob_chats = plugins
        .invoke("phone.list_chats", json!({}), Some("bob".into()))
        .await
        .unwrap();
    assert_eq!(bob_chats["chats"][0]["unread_count"].as_u64(), Some(0));

    let sent = plugins
        .invoke(
            "phone.send_message",
            json!({
                "channel_id": channel_id,
                "text": "reply @alice",
            }),
            Some("bob".into()),
        )
        .await
        .unwrap();
    assert!(sent["event_id"].is_string());
    let channel = store
        .load_channel_state(channel_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(channel.messages.len(), 2);
    assert_eq!(channel.messages[1].mentions, vec!["character:alice".to_string()]);

    let policy = plugins
        .invoke(
            "phone.set_notify_policy",
            json!({ "channel_id": channel_id, "policy": "dnd" }),
            Some("bob".into()),
        )
        .await
        .unwrap();
    assert_eq!(policy["ok"].as_bool(), Some(true));
    let bob_chats = plugins
        .invoke("phone.list_chats", json!({}), Some("bob".into()))
        .await
        .unwrap();
    assert_eq!(
        bob_chats["chats"][0]["policy"].as_str(),
        Some("do_not_disturb")
    );

    // Five messages exceed the four-image phone page budget. Keep the newest
    // four and bind each delivered image to its own message, in display order.
    for i in 0..5 {
        let path = dir.path.join(format!("{i}.png"));
        fs::write(&path, [i]).unwrap();
        plugins
            .invoke(
                "phone.send_message",
                json!({
                    "channel_id": channel_id, "text": format!("image {i}"), "file_paths": [path]
                }),
                Some("alice".into()),
            )
            .await
            .unwrap();
    }
    let output = JsSandbox::new(SandboxConfig::default()).execute(
        &format!(r#"return await callTool("phone.read_messages", {{channel_id:"{channel_id}",mode:"recent",limit:5}})"#),
        plugins.clone(), Some("bob".into()),
    ).await.unwrap();
    let page: Value = serde_json::from_str(&output.value_json).unwrap();
    assert_eq!(page["messages"][0]["attachments"][0]["attached"], false);
    assert_eq!(output.attachments.len(), 4);
    for (i, image) in output.attachments.iter().enumerate() {
        let message = &page["messages"][i + 1];
        assert_eq!(message["attachments"][0]["image_index"], i + 1);
        assert!(image.source_path.ends_with(&format!("_{}.png", i + 1)));
    }

    let pending = plugins
        .invoke(
            "phone.manage_group",
            json!({
                "action": "create",
                "name": "Book Club",
                "members": ["bob"],
                "reason": "weekly reading",
            }),
            Some("alice".into()),
        )
        .await
        .unwrap();
    assert_eq!(
        pending["status"].as_str(),
        Some("pending_owner_approval")
    );
    let request_id = Uuid::parse_str(pending["request_id"].as_str().unwrap()).unwrap();
    let alice_state = store.load_phone_state(alice.character_uuid).await.unwrap();
    let approval = alice_state.approvals.get(&request_id).unwrap();
    assert_eq!(approval.status, ApprovalStatus::Pending);
    assert_eq!(approval.requester_character_uuid, alice.character_uuid);
    assert_eq!(approval.action, MemberApprovalKind::CreateGroup);
    assert_eq!(approval.group_name, "Book Club");
    assert_eq!(approval.target_members, vec!["character:bob".to_string()]);
    assert!(notices.lock().unwrap().iter().any(|notice| {
        matches!(notice, PhoneRuntimeNotice::ApprovalRequested { request_id: rid, .. } if *rid == request_id)
    }));
    let alice_chats = plugins
        .invoke("phone.list_chats", json!({}), Some("alice".into()))
        .await
        .unwrap();
    assert_eq!(
        alice_chats["chats"].as_array().unwrap().len(),
        1,
        "creating a group must wait for owner approval"
    );

    let group_id = Uuid::now_v7();
    {
        let vault = store.vault().await.unwrap();
        vault
            .write()
            .unwrap()
            .put_dek(group_id, 1, [0x5Au8; 32])
            .unwrap();
    }
    let created = EventEnvelope::new(
        Uuid::now_v7(),
        group_id,
        1_000,
        "mac",
        EventPayload::Channel {
            action: ChannelAction::Created {
                channel_kind: ChannelKind::Group,
                name: Some("Existing Group".into()),
                creator: "character:alice".into(),
                members: vec!["character:alice".into(), "character:bob".into()],
            },
        },
    )
    .unwrap();
    store.append_local(created).await.unwrap();
    let pending_add = plugins
        .invoke(
            "phone.manage_group",
            json!({
                "action": "add_member",
                "channel_id": group_id,
                "member": "character:charlie",
            }),
            Some("alice".into()),
        )
        .await
        .unwrap();
    assert_eq!(
        pending_add["status"].as_str(),
        Some("pending_owner_approval")
    );
    let add_request_id = Uuid::parse_str(pending_add["request_id"].as_str().unwrap()).unwrap();
    let alice_state = store.load_phone_state(alice.character_uuid).await.unwrap();
    let add_approval = alice_state.approvals.get(&add_request_id).unwrap();
    assert_eq!(add_approval.action, MemberApprovalKind::AddMember);
    assert_eq!(add_approval.channel_id, Some(group_id));
    assert_eq!(
        add_approval.target_members,
        vec!["character:charlie".to_string()]
    );
    let group = store
        .load_channel_state(group_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        group.members,
        vec!["character:alice".to_string(), "character:bob".to_string()],
        "adding a member must wait for owner approval"
    );
}
