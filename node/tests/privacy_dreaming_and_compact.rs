mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use common::dream_fixture::{
    DreamCallKind, layer_no_update, layer_update, message, run_dream_outcome, semantic_llm,
    skill_no_update,
};
use animus_node::core::{
    CharacterPolicy, ContextItem, CoreState, EventEnvelope, EventPayload, ExperienceKind,
    GroupAccessRole, InputOrigin, MemorySlot, MemoryUpdateSource, ModelOutputItem,
};
use animus_node::runtime::{
    BoxFuture, CharacterConfig, CharacterRuntime, DreamOutcome, JsSandbox, LlmProvider,
    ModelCompletion, ModelRequest, PluginRegistry, RUN_JS_TOOL_NAME, SandboxConfig, TokenUsage,
    register_memory_tools_for_uuid,
};
use animus_node::storage::{
    KekProvider, LocalVault, SqliteStore, StorageError, StoreHandle, VaultUnlockMode,
};
use serde_json::json;
use uuid::Uuid;

struct StaticKekProvider([u8; 32]);

impl KekProvider for StaticKekProvider {
    fn load_or_create_kek(&self, _service: &str, _account: &str) -> Result<[u8; 32], StorageError> {
        Ok(self.0)
    }

    fn load_existing_kek(&self, _service: &str, _account: &str) -> Result<[u8; 32], StorageError> {
        Ok(self.0)
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("animus-task4-{prefix}-{}", Uuid::now_v7()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn open_test_store(dir: &TempDir, character_uuid: Uuid) -> StoreHandle {
    let vault_path = dir.path.join("vault.enc");
    let db_path = dir.path.join("ledger.db");
    let mut vault = LocalVault::unlock_or_init(
        &vault_path,
        VaultUnlockMode::Custom(Arc::new(StaticKekProvider([0x22; 32]))),
    )
    .expect("unlock vault");
    vault
        .put_dek(character_uuid, 1, [0x55; 32])
        .expect("put dek");
    let db_key = vault.db_key();
    let shared_vault = Arc::new(RwLock::new(vault));
    let sqlite =
        SqliteStore::open_encrypted(&db_path, db_key, shared_vault).expect("open encrypted store");
    StoreHandle::spawn(sqlite)
}

fn make_event(
    character_uuid: Uuid,
    occurred_at: i64,
    device_id: &str,
    payload: EventPayload,
) -> EventEnvelope {
    EventEnvelope::new(
        Uuid::now_v7(),
        character_uuid,
        occurred_at,
        device_id,
        payload,
    )
    .expect("valid event")
}

#[derive(Clone)]
struct RecordedCall {
    prompt_cache_key: Option<String>,
    input: Vec<ContextItem>,
}

struct ScriptedLlm {
    recorded: Arc<Mutex<Vec<RecordedCall>>>,
    responder: Arc<dyn Fn(&ModelRequest<'_>, usize) -> Result<ModelCompletion, String> + Send + Sync>,
}

impl ScriptedLlm {
    fn new<F>(f: F) -> (Self, Arc<Mutex<Vec<RecordedCall>>>)
    where
        F: Fn(&ModelRequest<'_>, usize) -> Result<ModelCompletion, String> + Send + Sync + 'static,
    {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                recorded: Arc::clone(&recorded),
                responder: Arc::new(f),
            },
            recorded,
        )
    }
}

impl LlmProvider for ScriptedLlm {
    fn complete<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        let recorded = Arc::clone(&self.recorded);
        let responder = Arc::clone(&self.responder);
        let call_idx = {
            let mut guard = recorded.lock().expect("lock recorded");
            let idx = guard.len();
            guard.push(RecordedCall {
                prompt_cache_key: request.prompt_cache_key.map(str::to_string),
                input: request.input.to_vec(),
            });
            idx
        };
        let result = responder(&request, call_idx).map(|c| c.items);
        Box::pin(async move { result })
    }

    fn complete_with_usage<'a>(
        &'a self,
        request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<ModelCompletion, String>> {
        let recorded = Arc::clone(&self.recorded);
        let responder = Arc::clone(&self.responder);
        let call_idx = {
            let mut guard = recorded.lock().expect("lock recorded");
            let idx = guard.len();
            guard.push(RecordedCall {
                prompt_cache_key: request.prompt_cache_key.map(str::to_string),
                input: request.input.to_vec(),
            });
            idx
        };
        let result = responder(&request, call_idx);
        Box::pin(async move { result })
    }
}

fn all_text(items: &[ContextItem]) -> String {
    items
        .iter()
        .filter_map(|it| match it {
            ContextItem::Message { content, .. } => Some(content.as_str()),
            ContextItem::FunctionCall { arguments, .. } => Some(arguments.as_str()),
            ContextItem::FunctionCallOutput { output, .. } => output.text_content(),
            ContextItem::Reasoning { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn group_turn_rejects_private_write_and_direct_open_but_allows_relationship_update() {
    let dir = TempDir::new("group-guards");
    let character_uuid = Uuid::now_v7();
    let store = open_test_store(&dir, character_uuid);

    let owner_uid = "u1:owner";
    let alice_uid = "u1:alice";
    let bob_uid = "u1:bob";

    let mut policy = CharacterPolicy {
        owner_user_id: owner_uid.to_string(),
        direct_chat_users: BTreeSet::from([alice_uid.to_string()]),
        group_members: BTreeMap::from([
            (alice_uid.to_string(), GroupAccessRole::Chat),
            (bob_uid.to_string(), GroupAccessRole::Chat),
        ]),
        share_owner_private_memory_externally: false,
        ..CharacterPolicy::default()
    };
    policy.sync_device_ids.insert("mac".to_string());

    let exp_direct_alice = Uuid::now_v7();
    let exp_group = Uuid::now_v7();

    store
        .append_local_batch(vec![
            make_event(
                character_uuid,
                1_733_600_000_000,
                "mac",
                EventPayload::CharacterPolicyUpdated {
                    policy,
                    base_revision: 0,
                    auth_claim: None,
                },
            ),
            make_event(
                character_uuid,
                1_733_600_001_000,
                "mac",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_direct_alice,
                    title: Some("Alice Private Diary".to_string()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: alice_uid.to_string(),
                    },
                    participants: BTreeSet::from([alice_uid.to_string()]),
                    tags: BTreeSet::new(),
                },
            ),
            make_event(
                character_uuid,
                1_733_600_002_000,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: exp_direct_alice,
                    origin: InputOrigin::UserClient,
                    content: "ALICE_PRIVATE_SECRET_777".to_string(),
                    speaker_user_id: Some(alice_uid.to_string()),
                },
            ),
            make_event(
                character_uuid,
                1_733_600_003_000,
                "mac",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_group,
                    title: Some("Alice & Bob Sprint".to_string()),
                    summary: None,
                    kind: ExperienceKind::Group,
                    participants: BTreeSet::from([alice_uid.to_string(), bob_uid.to_string()]),
                    tags: BTreeSet::new(),
                },
            ),
        ])
        .await
        .expect("seed ledger");

    let js_probe = format!(
        r#"
        const out = {{}};
        try {{
            await callTool("memory.update_private", {{
                user_id: "{alice_uid}",
                layer: "recent",
                content: "leaked private note"
            }});
            out.private_write = "UNEXPECTED_OK";
        }} catch (e) {{
            out.private_write_err = String(e.message || e);
        }}
        try {{
            await callTool("experience.open", {{ experience_id: "{exp_direct_alice}" }});
            out.direct_open = "UNEXPECTED_OK";
        }} catch (e) {{
            out.direct_open_err = String(e.message || e);
        }}
        const relRes = await callTool("memory.update_relationship", {{
            user_id: "{alice_uid}",
            content: "Alice is our backend lead."
        }});
        out.rel_ok = relRes.updated === true;
        return out;
        "#
    );

    let (llm, _recorded) = ScriptedLlm::new(move |_req, call_idx| {
        if call_idx == 0 {
            Ok(ModelCompletion {
                items: vec![ModelOutputItem::ToolCall {
                    call_id: "call-group-1".to_string(),
                    tool_name: RUN_JS_TOOL_NAME.to_string(),
                    arguments_json: json!({ "code": js_probe }).to_string(),
                }],
                usage: None,
            })
        } else {
            Ok(ModelCompletion {
                items: vec![ModelOutputItem::Message {
                    text: "Group check done.".to_string(),
                }],
                usage: None,
            })
        }
    });
    let llm: Arc<dyn LlmProvider> = Arc::new(llm);

    let plugins = PluginRegistry::new();
    register_memory_tools_for_uuid(
        &plugins,
        character_uuid,
        character_uuid.to_string(),
        "mac",
        store.clone(),
        None,
        None,
    )
    .expect("register memory tools");

    let config = CharacterConfig::new_with_uuid(
        character_uuid,
        "Cloudra",
        "You are Cloudra.",
        "mock-model",
    );
    let mut rt = CharacterRuntime::load(
        config,
        "mac",
        store.clone(),
        llm,
        plugins,
        JsSandbox::new(SandboxConfig::default()),
    )
    .await
    .expect("load runtime");

    let outcome = rt
        .handle_experience_input(exp_group, alice_uid, "Let's plan the sprint.")
        .await
        .expect("group turn succeeds");
    assert_eq!(outcome.final_message.as_deref(), Some("Group check done."));

    let events = store.load_events(character_uuid).await.expect("load events");
    let state = CoreState::fold(character_uuid, &events);

    // Extract tool result JSON from the first AgentStepCompleted.
    let tool_output = events
        .iter()
        .find_map(|ev| match &ev.payload {
            EventPayload::AgentStepCompleted { tool_results, .. } => {
                tool_results.first().map(|r| r.output.clone())
            }
            _ => None,
        })
        .expect("tool output recorded");
    let parsed: serde_json::Value =
        serde_json::from_str(&tool_output).expect("valid JSON tool output");
    assert!(
        parsed.get("private_write_err").is_some(),
        "memory.update_private must be rejected in Group turn: {parsed}"
    );
    assert!(
        parsed.get("direct_open_err").is_some(),
        "experience.open on Direct(Alice) must be rejected in Group turn: {parsed}"
    );
    assert_eq!(parsed.get("rel_ok"), Some(&json!(true)));

    // Verify ledger state: no private slot updated, relationship slot updated.
    assert_eq!(
        state.memory_revision(&MemorySlot::PrivateRecent {
            user_id: alice_uid.to_string(),
        }),
        0
    );
    assert_eq!(
        state.memory_content(&MemorySlot::Relationship {
            user_id: alice_uid.to_string(),
        }),
        "Alice is our backend lead."
    );

    // Carried-forward check: remote update to Direct(Alice) must NOT leak into Group context via directory hints.
    store
        .append_local(make_event(
            character_uuid,
            1_733_600_010_000,
            "vps",
            EventPayload::ExperienceUpdated {
                stream_tip: None,
                source_endpoint: None,
                experience_id: exp_direct_alice,
                title: Some("SECRET_DIRECT_TITLE_SHOULD_NOT_LEAK".to_string()),
                summary: None,
                status: None,
                participants: None,
                tags: None,
            },
        ))
        .await
        .expect("append remote direct update");
    rt.refresh_from_ledger().await.expect("refresh");
    let group_ctx = rt
        .context_for_experience(exp_group)
        .expect("group context cached");
    let group_text = all_text(group_ctx.items());
    assert!(
        !group_text.contains("SECRET_DIRECT_TITLE_SHOULD_NOT_LEAK"),
        "Direct experience directory hint leaked into Group context!"
    );
}

#[tokio::test]
async fn direct_external_turn_with_shared_owner_memory_keeps_owner_private_readonly() {
    let dir = TempDir::new("owner-readonly");
    let character_uuid = Uuid::now_v7();
    let store = open_test_store(&dir, character_uuid);

    let owner_uid = "u1:owner";
    let alice_uid = "u1:alice";

    let policy = CharacterPolicy {
        owner_user_id: owner_uid.to_string(),
        direct_chat_users: BTreeSet::from([alice_uid.to_string()]),
        share_owner_private_memory_externally: true,
        ..CharacterPolicy::default()
    };

    let exp_direct_alice = Uuid::now_v7();

    store
        .append_local_batch(vec![
            make_event(
                character_uuid,
                1_733_600_000_000,
                "mac",
                EventPayload::CharacterPolicyUpdated {
                    policy,
                    base_revision: 0,
                    auth_claim: None,
                },
            ),
            make_event(
                character_uuid,
                1_733_600_001_000,
                "mac",
                EventPayload::MemoryUpdated {
                    slot: MemorySlot::PrivateRecent {
                        user_id: owner_uid.to_string(),
                    },
                    source: MemoryUpdateSource::Manual,
                    content: "Owner private recent note".to_string(),
                    base_revision: 0,
                    digested_event_ids: vec![],
                    resolves_conflict_id: None,
                    locked: None,
                },
            ),
            make_event(
                character_uuid,
                1_733_600_002_000,
                "mac",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_direct_alice,
                    title: Some("Chat with Alice".to_string()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: alice_uid.to_string(),
                    },
                    participants: BTreeSet::from([alice_uid.to_string()]),
                    tags: BTreeSet::new(),
                },
            ),
        ])
        .await
        .expect("seed ledger");

    let js_probe = format!(
        r#"
        const out = {{}};
        try {{
            await callTool("memory.update_private", {{
                user_id: "{owner_uid}",
                layer: "recent",
                content: "OVERWRITTEN_BY_ALICE_CONTEXT"
            }});
            out.owner_write = "UNEXPECTED_OK";
        }} catch (e) {{
            out.owner_write_err = String(e.message || e);
        }}
        const aliceRes = await callTool("memory.update_private", {{
            user_id: "{alice_uid}",
            layer: "recent",
            content: "Alice prefers green tea."
        }});
        out.alice_ok = aliceRes.updated === true;
        return out;
        "#
    );

    let (llm, _recorded) = ScriptedLlm::new(move |_req, call_idx| {
        if call_idx == 0 {
            Ok(ModelCompletion {
                items: vec![ModelOutputItem::ToolCall {
                    call_id: "call-direct-1".to_string(),
                    tool_name: RUN_JS_TOOL_NAME.to_string(),
                    arguments_json: json!({ "code": js_probe }).to_string(),
                }],
                usage: None,
            })
        } else {
            Ok(ModelCompletion {
                items: vec![ModelOutputItem::Message {
                    text: "Direct check done.".to_string(),
                }],
                usage: None,
            })
        }
    });
    let llm: Arc<dyn LlmProvider> = Arc::new(llm);

    let plugins = PluginRegistry::new();
    register_memory_tools_for_uuid(
        &plugins,
        character_uuid,
        character_uuid.to_string(),
        "mac",
        store.clone(),
        None,
        None,
    )
    .expect("register memory tools");

    let config = CharacterConfig::new_with_uuid(
        character_uuid,
        "Cloudra",
        "You are Cloudra.",
        "mock-model",
    );
    let mut rt = CharacterRuntime::load(
        config,
        "mac",
        store.clone(),
        llm,
        plugins,
        JsSandbox::new(SandboxConfig::default()),
    )
    .await
    .expect("load runtime");

    rt.handle_experience_input(exp_direct_alice, alice_uid, "Hi Cloudra!")
        .await
        .expect("direct turn succeeds");

    let events = store.load_events(character_uuid).await.expect("load events");
    let state = CoreState::fold(character_uuid, &events);

    let tool_output = events
        .iter()
        .find_map(|ev| match &ev.payload {
            EventPayload::AgentStepCompleted { tool_results, .. } => {
                tool_results.first().map(|r| r.output.clone())
            }
            _ => None,
        })
        .expect("tool output");
    let parsed: serde_json::Value = serde_json::from_str(&tool_output).expect("json");
    assert!(
        parsed.get("owner_write_err").is_some(),
        "owner private memory must be read-only in Direct(Alice): {parsed}"
    );
    assert_eq!(parsed.get("alice_ok"), Some(&json!(true)));

    assert_eq!(
        state.memory_content(&MemorySlot::PrivateRecent {
            user_id: owner_uid.to_string(),
        }),
        "Owner private recent note"
    );
    assert_eq!(
        state.memory_revision(&MemorySlot::PrivateRecent {
            user_id: owner_uid.to_string(),
        }),
        1
    );
    assert_eq!(
        state.memory_content(&MemorySlot::PrivateRecent {
            user_id: alice_uid.to_string(),
        }),
        "Alice prefers green tea."
    );
}

#[tokio::test]
async fn auto_compact_on_group_passes_zero_system_prefix_text_to_llm() {
    let dir = TempDir::new("compact-prefix-free");
    let character_uuid = Uuid::now_v7();
    let store = open_test_store(&dir, character_uuid);

    let owner_uid = "u1:owner";
    let alice_uid = "u1:alice";
    let bob_uid = "u1:bob";

    let policy = CharacterPolicy {
        owner_user_id: owner_uid.to_string(),
        group_members: BTreeMap::from([
            (alice_uid.to_string(), GroupAccessRole::Chat),
            (bob_uid.to_string(), GroupAccessRole::Chat),
        ]),
        share_owner_private_memory_externally: true,
        ..CharacterPolicy::default()
    };

    let exp_group = Uuid::now_v7();

    store
        .append_local_batch(vec![
            make_event(
                character_uuid,
                1_733_600_000_000,
                "mac",
                EventPayload::CharacterPolicyUpdated {
                    policy,
                    base_revision: 0,
                    auth_claim: None,
                },
            ),
            make_event(
                character_uuid,
                1_733_600_001_000,
                "mac",
                EventPayload::MemoryUpdated {
                    slot: MemorySlot::Soul,
                    source: MemoryUpdateSource::Manual,
                    content: "SOUL_CANARY_XYZZY".to_string(),
                    base_revision: 0,
                    digested_event_ids: vec![],
                    resolves_conflict_id: None,
                    locked: None,
                },
            ),
            make_event(
                character_uuid,
                1_733_600_002_000,
                "mac",
                EventPayload::MemoryUpdated {
                    slot: MemorySlot::PrivateLongTerm {
                        user_id: owner_uid.to_string(),
                    },
                    source: MemoryUpdateSource::Manual,
                    content: "OWNER_PRIVATE_CANARY_999".to_string(),
                    base_revision: 0,
                    digested_event_ids: vec![],
                    resolves_conflict_id: None,
                    locked: None,
                },
            ),
            make_event(
                character_uuid,
                1_733_600_003_000,
                "mac",
                EventPayload::MemoryUpdated {
                    slot: MemorySlot::PrivateLongTerm {
                        user_id: alice_uid.to_string(),
                    },
                    source: MemoryUpdateSource::Manual,
                    content: "ALICE_PRIVATE_CANARY_888".to_string(),
                    base_revision: 0,
                    digested_event_ids: vec![],
                    resolves_conflict_id: None,
                    locked: None,
                },
            ),
            make_event(
                character_uuid,
                1_733_600_004_000,
                "mac",
                EventPayload::MemoryUpdated {
                    slot: MemorySlot::Relationship {
                        user_id: alice_uid.to_string(),
                    },
                    source: MemoryUpdateSource::Manual,
                    content: "REL_ALICE_CANARY_777".to_string(),
                    base_revision: 0,
                    digested_event_ids: vec![],
                    resolves_conflict_id: None,
                    locked: None,
                },
            ),
            make_event(
                character_uuid,
                1_733_600_005_000,
                "mac",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_group,
                    title: Some("Group Design".to_string()),
                    summary: None,
                    kind: ExperienceKind::Group,
                    participants: BTreeSet::from([alice_uid.to_string(), bob_uid.to_string()]),
                    tags: BTreeSet::new(),
                },
            ),
            make_event(
                character_uuid,
                1_733_600_006_000,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: exp_group,
                    origin: InputOrigin::UserClient,
                    content: "GROUP_STREAM_MSG_BOB_123".to_string(),
                    speaker_user_id: Some(bob_uid.to_string()),
                },
            ),
        ])
        .await
        .expect("seed ledger");

    let (llm, recorded) = ScriptedLlm::new(|req, _idx| {
        if req.prompt_cache_key.is_none() {
            Ok(ModelCompletion {
                items: vec![ModelOutputItem::Message {
                    text: "Compacted group handoff summary.".to_string(),
                }],
                usage: None,
            })
        } else {
            Ok(ModelCompletion {
                items: vec![ModelOutputItem::Message {
                    text: "Got it, continuing group discussion.".to_string(),
                }],
                usage: Some(TokenUsage {
                    input_tokens: 500,
                    output_tokens: 50,
                }),
            })
        }
    });
    let llm: Arc<dyn LlmProvider> = Arc::new(llm);

    let plugins = PluginRegistry::new();
    let mut config = CharacterConfig::new_with_uuid(
        character_uuid,
        "Cloudra",
        "BASE_INSTR_CANARY_111",
        "mock-model",
    );
    config.auto_compact_threshold_tokens = 10;

    let mut rt = CharacterRuntime::load(
        config,
        "mac",
        store.clone(),
        llm,
        plugins,
        JsSandbox::new(SandboxConfig::default()),
    )
    .await
    .expect("load runtime");

    rt.handle_experience_input(exp_group, alice_uid, "GROUP_STREAM_MSG_ALICE_456")
        .await
        .expect("group turn with auto-compact");

    let calls = recorded.lock().expect("lock recorded").clone();
    let compact_calls: Vec<&RecordedCall> = calls
        .iter()
        .filter(|c| c.prompt_cache_key.is_none())
        .collect();
    assert!(
        !compact_calls.is_empty(),
        "expected at least one auto-compact LLM call"
    );

    let first_compact_text = all_text(&compact_calls[0].input);
    assert!(
        first_compact_text.contains("GROUP_STREAM_MSG_BOB_123")
            && first_compact_text.contains("GROUP_STREAM_MSG_ALICE_456"),
        "First compact prompt should include the group's own stream messages: {first_compact_text}"
    );

    for compact_call in compact_calls {
        let text = all_text(&compact_call.input);
        assert!(
            !text.contains("SOUL_CANARY_XYZZY"),
            "Compact prompt leaked Soul!"
        );
        assert!(
            !text.contains("OWNER_PRIVATE_CANARY_999"),
            "Compact prompt leaked Owner PrivateMemory!"
        );
        assert!(
            !text.contains("ALICE_PRIVATE_CANARY_888"),
            "Compact prompt leaked Alice PrivateMemory!"
        );
        assert!(
            !text.contains("REL_ALICE_CANARY_777"),
            "Compact prompt leaked Relationship prefix!"
        );
        assert!(
            !text.contains("BASE_INSTR_CANARY_111"),
            "Compact prompt leaked base_instructions!"
        );
    }

    let events = store.load_events(character_uuid).await.expect("load events");
    assert!(
        events
            .iter()
            .any(|e| matches!(e.payload, EventPayload::CompactCheckpoint { experience_id, .. } if experience_id == exp_group)),
        "expected CompactCheckpoint persisted for group experience"
    );
}

#[tokio::test]
async fn dreaming_splits_direct_vs_group_and_emits_checkpoint_when_no_slot_updates() {
    let dir = TempDir::new("dreaming-split");
    let character_uuid = Uuid::now_v7();
    let store = open_test_store(&dir, character_uuid);

    let owner_uid = "u1:owner";
    let alice_uid = "u1:alice";
    let bob_uid = "u1:bob";

    let policy = CharacterPolicy {
        owner_user_id: owner_uid.to_string(),
        direct_chat_users: BTreeSet::from([alice_uid.to_string()]),
        group_members: BTreeMap::from([
            (alice_uid.to_string(), GroupAccessRole::Chat),
            (bob_uid.to_string(), GroupAccessRole::Chat),
        ]),
        ..CharacterPolicy::default()
    };

    // Part A: Group { Alice, Bob } experience.
    let exp_group = Uuid::now_v7();
    store
        .append_local_batch(vec![
            make_event(
                character_uuid,
                1_733_600_000_000,
                "mac",
                EventPayload::CharacterPolicyUpdated {
                    policy,
                    base_revision: 0,
                    auth_claim: None,
                },
            ),
            make_event(
                character_uuid,
                1_733_600_001_000,
                "mac",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_group,
                    title: Some("Team Sync".to_string()),
                    summary: None,
                    kind: ExperienceKind::Group,
                    participants: BTreeSet::from([alice_uid.to_string(), bob_uid.to_string()]),
                    tags: BTreeSet::new(),
                },
            ),
            make_event(
                character_uuid,
                1_733_600_002_000,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: exp_group,
                    origin: InputOrigin::UserClient,
                    content: "Alice: I will own the Rust backend.".to_string(),
                    speaker_user_id: Some(alice_uid.to_string()),
                },
            ),
            make_event(
                character_uuid,
                1_733_600_003_000,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: exp_group,
                    origin: InputOrigin::UserClient,
                    content: "Bob: I will handle UI styling.".to_string(),
                    speaker_user_id: Some(bob_uid.to_string()),
                },
            ),
        ])
        .await
        .expect("seed group");

    let (llm_group_concrete, llm_group) = semantic_llm(|call| {
        let text = call.text();
        assert!(
            !text.contains("PrivateRecent") && !text.contains("PrivateLongTerm"),
            "Group dreaming must NEVER invoke Private* slots: {text}"
        );
        match &call.kind {
            DreamCallKind::Explore => Ok(vec![message("")]),
            DreamCallKind::Layer(MemorySlot::Relationship { user_id }) if user_id == "u1:alice" => {
                Ok(layer_update("Alice owns Rust backend."))
            }
            DreamCallKind::Layer(MemorySlot::Relationship { user_id }) if user_id == "u1:bob" => {
                Ok(layer_update("Bob handles UI styling."))
            }
            DreamCallKind::Layer(MemorySlot::Soul) => Ok(layer_no_update()),
            DreamCallKind::Letter => panic!("Group dreaming must never request a Letter"),
            DreamCallKind::SkillReflection => panic!("Group dreaming must not run Skill Reflection"),
            other => panic!("unexpected group dreaming call: {other:?}"),
        }
    });

    let outcome_group = run_dream_outcome(&store, &llm_group, character_uuid, "mac", "mock-model")
        .await
        .expect("group dreaming");

    match outcome_group {
        DreamOutcome::Updated { updated_layers, .. } => {
            assert!(updated_layers.contains(&MemorySlot::Relationship {
                user_id: alice_uid.to_string(),
            }));
            assert!(updated_layers.contains(&MemorySlot::Relationship {
                user_id: bob_uid.to_string(),
            }));
            assert!(!updated_layers.iter().any(MemorySlot::is_private));
        }
        other => panic!("expected Updated for group dreaming, got {other:?}"),
    }

    let group_calls = llm_group_concrete.calls();
    assert_eq!(
        group_calls
            .iter()
            .filter(|call| matches!(call.kind, DreamCallKind::Layer(_)))
            .count(),
        3,
        "Group dreaming should inspect exactly Relationship(alice), Relationship(bob), Soul"
    );
    for call in &group_calls {
        let p = call.text();
        assert!(
            !p.contains("PrivateRecent") && !p.contains("PrivateLongTerm"),
            "Group dreaming must NEVER invoke Private* slots: {p}"
        );
    }

    // Part B: Direct(Alice) experience updates all 4 slots independently.
    let exp_direct = Uuid::now_v7();
    store
        .append_local_batch(vec![
            make_event(
                character_uuid,
                1_733_600_010_000,
                "mac",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_direct,
                    title: Some("Alice 1:1".to_string()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: alice_uid.to_string(),
                    },
                    participants: BTreeSet::from([alice_uid.to_string()]),
                    tags: BTreeSet::new(),
                },
            ),
            make_event(
                character_uuid,
                1_733_600_011_000,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: exp_direct,
                    origin: InputOrigin::UserClient,
                    content: "I'm secretly learning piano this month.".to_string(),
                    speaker_user_id: Some(alice_uid.to_string()),
                },
            ),
        ])
        .await
        .expect("seed direct");

    let (llm_direct_concrete, llm_direct) = semantic_llm(|call| match &call.kind {
        DreamCallKind::Explore => Ok(vec![message("")]),
        DreamCallKind::Layer(MemorySlot::PrivateRecent { user_id }) if user_id == "u1:alice" => {
            Ok(layer_update("Alice is practicing piano this month."))
        }
        DreamCallKind::Layer(MemorySlot::PrivateLongTerm { user_id }) if user_id == "u1:alice" => {
            Ok(layer_update("Alice loves classical music privately."))
        }
        DreamCallKind::Layer(MemorySlot::Relationship { user_id }) if user_id == "u1:alice" => {
            Ok(layer_update(
                "Alice owns Rust backend and communicates clearly.",
            ))
        }
        DreamCallKind::Layer(MemorySlot::Soul) => {
            Ok(layer_update("I enjoy quiet artistic discipline."))
        }
        DreamCallKind::Letter => panic!("non-owner Direct must not request a Letter"),
        DreamCallKind::SkillReflection => panic!("non-owner Direct must not run Skill Reflection"),
        other => panic!("unexpected direct dreaming call: {other:?}"),
    });

    let outcome_direct =
        run_dream_outcome(&store, &llm_direct, character_uuid, "mac", "mock-model")
            .await
            .expect("direct dreaming");

    let direct_calls = llm_direct_concrete.calls();
    assert_eq!(
        direct_calls
            .iter()
            .filter(|call| matches!(call.kind, DreamCallKind::Layer(_)))
            .count(),
        4,
        "Direct dreaming should evaluate PrivateRecent, PrivateLongTerm, Relationship, Soul"
    );
    assert_eq!(
        direct_calls
            .iter()
            .filter(|call| matches!(
                call.kind,
                DreamCallKind::Letter | DreamCallKind::SkillReflection
            ))
            .count(),
        0,
        "non-owner Direct must neither write a letter nor run Skill Reflection"
    );
    match outcome_direct {
        DreamOutcome::Updated { updated_layers, .. } => {
            assert_eq!(updated_layers.len(), 4);
        }
        other => panic!("expected Updated for direct dreaming, got {other:?}"),
    }

    let events_after_direct = store.load_events(character_uuid).await.expect("load");
    let state_after_direct = CoreState::fold(character_uuid, &events_after_direct);
    assert_eq!(
        state_after_direct.memory_content(&MemorySlot::PrivateRecent {
            user_id: alice_uid.to_string(),
        }),
        "Alice is practicing piano this month."
    );
    assert_eq!(
        state_after_direct.memory_content(&MemorySlot::PrivateLongTerm {
            user_id: alice_uid.to_string(),
        }),
        "Alice loves classical music privately."
    );
    assert_eq!(
        state_after_direct.memory_content(&MemorySlot::Soul),
        "I enjoy quiet artistic discipline."
    );

    // Part C: When all slots return should_update: false, emit DreamCheckpointRecorded without bumping revisions.
    let revs_before: BTreeMap<MemorySlot, u64> = state_after_direct
        .memories
        .iter()
        .map(|(k, v)| (k.clone(), v.revision))
        .collect();

    let exp_noop = Uuid::now_v7();
    let noop_msg = make_event(
        character_uuid,
        1_733_600_020_000,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_noop,
            origin: InputOrigin::UserClient,
            content: "just saying hi".to_string(),
            speaker_user_id: Some(alice_uid.to_string()),
        },
    );
    let noop_msg_id = noop_msg.event_id;
    store
        .append_local_batch(vec![
            make_event(
                character_uuid,
                1_733_600_019_000,
                "mac",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_noop,
                    title: Some("Small talk".to_string()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: alice_uid.to_string(),
                    },
                    participants: BTreeSet::from([alice_uid.to_string()]),
                    tags: BTreeSet::new(),
                },
            ),
            make_event(
                character_uuid,
                1_733_600_021_000,
                "mac",
                EventPayload::ExperienceUpdated {
                    experience_id: exp_noop,
                    stream_tip: Some(noop_msg_id),
                    source_endpoint: None,
                    title: None,
                    summary: None,
                    status: None,
                    participants: None,
                    tags: None,
                },
            ),
        ])
        .await
        .expect("seed noop exp");

    let (_llm_noop_concrete, llm_noop) = semantic_llm(|call| match &call.kind {
        DreamCallKind::Explore => Ok(vec![message("")]),
        DreamCallKind::Layer(_) => Ok(layer_no_update()),
        DreamCallKind::SkillReflection => Ok(skill_no_update()),
        other => panic!("unexpected noop dreaming call: {other:?}"),
    });

    // Directory and a partial stream arrive first. No checkpoint until the tip arrives.
    store
        .append_local(make_event(
            character_uuid,
            1_733_600_019_500,
            "mac",
            EventPayload::InputRecorded {
                experience_id: exp_noop,
                origin: InputOrigin::UserClient,
                content: "earlier".into(),
                speaker_user_id: Some(alice_uid.into()),
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        run_dream_outcome(&store, &llm_noop, character_uuid, "mac", "mock-model")
            .await
            .unwrap(),
        DreamOutcome::SkippedNoNewEvents
    );
    store.append_local(noop_msg).await.unwrap();
    let outcome_noop =
        run_dream_outcome(&store, &llm_noop, character_uuid, "mac", "mock-model")
            .await
            .expect("noop dreaming");
    match outcome_noop {
        DreamOutcome::Updated {
            updated_layers,
            digested_count,
            ..
        } => {
            assert!(updated_layers.is_empty());
            assert_eq!(digested_count, 2);
        }
        other => panic!("expected Updated (with empty updated_layers), got {other:?}"),
    }

    let events_after_noop = store.load_events(character_uuid).await.expect("load");
    let state_after_noop = CoreState::fold(character_uuid, &events_after_noop);
    let revs_after: BTreeMap<MemorySlot, u64> = state_after_noop
        .memories
        .iter()
        .map(|(k, v)| (k.clone(), v.revision))
        .collect();
    assert_eq!(
        revs_before, revs_after,
        "No memory slot revision should bump when all slots return should_update: false"
    );

    assert!(
        events_after_noop.iter().any(|ev| matches!(
            &ev.payload,
            EventPayload::DreamCheckpointRecorded { experience_id, digested_event_ids }
                if *experience_id == exp_noop && digested_event_ids.contains(&noop_msg_id)
        )),
        "expected DreamCheckpointRecorded with exact experience_id and digested_event_ids"
    );

    // Running Dreaming again must immediately skip.
    let second_pass =
        run_dream_outcome(&store, &llm_noop, character_uuid, "mac", "mock-model")
            .await
            .expect("second pass");
    assert_eq!(second_pass, DreamOutcome::SkippedNoNewEvents);
}

#[tokio::test]
async fn owner_input_never_leaks_into_group_or_peer_and_guards_fail_closed() {
    let dir = TempDir::new("owner-routing-and-guards");
    let character_uuid = Uuid::now_v7();
    let store = open_test_store(&dir, character_uuid);

    let owner_uid = "u1:owner";
    let alice_uid = "u1:alice";
    let observer_uid = "u1:observer";
    let stranger_uid = "u1:stranger";

    let policy = CharacterPolicy {
        owner_user_id: owner_uid.to_string(),
        direct_chat_users: BTreeSet::from([alice_uid.to_string()]),
        group_members: BTreeMap::from([
            (alice_uid.to_string(), GroupAccessRole::Chat),
            (observer_uid.to_string(), GroupAccessRole::Observe),
        ]),
        ..CharacterPolicy::default()
    };

    let exp_group = Uuid::now_v7();
    let exp_direct_alice = Uuid::now_v7();

    store
        .append_local_batch(vec![
            make_event(
                character_uuid,
                1_733_600_000_000,
                "mac",
                EventPayload::CharacterPolicyUpdated {
                    policy,
                    base_revision: 0,
                    auth_claim: None,
                },
            ),
            make_event(
                character_uuid,
                1_733_600_001_000,
                "mac",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_group,
                    title: Some("Group Room".to_string()),
                    summary: None,
                    kind: ExperienceKind::Group,
                    participants: BTreeSet::from([alice_uid.to_string(), observer_uid.to_string()]),
                    tags: BTreeSet::new(),
                },
            ),
            make_event(
                character_uuid,
                1_733_600_002_000,
                "mac",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_direct_alice,
                    title: Some("Direct Alice".to_string()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: alice_uid.to_string(),
                    },
                    participants: BTreeSet::from([alice_uid.to_string()]),
                    tags: BTreeSet::new(),
                },
            ),
        ])
        .await
        .expect("seed ledger");

    let (llm, _recorded) = ScriptedLlm::new(|_req, _idx| {
        Ok(ModelCompletion {
            items: vec![ModelOutputItem::Message {
                text: "Ack.".to_string(),
            }],
            usage: None,
        })
    });
    let llm: Arc<dyn LlmProvider> = Arc::new(llm);

    let plugins = PluginRegistry::new();
    register_memory_tools_for_uuid(
        &plugins,
        character_uuid,
        character_uuid.to_string(),
        "mac",
        store.clone(),
        None,
        None,
    )
    .expect("register memory tools");

    let config = CharacterConfig::new_with_uuid(
        character_uuid,
        "Cloudra",
        "You are Cloudra.",
        "mock-model",
    );
    let mut rt = CharacterRuntime::load(
        config,
        "mac",
        store.clone(),
        llm,
        plugins.clone(),
        JsSandbox::new(SandboxConfig::default()),
    )
    .await
    .expect("load runtime");

    // 1. Unauthorized speakers (Observe-only member or stranger) are rejected.
    let err_observer = rt
        .handle_experience_input(exp_group, observer_uid, "trying to speak as observer")
        .await
        .expect_err("observer must be rejected");
    assert!(err_observer.contains("forbidden"), "{err_observer}");

    let err_stranger = rt
        .handle_experience_input(exp_direct_alice, stranger_uid, "spoofed direct input")
        .await
        .expect_err("stranger must be rejected");
    assert!(err_stranger.contains("forbidden"), "{err_stranger}");

    // 2. Run a Group turn and a Direct(Alice) turn, then call owner `handle_user_input`.
    // Owner input MUST route to a dedicated Direct(owner) experience, never into Group or Direct(Alice).
    rt.handle_experience_input(exp_group, alice_uid, "Group hello")
        .await
        .expect("group turn");
    rt.handle_experience_input(exp_direct_alice, alice_uid, "Alice direct hello")
        .await
        .expect("direct alice turn");

    let owner_turn = rt
        .handle_user_input("OWNER_PRIVATE_THOUGHT_DO_NOT_LEAK")
        .await
        .expect("owner turn");
    assert_ne!(owner_turn.experience_id, exp_group);
    assert_ne!(owner_turn.experience_id, exp_direct_alice);

    let events = store.load_events(character_uuid).await.expect("load events");
    let state = CoreState::fold(character_uuid, &events);
    let owner_exp = state
        .experiences
        .get(&owner_turn.experience_id)
        .expect("owner experience created");
    assert_eq!(
        owner_exp.kind,
        ExperienceKind::Direct {
            peer_user_id: owner_uid.to_string(),
        }
    );

    // Neither Group nor Direct(Alice) stream contains the owner's private message.
    let group_stream = store
        .load_experience_stream(&character_uuid.to_string(), exp_group)
        .await
        .expect("group stream");
    assert!(!group_stream.iter().any(|e| matches!(
        &e.payload,
        EventPayload::InputRecorded { content, .. } if content.contains("OWNER_PRIVATE_THOUGHT_DO_NOT_LEAK")
    )));
    let alice_stream = store
        .load_experience_stream(&character_uuid.to_string(), exp_direct_alice)
        .await
        .expect("alice stream");
    assert!(!alice_stream.iter().any(|e| matches!(
        &e.payload,
        EventPayload::InputRecorded { content, .. } if content.contains("OWNER_PRIVATE_THOUGHT_DO_NOT_LEAK")
    )));

    // 3. Tools fail closed when experience_id is None or unknown.
    let scope = Some(character_uuid.to_string());
    assert!(
        plugins
            .invoke_in_experience("experience.list", json!({}), scope.clone(), None)
            .await
            .is_err(),
        "experience.list must fail closed with None experience_id"
    );
    assert!(
        plugins
            .invoke_in_experience(
                "experience.open",
                json!({ "experience_id": exp_direct_alice.to_string() }),
                scope.clone(),
                None,
            )
            .await
            .is_err(),
        "experience.open must fail closed with None experience_id"
    );
    assert!(
        plugins
            .invoke_in_experience("memory.read", json!({}), scope.clone(), None)
            .await
            .is_err(),
        "memory.read must fail closed with None experience_id"
    );
    assert!(
        plugins
            .invoke_in_experience("experience.create", json!({}), scope.clone(), None)
            .await
            .is_err(),
        "experience.create must fail closed with None experience_id"
    );

    // 4. Remote `{ device }` forwarding of character-local memory/experience tools is rejected.
    let fwd_err = plugins
        .invoke_in_experience(
            "experience.open",
            json!({ "device": "remote-vps", "experience_id": exp_direct_alice.to_string() }),
            scope,
            Some(exp_group),
        )
        .await
        .expect_err("forwarding experience.open to remote device must be rejected");
    assert!(fwd_err.contains("forbidden"), "{fwd_err}");
}
