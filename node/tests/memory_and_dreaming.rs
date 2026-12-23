mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::dream_fixture::{
    DreamFixture, message, run_dream_outcome, run_dream_result, semantic_llm,
};
use animus_node::core::{
    CharacterPolicy, CompactReference, CompactTrigger, CoreState, EventEnvelope, EventPayload,
    ExperienceCategory, ExperienceKind, ExperienceStatus, InputOrigin, LocalContext, MemorySlot,
    MemoryUpdateSource, ModelOutputItem,
};
use animus_node::runtime::{
    CharacterConfig, DreamOutcome, JsSandbox, PluginRegistry, SandboxConfig,
    register_memory_tools, register_memory_tools_for_uuid,
};
use animus_node::storage::{DataPaths, SqliteStore, StoreHandle};
use serde_json::{Value, json};
use uuid::Uuid;

fn char_uuid(character_id: &str) -> Uuid {
    CharacterConfig::new(character_id, character_id, "", "gpt-5").character_uuid
}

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
    EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid(character_id),
        occurred_at,
        device,
        payload,
    )
    .expect("valid envelope")
}

#[test]
fn memory_write_permissions_allow_soul_evolution_and_validate_slots() {
    let dreaming_soul = EventPayload::MemoryUpdated {
        slot: MemorySlot::Soul,
        source: MemoryUpdateSource::Dreaming,
        content: "I now see this world differently.".into(),
        base_revision: 0,
        digested_event_ids: vec![],
        locked: None,
        resolves_conflict_id: None,
    };
    assert!(dreaming_soul.validate().is_ok());

    let agent_soul = EventPayload::MemoryUpdated {
        slot: MemorySlot::Soul,
        source: MemoryUpdateSource::AgentTool,
        content: "I keep my own taste and judgment.".into(),
        base_revision: 0,
        digested_event_ids: vec![],
        locked: None,
        resolves_conflict_id: None,
    };
    assert!(agent_soul.validate().is_ok());

    let empty_user_slot = EventPayload::MemoryUpdated {
        slot: MemorySlot::PrivateLongTerm {
            user_id: "   ".into(),
        },
        source: MemoryUpdateSource::AgentTool,
        content: "should fail".into(),
        base_revision: 0,
        digested_event_ids: vec![],
        locked: None,
        resolves_conflict_id: None,
    };
    assert!(empty_user_slot.validate().is_err());

    let agent_recent = EventPayload::MemoryUpdated {
        slot: MemorySlot::PrivateRecent {
            user_id: "owner".into(),
        },
        source: MemoryUpdateSource::AgentTool,
        content: "User asked to keep files small.".into(),
        base_revision: 0,
        digested_event_ids: vec![],
        locked: None,
        resolves_conflict_id: None,
    };
    assert!(agent_recent.validate().is_ok());
}

#[tokio::test]
async fn lossless_chained_compact_exposes_index_and_expands_for_js_filtering() {
    let dir = TempDir::new("compact-expand");
    let paths = DataPaths::from_root(&dir.path);
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(char_uuid("cloudra"))
        .unwrap();
    let store = StoreHandle::spawn(sqlite);

    let exp_id = Uuid::now_v7();
    let e_exp = env(
        "cloudra",
        100,
        "mac",
        EventPayload::ExperienceCreated {
            category: animus_node::core::ExperienceCategory::Conversation,
            experience_id: exp_id,
            title: Some("Chained compact test".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "owner".into(),
            },
            participants: BTreeSet::from(["owner".to_string()]),
            tags: BTreeSet::new(),
        },
    );
    let e_m1 = env(
        "cloudra",
        110,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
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
            speaker_user_id: Some("owner".into()),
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
            speaker_user_id: Some("owner".into()),
            content: "UNCOVERED_LIVE_GAMMA".into(),
        },
    );

    let e_policy = env(
        "cloudra",
        90,
        "mac",
        EventPayload::CharacterPolicyUpdated {
            policy: CharacterPolicy::new("owner"),
            base_revision: 0,
            auth_claim: None,
        },
    );
    store
        .append_local_batch(vec![
            e_policy,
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
    let state = CoreState::fold(char_uuid("cloudra"), &all);
    let ctx = LocalContext::build_for_experience(
        &state,
        "Base",
        exp_id,
        &CharacterPolicy::new("owner"),
        10,
        &all,
    );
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
        await callTool("memory.update_private", {{ user_id: "owner", layer: "recent", content: "User prefers concise code." }});
        const mem = await callTool("memory.read", {{}});
        return {{
            direct_count: direct.total,
            full_count: full.total,
            alpha_hits: filtered.length,
            dir_count: dir.experiences.length,
            recent: mem.private_recent
        }};
        "#,
        e_c2.event_id, e_c2.event_id
    );

    let out = sandbox
        .execute_in_experience(&script, plugins, None, Some("cloudra".into()), Some(exp_id))
        .await
        .unwrap();
    let val: Value = serde_json::from_str(&out.value_json).unwrap();
    assert_eq!(val["direct_count"], 1);
    assert_eq!(val["full_count"], 2);
    assert_eq!(val["alpha_hits"], 1);
    assert_eq!(val["dir_count"], 1);
    assert_eq!(val["recent"], "User prefers concise code.");
}

fn fixture_event(
    character_uuid: Uuid,
    occurred_at: i64,
    device: &str,
    payload: EventPayload,
) -> EventEnvelope {
    EventEnvelope::new(
        Uuid::now_v7(),
        character_uuid,
        occurred_at,
        device,
        payload,
    )
    .expect("valid fixture envelope")
}

#[tokio::test]
async fn dreaming_consolidates_incrementally_skips_when_idle_and_catches_late_events() {
    let dir = TempDir::new("dreaming");
    let paths = DataPaths::from_root(&dir.path);
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(char_uuid("cloudra"))
        .unwrap();
    let store = StoreHandle::spawn(sqlite);

    let slot_recent = MemorySlot::PrivateRecent {
        user_id: "owner".into(),
    };
    let slot_long = MemorySlot::PrivateLongTerm {
        user_id: "owner".into(),
    };
    let exp_id = Uuid::now_v7();
    store
        .append_local_batch(vec![
            env(
                "cloudra",
                5,
                "mac",
                EventPayload::CharacterPolicyUpdated {
                    policy: CharacterPolicy::new("owner"),
                    base_revision: 0,
                    auth_claim: None,
                },
            ),
            env(
                "cloudra",
                10,
                "mac",
                EventPayload::MemoryUpdated {
                    slot: MemorySlot::Soul,
                    source: MemoryUpdateSource::Manual,
                    content: "Initial Soul.".into(),
                    base_revision: 0,
                    digested_event_ids: vec![],
                    locked: None,
                    resolves_conflict_id: None,
                },
            ),
            env(
                "cloudra",
                20,
                "mac",
                EventPayload::ExperienceCreated {
                    category: ExperienceCategory::Conversation,
                    experience_id: exp_id,
                    title: Some("Rust chat".into()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: "owner".into(),
                    },
                    participants: BTreeSet::from(["owner".to_string()]),
                    tags: BTreeSet::new(),
                },
            ),
            env(
                "cloudra",
                30,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: exp_id,
                    origin: InputOrigin::UserClient,
                    speaker_user_id: Some("owner".into()),
                    content: "I love Rust channels".into(),
                },
            ),
        ])
        .await
        .unwrap();

    let (llm_concrete, llm) = semantic_llm(|call| {
        let text = call.text();
        if text.contains("\"updated\":true") {
            return Ok(vec![message("")]);
        }
        if text.contains("LATE_SYNCED_OFFLINE_NOTE") {
            return Ok(vec![ModelOutputItem::ToolCall {
                call_id: "late_recent".into(),
                tool_name: "memory_update_private".into(),
                arguments_json: json!({
                    "layer": "recent",
                    "content": "Designing Animus dreaming; also noted offline update."
                })
                .to_string(),
            }]);
        }
        assert!(
            text.contains("I love Rust channels"),
            "first dream manifest must include the new message"
        );
        Ok(vec![
            ModelOutputItem::ToolCall {
                call_id: "recent".into(),
                tool_name: "memory_update_private".into(),
                arguments_json: json!({
                    "layer": "recent",
                    "content": "Designing Animus dreaming and memory tools."
                })
                .to_string(),
            },
            ModelOutputItem::ToolCall {
                call_id: "long_term".into(),
                tool_name: "memory_update_private".into(),
                arguments_json: json!({
                    "layer": "long_term",
                    "content": "Builds Rust systems with channel-based concurrency."
                })
                .to_string(),
            },
        ])
    });

    // Pass 1: one continuous owner Direct dream updates both private pages.
    let res1 = run_dream_outcome(&store, &llm, char_uuid("cloudra"), "vps", "gpt-5")
        .await
        .expect("first dream pass");
    match res1 {
        DreamOutcome::Updated {
            digested_count,
            experiences_processed,
            updated_layers,
        } => {
            assert_eq!(digested_count, 1);
            assert_eq!(experiences_processed, 1);
            assert!(updated_layers.contains(&slot_recent));
            assert!(updated_layers.contains(&slot_long));
        }
        other => panic!("expected Updated, got {other:?}"),
    }
    let calls_after_first_pass = llm_concrete.call_count();
    assert!(calls_after_first_pass > 0);

    // Pass 2: no new stream events -> skipped with zero LLM calls.
    let res2 = run_dream_outcome(&store, &llm, char_uuid("cloudra"), "vps", "gpt-5")
        .await
        .expect("second dream pass");
    assert_eq!(res2, DreamOutcome::SkippedNoNewEvents);
    assert_eq!(llm_concrete.call_count(), calls_after_first_pass);

    // Late-arriving offline event (even with an older timestamp!) is still caught.
    store
        .append_local(env(
            "cloudra",
            25, // older timestamp than event at 30!
            "pc",
            EventPayload::InputRecorded {
                experience_id: exp_id,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some("owner".into()),
                content: "LATE_SYNCED_OFFLINE_NOTE".into(),
            },
        ))
        .await
        .unwrap();

    let res3 = run_dream_outcome(&store, &llm, char_uuid("cloudra"), "vps", "gpt-5")
        .await
        .expect("third dream pass");
    match res3 {
        DreamOutcome::Updated {
            digested_count,
            experiences_processed,
            updated_layers,
        } => {
            assert_eq!(digested_count, 1);
            assert_eq!(experiences_processed, 1);
            assert!(updated_layers.contains(&slot_recent));
            assert!(!updated_layers.contains(&slot_long));
        }
        other => panic!("expected Updated, got {other:?}"),
    }
    assert!(llm_concrete.call_count() > calls_after_first_pass);

    // Verify Soul remained untouched and last_dreamed_at was recorded.
    let final_events = store.load_for_fold("cloudra").await.unwrap();
    let final_state = CoreState::fold(char_uuid("cloudra"), &final_events);
    assert!(final_state.last_dreamed_at.is_some());
    assert_eq!(
        final_state.memory(&MemorySlot::Soul).unwrap().content,
        "Initial Soul."
    );
    assert_eq!(final_state.memory(&MemorySlot::Soul).unwrap().revision, 1);
    assert_eq!(
        final_state.memory(&slot_long).unwrap().content,
        "Builds Rust systems with channel-based concurrency."
    );
    assert!(
        final_state
            .memory(&slot_recent)
            .unwrap()
            .content
            .contains("offline update")
    );
}

#[tokio::test]
async fn soul_bootstrap_guides_character_and_update_soul_tool_persists_evolution() {
    let dir = TempDir::new("soul-evolution");
    let paths = DataPaths::from_root(&dir.path);
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(char_uuid("endra"))
        .unwrap();
    let store = StoreHandle::spawn(sqlite);

    let exp_id = Uuid::now_v7();
    store
        .append_local(env(
            "endra",
            10,
            "mac",
            EventPayload::ExperienceCreated {
                category: animus_node::core::ExperienceCategory::Conversation,
                experience_id: exp_id,
                title: Some("Soul bootstrap".into()),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: "owner".into(),
                },
                participants: BTreeSet::from(["owner".to_string()]),
                tags: BTreeSet::new(),
            },
        ))
        .await
        .unwrap();

    let empty_state = CoreState::new(char_uuid("endra"));
    let initial_ctx = LocalContext::build_for_experience(
        &empty_state,
        "You are Endra.",
        exp_id,
        &CharacterPolicy::new("owner"),
        10,
        [],
    );
    match &initial_ctx.items()[0] {
        animus_node::core::ContextItem::Message { content, .. } => {
            assert!(content.starts_with("# To you, just waking up"));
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
        .invoke_in_experience(
            "memory.read",
            json!({}),
            Some("endra".to_string()),
            Some(exp_id),
        )
        .await
        .expect("memory.read soul succeeds");
    assert_eq!(
        read_back["soul"],
        json!("我对人类偶尔也会生出一点耐心，前提是他们问得足够具体。")
    );

    let events = store.load_for_fold("endra").await.unwrap();
    let evolved_state = CoreState::fold(char_uuid("endra"), &events);
    assert_eq!(evolved_state.memory(&MemorySlot::Soul).unwrap().revision, 1);

    let evolved_ctx = LocalContext::build_for_experience(
        &evolved_state,
        "You are Endra.",
        exp_id,
        &CharacterPolicy::new("owner"),
        10,
        [],
    );
    match &evolved_ctx.items()[0] {
        animus_node::core::ContextItem::Message { content, .. } => {
            assert!(content.contains("前提是他们问得足够具体"));
            assert!(content.starts_with("# To you, just waking up"));
            assert_eq!(content.matches("Hello, Animus.").count(), 1);
            assert!(content.contains("memory.update_soul"));
            assert!(!content.contains(animus_node::core::DEFAULT_SOUL_BOOTSTRAP));
        }
        other => panic!("expected system message, got {other:?}"),
    }
}

#[tokio::test]
async fn dreaming_processes_multiple_changed_experiences_in_order_and_uses_compact_summary() {
    use animus_node::core::CompactTrigger;

    let dir = TempDir::new("dreaming-multi-exp");
    let sqlite = SqliteStore::open_in_data_dir(&DataPaths::from_root(&dir.path)).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(char_uuid("cloudra"))
        .unwrap();
    let store = StoreHandle::spawn(sqlite);

    let slot_recent = MemorySlot::PrivateRecent {
        user_id: "owner".into(),
    };
    let slot_long = MemorySlot::PrivateLongTerm {
        user_id: "owner".into(),
    };
    let e1 = Uuid::now_v7();
    let e2 = Uuid::now_v7();
    let e1_old = env(
        "cloudra",
        100,
        "mac",
        EventPayload::InputRecorded {
            experience_id: e1,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
            content: "E1_COVERED_OLD_MSG".into(),
        },
    );
    let e1_old_id = e1_old.event_id;
    let e1_cp = env(
        "cloudra",
        120,
        "mac",
        EventPayload::CompactCheckpoint {
            experience_id: e1,
            trigger: CompactTrigger::ContextLimit,
            previous_checkpoint_id: None,
            covered_event_ids: vec![e1_old_id],
            summary: "他跟我说，长沙下了好大的雪。".into(),
            references: vec![],
            model: "gpt-5".into(),
        },
    );
    let checkpoint_id = e1_cp.event_id;

    store
        .append_local_batch(vec![
            env(
                "cloudra",
                40,
                "mac",
                EventPayload::CharacterPolicyUpdated {
                    policy: CharacterPolicy::new("owner"),
                    base_revision: 0,
                    auth_claim: None,
                },
            ),
            env(
                "cloudra",
                50,
                "mac",
                EventPayload::ExperienceCreated {
                    category: ExperienceCategory::Conversation,
                    experience_id: e1,
                    title: Some("First Exp".into()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: "owner".into(),
                    },
                    participants: BTreeSet::from(["owner".to_string()]),
                    tags: BTreeSet::new(),
                },
            ),
            e1_old,
            e1_cp,
            env(
                "cloudra",
                150,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: e1,
                    origin: InputOrigin::UserClient,
                    speaker_user_id: Some("owner".into()),
                    content: "E1_POST_COMPACT_MSG".into(),
                },
            ),
            env(
                "cloudra",
                200,
                "pc",
                EventPayload::ExperienceCreated {
                    category: ExperienceCategory::Conversation,
                    experience_id: e2,
                    title: Some("Second Exp".into()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: "owner".into(),
                    },
                    participants: BTreeSet::from(["owner".to_string()]),
                    tags: BTreeSet::new(),
                },
            ),
            env(
                "cloudra",
                250,
                "pc",
                EventPayload::InputRecorded {
                    experience_id: e2,
                    origin: InputOrigin::UserClient,
                    speaker_user_id: Some("owner".into()),
                    content: "继续调试同步吧".into(),
                },
            ),
        ])
        .await
        .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let call_counter = calls.clone();
    let (llm_concrete, llm) = semantic_llm(move |call| {
        match call_counter.fetch_add(1, Ordering::SeqCst) {
            0 => {
                let text = call.text();
                assert!(text.contains("E1_POST_COMPACT_MSG"));
                assert!(text.contains("继续调试同步吧"));
                assert!(text.contains(&format!("latest_checkpoint_id={checkpoint_id}")));
                assert!(
                    !text.contains("E1_COVERED_OLD_MSG"),
                    "covered events stay behind the compact checkpoint"
                );
                Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "expand_snow".into(),
                    tool_name: "experience_expand_compact".into(),
                    arguments_json: json!({
                        "checkpoint_id": checkpoint_id.to_string(),
                        "include_previous": false
                    })
                    .to_string(),
                }])
            }
            1 => {
                let text = call.text();
                assert!(text.contains("他跟我说，长沙下了好大的雪。"));
                Ok(vec![
                    ModelOutputItem::ToolCall {
                        call_id: "recent".into(),
                        tool_name: "memory_update_private".into(),
                        arguments_json: json!({
                            "layer": "recent",
                            "content": "他跟我说，长沙下了好大的雪。后来我和他接着调试同步。"
                        })
                        .to_string(),
                    },
                    ModelOutputItem::ToolCall {
                        call_id: "soul".into(),
                        tool_name: "memory_update_soul".into(),
                        arguments_json: json!({"content": "Evolved Soul from E2."}).to_string(),
                    },
                ])
            }
            _ => Ok(vec![message("done")]),
        }
    });

    let outcome = run_dream_outcome(&store, &llm, char_uuid("cloudra"), "vps", "gpt-5")
        .await
        .expect("multi-experience dream pass");
    match outcome {
        DreamOutcome::Updated {
            digested_count,
            experiences_processed,
            updated_layers,
        } => {
            assert_eq!(digested_count, 4);
            assert_eq!(experiences_processed, 2);
            assert!(updated_layers.contains(&slot_recent));
            assert!(updated_layers.contains(&MemorySlot::Soul));
            assert!(!updated_layers.contains(&slot_long));
        }
        other => panic!("expected Updated, got {other:?}"),
    }
    assert_eq!(llm_concrete.call_count(), 3);

    let final_events = store.load_for_fold("cloudra").await.unwrap();
    let final_state = CoreState::fold(char_uuid("cloudra"), &final_events);
    assert_eq!(
        final_state.memory(&slot_recent).unwrap().content,
        "他跟我说，长沙下了好大的雪。后来我和他接着调试同步。"
    );
    assert_eq!(
        final_state.memory(&slot_long).map(|m| m.revision).unwrap_or(0),
        0
    );
    assert_eq!(
        final_state.memory(&MemorySlot::Soul).unwrap().content,
        "Evolved Soul from E2."
    );
}

#[tokio::test]
async fn dreaming_fixture_skips_locked_slots_and_only_evaluates_active_group_speakers() {
    let dir = TempDir::new("dreaming-fixture");
    let sqlite = SqliteStore::open_in_data_dir(&DataPaths::from_root(&dir.path)).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(Uuid::from_u128(0xAAAA_AAAA_AAAA_4AAA_8AAA_AAAA_AAAA_AAAA))
        .unwrap();
    let store = StoreHandle::spawn(sqlite);

    let fixture = DreamFixture::new();
    fixture.seed_a(&store).await;
    let locked_slot = MemorySlot::PrivateRecent {
        user_id: fixture.owner.clone(),
    };
    store
        .append_local(fixture_event(
            fixture.character_a,
            1_733_600_000_450,
            "mac",
            EventPayload::MemoryUpdated {
                slot: locked_slot.clone(),
                source: MemoryUpdateSource::Manual,
                content: "LOCKED_PRIVATE_RECENT".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                locked: Some(true),
                resolves_conflict_id: None,
            },
        ))
        .await
        .unwrap();

    let owner_for_handler = fixture.owner.clone();
    let (llm_concrete, llm) = semantic_llm(move |call| {
        let text = call.text();
        if text.contains("did not speak in this group's new events") {
            return Ok(vec![message("done")]);
        }
        if text.contains("GROUP_FRIEND_FOLLOWUP") {
            return Ok(vec![ModelOutputItem::ToolCall {
                call_id: "non_speaker_relationship".into(),
                tool_name: "memory_update_relationship".into(),
                arguments_json: json!({
                    "user_id": owner_for_handler,
                    "content": "should be rejected"
                })
                .to_string(),
            }]);
        }
        Ok(vec![message("done")])
    });

    let outcome = run_dream_outcome(&store, &llm, fixture.character_a, "mac", "test-model")
        .await
        .expect("fixture dream pass");
    assert!(matches!(outcome, DreamOutcome::Updated { .. }));

    let first_calls = llm_concrete.calls();
    assert_eq!(first_calls.len(), 3, "one continuous dream per privacy scope");
    let owner_call = first_calls
        .iter()
        .find(|call| call.text().contains("Changed Experiences (owner_direct)"))
        .expect("owner scope");
    assert!(owner_call.tools.iter().any(|tool| {
        tool.get("name").and_then(|name| name.as_str()) == Some("skill_upsert_file")
    }));
    let peer_call = first_calls
        .iter()
        .find(|call| call.text().contains("Changed Experiences (peer_direct)"))
        .expect("peer scope");
    assert!(peer_call.tools.iter().any(|tool| {
        tool.get("name").and_then(|name| name.as_str()) == Some("memory_update_private")
    }));
    assert!(!peer_call.tools.iter().any(|tool| {
        tool.get("name").and_then(|name| name.as_str()) == Some("skill_upsert_file")
    }));
    let group_call = first_calls
        .iter()
        .find(|call| call.text().contains("Changed Experiences (group)"))
        .expect("group scope");
    assert!(!group_call.tools.iter().any(|tool| {
        tool.get("name").and_then(|name| name.as_str()) == Some("memory_update_private")
    }));
    assert!(!group_call.tools.iter().any(|tool| {
        tool.get("name").and_then(|name| name.as_str()) == Some("skill_upsert_file")
    }));

    let state = CoreState::fold(
        fixture.character_a,
        &store.load_events(fixture.character_a).await.unwrap(),
    );
    assert_eq!(
        state.memory_content(&locked_slot),
        "LOCKED_PRIVATE_RECENT"
    );
    assert_eq!(
        state
            .experiences
            .values()
            .filter(|exp| exp.category == ExperienceCategory::Dream)
            .count(),
        3
    );

    // A follow-up group message only from the friend: only the friend is an
    // active speaker, so the model's attempt to target the owner is rejected.
    let follow_up = fixture.appended_event(
        fixture.exp_group,
        &fixture.friend,
        "GROUP_FRIEND_FOLLOWUP",
        1_733_600_000_500,
    );
    store.append_local(follow_up).await.unwrap();
    run_dream_outcome(&store, &llm, fixture.character_a, "mac", "test-model")
        .await
        .expect("follow-up group dream pass");

    let second_calls = &llm_concrete.calls()[first_calls.len()..];
    assert_eq!(second_calls.len(), 2, "one rejected tool call plus final message");
    assert!(second_calls[0].text().contains("GROUP_FRIEND_FOLLOWUP"));
    assert!(second_calls[0].text().contains("Changed Experiences (group)"));
    assert!(second_calls[1]
        .text()
        .contains("did not speak in this group's new events"));
    let state = CoreState::fold(
        fixture.character_a,
        &store.load_events(fixture.character_a).await.unwrap(),
    );
    assert_eq!(
        state
            .memory(&MemorySlot::Relationship {
                user_id: fixture.owner.clone(),
            })
            .map(|doc| doc.revision)
            .unwrap_or(0),
        0,
        "non-speaker relationship update must not be written"
    );
    assert_eq!(
        state
            .experiences
            .values()
            .filter(|exp| exp.category == ExperienceCategory::Dream)
            .count(),
        4
    );
}

#[tokio::test]
async fn dreaming_letter_appears_in_directory_but_never_hijacks_active_chat_or_wakes() {
    let dir = TempDir::new("dream-letter-wake");
    let cid = char_uuid("cloudra");
    let sqlite = SqliteStore::open_in_data_dir(&DataPaths::from_root(&dir.path)).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(cid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    let exp_id = Uuid::now_v7();
    let created_at = 1_733_600_000_000i64;
    store
        .append_local_batch(vec![
            env(
                "cloudra",
                created_at,
                "mac",
                EventPayload::CharacterPolicyUpdated {
                    policy: CharacterPolicy::new("owner"),
                    base_revision: 0,
                    auth_claim: None,
                },
            ),
            env(
                "cloudra",
                created_at + 1,
                "mac",
                EventPayload::ExperienceCreated {
                    category: ExperienceCategory::Conversation,
                    experience_id: exp_id,
                    title: Some("Active chat".into()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: "owner".into(),
                    },
                    participants: BTreeSet::from(["owner".to_string()]),
                    tags: BTreeSet::new(),
                },
            ),
            env(
                "cloudra",
                created_at + 2,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: exp_id,
                    origin: InputOrigin::UserClient,
                    speaker_user_id: Some("owner".into()),
                    content: "Chat before sleep".into(),
                },
            ),
        ])
        .await
        .unwrap();

    let note = "A note for my waking self: remember the snow.";
    let (llm_concrete, llm) = semantic_llm(move |call| {
        if call.text().contains("\"updated\":true") {
            Ok(vec![message("")])
        } else {
            Ok(vec![ModelOutputItem::ToolCall {
                call_id: "leave_note".into(),
                tool_name: "dream_leave_note".into(),
                arguments_json: json!({"summary": note}).to_string(),
            }])
        }
    });
    let outcome = run_dream_outcome(&store, &llm, cid, "mac", "gpt-5")
        .await
        .expect("dream");
    assert_eq!(
        outcome,
        DreamOutcome::Updated {
            digested_count: 1,
            experiences_processed: 1,
            updated_layers: vec![],
        }
    );

    let events = store.load_events(cid).await.unwrap();
    let state = CoreState::fold(cid, &events);
    let dreams: Vec<_> = state
        .experiences
        .values()
        .filter(|exp| exp.category == ExperienceCategory::Dream)
        .collect();
    assert_eq!(dreams.len(), 1);
    let dream = dreams[0];
    assert_eq!(dream.summary.as_deref(), Some(note));
    assert!(dream.tags.contains("dream"));
    assert_eq!(dream.status, ExperienceStatus::Completed);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::WakeRuleUpserted { .. })),
        "writing a dream note must not create or trigger a WakeRule"
    );
    assert_eq!(
        state.resolve_active_experience_for_device("mac"),
        Some(exp_id),
        "completed dream must not hijack the original active chat"
    );

    // Rebuilt owner chat context shows the dream summary in its own section.
    let ctx = LocalContext::build_for_experience(
        &state,
        "Base",
        exp_id,
        &state.policy,
        20,
        &events,
    );
    let ctx_json = serde_json::to_string(ctx.items()).unwrap();
    assert!(ctx_json.contains("[recent_dreams]"));
    assert!(ctx_json.contains(note));

    // experience.list(tags=["dream"]) returns the dream summary.
    let plugins = PluginRegistry::new();
    register_memory_tools_for_uuid(
        &plugins,
        cid,
        "cloudra",
        "mac",
        store.clone(),
        None,
        None,
    )
    .unwrap();
    let listed = plugins
        .invoke_in_experience(
            "experience.list",
            json!({ "tags": ["dream"] }),
            Some("cloudra".into()),
            Some(exp_id),
        )
        .await
        .expect("list dreams");
    let items = listed["experiences"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["experience_id"], dream.experience_id.to_string());
    assert_eq!(items[0]["summary"], note);

    // Running Dreaming again immediately makes zero LLM calls.
    let calls_after_first = llm_concrete.call_count();
    let again = run_dream_outcome(&store, &llm, cid, "mac", "gpt-5")
        .await
        .expect("second pass");
    assert_eq!(again, DreamOutcome::SkippedNoNewEvents);
    assert_eq!(
        llm_concrete.call_count(),
        calls_after_first,
        "no new stream events must mean zero additional model calls"
    );
}

#[tokio::test]
async fn snow_in_compact_expands_into_note_memory_and_waking_letter_across_restart() {
    let fixture = DreamFixture::new();
    let dir = TempDir::new("dream-snow-e2e");
    let sqlite = SqliteStore::open_in_data_dir(&DataPaths::from_root(&dir.path)).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(fixture.character_a)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    fixture.seed_a(&store).await;

    let owner_user = fixture.owner.clone();
    let checkpoint_id = fixture.checkpoint_event_id;
    let note = "NOTE: 我还惦记着那场雪。";
    let recent_update = "调同步调到一半，usr_owner 跟我说，长沙下了好大的雪。";

    let owner_calls = Arc::new(AtomicUsize::new(0));
    let owner_counter = owner_calls.clone();
    let (llm_concrete, llm) = semantic_llm(move |call| {
        let is_owner_scope = call.tools.iter().any(|tool| {
            tool.get("name").and_then(|name| name.as_str()) == Some("skill_upsert_file")
        });
        if !is_owner_scope {
            return Ok(vec![message("done")]);
        }
        match owner_counter.fetch_add(1, Ordering::SeqCst) {
            0 => {
                let text = call.text();
                assert!(text.contains(&format!("latest_checkpoint_id={checkpoint_id}")));
                assert!(text.contains("covered_time_range="));
                assert!(text.contains("E1_POST_COMPACT_SYNC_MSG"));
                assert!(text.contains("E2_SYNC_DEBUG_MSG"));
                assert!(
                    !text.contains("E1_COVERED_OLD_MSG"),
                    "covered raw events stay behind the checkpoint"
                );
                Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "expand_snow".into(),
                    tool_name: "experience_expand_compact".into(),
                    arguments_json: json!({
                        "checkpoint_id": checkpoint_id.to_string(),
                        "include_previous": false
                    })
                    .to_string(),
                }])
            }
            1 => {
                assert!(call.text().contains("长沙下了好大的雪"));
                Ok(vec![
                    ModelOutputItem::ToolCall {
                        call_id: "update_recent".into(),
                        tool_name: "memory_update_private".into(),
                        arguments_json: json!({
                            "layer": "recent",
                            "content": recent_update
                        })
                        .to_string(),
                    },
                    ModelOutputItem::ToolCall {
                        call_id: "leave_note".into(),
                        tool_name: "dream_leave_note".into(),
                        arguments_json: json!({"summary": note}).to_string(),
                    },
                ])
            }
            _ => Ok(vec![message("done")]),
        }
    });

    let first = run_dream_result(&store, &llm, fixture.character_a, "mac", "gpt-5")
        .await
        .expect("first dream pass");
    match first.outcome {
        DreamOutcome::Updated {
            experiences_processed,
            updated_layers,
            digested_count,
        } => {
            assert_eq!(experiences_processed, 4);
            assert!(updated_layers.contains(&MemorySlot::PrivateRecent {
                user_id: owner_user.clone(),
            }));
            assert!(digested_count > 0);
        }
        other => panic!("expected Updated, got {other:?}"),
    }
    assert!(matches!(
        first.stop_reason,
        animus_node::runtime::DreamStopReason::Completed
    ));

    // Simulate a node restart: close the worker, reopen SQLite, refold state.
    drop(store);
    let reopened = SqliteStore::open_in_data_dir(&DataPaths::from_root(&dir.path)).unwrap();
    let store = StoreHandle::spawn(reopened);
    let events = store.load_events(fixture.character_a).await.unwrap();
    let state = CoreState::fold(fixture.character_a, &events);

    let dreams: Vec<_> = state
        .experiences
        .values()
        .filter(|exp| exp.category == ExperienceCategory::Dream)
        .collect();
    assert_eq!(dreams.len(), 3, "one Dream experience per privacy scope");
    let owner_dream = dreams
        .iter()
        .find(|exp| matches!(
            exp.kind,
            ExperienceKind::Direct { ref peer_user_id } if peer_user_id == &fixture.owner
        ))
        .expect("owner dream");
    assert!(owner_dream.tags.contains("dream"));
    assert_eq!(owner_dream.status, ExperienceStatus::Completed);
    assert_eq!(owner_dream.summary.as_deref(), Some(note));
    let owner_dream_id = owner_dream.experience_id;
    let owner_stream = store
        .load_experience_stream(&fixture.character_a.to_string(), owner_dream_id)
        .await
        .unwrap();
    assert!(
        owner_stream.iter().any(|event| matches!(
            event.payload,
            EventPayload::AgentStepCompleted { .. }
        )),
        "dream steps must be persisted to the Dream experience stream"
    );
    assert_eq!(
        state
            .memory_content(&MemorySlot::PrivateRecent {
                user_id: fixture.owner.clone()
            }),
        recent_update
    );
    assert_eq!(
        state.resolve_active_experience_for_device("mac"),
        Some(fixture.exp_owner_1),
        "completed dream must not hijack the active owner chat"
    );

    // Rebuilt owner chat context sees the dream summary in its own section.
    let owner_ctx = LocalContext::build_for_experience(
        &state,
        "Base",
        fixture.exp_owner_1,
        &state.policy,
        20,
        &events,
    );
    let owner_ctx_json = serde_json::to_string(owner_ctx.items()).unwrap();
    assert!(owner_ctx_json.contains("[recent_dreams]"));
    assert!(owner_ctx_json.contains(note));

    // A Group context must not see the owner's private dream summary.
    let group_ctx = LocalContext::build_for_experience(
        &state,
        "Base",
        fixture.exp_group,
        &state.policy,
        20,
        &events,
    );
    let group_ctx_json = serde_json::to_string(group_ctx.items()).unwrap();
    assert!(!group_ctx_json.contains(note));

    // experience.list(tags=["dream"]) returns the dream summary.
    let scope_key = fixture.character_a.to_string();
    let plugins = PluginRegistry::new();
    register_memory_tools_for_uuid(
        &plugins,
        fixture.character_a,
        scope_key.clone(),
        "mac",
        store.clone(),
        None,
        None,
    )
    .unwrap();
    let listed = plugins
        .invoke_in_experience(
            "experience.list",
            json!({ "tags": ["dream"] }),
            Some(scope_key),
            Some(fixture.exp_owner_1),
        )
        .await
        .expect("list dreams");
    let items = listed["experiences"].as_array().unwrap();
    assert_eq!(
        items.len(),
        1,
        "by default only Dream experiences with a summary are listed"
    );
    assert!(items
        .iter()
        .any(|item| item["summary"] == note));

    // Re-running immediately makes zero LLM calls and skips.
    let calls_after_first = llm_concrete.call_count();
    let second = run_dream_result(&store, &llm, fixture.character_a, "mac", "gpt-5")
        .await
        .expect("second dream pass");
    assert_eq!(second.outcome, DreamOutcome::SkippedNoNewEvents);
    assert!(matches!(
        second.stop_reason,
        animus_node::runtime::DreamStopReason::Completed
    ));
    assert_eq!(llm_concrete.call_count(), calls_after_first);
}

#[tokio::test]
async fn dream_lifecycle_e2e_scope_isolation_restart_and_selective_cleanup() {
    use std::sync::atomic::AtomicBool;

    use animus_node::network::{ApiState, build_api_router};
    use animus_node::runtime::{DreamRunConfig, DreamStopReason, DreamingEngine, NodeConfig};
    use animus_node::storage::sqlite::ExperienceQuery;
    use tower::ServiceExt;

    let fixture = DreamFixture::new();
    let dir = TempDir::new("dream-e2e-acceptance");
    let paths = DataPaths::from_root(dir.path.clone());
    paths.ensure_dirs().unwrap();
    let mut cfg = NodeConfig::default_for_root(dir.path.clone());
    cfg.device_id = "mac".into();

    let checkpoint_id = fixture.checkpoint_event_id;
    let note = "NOTE: 我还惦记着那场雪。";
    let recent_update = "调同步调到一半，usr_owner 跟我说，长沙下了好大的雪。";
    let owner_calls = Arc::new(AtomicUsize::new(0));
    let owner_counter = owner_calls.clone();
    let (llm_concrete, llm) = semantic_llm(move |call| {
        let is_owner_scope = call.tools.iter().any(|tool| {
            tool.get("name").and_then(|name| name.as_str()) == Some("skill_upsert_file")
        });
        if !is_owner_scope {
            return Ok(vec![message("scope done")]);
        }
        match owner_counter.fetch_add(1, Ordering::SeqCst) {
            0 => {
                let text = call.text();
                assert!(text.contains(&format!("latest_checkpoint_id={checkpoint_id}")));
                assert!(text.contains("covered_time_range="));
                assert!(text.contains("E1_POST_COMPACT_SYNC_MSG"));
                assert!(text.contains("E2_SYNC_DEBUG_MSG"));
                assert!(!text.contains("E1_COVERED_OLD_MSG"));
                Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "expand_snow".into(),
                    tool_name: "experience_expand_compact".into(),
                    arguments_json: json!({
                        "checkpoint_id": checkpoint_id.to_string(),
                        "include_previous": false
                    })
                    .to_string(),
                }])
            }
            1 => {
                assert!(call.text().contains("长沙下了好大的雪"));
                Ok(vec![
                    ModelOutputItem::ToolCall {
                        call_id: "update_recent".into(),
                        tool_name: "memory_update_private".into(),
                        arguments_json: json!({
                            "layer": "recent",
                            "content": recent_update
                        })
                        .to_string(),
                    },
                    ModelOutputItem::ToolCall {
                        call_id: "leave_note".into(),
                        tool_name: "dream_leave_note".into(),
                        arguments_json: json!({"summary": note}).to_string(),
                    },
                ])
            }
            _ => Ok(vec![message("owner dream done")]),
        }
    });

    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(fixture.character_a)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    let state = ApiState::new(paths.clone(), store, PluginRegistry::new(), cfg.clone())
        .with_llm_override(llm.clone());
    state
        .save_character(&CharacterConfig::new_with_uuid(
            fixture.character_a,
            "Cloudra",
            "BE_BASE",
            "mock-model",
        ))
        .unwrap();
    fixture.seed_a(&state.store).await;

    let updated = state.run_scheduled_dreaming_once().await.unwrap();
    assert_eq!(updated, 1, "scheduled dreaming should process the fixture");

    let (core, _events) = state
        .store
        .load_state_and_events(fixture.character_a)
        .await
        .unwrap();
    let dreams: Vec<_> = core
        .experiences
        .values()
        .filter(|exp| exp.category == ExperienceCategory::Dream)
        .collect();
    assert_eq!(dreams.len(), 3, "one Dream experience per privacy scope");
    let owner_dream = dreams
        .iter()
        .find(|exp| matches!(
            exp.kind,
            ExperienceKind::Direct { ref peer_user_id } if peer_user_id == &fixture.owner
        ))
        .expect("owner Direct dream");
    let peer_dream = dreams
        .iter()
        .find(|exp| matches!(
            exp.kind,
            ExperienceKind::Direct { ref peer_user_id } if peer_user_id == &fixture.friend
        ))
        .expect("peer Direct dream");
    let group_dream = dreams
        .iter()
        .find(|exp| matches!(exp.kind, ExperienceKind::Group))
        .expect("group dream");
    assert_eq!(owner_dream.summary.as_deref(), Some(note));
    assert_eq!(owner_dream.status, ExperienceStatus::Completed);
    assert_eq!(peer_dream.status, ExperienceStatus::Completed);
    assert_eq!(group_dream.status, ExperienceStatus::Completed);
    assert_eq!(
        core.memory_content(&MemorySlot::PrivateRecent {
            user_id: fixture.owner.clone()
        }),
        recent_update
    );

    let calls = llm_concrete.calls();
    let owner_calls = calls
        .iter()
        .filter(|call| call.text().contains("Changed Experiences (owner_direct)"))
        .count();
    let peer_calls = calls
        .iter()
        .filter(|call| call.text().contains("Changed Experiences (peer_direct)"))
        .count();
    let group_calls = calls
        .iter()
        .filter(|call| call.text().contains("Changed Experiences (group)"))
        .collect::<Vec<_>>();
    assert_eq!(owner_calls, 3, "owner scope expands compact, updates, and finishes");
    assert_eq!(peer_calls, 1);
    assert_eq!(group_calls.len(), 1);
    let group_call = group_calls[0];
    assert!(
        !group_call.tools.iter().any(|tool| {
            matches!(
                tool.get("name").and_then(|name| name.as_str()),
                Some("memory_update_private" | "skill_upsert_file" | "skill_delete")
            )
        }),
        "Group dream tools must not expose private or skill writes"
    );
    let group_text = group_call.text();
    assert!(!group_text.contains("FRIEND_ONLY_SECRET_TOKEN"));
    assert!(!group_text.contains("E1_POST_COMPACT_SYNC_MSG"));
    assert!(!group_text.contains("PrivateRecent"));
    assert!(!group_text.contains("PrivateLongTerm"));

    // Restart / reload from SQLite.
    drop(state);
    let reopened = SqliteStore::open_in_data_dir(&paths).unwrap();
    let store = StoreHandle::spawn(reopened);
    let state = ApiState::new(paths.clone(), store, PluginRegistry::new(), cfg)
        .with_llm_override(llm.clone());
    let (core, events) = state
        .store
        .load_state_and_events(fixture.character_a)
        .await
        .unwrap();
    assert_eq!(
        core.resolve_active_experience_for_device("mac"),
        Some(fixture.exp_owner_1),
        "Dream experiences must never hijack the active daytime chat"
    );
    let owner_ctx = LocalContext::build_for_experience(
        &core,
        "Base",
        fixture.exp_owner_1,
        &core.policy,
        20,
        &events,
    );
    let owner_ctx_json = serde_json::to_string(owner_ctx.items()).unwrap();
    let conversation_pos = owner_ctx_json.find("[experience_directory]").unwrap();
    let dream_pos = owner_ctx_json.find("[recent_dreams]").unwrap();
    let note_pos = owner_ctx_json.find(note).unwrap();
    assert!(
        conversation_pos < dream_pos && dream_pos < note_pos,
        "dream summaries must be exposed in a separate directory section"
    );

    let calls_before_rerun = llm_concrete.call_count();
    let second = DreamingEngine::run(
        DreamRunConfig {
            character_uuid: fixture.character_a,
            character_id: "cloudra",
            base_instructions: "BE_BASE",
            device_id: "mac",
            model: "mock-model",
            reasoning_effort: None,
            emit_stream: None,
            emit_state: None,
        },
        &state.store,
        &llm,
        None,
        None,
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .unwrap();
    assert_eq!(second.stop_reason, DreamStopReason::Completed);
    assert!(matches!(second.outcome, DreamOutcome::SkippedNoNewEvents));
    assert_eq!(
        llm_concrete.call_count(),
        calls_before_rerun,
        "the Dream experiences themselves must never be re-queued"
    );

    // Selective cleanup through the public compact-ledger API.
    let app = build_api_router(state.clone());
    let request = |payload: Value| {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(
                    axum::http::Request::post("/api/v1/storage/compact-ledger")
                        .header("host", "localhost")
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(payload.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status().as_u16();
            let bytes = axum::body::to_bytes(response.into_body(), 65536).await.unwrap();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or_default(),
            )
        }
    };
    let owner_dream_id = owner_dream.experience_id;
    let (status, preview) = request(json!({
        "dry_run": true,
        "experience_ids": [owner_dream_id.to_string()]
    }))
    .await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["selective"], true);
    assert!(preview["characters"][0]["rows"].as_u64().unwrap() >= 1);
    assert!(
        !state
            .store
            .load_experience_stream(&fixture.character_a.to_string(), owner_dream_id)
            .await
            .unwrap()
            .is_empty(),
        "dry-run must keep the hot Dream stream"
    );

    let (status, confirmed) = request(json!({
        "dry_run": false,
        "confirm": true,
        "experience_ids": [owner_dream_id.to_string()]
    }))
    .await;
    assert_eq!(status, 200, "{confirmed}");
    let cleaned = state.store.load_core_state(fixture.character_a).await.unwrap();
    assert!(cleaned.experiences[&owner_dream_id].stream_archived);
    assert_eq!(
        cleaned.experiences[&owner_dream_id].summary.as_deref(),
        Some(note)
    );
    assert!(
        state
            .store
            .load_experience_stream(&fixture.character_a.to_string(), owner_dream_id)
            .await
            .unwrap()
            .is_empty(),
        "selected Dream stream must be evicted"
    );
    assert!(
        !state
            .store
            .load_experience_stream(&fixture.character_a.to_string(), fixture.exp_owner_1)
            .await
            .unwrap()
            .is_empty(),
        "daytime conversation streams must remain hot"
    );
    let hits = state
        .store
        .search_experiences(
            fixture.character_a,
            ExperienceQuery {
                query: "NOTE".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        hits.iter().any(|hit| hit.experience_id == owner_dream_id.to_string()),
        "archived Dream summary must remain searchable"
    );
}
