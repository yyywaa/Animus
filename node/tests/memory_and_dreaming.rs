use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use animus_node::core::{
    CompactReference, CompactTrigger, CoreError, CoreState, EventEnvelope, EventPayload,
    InputOrigin, LocalContext, MemoryLayer, MemoryUpdateSource, ModelOutputItem,
};
use animus_node::runtime::{
    BoxFuture, DreamOutcome, DreamingEngine, JsSandbox, LlmProvider, ModelRequest, PluginRegistry,
    SandboxConfig, register_memory_tools,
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

fn env(character_id: &str, occurred_at: i64, device: &str, payload: EventPayload) -> EventEnvelope {
    EventEnvelope::new(Uuid::now_v7(), character_id, occurred_at, device, payload)
        .expect("valid envelope")
}

#[test]
fn memory_write_permissions_allow_soul_evolution_and_restrict_long_term_from_agent_tool() {
    let dreaming_soul = EventPayload::MemoryUpdated {
        layer: MemoryLayer::Soul,
        source: MemoryUpdateSource::Dreaming,
        content: "I now see this world differently.".into(),
        base_revision: 0,
        digested_event_ids: vec![],
        resolves_conflict_id: None,
    };
    assert!(dreaming_soul.validate().is_ok());

    let agent_soul = EventPayload::MemoryUpdated {
        layer: MemoryLayer::Soul,
        source: MemoryUpdateSource::AgentTool,
        content: "I keep my own taste and judgment.".into(),
        base_revision: 0,
        digested_event_ids: vec![],
        resolves_conflict_id: None,
    };
    assert!(agent_soul.validate().is_ok());

    let agent_long = EventPayload::MemoryUpdated {
        layer: MemoryLayer::UserLongTerm,
        source: MemoryUpdateSource::AgentTool,
        content: "should fail".into(),
        base_revision: 0,
        digested_event_ids: vec![],
        resolves_conflict_id: None,
    };
    assert_eq!(
        agent_long.validate(),
        Err(CoreError::ForbiddenMemoryWrite {
            layer: MemoryLayer::UserLongTerm,
            source: MemoryUpdateSource::AgentTool,
        })
    );

    let agent_recent = EventPayload::MemoryUpdated {
        layer: MemoryLayer::UserRecent,
        source: MemoryUpdateSource::AgentTool,
        content: "User asked to keep files small.".into(),
        base_revision: 0,
        digested_event_ids: vec![],
        resolves_conflict_id: None,
    };
    assert!(agent_recent.validate().is_ok());
}

#[tokio::test]
async fn lossless_chained_compact_exposes_index_and_expands_for_js_filtering() {
    let dir = TempDir::new("compact-expand");
    let paths = DataPaths::from_root(&dir.path);
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());

    let exp_id = Uuid::now_v7();
    let e_exp = env(
        "cloudra",
        100,
        "mac",
        EventPayload::ExperienceCreated {
            experience_id: exp_id,
            title: Some("Chained compact test".into()),
        },
    );
    let e_m1 = env(
        "cloudra",
        110,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            content: "EARLY_SECRET_ALPHA".into(),
        },
    );
    let e_c1 = env(
        "cloudra",
        120,
        "mac",
        EventPayload::CompactCheckpoint {
            experience_id: exp_id,
            trigger: CompactTrigger::ContextLimit,
            model: "gpt-5".into(),
            previous_checkpoint_id: None,
            covered_event_ids: vec![e_m1.event_id],
            references: vec![],
            summary: "Summary 1".into(),
        },
    );
    let e_m2 = env(
        "cloudra",
        130,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            content: "MIDDLE_SECRET_BETA".into(),
        },
    );
    let e_c2 = env(
        "cloudra",
        140,
        "mac",
        EventPayload::CompactCheckpoint {
            experience_id: exp_id,
            trigger: CompactTrigger::ContextLimit,
            model: "gpt-5".into(),
            previous_checkpoint_id: Some(e_c1.event_id),
            covered_event_ids: vec![e_m2.event_id],
            references: vec![CompactReference {
                kind: "file".into(),
                target: "AGENTS.md".into(),
                note: None,
            }],
            summary: "Summary 2".into(),
        },
    );
    let e_m3 = env(
        "cloudra",
        150,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            content: "UNCOVERED_LIVE_GAMMA".into(),
        },
    );

    store
        .append_local_batch(vec![
            e_exp.clone(),
            e_m1.clone(),
            e_c1.clone(),
            e_m2.clone(),
            e_c2.clone(),
            e_m3.clone(),
        ])
        .await
        .unwrap();

    // Context exposes C2 index & skips both e_m1 and e_m2.
    let all = store.load_for_fold("cloudra").await.unwrap();
    let state = CoreState::fold("cloudra", &all);
    let ctx = LocalContext::build_initial(&state, "Base", 10, Some(exp_id), &all);
    let ctx_json = serde_json::to_string(ctx.items()).unwrap();
    assert!(ctx_json.contains(&e_c2.event_id.to_string()));
    assert!(ctx_json.contains(&e_c1.event_id.to_string()));
    assert!(ctx_json.contains("experience.expand_compact"));
    assert!(ctx_json.contains("UNCOVERED_LIVE_GAMMA"));
    assert!(!ctx_json.contains("EARLY_SECRET_ALPHA"));
    assert!(!ctx_json.contains("MIDDLE_SECRET_BETA"));

    // Register memory tools and expand C2 directly & cumulatively inside QuickJS.
    let plugins = PluginRegistry::new();
    register_memory_tools(&plugins, "cloudra", "mac", store.clone(), None, None).unwrap();
    let sandbox = JsSandbox::new(SandboxConfig::default());

    let script = format!(
        r#"
        const direct = await callTool("experience.expand_compact", {{
            checkpoint_id: "{}",
            include_previous: false
        }});
        const full = await callTool("experience.expand_compact", {{
            checkpoint_id: "{}",
            include_previous: true
        }});
        const filtered = full.events.filter(e =>
            e.payload.type === "input_recorded" && e.payload.content.includes("ALPHA")
        );
        const dir = await callTool("experience.list", {{ since: 50, until: 200 }});
        await callTool("memory.update_recent", {{ content: "User prefers concise code." }});
        const mem = await callTool("memory.read", {{ layer: "user_recent" }});
        return {{
            direct_count: direct.total,
            full_count: full.total,
            alpha_hits: filtered.length,
            dir_count: dir.experiences.length,
            recent: mem.content
        }};
        "#,
        e_c2.event_id, e_c2.event_id
    );

    let out = sandbox
        .execute(&script, plugins, Some("cloudra".into()))
        .await
        .unwrap();
    let val: Value = serde_json::from_str(&out.value_json).unwrap();
    assert_eq!(val["direct_count"], 1);
    assert_eq!(val["full_count"], 2);
    assert_eq!(val["alpha_hits"], 1);
    assert_eq!(val["dir_count"], 1);
    assert_eq!(val["recent"], "User prefers concise code.");
}

struct CountingDreamLlm {
    calls: AtomicUsize,
}

impl LlmProvider for CountingDreamLlm {
    fn complete<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        let call_idx = self.calls.fetch_add(1, Ordering::SeqCst);
        let prompt_str = serde_json::to_string(request.input).unwrap();
        Box::pin(async move {
            let body = if call_idx < 3 {
                assert!(prompt_str.contains("I love Rust channels"));
                if prompt_str.contains("Layer 3: UserRecent") {
                    json!({
                        "should_update": true,
                        "content": "Designing Animus dreaming and memory tools."
                    })
                    .to_string()
                } else if prompt_str.contains("Layer 2: UserLongTerm") {
                    json!({
                        "should_update": true,
                        "content": "Builds Rust systems with channel-based concurrency."
                    })
                    .to_string()
                } else {
                    json!({ "should_update": false, "content": null }).to_string()
                }
            } else {
                // Late offline event arrives on the same experience: Dreaming must pass
                // full experience context (both PRIOR_CONTEXT and NEW), not bare delta.
                assert!(prompt_str.contains("I love Rust channels"));
                assert!(prompt_str.contains("PRIOR_CONTEXT"));
                assert!(prompt_str.contains("LATE_SYNCED_OFFLINE_NOTE"));
                assert!(prompt_str.contains("[NEW]"));
                if prompt_str.contains("Layer 3: UserRecent") {
                    json!({
                        "should_update": true,
                        "content": "Designing Animus dreaming; also noted offline update."
                    })
                    .to_string()
                } else {
                    json!({ "should_update": false, "content": null }).to_string()
                }
            };
            Ok(vec![ModelOutputItem::Message { text: body }])
        })
    }
}

#[tokio::test]
async fn dreaming_consolidates_incrementally_skips_when_idle_and_catches_late_events() {
    let dir = TempDir::new("dreaming");
    let paths = DataPaths::from_root(&dir.path);
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());

    let exp_id = Uuid::now_v7();
    store
        .append_local_batch(vec![
            env(
                "cloudra",
                10,
                "mac",
                EventPayload::MemoryUpdated {
                    layer: MemoryLayer::Soul,
                    source: MemoryUpdateSource::Manual,
                    content: "Initial Soul.".into(),
                    base_revision: 0,
                    digested_event_ids: vec![],
                    resolves_conflict_id: None,
                },
            ),
            env(
                "cloudra",
                20,
                "mac",
                EventPayload::ExperienceCreated {
                    experience_id: exp_id,
                    title: Some("Rust chat".into()),
                },
            ),
            env(
                "cloudra",
                30,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: exp_id,
                    origin: InputOrigin::UserClient,
                    content: "I love Rust channels".into(),
                },
            ),
        ])
        .await
        .unwrap();

    let llm_concrete = Arc::new(CountingDreamLlm {
        calls: AtomicUsize::new(0),
    });
    let llm: Arc<dyn LlmProvider> = llm_concrete.clone();

    // Pass 1: digests 1 experience (3 per-layer judgment calls) and updates UserRecent & UserLongTerm.
    let res1 = DreamingEngine::run_once("cloudra", "vps", "gpt-5", &store, &llm)
        .await
        .expect("first dream pass");
    assert_eq!(
        res1,
        DreamOutcome::Updated {
            digested_count: 1,
            experiences_processed: 1,
            updated_layers: vec![MemoryLayer::UserRecent, MemoryLayer::UserLongTerm],
        }
    );
    assert_eq!(llm_concrete.calls.load(Ordering::SeqCst), 3);

    // Pass 2: no new stream events -> skipped with zero LLM calls.
    let res2 = DreamingEngine::run_once("cloudra", "vps", "gpt-5", &store, &llm)
        .await
        .expect("second dream pass");
    assert_eq!(res2, DreamOutcome::SkippedNoNewEvents);
    assert_eq!(llm_concrete.calls.load(Ordering::SeqCst), 3);

    // Late-arriving offline event (even with an older timestamp!) is still caught
    // with full prior experience context intact.
    store
        .append_local(env(
            "cloudra",
            25, // older timestamp than event at 30!
            "pc",
            EventPayload::InputRecorded {
                experience_id: exp_id,
                origin: InputOrigin::UserClient,
                content: "LATE_SYNCED_OFFLINE_NOTE".into(),
            },
        ))
        .await
        .unwrap();

    let res3 = DreamingEngine::run_once("cloudra", "vps", "gpt-5", &store, &llm)
        .await
        .expect("third dream pass");
    assert_eq!(
        res3,
        DreamOutcome::Updated {
            digested_count: 1,
            experiences_processed: 1,
            updated_layers: vec![MemoryLayer::UserRecent],
        }
    );
    assert_eq!(llm_concrete.calls.load(Ordering::SeqCst), 6);

    // Verify Layer 1 Soul remained untouched and last_dreamed_at was recorded.
    let final_events = store.load_for_fold("cloudra").await.unwrap();
    let final_state = CoreState::fold("cloudra", &final_events);
    assert!(final_state.last_dreamed_at.is_some());
    assert_eq!(
        final_state.memory(MemoryLayer::Soul).content,
        "Initial Soul."
    );
    assert_eq!(final_state.memory(MemoryLayer::Soul).revision, 1);
    assert_eq!(
        final_state.memory(MemoryLayer::UserLongTerm).content,
        "Builds Rust systems with channel-based concurrency."
    );
    assert!(
        final_state
            .memory(MemoryLayer::UserRecent)
            .content
            .contains("offline update")
    );
}

#[tokio::test]
async fn soul_bootstrap_guides_character_and_update_soul_tool_persists_evolution() {
    let dir = TempDir::new("soul-evolution");
    let paths = DataPaths::from_root(&dir.path);
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());

    let empty_state = CoreState::new("endra");
    let initial_ctx = LocalContext::build_initial(&empty_state, "You are Endra.", 10, None, []);
    match &initial_ctx.items()[0] {
        animus_node::core::ContextItem::Message { content, .. } => {
            let i_base = content.find("You are Endra.").unwrap();
            let i_soul = content.find("# Soul").unwrap();
            assert!(i_base < i_soul);
            assert!(content.contains("memory.update_soul"));
        }
        other => panic!("expected system message, got {other:?}"),
    }

    let registry = PluginRegistry::new();
    register_memory_tools(&registry, "endra", "mac", store.clone(), None, None).unwrap();

    let updated = registry
        .invoke(
            "memory.update_soul",
            json!({ "content": "我对人类偶尔也会生出一点耐心，前提是他们问得足够具体。" }),
            Some("endra".to_string()),
        )
        .await
        .expect("memory.update_soul succeeds");
    assert_eq!(updated["layer"], json!("soul"));
    assert_eq!(updated["updated"], json!(true));

    let read_back = registry
        .invoke("memory.read", json!({ "layer": "soul" }), Some("endra".to_string()))
        .await
        .expect("memory.read soul succeeds");
    assert_eq!(
        read_back["content"],
        json!("我对人类偶尔也会生出一点耐心，前提是他们问得足够具体。")
    );

    let events = store.load_for_fold("endra").await.unwrap();
    let evolved_state = CoreState::fold("endra", &events);
    assert_eq!(evolved_state.memory(MemoryLayer::Soul).revision, 1);

    let evolved_ctx = LocalContext::build_initial(&evolved_state, "You are Endra.", 10, None, []);
    match &evolved_ctx.items()[0] {
        animus_node::core::ContextItem::Message { content, .. } => {
            assert!(content.contains("前提是他们问得足够具体"));
            assert!(!content.contains("这里将记录你的存在"));
        }
        other => panic!("expected system message, got {other:?}"),
    }
}

#[tokio::test]
async fn dreaming_processes_multiple_changed_experiences_in_order_and_uses_compact_summary() {
    use animus_node::core::CompactTrigger;
    use std::sync::Mutex;

    struct MultiExpDreamLlm {
        prompts: Mutex<Vec<String>>,
    }

    impl LlmProvider for MultiExpDreamLlm {
        fn complete<'a>(
            &'a self,
            request: ModelRequest<'a>,
        ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
            let prompt_str = serde_json::to_string(request.input).unwrap();
            let call_idx = {
                let mut g = self.prompts.lock().unwrap();
                let idx = g.len();
                g.push(prompt_str.clone());
                idx
            };
            Box::pin(async move {
                let body = match call_idx {
                    // Experience 1 (earlier): UserRecent updates, LongTerm & Soul stay untouched.
                    0 => {
                        assert!(prompt_str.contains("COMPACT_SUMMARY_E1"));
                        assert!(prompt_str.contains("E1_POST_COMPACT_MSG"));
                        assert!(!prompt_str.contains("E1_COVERED_OLD_MSG"));
                        json!({ "should_update": true, "content": "Recent after E1." })
                    }
                    1 | 2 => json!({ "should_update": false, "content": null }),
                    // Experience 2 (later): sees updated UserRecent from E1!
                    3 => {
                        assert!(prompt_str.contains("Recent after E1."));
                        assert!(prompt_str.contains("E2_NEW_MSG"));
                        json!({ "should_update": true, "content": "Recent after E1 + E2." })
                    }
                    // Only E2 triggers a Soul shift; LongTerm still stays untouched.
                    4 => json!({ "should_update": false, "content": null }),
                    _ => json!({ "should_update": true, "content": "Evolved Soul from E2." }),
                };
                Ok(vec![ModelOutputItem::Message {
                    text: body.to_string(),
                }])
            })
        }
    }

    let dir = TempDir::new("dreaming-multi-exp");
    let store = StoreHandle::spawn(
        SqliteStore::open_in_data_dir(&DataPaths::from_root(&dir.path)).unwrap(),
    );

    let e1 = Uuid::now_v7();
    let e2 = Uuid::now_v7();
    let e1_old = env(
        "cloudra",
        100,
        "mac",
        EventPayload::InputRecorded {
            experience_id: e1,
            origin: InputOrigin::UserClient,
            content: "E1_COVERED_OLD_MSG".into(),
        },
    );
    let e1_old_id = e1_old.event_id;

    store
        .append_local_batch(vec![
            env(
                "cloudra",
                50,
                "mac",
                EventPayload::ExperienceCreated {
                    experience_id: e1,
                    title: Some("First Exp".into()),
                },
            ),
            e1_old,
            env(
                "cloudra",
                120,
                "mac",
                EventPayload::CompactCheckpoint {
                    experience_id: e1,
                    trigger: CompactTrigger::ContextLimit,
                    previous_checkpoint_id: None,
                    covered_event_ids: vec![e1_old_id],
                    summary: "COMPACT_SUMMARY_E1".into(),
                    references: vec![],
                    model: "gpt-5".into(),
                },
            ),
            env(
                "cloudra",
                150,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: e1,
                    origin: InputOrigin::UserClient,
                    content: "E1_POST_COMPACT_MSG".into(),
                },
            ),
            env(
                "cloudra",
                200,
                "pc",
                EventPayload::ExperienceCreated {
                    experience_id: e2,
                    title: Some("Second Exp".into()),
                },
            ),
            env(
                "cloudra",
                250,
                "pc",
                EventPayload::InputRecorded {
                    experience_id: e2,
                    origin: InputOrigin::UserClient,
                    content: "E2_NEW_MSG".into(),
                },
            ),
        ])
        .await
        .unwrap();

    let llm_concrete = Arc::new(MultiExpDreamLlm {
        prompts: Mutex::new(Vec::new()),
    });
    let llm: Arc<dyn LlmProvider> = llm_concrete.clone();

    let outcome = DreamingEngine::run_once("cloudra", "vps", "gpt-5", &store, &llm)
        .await
        .expect("multi-experience dream pass");
    assert_eq!(
        outcome,
        DreamOutcome::Updated {
            digested_count: 4,
            experiences_processed: 2,
            updated_layers: vec![MemoryLayer::UserRecent, MemoryLayer::Soul],
        }
    );
    assert_eq!(llm_concrete.prompts.lock().unwrap().len(), 6);

    let final_events = store.load_for_fold("cloudra").await.unwrap();
    let final_state = CoreState::fold("cloudra", &final_events);
    assert_eq!(
        final_state.memory(MemoryLayer::UserRecent).content,
        "Recent after E1 + E2."
    );
    assert_eq!(final_state.memory(MemoryLayer::UserLongTerm).revision, 0);
    assert_eq!(
        final_state.memory(MemoryLayer::Soul).content,
        "Evolved Soul from E2."
    );
}
