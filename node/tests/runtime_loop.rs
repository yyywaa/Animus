use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use animus_node::core::{ContextItem, ModelOutputItem};
use animus_node::runtime::{
    BoxFuture, CapabilitySpec, CharacterConfig, CharacterRuntime, HostCapability, JsSandbox,
    LlmProvider, ModelRequest, PluginRegistry, RUN_JS_TOOL_NAME, ResponsesClient, SandboxConfig,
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

    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).expect("open store"));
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
    let prefix_before = runtime.context().items().to_vec();
    runtime
        .notify_plugin_change("Loaded plugin `whiteboard`: whiteboard.read, whiteboard.post")
        .await
        .expect("notify plugin change");
    assert_eq!(
        runtime.context().items()[..prefix_before.len()],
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

    let ctx_json = serde_json::to_string(reloaded.context().items()).unwrap();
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
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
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
    let has_hydrated_image = reloaded_ok.context().items().iter().any(|item| {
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

    // Only an explicit restore gets an independent copy. Deleting the
    // original must still remove it from ordinary live-context replay.
    let mut settings = animus_node::runtime::NodeConfig::default_for_root(dir.path.clone());
    settings.device_id = "mac".into();
    settings.save_atomic(&dir.path.join("config.json")).unwrap();
    let snapshot = animus_node::storage::archive::create(paths.clone(), store.clone(), None).await.unwrap();
    let restored = animus_node::storage::archive::restore(
        &paths, snapshot.file_name().unwrap().to_str().unwrap(), None, false,
    ).unwrap().directory.unwrap();

    // Delete image file and reload -> graceful fallback to [image_unavailable: ...].
    std::fs::remove_file(&img_path).unwrap();
    let recovered_store = StoreHandle::spawn(SqliteStore::open(&restored.join("ledger.db")).unwrap());
    let recovered_runtime = CharacterRuntime::load(
        config.clone(), "mac", recovered_store, llm.clone(), plugins.clone(), sandbox.clone(),
    ).await.unwrap();
    assert!(recovered_runtime.context().items().iter().any(|item| matches!(
        item, ContextItem::FunctionCallOutput { output: FunctionCallOutputContent::Parts(parts), .. }
        if parts.iter().any(|part| matches!(part, InputContentPart::InputImage { .. }))
    )));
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
    let fallback_ok = reloaded_missing.context().items().iter().any(|item| {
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
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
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
    let hydrated = reloaded.context().items().iter().any(|item| {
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
