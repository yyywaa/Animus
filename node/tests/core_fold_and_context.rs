use std::collections::BTreeSet;

use animus_node::core::{
    CharacterPolicy, CompactReference, CompactTrigger, ContextItem, ContextRole, CoreError,
    CoreState, EventEnvelope, EventPayload, ExperienceCategory, ExperienceKind, ExperienceStatus,
    InputOrigin, LocalContext, MemorySlot, MemoryUpdateSource, ModelOutputItem, SyncChannel,
    ToolCallResult,
};
use animus_node::runtime::CharacterConfig;
use uuid::Uuid;

fn char_uuid(character_id: &str) -> Uuid {
    CharacterConfig::new(character_id, character_id, "", "gpt-5").character_uuid
}

fn env(occurred_at: i64, device: &str, payload: EventPayload) -> EventEnvelope {
    env_for("cloudra", occurred_at, device, payload)
}

fn env_for(
    character_id: &str,
    occurred_at: i64,
    device: &str,
    payload: EventPayload,
) -> EventEnvelope {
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
fn agent_step_pairing_invariant_blocks_invalid_steps() {
    let exp_id = Uuid::now_v7();

    let missing_result = EventPayload::agent_step_completed(
        exp_id,
        "gpt-5",
        vec![
            ModelOutputItem::Reasoning {
                item_id: Some("rs_1".into()),
                summary: vec!["Need to inspect file".into()],
                encrypted_content: Some("enc_blob".into()),
            },
            ModelOutputItem::ToolCall {
                call_id: "call_1".into(),
                tool_name: "read_file".into(),
                arguments_json: r#"{"path":"AGENTS.md"}"#.into(),
            },
        ],
        vec![],
    );
    assert_eq!(
        missing_result,
        Err(CoreError::MissingToolResult("call_1".into()))
    );

    let extra_result = EventPayload::agent_step_completed(
        exp_id,
        "gpt-5",
        vec![ModelOutputItem::Message {
            text: "done".into(),
        }],
        vec![ToolCallResult {
            call_id: "call_ghost".into(),
            output: "oops".into(),
            is_error: false,
            attachments: Vec::new(),
        
            receipts: Vec::new(),
        }],
    );
    assert_eq!(
        extra_result,
        Err(CoreError::UnexpectedToolResult("call_ghost".into()))
    );

    let duplicate_call = EventPayload::agent_step_completed(
        exp_id,
        "gpt-5",
        vec![
            ModelOutputItem::ToolCall {
                call_id: "call_dup".into(),
                tool_name: "t1".into(),
                arguments_json: "{}".into(),
            },
            ModelOutputItem::ToolCall {
                call_id: "call_dup".into(),
                tool_name: "t2".into(),
                arguments_json: "{}".into(),
            },
        ],
        vec![ToolCallResult {
            call_id: "call_dup".into(),
            output: "ok".into(),
            is_error: false,
            attachments: Vec::new(),
        
            receipts: Vec::new(),
        }],
    );
    assert_eq!(
        duplicate_call,
        Err(CoreError::DuplicateToolCallId("call_dup".into()))
    );

    let valid = EventPayload::agent_step_completed(
        exp_id,
        "gpt-5",
        vec![
            ModelOutputItem::Reasoning {
                item_id: Some("rs_2".into()),
                summary: vec!["Checking status".into()],
                encrypted_content: Some("enc_2".into()),
            },
            ModelOutputItem::ToolCall {
                call_id: "call_ok".into(),
                tool_name: "experience.open".into(),
                arguments_json: r#"{"id":"e1"}"#.into(),
            },
        ],
        vec![ToolCallResult {
            call_id: "call_ok".into(),
            output: "loaded".into(),
            is_error: false,
            attachments: Vec::new(),
        
            receipts: Vec::new(),
        }],
    );
    assert!(valid.is_ok());
    assert_eq!(valid.unwrap().sync_channel(), SyncChannel::Stream);
}

#[test]
fn memory_layers_have_independent_revisions_and_conflict_resolution() {
    let slot_recent = MemorySlot::PrivateRecent {
        user_id: "owner".into(),
    };
    let slot_long = MemorySlot::PrivateLongTerm {
        user_id: "owner".into(),
    };
    let e_self = env(
        100,
        "mac",
        EventPayload::MemoryUpdated {
            slot: MemorySlot::Soul,
            source: MemoryUpdateSource::Manual,
            content: "I am Animus.".into(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    );
    let e_recent_1 = env(
        200,
        "vps",
        EventPayload::MemoryUpdated {
            slot: slot_recent.clone(),
            source: MemoryUpdateSource::Dreaming,
            content: "Learning Rust.".into(),
            base_revision: 0,
            digested_event_ids: vec![Uuid::now_v7()],
            locked: None,
            resolves_conflict_id: None,
        },
    );
    let rejected_id = Uuid::now_v7();
    let e_conflict = env(
        250,
        "mac",
        EventPayload::ConflictRecorded {
            slot: slot_recent.clone(),
            rejected_event_id: rejected_id,
            base_revision: 0,
            cloud_revision: 1,
            local_content: "Building Animus core.".into(),
        },
    );
    let stale_fix = env(
        260,
        "mac",
        EventPayload::MemoryUpdated {
            slot: slot_recent.clone(),
            source: MemoryUpdateSource::ConflictFix,
            content: "stale attempt".into(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: Some(e_conflict.event_id),
        },
    );
    let valid_fix = env(
        300,
        "mac",
        EventPayload::MemoryUpdated {
            slot: slot_recent.clone(),
            source: MemoryUpdateSource::ConflictFix,
            content: "Learning Rust and building Animus core.".into(),
            base_revision: 1,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: Some(e_conflict.event_id),
        },
    );

    let state = CoreState::fold(
        char_uuid("cloudra"),
        [&e_self, &e_recent_1, &e_conflict, &stale_fix],
    );
    assert_eq!(state.memory(&MemorySlot::Soul).unwrap().revision, 1);
    assert_eq!(state.memory(&slot_long).map(|m| m.revision).unwrap_or(0), 0);
    assert_eq!(state.memory(&slot_recent).unwrap().revision, 1);
    assert_eq!(state.open_conflicts.len(), 1);
    assert!(state.open_conflicts.contains_key(&e_conflict.event_id));

    let resolved = state.apply(&valid_fix);
    assert_eq!(resolved.memory(&slot_recent).unwrap().revision, 2);
    assert_eq!(
        resolved.memory(&slot_recent).unwrap().content,
        "Learning Rust and building Animus core."
    );
    assert!(resolved.open_conflicts.is_empty());
}

#[test]
fn duplicate_delivery_is_idempotent_and_replay_matches_incremental_fold() {
    let slot_long = MemorySlot::PrivateLongTerm {
        user_id: "owner".into(),
    };
    let exp_id = Uuid::now_v7();
    let e1 = env(
        100,
        "mac",
        EventPayload::ExperienceCreated {
            category: animus_node::core::ExperienceCategory::Conversation,
            experience_id: exp_id,
            title: None,
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "owner".into(),
            },
            participants: BTreeSet::from(["owner".to_string()]),
            tags: BTreeSet::new(),
        },
    );
    let e2 = env(
        200,
        "mac",
        EventPayload::ExperienceUpdated {
            stream_tip: None,
            source_endpoint: None,
            experience_id: exp_id,
            title: Some("Design core events".into()),
            summary: None,
            status: None,
            participants: None,
            tags: None,
        },
    );
    let e3 = env(
        300,
        "pc",
        EventPayload::MemoryUpdated {
            slot: slot_long.clone(),
            source: MemoryUpdateSource::Dreaming,
            content: "Computational chemistry researcher.".into(),
            base_revision: 0,
            digested_event_ids: vec![e1.event_id],
            locked: None,
            resolves_conflict_id: None,
        },
    );

    let full = CoreState::fold(char_uuid("cloudra"), [&e1, &e2, &e3, &e2, &e3]);
    let incremental = CoreState::new(char_uuid("cloudra"))
        .apply(&e1)
        .apply(&e2)
        .apply(&e3)
        .apply(&e1);

    assert_eq!(full, incremental);
    assert_eq!(full.memory(&slot_long).unwrap().revision, 1);
    assert_eq!(full.resolve_target_experience(), Some(exp_id));

    // Closing the active experience makes resolve_target_experience return None.
    let e4 = env(
        400,
        "pc",
        EventPayload::ExperienceUpdated {
            stream_tip: None,
            source_endpoint: None,
            experience_id: exp_id,
            title: None,
            summary: None,
            status: Some(ExperienceStatus::Completed),
            participants: None,
            tags: None,
        },
    );
    let after_close = full.apply(&e4);
    assert_eq!(after_close.resolve_target_experience(), None);
}

#[test]
fn fold_builds_valid_append_only_responses_context_with_compact_references() {
    let exp_id = Uuid::now_v7();
    let e_self = env(
        10,
        "mac",
        EventPayload::MemoryUpdated {
            slot: MemorySlot::Soul,
            source: MemoryUpdateSource::Manual,
            content: "Calm, direct personal agent.".into(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    );
    let e_long = env(
        20,
        "mac",
        EventPayload::MemoryUpdated {
            slot: MemorySlot::PrivateLongTerm {
                user_id: "owner".into(),
            },
            source: MemoryUpdateSource::Manual,
            content: "Prefers minimal, principled systems.".into(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    );
    let e_recent = env(
        30,
        "mac",
        EventPayload::MemoryUpdated {
            slot: MemorySlot::PrivateRecent {
                user_id: "owner".into(),
            },
            source: MemoryUpdateSource::Dreaming,
            content: "Implementing Animus core in Rust.".into(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    );
    let e_exp = env(
        40,
        "mac",
        EventPayload::ExperienceCreated {
            category: animus_node::core::ExperienceCategory::Conversation,
            experience_id: exp_id,
            title: Some("Core event fold".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "owner".into(),
            },
            participants: BTreeSet::from(["owner".to_string()]),
            tags: BTreeSet::new(),
        },
    );
    let e_old_input = env(
        50,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
            content: "OLD_COVERED_MESSAGE_SHOULD_NOT_REPEAT".into(),
        },
    );
    let e_compact = env(
        60,
        "mac",
        EventPayload::CompactCheckpoint {
            experience_id: exp_id,
            trigger: CompactTrigger::ContextLimit,
            model: "gpt-5".into(),
            previous_checkpoint_id: None,
            covered_event_ids: vec![e_old_input.event_id],
            references: vec![
                CompactReference {
                    kind: "skill".into(),
                    target: "superpowers:tdd".into(),
                    note: Some("write failing test first".into()),
                },
                CompactReference {
                    kind: "file".into(),
                    target: "AGENTS.md".into(),
                    note: None,
                },
            ],
            summary: "Goal: implement core event model and fold.".into(),
        },
    );
    let e_new_input = env(
        70,
        "pc",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
            content: "Build the context from folded state.".into(),
        },
    );
    let e_step = env(
        80,
        "pc",
        EventPayload::agent_step_completed(
            exp_id,
            "gpt-5",
            vec![
                ModelOutputItem::Reasoning {
                    item_id: Some("rs_100".into()),
                    summary: vec!["Check experience stream".into()],
                    encrypted_content: Some("enc_payload_xyz".into()),
                },
                ModelOutputItem::ToolCall {
                    call_id: "call_100".into(),
                    tool_name: "experience.list".into(),
                    arguments_json: r#"{"limit":5}"#.into(),
                },
            ],
            vec![ToolCallResult {
                call_id: "call_100".into(),
                output: r#"["Core event fold"]"#.into(),
                is_error: false,
                attachments: Vec::new(),
            
                receipts: Vec::new(),
            }],
        )
        .expect("valid step"),
    );

    let all_events = [
        &e_self,
        &e_long,
        &e_recent,
        &e_exp,
        &e_old_input,
        &e_compact,
        &e_new_input,
        &e_step,
    ];
    let state = CoreState::fold(char_uuid("cloudra"), all_events);

    let mut ctx = LocalContext::build_for_experience(
        &state,
        "Follow Animus invariants.",
        exp_id,
        &CharacterPolicy::new("owner"),
        10,
        all_events,
    );

    // Verify wire JSON format, layer ordering, no covered message duplication, and no sync metadata leak.
    let wire_json = serde_json::to_string_pretty(ctx.items()).expect("serialize responses input");
    assert!(!wire_json.contains("OLD_COVERED_MESSAGE_SHOULD_NOT_REPEAT"));
    assert!(!wire_json.contains("base_revision"));
    assert!(!wire_json.contains("cloud_seq"));
    assert!(wire_json.contains("[prior_references]"));
    assert!(wire_json.contains("[skill] superpowers:tdd (write failing test first)"));
    assert!(wire_json.contains("[file] AGENTS.md"));
    assert!(wire_json.contains(r#""type": "reasoning""#));
    assert!(wire_json.contains(r#""encrypted_content": "enc_payload_xyz""#));
    assert!(wire_json.contains(r#""type": "function_call""#));
    assert!(wire_json.contains(r#""type": "function_call_output""#));

    // Verify 5-layer prefix ordering inside system message.
    match &ctx.items()[0] {
        ContextItem::Message {
            role: ContextRole::System,
            content,
        } => {
            let i_base = content.find("Follow Animus invariants.").unwrap();
            let i_soul = content.find("# Soul").unwrap();
            let i_long = content.find("# Private Long-Term Memory (owner)").unwrap();
            let i_recent = content.find("# Private Recent Memory (owner)").unwrap();
            assert!(i_base < i_soul && i_soul < i_long && i_long < i_recent);
        }
        other => panic!("expected system prefix message, got {other:?}"),
    }

    // Verify append-only Prefix Cache guarantee: appending guidance & directory hint never mutates prefix.
    let prefix_snapshot = ctx.items()[..ctx.prefix_len()].to_vec();
    let e_guidance = env(
        90,
        "pc",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::PostToolGuidance,
            speaker_user_id: None,
            content: "Proceed to answer concisely.".into(),
        },
    );
    ctx.append_event(&e_guidance);
    ctx.append_directory_hint(state.experiences.get(&exp_id).unwrap());

    assert_eq!(ctx.items()[..prefix_snapshot.len()], prefix_snapshot[..]);
    assert_eq!(ctx.items().len(), prefix_snapshot.len() + 2);
}

#[test]
fn character_isolation_prevents_cross_character_leakage_in_fold_and_context() {
    let exp_a = Uuid::now_v7();
    let exp_b = Uuid::now_v7();

    let a_mem = env_for(
        "alpha",
        10,
        "mac",
        EventPayload::MemoryUpdated {
            slot: MemorySlot::Soul,
            source: MemoryUpdateSource::Manual,
            content: "I am Alpha.".into(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    );
    let b_mem = env_for(
        "beta",
        11,
        "mac",
        EventPayload::MemoryUpdated {
            slot: MemorySlot::Soul,
            source: MemoryUpdateSource::Manual,
            content: "I am Beta.".into(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    );
    let a_exp = env_for(
        "alpha",
        20,
        "mac",
        EventPayload::ExperienceCreated {
            category: animus_node::core::ExperienceCategory::Conversation,
            experience_id: exp_a,
            title: Some("Alpha private".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "owner".into(),
            },
            participants: BTreeSet::from(["owner".to_string()]),
            tags: BTreeSet::new(),
        },
    );
    let b_exp = env_for(
        "beta",
        21,
        "mac",
        EventPayload::ExperienceCreated {
            category: animus_node::core::ExperienceCategory::Conversation,
            experience_id: exp_b,
            title: Some("Beta private".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "owner".into(),
            },
            participants: BTreeSet::from(["owner".to_string()]),
            tags: BTreeSet::new(),
        },
    );
    let b_msg = env_for(
        "beta",
        30,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_a, // even with matching exp_id, character_id mismatch must block it
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
            content: "BETA_SECRET".into(),
        },
    );

    let mixed = [&a_mem, &b_mem, &a_exp, &b_exp, &b_msg];
    let state_a = CoreState::fold(char_uuid("alpha"), mixed);
    assert_eq!(state_a.memory(&MemorySlot::Soul).unwrap().content, "I am Alpha.");
    assert!(state_a.experiences.contains_key(&exp_a));
    assert!(!state_a.experiences.contains_key(&exp_b));

    let mut ctx_a = LocalContext::build_for_experience(
        &state_a,
        "Base",
        exp_a,
        &CharacterPolicy::new("owner"),
        10,
        mixed,
    );
    ctx_a.append_event(&b_msg);
    let json_a = serde_json::to_string(ctx_a.items()).unwrap();
    assert!(!json_a.contains("Beta"));
    assert!(!json_a.contains("BETA_SECRET"));
}

#[test]
fn cross_channel_out_of_order_fold_preserves_stream_and_checkpoint() {
    let exp_id = Uuid::now_v7();

    let e_created = env(
        10,
        "mac",
        EventPayload::ExperienceCreated {
            category: animus_node::core::ExperienceCategory::Conversation,
            experience_id: exp_id,
            title: Some("Initial Title".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "owner".into(),
            },
            participants: BTreeSet::from(["owner".to_string()]),
            tags: BTreeSet::new(),
        },
    );
    let e_input = env(
        20,
        "pc",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
            content: "hello from pc".into(),
        },
    );
    let e_cp = env(
        30,
        "pc",
        EventPayload::CompactCheckpoint {
            experience_id: exp_id,
            previous_checkpoint_id: None,
            covered_event_ids: vec![e_input.event_id],
            summary: "Compacted summary".into(),
            references: vec![],
            trigger: CompactTrigger::ContextLimit,
            model: "gpt-5".into(),
        },
    );
    let e_updated = env(
        40,
        "pc",
        EventPayload::ExperienceUpdated {
            stream_tip: None,
            source_endpoint: None,
            experience_id: exp_id,
            title: Some("Renamed Title".into()),
            summary: None,
            status: None,
            participants: None,
            tags: None,
        },
    );

    // Simulate stream channel events syncing before pending ExperienceCreated.
    let out_of_order = [&e_input, &e_cp, &e_updated, &e_created];
    let state = CoreState::fold(char_uuid("cloudra"), out_of_order);

    let summary = state.experiences.get(&exp_id).expect("experience present");
    assert_eq!(summary.source_device_id, "mac");
    assert_eq!(summary.created_at, 10);
    assert_eq!(summary.last_active_device_id, "pc");
    assert_eq!(summary.last_active_at, 40);
    assert_eq!(summary.title.as_deref(), Some("Renamed Title"));
    assert_eq!(summary.latest_checkpoint_id, Some(e_cp.event_id));
    assert_eq!(
        state.latest_checkpoint(exp_id).map(|c| c.summary.as_str()),
        Some("Compacted summary")
    );
}

#[test]
fn tool_call_result_attachments_roundtrip_and_skip_inline_data_url() {
    use animus_node::core::{MediaAttachment, MediaKind};

    let result = ToolCallResult {
        call_id: "call_img".into(),
        output: r#"{"attached":true}"#.into(),
        is_error: false,
        attachments: vec![MediaAttachment {
            kind: MediaKind::Image,
            mime_type: "image/png".into(),
            bytes: 42,
            source_path: "/tmp/a.png".into(),
            source_device_id: Some("mac-1".into()),
            inline_data_url: Some("data:image/png;base64,AAAA".into()),
        }],
    
        receipts: Vec::new(),
    };

    let json = serde_json::to_string(&result).unwrap();
    assert!(!json.contains("data:image/png;base64,AAAA"));
    assert!(!json.contains("inline_data_url"));

    let restored: ToolCallResult = serde_json::from_str(&json).unwrap();
    assert_eq!(restored.attachments.len(), 1);
    assert_eq!(restored.attachments[0].kind, MediaKind::Image);
    assert_eq!(restored.attachments[0].mime_type, "image/png");
    assert_eq!(restored.attachments[0].bytes, 42);
    assert_eq!(restored.attachments[0].source_path, "/tmp/a.png");
    assert_eq!(
        restored.attachments[0].source_device_id.as_deref(),
        Some("mac-1")
    );
    assert_eq!(restored.attachments[0].inline_data_url, None);

    // Legacy JSON without `attachments` field must deserialize cleanly.
    let legacy: ToolCallResult =
        serde_json::from_str(r#"{"call_id":"c1","output":"ok","is_error":false}"#).unwrap();
    assert!(legacy.attachments.is_empty());
}

#[test]
fn function_call_output_renders_plain_string_without_attachments_and_parts_with_images() {
    use animus_node::core::{MediaAttachment, MediaKind};

    let exp_id = Uuid::now_v7();
    let e_created = env(
        10,
        "mac-1",
        EventPayload::ExperienceCreated {
            category: animus_node::core::ExperienceCategory::Conversation,
            experience_id: exp_id,
            title: Some("Multimodal".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "owner".into(),
            },
            participants: BTreeSet::from(["owner".to_string()]),
            tags: BTreeSet::new(),
        },
    );
    let step_plain = env(
        20,
        "mac-1",
        EventPayload::agent_step_completed(
            exp_id,
            "gpt-5",
            vec![ModelOutputItem::ToolCall {
                call_id: "call_plain".into(),
                tool_name: "run_js".into(),
                arguments_json: r#"{"code":"return 1"}"#.into(),
            }],
            vec![ToolCallResult {
                call_id: "call_plain".into(),
                output: "1".into(),
                is_error: false,
                attachments: Vec::new(),
            
                receipts: Vec::new(),
            }],
        )
        .unwrap(),
    );
    let step_img = env(
        30,
        "mac-1",
        EventPayload::agent_step_completed(
            exp_id,
            "gpt-5",
            vec![ModelOutputItem::ToolCall {
                call_id: "call_img".into(),
                tool_name: "run_js".into(),
                arguments_json: r#"{"code":"return await callTool('read', {path:'a.png'})"}"#.into(),
            }],
            vec![ToolCallResult {
                call_id: "call_img".into(),
                output: r#"{"attached":true}"#.into(),
                is_error: false,
                attachments: vec![
                    MediaAttachment {
                        kind: MediaKind::Image,
                        mime_type: "image/png".into(),
                        bytes: 8,
                        source_path: "/tmp/a.png".into(),
                        source_device_id: Some("mac-1".into()),
                        inline_data_url: Some("data:image/png;base64,AA==".into()),
                    },
                    MediaAttachment {
                        kind: MediaKind::Image,
                        mime_type: "image/jpeg".into(),
                        bytes: 16,
                        source_path: "/remote/b.jpg".into(),
                        source_device_id: Some("pc-2".into()),
                        inline_data_url: None,
                    },
                ],
            
                receipts: Vec::new(),
            }],
        )
        .unwrap(),
    );

    let all = [&e_created, &step_plain, &step_img];
    let state = CoreState::fold(char_uuid("cloudra"), all);
    let ctx = LocalContext::build_for_experience(
        &state,
        "Base",
        exp_id,
        &CharacterPolicy::new("owner"),
        10,
        all,
    );
    let wire = serde_json::to_value(ctx.items()).unwrap();
    let arr = wire.as_array().unwrap();

    let plain_out = arr
        .iter()
        .find(|v| v["type"] == "function_call_output" && v["call_id"] == "call_plain")
        .expect("plain function_call_output");
    assert_eq!(plain_out["output"].as_str(), Some("1"));

    let img_out = arr
        .iter()
        .find(|v| v["type"] == "function_call_output" && v["call_id"] == "call_img")
        .expect("image function_call_output");
    let parts = img_out["output"].as_array().expect("parts array");
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["type"], "input_text");
    let text = parts[0]["text"].as_str().unwrap();
    assert!(text.contains(r#"{"attached":true}"#));
    assert!(text.contains("[image_unavailable:"));
    assert!(text.contains("/remote/b.jpg"));
    assert!(text.contains("pc-2"));
    assert_eq!(parts[1]["type"], "input_image");
    assert_eq!(parts[1]["image_url"], "data:image/png;base64,AA==");
}

#[test]
fn local_context_estimate_tokens_scales_with_text_and_caps_base64_images() {
    use animus_node::core::{MediaAttachment, MediaKind};

    let exp_id = Uuid::now_v7();
    let e_created = env(
        10,
        "mac-1",
        EventPayload::ExperienceCreated {
            category: animus_node::core::ExperienceCategory::Conversation,
            experience_id: exp_id,
            title: Some("Estimate".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "owner".into(),
            },
            participants: BTreeSet::from(["owner".to_string()]),
            tags: BTreeSet::new(),
        },
    );
    let e_short = env(
        20,
        "mac-1",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
            content: "short".into(),
        },
    );
    let state = CoreState::fold(char_uuid("cloudra"), [&e_created, &e_short]);
    let ctx_short = LocalContext::build_for_experience(
        &state,
        "Base",
        exp_id,
        &CharacterPolicy::new("owner"),
        10,
        [&e_created, &e_short],
    );
    let base_tokens = ctx_short.estimate_tokens();

    let e_long = env(
        30,
        "mac-1",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
            content: "x".repeat(3_000),
        },
    );
    let mut ctx_long = ctx_short.clone();
    ctx_long.append_event(&e_long);
    assert!(
        ctx_long.estimate_tokens() >= base_tokens + 900,
        "long text should increase estimated tokens"
    );

    // Huge base64 image data URL must be counted with a fixed budget (~1000 tokens),
    // not raw base64 byte length (~100k tokens).
    let huge_b64 = format!("data:image/png;base64,{}", "A".repeat(300_000));
    let step_img = env(
        40,
        "mac-1",
        EventPayload::agent_step_completed(
            exp_id,
            "gpt-5",
            vec![ModelOutputItem::ToolCall {
                call_id: "c_img".into(),
                tool_name: "run_js".into(),
                arguments_json: r#"{"code":"return 1"}"#.into(),
            }],
            vec![ToolCallResult {
                call_id: "c_img".into(),
                output: "ok".into(),
                is_error: false,
                attachments: vec![MediaAttachment {
                    kind: MediaKind::Image,
                    mime_type: "image/png".into(),
                    bytes: 200_000,
                    source_path: "/tmp/big.png".into(),
                    source_device_id: Some("mac-1".into()),
                    inline_data_url: Some(huge_b64),
                }],
            
                receipts: Vec::new(),
            }],
        )
        .unwrap(),
    );
    let mut ctx_img = ctx_short.clone();
    ctx_img.append_event(&step_img);
    let delta = ctx_img.estimate_tokens() - base_tokens;
    assert!(
        delta < 5_000,
        "base64 image should not inflate token estimate (got delta={delta})"
    );
}

#[test]
fn legacy_experience_created_without_category_defaults_to_conversation() {
    let exp_id = Uuid::now_v7();
    let legacy = serde_json::json!({
        "type": "experience_created",
        "experience_id": exp_id,
        "title": "Legacy chat",
        "summary": null,
        "kind": {"kind": "direct", "peer_user_id": "owner"},
        "participants": ["owner"],
        "tags": ["legacy"]
    });
    let payload: EventPayload = serde_json::from_value(legacy).expect("legacy JSON deserializes");
    match &payload {
        EventPayload::ExperienceCreated { category, .. } => {
            assert_eq!(*category, ExperienceCategory::Conversation);
        }
        other => panic!("expected ExperienceCreated, got {other:?}"),
    }
    let serialized = serde_json::to_string(&payload).unwrap();
    assert!(!serialized.contains("\"category\""));

    let dream = EventPayload::ExperienceCreated {
        experience_id: exp_id,
        title: Some("Dream".into()),
        summary: None,
        kind: ExperienceKind::Direct {
            peer_user_id: "owner".into(),
        },
        participants: BTreeSet::from(["owner".to_string()]),
        tags: BTreeSet::new(),
        category: ExperienceCategory::Dream,
    };
    let serialized = serde_json::to_string(&dream).unwrap();
    assert!(serialized.contains("\"category\":\"dream\""));
}

#[test]
fn dream_experience_never_hijacks_resolve_active_experience_for_device() {
    let conversation_id = Uuid::now_v7();
    let dream_id = Uuid::now_v7();
    let events = [
        env(
            10,
            "mac",
            EventPayload::ExperienceCreated {
                experience_id: conversation_id,
                title: Some("Daytime chat".into()),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: "owner".into(),
                },
                participants: BTreeSet::from(["owner".to_string()]),
                tags: BTreeSet::new(),
                category: ExperienceCategory::Conversation,
            },
        ),
        env(
            20,
            "mac",
            EventPayload::ExperienceCreated {
                experience_id: dream_id,
                title: Some("Dream".into()),
                summary: Some("A note for waking".into()),
                kind: ExperienceKind::Direct {
                    peer_user_id: "owner".into(),
                },
                participants: BTreeSet::from(["owner".to_string()]),
                tags: BTreeSet::new(),
                category: ExperienceCategory::Dream,
            },
        ),
    ];
    let state = CoreState::fold(char_uuid("cloudra"), events.iter());
    assert_eq!(
        state
            .experiences
            .get(&dream_id)
            .expect("dream summary")
            .category,
        ExperienceCategory::Dream
    );
    assert_eq!(
        state.resolve_active_experience_for_device("mac"),
        Some(conversation_id),
        "a newer Dream experience must never become the active chat"
    );
}

fn created_experience(
    experience_id: Uuid,
    title: &str,
    summary: Option<&str>,
    category: ExperienceCategory,
) -> EventPayload {
    EventPayload::ExperienceCreated {
        experience_id,
        title: Some(title.into()),
        summary: summary.map(str::to_string),
        kind: ExperienceKind::Direct {
            peer_user_id: "owner".into(),
        },
        participants: BTreeSet::from(["owner".to_string()]),
        tags: BTreeSet::new(),
        category,
    }
}

#[test]
fn local_context_directory_allocates_independent_budgets_to_conversations_and_dream_summaries() {
    let active = Uuid::now_v7();
    let events = vec![
        env(
            10,
            "mac",
            created_experience(
                Uuid::now_v7(),
                "CONV_A",
                None,
                ExperienceCategory::Conversation,
            ),
        ),
        env(
            20,
            "mac",
            created_experience(
                Uuid::now_v7(),
                "CONV_B",
                None,
                ExperienceCategory::Conversation,
            ),
        ),
        env(
            30,
            "mac",
            created_experience(
                Uuid::now_v7(),
                "CONV_C",
                None,
                ExperienceCategory::Conversation,
            ),
        ),
        env(
            40,
            "mac",
            created_experience(
                Uuid::now_v7(),
                "DREAM_1",
                Some("first dream summary"),
                ExperienceCategory::Dream,
            ),
        ),
        env(
            50,
            "mac",
            created_experience(
                Uuid::now_v7(),
                "DREAM_2",
                Some("second dream summary"),
                ExperienceCategory::Dream,
            ),
        ),
        env(
            60,
            "mac",
            created_experience(
                Uuid::now_v7(),
                "DREAM_3",
                Some("third dream summary"),
                ExperienceCategory::Dream,
            ),
        ),
        env(
            70,
            "mac",
            created_experience(
                Uuid::now_v7(),
                "DREAM_4",
                Some("fourth dream summary"),
                ExperienceCategory::Dream,
            ),
        ),
        env(
            80,
            "mac",
            created_experience(
                Uuid::now_v7(),
                "DREAM_BLANK",
                None,
                ExperienceCategory::Dream,
            ),
        ),
        env(
            100,
            "mac",
            created_experience(
                active,
                "CONV_NEW_ACTIVE",
                None,
                ExperienceCategory::Conversation,
            ),
        ),
    ];

    let state = CoreState::fold(char_uuid("cloudra"), events.iter());
    let ctx = LocalContext::build_for_experience(
        &state,
        "Base",
        active,
        &CharacterPolicy::new("owner"),
        2,
        std::iter::empty(),
    );
    let text = serde_json::to_string(ctx.items()).unwrap();

    // Conversation budget 2: active + newest conversation only.
    assert!(text.contains("CONV_NEW_ACTIVE"));
    assert!(text.contains("CONV_C"));
    assert!(!text.contains("CONV_B"));
    assert!(!text.contains("CONV_A"));
    // Independent dream budget 3: newest three dreams that actually have summaries.
    assert!(text.contains("DREAM_4"));
    assert!(text.contains("DREAM_3"));
    assert!(text.contains("DREAM_2"));
    assert!(!text.contains("DREAM_1"));
    assert!(!text.contains("DREAM_BLANK"));
}
