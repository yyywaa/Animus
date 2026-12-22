use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use animus_node::core::{ContextItem, EventPayload, ModelOutputItem};
use animus_node::runtime::{
    BoxFuture, CapabilitySpec, CharacterConfig, CharacterRuntime, HostCapability, JsSandbox,
    LlmProvider, ModelCompletion, ModelRequest, PluginRegistry, RUN_JS_TOOL_NAME, ResponsesClient,
    RuntimeStreamEvent, SandboxConfig, StreamDelta,
};
use animus_node::storage::{DataPaths, SqliteStore, StoreHandle};
use axum::extract::State;
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use tokio::net::TcpListener;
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

struct ScriptedTwoStepLlm {
    turn: AtomicUsize,
}

impl LlmProvider for ScriptedTwoStepLlm {
    fn complete<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        let step = self.turn.fetch_add(1, Ordering::SeqCst);
        let saw_tool_output = request.input.iter().any(|item| {
            matches!(item, ContextItem::FunctionCallOutput { output, .. } if output.contains("42"))
        });

        Box::pin(async move {
            if step == 0 {
                Ok(vec![
                    ModelOutputItem::Reasoning {
                        item_id: Some("rs_step1".into()),
                        summary: vec!["Use math.add inside QuickJS".into()],
                        encrypted_content: Some("enc_step1".into()),
                    },
                    ModelOutputItem::ToolCall {
                        call_id: "call_js_1".into(),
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
                    "second model turn must receive paired FunctionCallOutput with 42"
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

    let llm = Arc::new(ScriptedTwoStepLlm {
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
    assert_eq!(outcome.steps_executed, 2);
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
    let reloaded = CharacterRuntime::load(loaded_config, "mac", store, llm, plugins, sandbox)
        .await
        .expect("reload runtime from SQLite");
    assert_eq!(reloaded.state(), &state_before_restart);
    assert_eq!(reloaded.state().resolve_target_experience(), Some(exp_id));

    let ctx_json = serde_json::to_string(reloaded.context().expect("active context").items()).unwrap();
    assert!(ctx_json.contains("The answer is 42."));
    assert!(ctx_json.contains("whiteboard.read"));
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
