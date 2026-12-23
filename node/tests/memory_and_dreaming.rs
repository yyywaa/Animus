mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use common::dream_fixture::{
    DreamCallKind, DreamFixture, layer_no_update, layer_update, message, run_dream_outcome,
    run_dream_result, semantic_llm, skill_no_update,
};
use animus_node::core::{
    CharacterPolicy, CompactReference, CompactTrigger, CoreState, EventEnvelope, EventPayload,
    ExperienceKind, InputOrigin, LocalContext, MemorySlot, MemoryUpdateSource,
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
                    category: animus_node::core::ExperienceCategory::Conversation,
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
        if !matches!(call.kind, DreamCallKind::Letter) {
            assert!(
                text.contains("I love Rust channels"),
                "dreaming call {:?} should include the full experience context",
                call.kind
            );
        }
        match &call.kind {
            DreamCallKind::Explore => Ok(vec![message("")]),
            DreamCallKind::Letter => {
                assert!(text.contains("Morning will come soon"));
                Ok(vec![message("")])
            }
            DreamCallKind::Layer(MemorySlot::PrivateRecent { .. }) => {
                if text.contains("LATE_SYNCED_OFFLINE_NOTE") {
                    // Late offline event arrives on the same experience: Dreaming must pass
                    // full experience context (both PRIOR_CONTEXT and NEW), not bare delta.
                    assert!(text.contains("PRIOR_CONTEXT"));
                    assert!(text.contains("[NEW]"));
                    Ok(layer_update(
                        "Designing Animus dreaming; also noted offline update.",
                    ))
                } else {
                    Ok(layer_update("Designing Animus dreaming and memory tools."))
                }
            }
            DreamCallKind::Layer(MemorySlot::PrivateLongTerm { .. })
                if !text.contains("LATE_SYNCED_OFFLINE_NOTE") =>
            {
                Ok(layer_update(
                    "Builds Rust systems with channel-based concurrency.",
                ))
            }
            DreamCallKind::Layer(_) => Ok(layer_no_update()),
            DreamCallKind::SkillReflection => Ok(skill_no_update()),
            other => panic!("unexpected dreaming call: {other:?}"),
        }
    });

    // Pass 1: digests 1 experience (4 per-slot judgment calls + 1 skill reflection) and updates PrivateRecent & PrivateLongTerm.
    let res1 = run_dream_outcome(&store, &llm, char_uuid("cloudra"), "vps", "gpt-5")
        .await
        .expect("first dream pass");
    assert_eq!(
        res1,
        DreamOutcome::Updated {
            digested_count: 1,
            experiences_processed: 1,
            updated_layers: vec![slot_recent.clone(), slot_long.clone()],
        }
    );
    let calls_after_first_pass = llm_concrete.call_count();
    assert!(calls_after_first_pass > 0);

    // Pass 2: no new stream events -> skipped with zero LLM calls.
    let res2 = run_dream_outcome(&store, &llm, char_uuid("cloudra"), "vps", "gpt-5")
        .await
        .expect("second dream pass");
    assert_eq!(res2, DreamOutcome::SkippedNoNewEvents);
    assert_eq!(llm_concrete.call_count(), calls_after_first_pass);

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
                speaker_user_id: Some("owner".into()),
                content: "LATE_SYNCED_OFFLINE_NOTE".into(),
            },
        ))
        .await
        .unwrap();

    let res3 = run_dream_outcome(&store, &llm, char_uuid("cloudra"), "vps", "gpt-5")
        .await
        .expect("third dream pass");
    assert_eq!(
        res3,
        DreamOutcome::Updated {
            digested_count: 1,
            experiences_processed: 1,
            updated_layers: vec![slot_recent.clone()],
        }
    );
    assert!(llm_concrete.call_count() > calls_after_first_pass);

    // Verify Layer 1 Soul remained untouched and last_dreamed_at was recorded.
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
                    category: animus_node::core::ExperienceCategory::Conversation,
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
            env(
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
            ),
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
                    category: animus_node::core::ExperienceCategory::Conversation,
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

    let (llm_concrete, llm) = semantic_llm(|call| {
        let text = call.text();
        match &call.kind {
            DreamCallKind::Explore => Ok(vec![message("")]),
            DreamCallKind::Letter => Ok(vec![message("")]),
            // Experience 1 (earlier): PrivateRecent updates; LongTerm, Relationship, Soul, Skill stay untouched.
            DreamCallKind::Layer(MemorySlot::PrivateRecent { .. })
                if text.contains("E1_POST_COMPACT_MSG") =>
            {
                assert!(text.contains("他跟我说，长沙下了好大的雪。"));
                assert!(!text.contains("E1_COVERED_OLD_MSG"));
                Ok(layer_update("他跟我说，长沙下了好大的雪。"))
            }
            // Experience 2 (later): sees updated PrivateRecent from E1!
            DreamCallKind::Layer(MemorySlot::PrivateRecent { .. })
                if text.contains("继续调试同步吧") =>
            {
                assert!(text.contains("他跟我说，长沙下了好大的雪。"));
                assert!(text.contains("继续调试同步吧"));
                Ok(layer_update(
                    "他跟我说，长沙下了好大的雪。后来我和他接着调试同步。",
                ))
            }
            // Only E2 triggers a Soul shift; LongTerm and Relationship stay untouched.
            DreamCallKind::Layer(MemorySlot::Soul) if text.contains("继续调试同步吧") => {
                Ok(layer_update("Evolved Soul from E2."))
            }
            DreamCallKind::Layer(MemorySlot::PrivateLongTerm { .. })
                if text.contains("继续调试同步吧") =>
            {
                // Private pages see each other's pre-write snapshot.
                assert!(
                    text.contains("长沙下了好大的雪"),
                    "E2 PrivateLongTerm should see the pre-write PrivateRecent snapshot"
                );
                Ok(layer_no_update())
            }
            DreamCallKind::Layer(MemorySlot::Relationship { .. })
                if text.contains("继续调试同步吧") =>
            {
                // Public pages never receive the private recollection.
                assert!(
                    !text.contains("长沙下了好大的雪"),
                    "E2 Relationship received E1's private recollection"
                );
                Ok(layer_no_update())
            }
            DreamCallKind::Layer(_) => Ok(layer_no_update()),
            DreamCallKind::SkillReflection => Ok(skill_no_update()),
            other => panic!("unexpected dreaming call: {other:?}"),
        }
    });

    let outcome = run_dream_outcome(&store, &llm, char_uuid("cloudra"), "vps", "gpt-5")
        .await
        .expect("multi-experience dream pass");
    assert_eq!(
        outcome,
        DreamOutcome::Updated {
            digested_count: 4,
            experiences_processed: 2,
            updated_layers: vec![slot_recent.clone(), MemorySlot::Soul],
        }
    );
    let calls = llm_concrete.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| matches!(call.kind, DreamCallKind::Layer(_)))
            .count(),
        8
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| matches!(call.kind, DreamCallKind::SkillReflection))
            .count(),
        2
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| matches!(call.kind, DreamCallKind::Letter))
            .count(),
        2,
        "both owner Direct experiences with memory changes may write a letter"
    );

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

    let (llm_concrete, llm) = semantic_llm(|call| match &call.kind {
        DreamCallKind::Explore => Ok(vec![message("")]),
        DreamCallKind::Layer(_) => Ok(layer_no_update()),
        DreamCallKind::SkillReflection => Ok(skill_no_update()),
        DreamCallKind::Letter => {
            panic!("fixture has no exploration note or memory changes, so no letter is written")
        }
        other => panic!("unexpected fixture dreaming call: {other:?}"),
    });

    let outcome = run_dream_outcome(&store, &llm, fixture.character_a, "mac", "test-model")
        .await
        .expect("fixture dream pass");
    assert!(matches!(outcome, DreamOutcome::Updated { .. }));

    let first_calls = llm_concrete.calls();
    assert!(
        first_calls.iter().all(|call| !matches!(
            &call.kind,
            DreamCallKind::Layer(MemorySlot::PrivateRecent { user_id }) if user_id == &fixture.owner
        )),
        "locked PrivateRecent slot must never be sent to the model"
    );
    let group_header = format!("# Experience: Group sync ({})", fixture.exp_group);
    let group_calls: Vec<_> = first_calls
        .iter()
        .filter(|call| call.text().contains(&group_header))
        .collect();
    let mut group_slots: Vec<MemorySlot> = group_calls
        .iter()
        .filter_map(|call| match &call.kind {
            DreamCallKind::Layer(slot) => Some(slot.clone()),
            _ => None,
        })
        .collect();
    group_slots.sort_by_key(|slot| slot.slot_key());
    assert_eq!(
        group_slots,
        {
            let mut expected = vec![
                MemorySlot::Relationship {
                    user_id: fixture.owner.clone(),
                },
                MemorySlot::Relationship {
                    user_id: fixture.friend.clone(),
                },
                MemorySlot::Soul,
            ];
            expected.sort_by_key(|slot| slot.slot_key());
            expected
        },
        "group dreaming must evaluate every active speaker plus Soul, and no Private* slot"
    );
    assert!(
        group_calls
            .iter()
            .all(|call| !matches!(&call.kind, DreamCallKind::Layer(slot) if slot.is_private()))
    );
    assert_eq!(
        first_calls
            .iter()
            .filter(|call| matches!(call.kind, DreamCallKind::SkillReflection))
            .count(),
        2,
        "both owner Direct experiences should trigger Skill Reflection with an explicit owner policy"
    );
    assert!(
        first_calls.iter().any(|call| matches!(
            &call.kind,
            DreamCallKind::Layer(MemorySlot::PrivateRecent { user_id })
                if user_id == &fixture.friend
        )),
        "friend Direct dreaming should still evaluate the friend's private page"
    );

    let state = CoreState::fold(
        fixture.character_a,
        &store.load_events(fixture.character_a).await.unwrap(),
    );
    assert_eq!(
        state.memory_content(&locked_slot),
        "LOCKED_PRIVATE_RECENT"
    );

    // A follow-up group message only from the friend: the owner's Relationship
    // page must not be re-evaluated because they are no longer an active speaker.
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
    let second_slots: Vec<MemorySlot> = second_calls
        .iter()
        .filter_map(|call| match &call.kind {
            DreamCallKind::Layer(slot) => Some(slot.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        second_slots,
        vec![
            MemorySlot::Relationship {
                user_id: fixture.friend.clone()
            },
            MemorySlot::Soul,
        ],
        "only active speakers in undigested events (friend) plus Soul should be evaluated"
    );
    assert!(
        second_calls
            .iter()
            .all(|call| !matches!(call.kind, DreamCallKind::SkillReflection)),
        "Group experiences must not run Skill Reflection"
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
                    category: animus_node::core::ExperienceCategory::Conversation,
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

    let (llm_concrete, llm) = semantic_llm(|call| match &call.kind {
        DreamCallKind::Explore => Ok(vec![message("A note for my waking self.")]),
        DreamCallKind::Layer(_) => Ok(layer_no_update()),
        DreamCallKind::Letter => {
            Ok(vec![message("Letter to waking self: remember the snow.")])
        }
        DreamCallKind::SkillReflection => {
            let text = call.text();
            assert!(
                !text.contains("A note for my waking self."),
                "dream exploration notes must not reach Skill Reflection"
            );
            assert!(
                !text.contains("Letter to waking self"),
                "waking letters must not reach Skill Reflection"
            );
            Ok(skill_no_update())
        }
        other => panic!("unexpected dreaming call: {other:?}"),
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
    let letters: Vec<_> = state
        .experiences
        .values()
        .filter(|exp| exp.title.as_deref() == Some("给醒来的自己"))
        .collect();
    assert_eq!(letters.len(), 1);
    let letter = letters[0];
    assert_eq!(
        letter.summary.as_deref(),
        Some("Letter to waking self: remember the snow.")
    );
    assert!(letter.tags.contains("dream"));
    assert_eq!(
        letter.status,
        animus_node::core::ExperienceStatus::Completed
    );
    let letter_id = letter.experience_id;
    assert!(
        store
            .load_experience_stream("cloudra", letter_id)
            .await
            .unwrap()
            .is_empty(),
        "waking letter must not create stream events"
    );
    assert!(!events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::InputRecorded { experience_id, .. } if *experience_id == letter_id
    )));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::WakeRuleUpserted { .. })),
        "writing a letter must not create or trigger a WakeRule"
    );
    assert_eq!(
        state.resolve_active_experience_for_device("mac"),
        Some(exp_id),
        "completed letter must not hijack the original active chat"
    );

    // Rebuilt owner chat context shows the letter in its directory.
    let ctx = LocalContext::build_for_experience(
        &state,
        "Base",
        exp_id,
        &state.policy,
        20,
        &events,
    );
    let ctx_json = serde_json::to_string(ctx.items()).unwrap();
    assert!(ctx_json.contains("给醒来的自己"));
    assert!(ctx_json.contains("Letter to waking self: remember the snow."));

    // experience.list(tags=["dream"]) returns the full letter summary.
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
        .expect("list dream letters");
    let items = listed["experiences"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["experience_id"], letter_id.to_string());
    assert_eq!(
        items[0]["summary"],
        "Letter to waking self: remember the snow."
    );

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
    use animus_node::core::{ContextItem, ModelOutputItem};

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

    let owner_exp_id = fixture.exp_owner_1;
    let owner_user = fixture.owner.clone();
    let owner_user_for_llm = owner_user.clone();
    let checkpoint_id = fixture.checkpoint_event_id;
    let note = "NOTE: 我还惦记着那场雪。";
    let recent_update = "调同步调到一半，usr_owner 跟我说，长沙下了好大的雪。";
    let letter = "我还惦记着那场雪。下次有机会，想问问他，雪积起来了没有。";

    let (llm_concrete, llm) = semantic_llm(move |call| match &call.kind {
        DreamCallKind::Explore => {
            let text = call.text();
            let for_owner_first = text.contains(&owner_exp_id.to_string())
                || text.contains("E1_POST_COMPACT_SYNC_MSG");
            if !for_owner_first {
                return Ok(vec![message("")]);
            }
            let has_list_output = call.input.iter().any(|item| {
                matches!(
                    item,
                    ContextItem::FunctionCallOutput { output, .. }
                        if output.contains("experiences")
                )
            });
            let has_expand_snow = call.input.iter().any(|item| {
                matches!(
                    item,
                    ContextItem::FunctionCallOutput { output, .. }
                        if output.contains("长沙下了好大的雪")
                )
            });
            if has_expand_snow {
                return Ok(vec![message(note)]);
            }
            // The compact header must expose the checkpoint id and covered time range.
            assert!(
                text.contains(&format!("checkpoint_id: {checkpoint_id}")),
                "exploration context must expose the checkpoint id"
            );
            assert!(
                text.contains("covered_at_ms:"),
                "exploration context must expose the covered event time range"
            );
            if has_list_output {
                return Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "call_expand_snow".into(),
                    tool_name: "experience_expand_compact".into(),
                    arguments_json: json!({
                        "checkpoint_id": checkpoint_id.to_string(),
                        "include_previous": false
                    })
                    .to_string(),
                }]);
            }
            Ok(vec![ModelOutputItem::ToolCall {
                call_id: "call_list_experiences".into(),
                tool_name: "experience_list".into(),
                arguments_json: "{}".into(),
            }])
        }
        DreamCallKind::Layer(slot) => {
            if matches!(
                slot,
                MemorySlot::PrivateRecent { user_id } if user_id == &owner_user_for_llm
            ) && call.text().contains(&owner_exp_id.to_string())
            {
                Ok(layer_update(recent_update))
            } else {
                Ok(layer_no_update())
            }
        }
        DreamCallKind::Letter => {
            let text = call.text();
            assert!(text.contains(note), "letter should receive the exploration note");
            assert!(
                text.contains(recent_update),
                "letter should receive the allowed memory change"
            );
            Ok(vec![message(letter)])
        }
        DreamCallKind::SkillReflection => Ok(skill_no_update()),
        other => panic!("unexpected call in snow-to-waking E2E: {other:?}"),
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
            assert_eq!(
                updated_layers,
                vec![MemorySlot::PrivateRecent {
                    user_id: owner_user.clone(),
                }]
            );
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

    let letters: Vec<_> = state
        .experiences
        .values()
        .filter(|exp| exp.title.as_deref() == Some("给醒来的自己"))
        .collect();
    assert_eq!(letters.len(), 1, "exactly one waking letter must exist");
    let letter_exp = letters[0];
    assert!(letter_exp.tags.contains("dream"));
    assert_eq!(
        letter_exp.status,
        animus_node::core::ExperienceStatus::Completed
    );
    assert_eq!(letter_exp.summary.as_deref(), Some(letter));
    assert!(
        store
            .load_experience_stream(
                &fixture.character_a.to_string(),
                letter_exp.experience_id
            )
            .await
            .unwrap()
            .is_empty(),
        "a waking letter is a completed directory entry, not a chat stream"
    );
    assert!(
        !events.iter().any(|event| {
            matches!(&event.payload, EventPayload::InputRecorded { experience_id, .. }
                if *experience_id == letter_exp.experience_id)
        }),
        "a waking letter must not inject InputRecorded"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::WakeRuleUpserted { .. })),
        "a waking letter must not create or trigger a WakeRule"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::AgentStepCompleted { .. })),
        "Dreaming exploration must not write chat AgentStep records"
    );
    assert_eq!(
        state.resolve_active_experience_for_device("mac"),
        Some(fixture.exp_owner_1),
        "completed letter must not hijack the active owner chat"
    );

    // Rebuilt owner chat context sees the letter in its directory.
    let owner_ctx = LocalContext::build_for_experience(
        &state,
        "Base",
        fixture.exp_owner_1,
        &state.policy,
        20,
        &events,
    );
    let owner_ctx_json = serde_json::to_string(owner_ctx.items()).unwrap();
    assert!(owner_ctx_json.contains("给醒来的自己"));
    assert!(owner_ctx_json.contains(letter));

    // A Group context must not see the private owner letter.
    let group_ctx = LocalContext::build_for_experience(
        &state,
        "Base",
        fixture.exp_group,
        &state.policy,
        20,
        &events,
    );
    let group_ctx_json = serde_json::to_string(group_ctx.items()).unwrap();
    assert!(
        !group_ctx_json.contains("给醒来的自己"),
        "group context must not expose the owner's waking letter"
    );

    // experience.list(tags=["dream"]) returns the full letter summary.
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
        .expect("list dream letters");
    let items = listed["experiences"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0]["experience_id"],
        letter_exp.experience_id.to_string()
    );
    assert_eq!(items[0]["summary"], letter);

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
