use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use animus_node::core::{
    CompactTrigger, EventEnvelope, EventPayload, InputOrigin, ModelOutputItem, ToolCallResult,
};
use animus_node::runtime::{
    BoxFuture, CharacterConfig, CharacterRuntime, CompactOutcome, JsSandbox, LlmProvider,
    ModelRequest, PluginRegistry, RUN_JS_TOOL_NAME, SandboxConfig, register_default_toolset,
};
use animus_node::storage::{DataPaths, SqliteStore, StoreHandle};
use serde_json::{Value, json};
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

struct StaticSummaryLlm;

impl LlmProvider for StaticSummaryLlm {
    fn complete<'a>(
        &'a self,
        _request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        Box::pin(async {
            Ok(vec![ModelOutputItem::Message {
                text: "Goal: ship Animus compact. Unfinished: wire sync.".into(),
            }])
        })
    }
}

#[tokio::test]
async fn tool_summary_prefix_omits_signatures_and_get_tool_docs_discovers_them() {
    let dir = TempDir::new("tool-docs");
    let paths = DataPaths::from_root(&dir.path);
    let workspace = dir.path.join("ws");
    fs::create_dir_all(&workspace).unwrap();

    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let plugins = PluginRegistry::new();
    register_default_toolset(
        &plugins,
        "cloudra",
        "mac",
        workspace,
        paths.blobs_dir.clone(),
        store,
        None,
    )
    .unwrap();

    // Top-level context text contains concise summaries only, NOT parameter signatures.
    let summary_text = plugins.describe_for_context(Some("cloudra"));
    assert!(summary_text.contains("get-tool-docs"));
    assert!(summary_text.contains("- read:"));
    assert!(summary_text.contains("- edit:"));
    assert!(!summary_text.contains("oldText: string"));
    assert!(!summary_text.contains("offset?: number"));

    // Agent dynamically fetches exact parameter signatures via `get-tool-docs`.
    let sandbox = JsSandbox::new(SandboxConfig::default());
    let out = sandbox
        .execute(
            r#"return await callTool("get-tool-docs", { names: ["edit", "bash", "nonexistent"] });"#,
            plugins,
            Some("cloudra".into()),
        )
        .await
        .expect("get-tool-docs call");

    let val: Value = serde_json::from_str(&out.value_json).unwrap();
    let tools = val["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    assert!(tools[0]["signature"].as_str().unwrap().contains("oldText"));
    assert!(tools[1]["signature"].as_str().unwrap().contains("wait_ms"));
    assert_eq!(val["missing"], json!(["nonexistent"]));
}

#[tokio::test]
async fn character_first_device_second_scopes_active_experience_stream_per_device() {
    let dir = TempDir::new("device-scope");
    let paths = DataPaths::from_root(&dir.path);
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    let char_uuid = CharacterConfig::new("cloudra", "Cloudra", "", "gpt-5").character_uuid;
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(char_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);

    let exp_mac = Uuid::now_v7();
    store
        .append_local_batch(vec![
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                100,
                "mac",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_mac,
                    title: Some("Mac debugging session".into()),
                    summary: None,
                    kind: animus_node::core::ExperienceKind::Direct {
                        peer_user_id: "owner".into(),
                    },
                    participants: std::collections::BTreeSet::from(["owner".to_string()]),
                    tags: std::collections::BTreeSet::new(),
                },
            )
            .unwrap(),
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                110,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: exp_mac,
                    origin: InputOrigin::UserClient,
                    speaker_user_id: Some("owner".into()),
                    content: "MAC_ONLY_RAW_STREAM_DETAIL".into(),
                },
            )
            .unwrap(),
        ])
        .await
        .unwrap();

    let cfg = CharacterConfig::new("cloudra", "Cloudra", "Be direct.", "gpt-5");
    let llm: Arc<dyn LlmProvider> = Arc::new(StaticSummaryLlm);
    let plugins = PluginRegistry::new();
    let sandbox = JsSandbox::new(SandboxConfig::default());

    // Loading on PC sees Mac's experience in the directory, but does NOT preload Mac's raw stream.
    let pc_rt = CharacterRuntime::load(
        cfg.clone(),
        "pc",
        store.clone(),
        llm.clone(),
        plugins.clone(),
        sandbox.clone(),
    )
    .await
    .unwrap();
    assert!(pc_rt.context().is_none());
    assert_eq!(
        pc_rt
            .state()
            .experiences
            .get(&exp_mac)
            .and_then(|e| e.title.as_deref()),
        Some("Mac debugging session")
    );

    // Loading back on Mac resumes Mac's own active experience stream.
    let mac_rt = CharacterRuntime::load(cfg, "mac", store, llm, plugins, sandbox)
        .await
        .unwrap();
    let mac_json = serde_json::to_string(mac_rt.context().expect("active context").items()).unwrap();
    assert!(mac_json.contains("MAC_ONLY_RAW_STREAM_DETAIL"));
}

#[tokio::test]
async fn compact_engine_auto_extracts_skill_refs_rebuilds_context_and_stays_lossless() {
    let dir = TempDir::new("compact-engine");
    let paths = DataPaths::from_root(&dir.path);
    let workspace = dir.path.join("ws");
    fs::create_dir_all(&workspace).unwrap();

    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    let char_uuid = CharacterConfig::new("cloudra", "Cloudra", "", "gpt-5").character_uuid;
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(char_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    let exp_id = Uuid::now_v7();

    store
        .append_local_batch(vec![
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                5,
                "mac",
                EventPayload::CharacterPolicyUpdated {
                    policy: animus_node::core::CharacterPolicy::new("owner"),
                    base_revision: 0,
                    auth_claim: None,
                },
            )
            .unwrap(),
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                10,
                "mac",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_id,
                    title: Some("Skill task".into()),
                    summary: None,
                    kind: animus_node::core::ExperienceKind::Direct {
                        peer_user_id: "owner".into(),
                    },
                    participants: std::collections::BTreeSet::from(["owner".to_string()]),
                    tags: std::collections::BTreeSet::new(),
                },
            )
            .unwrap(),
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                20,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: exp_id,
                    origin: InputOrigin::UserClient,
                    speaker_user_id: Some("owner".into()),
                    content: "ORIGINAL_PRE_COMPACT_USER_MESSAGE".into(),
                },
            )
            .unwrap(),
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                30,
                "mac",
                EventPayload::agent_step_completed(
                    exp_id,
                    "gpt-5",
                    vec![ModelOutputItem::ToolCall {
                        call_id: "c1".into(),
                        tool_name: RUN_JS_TOOL_NAME.into(),
                        arguments_json: json!({
                            "code": r#"return await callTool("read", { path: "skills/dft/SKILL.md" });"#
                        })
                        .to_string(),
                    }],
                    vec![ToolCallResult {
                        call_id: "c1".into(),
                        output: "skill content".into(),
                        is_error: false,
                        attachments: Vec::new(),
                    
                        receipts: Vec::new(),
                    }],
                )
                .unwrap(),
            )
            .unwrap(),
        ])
        .await
        .unwrap();

    let plugins = PluginRegistry::new();
    register_default_toolset(
        &plugins,
        "cloudra",
        "mac",
        workspace,
        paths.blobs_dir.clone(),
        store.clone(),
        None,
    )
    .unwrap();

    let cfg = CharacterConfig::new("cloudra", "Cloudra", "Be direct.", "gpt-5");
    let llm: Arc<dyn LlmProvider> = Arc::new(StaticSummaryLlm);
    let sandbox = JsSandbox::new(SandboxConfig::default());

    let mut rt = CharacterRuntime::load(
        cfg,
        "mac",
        store.clone(),
        llm,
        plugins.clone(),
        sandbox.clone(),
    )
    .await
    .unwrap();

    let outcome = rt
        .compact_now(CompactTrigger::Manual, vec![])
        .await
        .expect("run compact");

    let checkpoint_id = match outcome {
        CompactOutcome::Compacted {
            checkpoint_event_id,
            covered_count,
            references,
            ..
        } => {
            assert_eq!(covered_count, 2);
            assert!(
                references
                    .iter()
                    .any(|r| r.kind == "skill" && r.target == "skills/dft/SKILL.md")
            );
            checkpoint_event_id
        }
        other => panic!("expected Compacted, got {other:?}"),
    };

    // Rebuilt context hides covered raw messages, exposes checkpoint_id, and reminds to re-read skill.
    let rebuilt_json = serde_json::to_string(rt.context().expect("active context").items()).unwrap();
    assert_eq!(rebuilt_json.matches("Hello, Animus.").count(), 1);
    assert!(rebuilt_json.find("Hello, Animus.").unwrap() < rebuilt_json.find("Be direct.").unwrap());
    assert!(rebuilt_json.find("# Soul").unwrap() < rebuilt_json.find("[available_js_tools]").unwrap());
    assert!(!rebuilt_json.contains("ORIGINAL_PRE_COMPACT_USER_MESSAGE"));
    assert!(rebuilt_json.contains(&checkpoint_id.to_string()));
    assert!(rebuilt_json.contains("skills/dft/SKILL.md"));
    assert!(rebuilt_json.contains("[prior_references]"));

    // Lossless expansion recovers the exact original pre-compact user message.
    let expand_script = format!(
        r#"
        const res = await callTool("experience.expand_compact", {{ checkpoint_id: "{checkpoint_id}" }});
        return res.events.some(e => e.content === "ORIGINAL_PRE_COMPACT_USER_MESSAGE");
        "#
    );
    let expanded = sandbox
        .execute_in_experience(
            &expand_script,
            plugins.clone(),
            None,
            Some("cloudra".into()),
            Some(exp_id),
        )
        .await
        .unwrap();
    assert_eq!(expanded.value_json, "true");

    let target = store
        .load_experience_stream(char_uuid.to_string(), exp_id)
        .await
        .unwrap()
        .into_iter()
        .find(|ev| matches!(ev.payload, EventPayload::InputRecorded { .. }))
        .unwrap();
    store
        .append_local(
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                target.occurred_at + 100,
                "mac",
                EventPayload::EventRevoked {
                    experience_id: exp_id,
                    target_event_ids: vec![target.event_id],
                    reason: None,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    rt.refresh_from_ledger().await.unwrap();
    assert!(rt.state().latest_checkpoint(exp_id).is_none());
    let script = format!(
        r#"
        const opened = await callTool("experience.open", {{ experience_id: "{exp_id}" }});
        const expanded = await callTool("experience.expand_compact", {{ checkpoint_id: "{checkpoint_id}" }});
        return [...opened.events, ...expanded.events].some(e =>
            e.content === "ORIGINAL_PRE_COMPACT_USER_MESSAGE" || e.checkpoint_id === "{checkpoint_id}");
    "#
    );
    let result = sandbox
        .execute_in_experience(&script, plugins, None, Some("cloudra".into()), Some(exp_id))
        .await
        .unwrap();
    assert_eq!(result.value_json, "false");
}

#[tokio::test]
async fn character_scoped_plugins_isolate_memory_tools_between_characters() {
    let dir = TempDir::new("char-plugin-isolation");
    let paths = DataPaths::from_root(&dir.path);
    let cloudra_uuid = CharacterConfig::new("cloudra", "Cloudra", "", "gpt-5").character_uuid;
    let alice_uuid = CharacterConfig::new("alice", "Alice", "", "gpt-5").character_uuid;
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    {
        let vault = sqlite.vault();
        let mut v = vault.write().unwrap();
        v.ensure_character_dek(cloudra_uuid).unwrap();
        v.ensure_character_dek(alice_uuid).unwrap();
    }
    let store = StoreHandle::spawn(sqlite);
    let cloudra_exp = Uuid::now_v7();
    let alice_exp = Uuid::now_v7();
    for (cid, eid) in [(cloudra_uuid, cloudra_exp), (alice_uuid, alice_exp)] {
        store
            .append_local_batch(vec![
                EventEnvelope::new(
                    Uuid::now_v7(),
                    cid,
                    5,
                    "mac",
                    EventPayload::CharacterPolicyUpdated {
                        policy: animus_node::core::CharacterPolicy::new("owner"),
                        base_revision: 0,
                        auth_claim: None,
                    },
                )
                .unwrap(),
                EventEnvelope::new(
                    Uuid::now_v7(),
                    cid,
                    10,
                    "mac",
                    EventPayload::ExperienceCreated {
                        category: animus_node::core::ExperienceCategory::Conversation,
                        experience_id: eid,
                        title: Some("Private".into()),
                        summary: None,
                        kind: animus_node::core::ExperienceKind::Direct {
                            peer_user_id: "owner".into(),
                        },
                        participants: std::collections::BTreeSet::from(["owner".to_string()]),
                        tags: std::collections::BTreeSet::new(),
                    },
                )
                .unwrap(),
            ])
            .await
            .unwrap();
    }

    let plugins = PluginRegistry::new();
    plugins.register_tool_docs_capability().unwrap();

    // Register `core.memory` for TWO distinct characters into the SAME shared PluginRegistry.
    animus_node::runtime::register_memory_tools(&plugins, "cloudra", "mac", store.clone(), None, None).unwrap();
    animus_node::runtime::register_memory_tools(&plugins, "alice", "mac", store.clone(), None, None).unwrap();

    let sandbox = JsSandbox::new(SandboxConfig::default());

    // Cloudra writes her own PrivateRecent memory.
    sandbox
        .execute_in_experience(
            r#"await callTool("memory.update_private", { user_id: "owner", layer: "recent", content: "Cloudra secret note" });"#,
            plugins.clone(),
            None,
            Some("cloudra".into()),
            Some(cloudra_exp),
        )
        .await
        .unwrap();

    // Alice writes her own PrivateRecent memory.
    sandbox
        .execute_in_experience(
            r#"await callTool("memory.update_private", { user_id: "owner", layer: "recent", content: "Alice secret note" });"#,
            plugins.clone(),
            None,
            Some("alice".into()),
            Some(alice_exp),
        )
        .await
        .unwrap();

    // Each character reads ONLY their own memory despite sharing the same PluginRegistry.
    let cloudra_read = sandbox
        .execute_in_experience(
            r#"return await callTool("memory.read", {});"#,
            plugins.clone(),
            None,
            Some("cloudra".into()),
            Some(cloudra_exp),
        )
        .await
        .unwrap();
    let alice_read = sandbox
        .execute_in_experience(
            r#"return await callTool("memory.read", {});"#,
            plugins.clone(),
            None,
            Some("alice".into()),
            Some(alice_exp),
        )
        .await
        .unwrap();

    assert!(cloudra_read.value_json.contains("Cloudra secret note"));
    assert!(!cloudra_read.value_json.contains("Alice secret note"));
    assert!(alice_read.value_json.contains("Alice secret note"));
    assert!(!alice_read.value_json.contains("Cloudra secret note"));

    // Unregistering Alice's memory plugin leaves Cloudra's memory plugin intact.
    let removed = plugins
        .unregister_plugin(animus_node::runtime::CORE_MEMORY_PLUGIN_ID, Some("alice".into()))
        .unwrap();
    assert!(removed.contains(&"memory.read".to_string()));

    let cloudra_still_ok = sandbox
        .execute_in_experience(
            r#"return await callTool("memory.read", {});"#,
            plugins.clone(),
            None,
            Some("cloudra".into()),
            Some(cloudra_exp),
        )
        .await
        .unwrap();
    assert!(cloudra_still_ok.value_json.contains("Cloudra secret note"));

    let alice_err = sandbox
        .execute_in_experience(
            r#"return await callTool("memory.read", {});"#,
            plugins,
            None,
            Some("alice".into()),
            Some(alice_exp),
        )
        .await
        .unwrap_err();
    assert!(alice_err.contains("unknown or unloaded tool"));
}

#[tokio::test]
async fn auto_compact_triggers_on_reported_input_tokens_during_tool_loop() {
    use animus_node::runtime::{ModelCompletion, RuntimeStreamEvent, TokenUsage};
    use std::sync::Mutex;

    struct UsageScriptedLlm {
        step: Mutex<usize>,
        seen_inputs: Mutex<Vec<String>>,
    }

    impl LlmProvider for UsageScriptedLlm {
        fn complete<'a>(
            &'a self,
            request: ModelRequest<'a>,
        ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
            let input_json = serde_json::to_string(request.input).unwrap_or_default();
            self.seen_inputs.lock().unwrap().push(input_json);
            let idx = {
                let mut g = self.step.lock().unwrap();
                let v = *g;
                *g += 1;
                v
            };
            Box::pin(async move {
                match idx {
                    // CompactEngine calls `complete()` (non-usage) to produce the summary.
                    1 => Ok(vec![ModelOutputItem::Message {
                        text: "Auto-compacted handoff summary.".into(),
                    }]),
                    _ => Ok(vec![ModelOutputItem::Message {
                        text: "Done after auto-compact.".into(),
                    }]),
                }
            })
        }

        fn complete_stream_with_usage<'a>(
            &'a self,
            request: ModelRequest<'a>,
            _delta_tx: tokio::sync::mpsc::Sender<animus_node::runtime::StreamDelta>,
        ) -> BoxFuture<'a, Result<ModelCompletion, String>> {
            let input_json = serde_json::to_string(request.input).unwrap_or_default();
            self.seen_inputs.lock().unwrap().push(input_json);
            let idx = {
                let mut g = self.step.lock().unwrap();
                let v = *g;
                *g += 1;
                v
            };
            Box::pin(async move {
                match idx {
                    0 => Ok(ModelCompletion {
                        items: vec![ModelOutputItem::ToolCall {
                            call_id: "call_auto_1".into(),
                            tool_name: "run_js".into(),
                            arguments_json: r#"{"code":"return 42;"}"#.into(),
                        }],
                        usage: Some(TokenUsage {
                            input_tokens: 12_000,
                            output_tokens: 100,
                        }),
                    }),
                    _ => Ok(ModelCompletion {
                        items: vec![ModelOutputItem::Message {
                            text: "Final answer after auto-compact.".into(),
                        }],
                        usage: Some(TokenUsage {
                            input_tokens: 2_000,
                            output_tokens: 50,
                        }),
                    }),
                }
            })
        }
    }

    let dir = TempDir::new("auto-compact-usage");
    let paths = DataPaths::from_root(&dir.path);
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(CharacterConfig::new("cloudra", "Cloudra", "", "gpt-5").character_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);

    let plugins = PluginRegistry::new();
    plugins.register_tool_docs_capability().unwrap();
    let llm = Arc::new(UsageScriptedLlm {
        step: Mutex::new(0),
        seen_inputs: Mutex::new(Vec::new()),
    });

    let mut cfg = CharacterConfig::new("cloudra", "Cloudra", "You are Cloudra.", "gpt-5");
    cfg.auto_compact_threshold_tokens = 10_000;

    let mut rt = CharacterRuntime::load(
        cfg,
        "mac",
        store.clone(),
        llm.clone(),
        plugins,
        JsSandbox::new(SandboxConfig::default()),
    )
    .await
    .unwrap();

    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let outcome = rt
        .handle_user_input_stream("Please run a quick check", tx)
        .await
        .unwrap();
    assert_eq!(
        outcome.final_message.as_deref(),
        Some("Final answer after auto-compact.")
    );
    assert_eq!(outcome.steps_executed, 2);

    let mut saw_compacted_event = false;
    while let Ok(ev) = rx.try_recv() {
        if let RuntimeStreamEvent::Compacted { trigger, .. } = ev {
            assert_eq!(trigger, CompactTrigger::ContextLimit);
            saw_compacted_event = true;
        }
    }
    assert!(saw_compacted_event, "SSE stream should emit Compacted event");

    // Third LLM call (post-compact continuation step) must see the compacted summary.
    let seen = llm.seen_inputs.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert!(seen[2].contains("Auto-compacted handoff summary."));

    // Ledger must contain a CompactCheckpoint with trigger = ContextLimit.
    let all = store.load_for_fold("cloudra").await.unwrap();
    assert!(all.iter().any(|ev| matches!(
        ev.payload,
        EventPayload::CompactCheckpoint {
            trigger: CompactTrigger::ContextLimit,
            ..
        }
    )));
}

#[tokio::test]
async fn auto_compact_falls_back_to_estimate_and_respects_zero_disable() {
    struct SimpleLlm;
    impl LlmProvider for SimpleLlm {
        fn complete<'a>(
            &'a self,
            _request: ModelRequest<'a>,
        ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
            Box::pin(async move {
                Ok(vec![ModelOutputItem::Message {
                    text: "Compact or reply.".into(),
                }])
            })
        }
    }

    // 1. Threshold = 0 disables auto-compact completely even with large messages.
    let dir_off = TempDir::new("auto-compact-disabled");
    let sqlite_off = SqliteStore::open_in_data_dir(&DataPaths::from_root(&dir_off.path)).unwrap();
    sqlite_off
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(CharacterConfig::new("cloudra", "Cloudra", "", "gpt-5").character_uuid)
        .unwrap();
    let store_off = StoreHandle::spawn(sqlite_off);
    let mut cfg_off = CharacterConfig::new("cloudra", "Cloudra", "Base.", "gpt-5");
    cfg_off.auto_compact_threshold_tokens = 0;
    let mut rt_off = CharacterRuntime::load(
        cfg_off,
        "mac",
        store_off.clone(),
        Arc::new(SimpleLlm),
        PluginRegistry::new(),
        JsSandbox::new(SandboxConfig::default()),
    )
    .await
    .unwrap();
    rt_off.handle_user_input("x".repeat(6_000)).await.unwrap();
    assert!(
        rt_off.state().checkpoints.is_empty(),
        "threshold 0 must disable auto-compact"
    );

    // 2. Usage = None falls back to LocalContext::estimate_tokens() and triggers compact.
    let dir_on = TempDir::new("auto-compact-estimate");
    let sqlite_on = SqliteStore::open_in_data_dir(&DataPaths::from_root(&dir_on.path)).unwrap();
    sqlite_on
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(CharacterConfig::new("cloudra", "Cloudra", "", "gpt-5").character_uuid)
        .unwrap();
    let store_on = StoreHandle::spawn(sqlite_on);
    let mut cfg_on = CharacterConfig::new("cloudra", "Cloudra", "Base.", "gpt-5");
    cfg_on.auto_compact_threshold_tokens = 1_500;
    let mut rt_on = CharacterRuntime::load(
        cfg_on,
        "mac",
        store_on.clone(),
        Arc::new(SimpleLlm),
        PluginRegistry::new(),
        JsSandbox::new(SandboxConfig::default()),
    )
    .await
    .unwrap();
    rt_on.handle_user_input("x".repeat(6_000)).await.unwrap();
    assert!(
        !rt_on.state().checkpoints.is_empty(),
        "estimate_tokens fallback should trigger ContextLimit compact"
    );
}
