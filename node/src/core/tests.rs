use std::collections::{BTreeMap, BTreeSet};

use animus_crypto::HybridSigningKey;
use uuid::Uuid;

use super::{
    CharacterPolicy, ContextItem, ContextRole, CoreError, CoreState, EventEnvelope, EventPayload,
    ExperienceKind, ExperienceStatus, GroupAccessRole, InputOrigin, LocalContext, MemorySlot,
    MemoryUpdateSource,
};

fn make_event(
    character_uuid: Uuid,
    occurred_at: i64,
    device: &str,
    payload: EventPayload,
) -> EventEnvelope {
    EventEnvelope::new(Uuid::now_v7(), character_uuid, occurred_at, device, payload)
        .expect("valid event envelope")
}

fn all_system_text(ctx: &LocalContext) -> String {
    ctx.items()
        .iter()
        .filter_map(|item| match item {
            ContextItem::Message {
                role: ContextRole::System,
                content,
            } => Some(content.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn all_text(ctx: &LocalContext) -> String {
    ctx.items()
        .iter()
        .filter_map(|item| match item {
            ContextItem::Message { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn memory_slot_key_round_trip_and_independent_optimistic_locking() {
    let slots = [
        (MemorySlot::Soul, "soul"),
        (
            MemorySlot::Relationship {
                user_id: "u1:alice".into(),
            },
            "rel:u1:alice",
        ),
        (
            MemorySlot::PrivateLongTerm {
                user_id: "u1:alice".into(),
            },
            "priv_lt:u1:alice",
        ),
        (
            MemorySlot::PrivateRecent {
                user_id: "u1:bob".into(),
            },
            "priv_rc:u1:bob",
        ),
    ];

    for (slot, expected_key) in &slots {
        assert_eq!(slot.slot_key(), *expected_key);
        assert_eq!(MemorySlot::from_slot_key(expected_key).unwrap(), *slot);
    }
    assert!(MemorySlot::from_slot_key("unknown:x").is_err());
    assert!(MemorySlot::from_slot_key("rel:").is_err());

    let char_uuid = Uuid::now_v7();
    let alice_priv_lt = MemorySlot::PrivateLongTerm {
        user_id: "u1:alice".into(),
    };
    let alice_rel = MemorySlot::Relationship {
        user_id: "u1:alice".into(),
    };

    let events = vec![
        make_event(
            char_uuid,
            1000,
            "mac",
            EventPayload::MemoryUpdated {
                slot: MemorySlot::Soul,
                source: MemoryUpdateSource::AgentTool,
                content: "Curious and candid.".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            },
        ),
        make_event(
            char_uuid,
            1010,
            "mac",
            EventPayload::MemoryUpdated {
                slot: alice_priv_lt.clone(),
                source: MemoryUpdateSource::AgentTool,
                content: "Alice secret v1".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            },
        ),
        // Stale base_revision=0 on alice_priv_lt must be rejected (optimistic lock).
        make_event(
            char_uuid,
            1020,
            "vps",
            EventPayload::MemoryUpdated {
                slot: alice_priv_lt.clone(),
                source: MemoryUpdateSource::Dreaming,
                content: "Stale overwrite".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            },
        ),
        // Independent slot alice_rel still starts at revision 0 and succeeds.
        make_event(
            char_uuid,
            1030,
            "vps",
            EventPayload::MemoryUpdated {
                slot: alice_rel.clone(),
                source: MemoryUpdateSource::AgentTool,
                content: "Alice is a chemist.".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            },
        ),
    ];

    let state = CoreState::fold(char_uuid, &events);
    assert_eq!(state.memory_revision(&MemorySlot::Soul), 1);
    assert_eq!(state.memory_revision(&alice_priv_lt), 1);
    assert_eq!(state.memory_content(&alice_priv_lt), "Alice secret v1");
    assert_eq!(state.memory_revision(&alice_rel), 1);
    assert_eq!(state.memory_content(&alice_rel), "Alice is a chemist.");
}

#[test]
fn experience_visibility_and_reject_direct_to_group_transition() {
    let char_uuid = Uuid::now_v7();
    let owner = "u1:owner".to_string();
    let alice = "u1:alice".to_string();
    let bob = "u1:bob".to_string();
    let stranger = "u1:stranger".to_string();

    let policy = CharacterPolicy {
        owner_user_id: owner.clone(),
        direct_chat_users: BTreeSet::from([alice.clone()]),
        group_members: BTreeMap::from([
            (alice.clone(), GroupAccessRole::Chat),
            (bob.clone(), GroupAccessRole::Observe),
        ]),
        share_owner_private_memory_externally: false,
        sync_device_ids: BTreeSet::new(),
        territory_grants: BTreeMap::new(),
        revoked_device_ids: BTreeSet::new(),
        active_dek_version: 1,
    };

    let direct_alice_id = Uuid::now_v7();
    let group_ab_id = Uuid::now_v7();

    // EventEnvelope::validate rejects Direct with extra participants.
    let invalid_direct = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        1000,
        "mac",
        EventPayload::ExperienceCreated {
            experience_id: Uuid::now_v7(),
            title: Some("Bad direct".into()),
            kind: ExperienceKind::Direct {
                peer_user_id: alice.clone(),
            },
            participants: BTreeSet::from([alice.clone(), bob.clone()]),
        },
    );
    assert!(matches!(
        invalid_direct,
        Err(CoreError::InvalidExperienceTransition(_))
    ));

    let e1 = make_event(
        char_uuid,
        1000,
        "mac",
        EventPayload::ExperienceCreated {
            experience_id: direct_alice_id,
            title: Some("Alice 1:1".into()),
            kind: ExperienceKind::Direct {
                peer_user_id: alice.clone(),
            },
            participants: BTreeSet::from([alice.clone()]),
        },
    );
    let e2 = make_event(
        char_uuid,
        1010,
        "mac",
        EventPayload::ExperienceCreated {
            experience_id: group_ab_id,
            title: Some("Alice + Bob Group".into()),
            kind: ExperienceKind::Group,
            participants: BTreeSet::from([alice.clone(), bob.clone()]),
        },
    );

    let state = CoreState::fold(char_uuid, &[e1, e2]);
    let direct_exp = state.experiences.get(&direct_alice_id).unwrap();
    let group_exp = state.experiences.get(&group_ab_id).unwrap();

    // Direct visibility
    assert!(direct_exp.is_visible_to(&owner, &policy));
    assert!(direct_exp.is_visible_to(&alice, &policy));
    assert!(!direct_exp.is_visible_to(&bob, &policy));
    assert!(!direct_exp.is_visible_to(&stranger, &policy));

    // Group visibility
    assert!(group_exp.is_visible_to(&owner, &policy));
    assert!(group_exp.is_visible_to(&alice, &policy));
    assert!(group_exp.is_visible_to(&bob, &policy));
    assert!(!group_exp.is_visible_to(&stranger, &policy));

    // Attempt Direct -> Group transition via ExperienceCreated or ExperienceUpdated participants.
    let attempt_recreate_as_group = make_event(
        char_uuid,
        1020,
        "mac",
        EventPayload::ExperienceCreated {
            experience_id: direct_alice_id,
            title: Some("Hijacked group".into()),
            kind: ExperienceKind::Group,
            participants: BTreeSet::from([alice.clone(), bob.clone()]),
        },
    );
    assert!(matches!(
        state.validate_event(&attempt_recreate_as_group),
        Err(CoreError::InvalidExperienceTransition(_))
    ));
    let after_recreate = state.apply(&attempt_recreate_as_group);
    let exp_after_recreate = after_recreate.experiences.get(&direct_alice_id).unwrap();
    assert_eq!(
        exp_after_recreate.kind,
        ExperienceKind::Direct {
            peer_user_id: alice.clone()
        }
    );
    assert_eq!(exp_after_recreate.participants, BTreeSet::from([alice.clone()]));

    let attempt_add_bob = make_event(
        char_uuid,
        1030,
        "mac",
        EventPayload::ExperienceUpdated {
            experience_id: direct_alice_id,
            title: None,
            status: Some(ExperienceStatus::Active),
            participants: Some(BTreeSet::from([alice.clone(), bob.clone()])),
        },
    );
    assert!(matches!(
        state.validate_event(&attempt_add_bob),
        Err(CoreError::InvalidExperienceTransition(_))
    ));
    let after_update = state.apply(&attempt_add_bob);
    let exp_after_update = after_update.experiences.get(&direct_alice_id).unwrap();
    assert_eq!(
        exp_after_update.kind,
        ExperienceKind::Direct {
            peer_user_id: alice.clone()
        }
    );
    assert_eq!(exp_after_update.participants, BTreeSet::from([alice.clone()]));
}

fn build_multi_user_fixture(
    share_owner_private_externally: bool,
) -> (Uuid, CharacterPolicy, CoreState, Uuid, Uuid, Uuid) {
    let char_uuid = Uuid::now_v7();
    let owner = "u1:owner".to_string();
    let alice = "u1:alice".to_string();
    let bob = "u1:bob".to_string();

    let policy = CharacterPolicy {
        owner_user_id: owner.clone(),
        direct_chat_users: BTreeSet::from([alice.clone()]),
        group_members: BTreeMap::from([
            (alice.clone(), GroupAccessRole::Chat),
            (bob.clone(), GroupAccessRole::Chat),
        ]),
        share_owner_private_memory_externally: share_owner_private_externally,
        sync_device_ids: BTreeSet::from(["mac".into()]),
        territory_grants: BTreeMap::new(),
        revoked_device_ids: BTreeSet::new(),
        active_dek_version: 1,
    };

    let direct_owner_id = Uuid::now_v7();
    let direct_alice_id = Uuid::now_v7();
    let group_ab_id = Uuid::now_v7();

    let events = vec![
        make_event(
            char_uuid,
            1000,
            "mac",
            EventPayload::CharacterPolicyUpdated {
                policy: policy.clone(),
                base_revision: 0,
                auth_claim: None,
            },
        ),
        make_event(
            char_uuid,
            1001,
            "mac",
            EventPayload::MemoryUpdated {
                slot: MemorySlot::Soul,
                source: MemoryUpdateSource::Manual,
                content: "SOUL_MARKER: sharp green dragon".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            },
        ),
        make_event(
            char_uuid,
            1002,
            "mac",
            EventPayload::MemoryUpdated {
                slot: MemorySlot::Relationship {
                    user_id: owner.clone(),
                },
                source: MemoryUpdateSource::Manual,
                content: "REL_OWNER_MARKER: creator".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            },
        ),
        make_event(
            char_uuid,
            1003,
            "mac",
            EventPayload::MemoryUpdated {
                slot: MemorySlot::PrivateLongTerm {
                    user_id: owner.clone(),
                },
                source: MemoryUpdateSource::Manual,
                content: "PRIV_LT_OWNER_SECRET".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            },
        ),
        make_event(
            char_uuid,
            1004,
            "mac",
            EventPayload::MemoryUpdated {
                slot: MemorySlot::PrivateRecent {
                    user_id: owner.clone(),
                },
                source: MemoryUpdateSource::Manual,
                content: "PRIV_RC_OWNER_SECRET".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            },
        ),
        make_event(
            char_uuid,
            1005,
            "mac",
            EventPayload::MemoryUpdated {
                slot: MemorySlot::Relationship {
                    user_id: alice.clone(),
                },
                source: MemoryUpdateSource::AgentTool,
                content: "REL_ALICE_MARKER: likes quantum chem".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            },
        ),
        make_event(
            char_uuid,
            1006,
            "mac",
            EventPayload::MemoryUpdated {
                slot: MemorySlot::PrivateLongTerm {
                    user_id: alice.clone(),
                },
                source: MemoryUpdateSource::AgentTool,
                content: "PRIV_LT_ALICE_SECRET".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            },
        ),
        make_event(
            char_uuid,
            1007,
            "mac",
            EventPayload::MemoryUpdated {
                slot: MemorySlot::PrivateRecent {
                    user_id: alice.clone(),
                },
                source: MemoryUpdateSource::AgentTool,
                content: "PRIV_RC_ALICE_SECRET".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            },
        ),
        make_event(
            char_uuid,
            1008,
            "mac",
            EventPayload::MemoryUpdated {
                slot: MemorySlot::Relationship {
                    user_id: bob.clone(),
                },
                source: MemoryUpdateSource::AgentTool,
                content: "REL_BOB_MARKER: systems engineer".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            },
        ),
        make_event(
            char_uuid,
            1009,
            "mac",
            EventPayload::MemoryUpdated {
                slot: MemorySlot::PrivateLongTerm {
                    user_id: bob.clone(),
                },
                source: MemoryUpdateSource::AgentTool,
                content: "PRIV_LT_BOB_SECRET".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            },
        ),
        make_event(
            char_uuid,
            1010,
            "mac",
            EventPayload::ExperienceCreated {
                experience_id: direct_owner_id,
                title: Some("EXP_DIRECT_OWNER".into()),
                kind: ExperienceKind::Direct {
                    peer_user_id: owner.clone(),
                },
                participants: BTreeSet::from([owner.clone()]),
            },
        ),
        make_event(
            char_uuid,
            1011,
            "mac",
            EventPayload::ExperienceCreated {
                experience_id: direct_alice_id,
                title: Some("EXP_DIRECT_ALICE".into()),
                kind: ExperienceKind::Direct {
                    peer_user_id: alice.clone(),
                },
                participants: BTreeSet::from([alice.clone()]),
            },
        ),
        make_event(
            char_uuid,
            1012,
            "mac",
            EventPayload::ExperienceCreated {
                experience_id: group_ab_id,
                title: Some("EXP_GROUP_ALICE_BOB".into()),
                kind: ExperienceKind::Group,
                participants: BTreeSet::from([alice.clone(), bob.clone()]),
            },
        ),
    ];

    let state = CoreState::fold(char_uuid, &events);
    (
        char_uuid,
        policy,
        state,
        direct_owner_id,
        direct_alice_id,
        group_ab_id,
    )
}

#[test]
fn group_context_physically_excludes_all_private_memories_and_direct_experiences() {
    let (_char_uuid, policy, state, _direct_owner_id, _direct_alice_id, group_ab_id) =
        build_multi_user_fixture(false);

    let ctx = LocalContext::build_for_experience(
        &state,
        "Base instructions.",
        group_ab_id,
        &policy,
        20,
        std::iter::empty(),
    );

    let sys = all_system_text(&ctx);
    let full = all_text(&ctx);

    assert!(sys.contains("SOUL_MARKER"));
    assert!(sys.contains("REL_ALICE_MARKER"));
    assert!(sys.contains("REL_BOB_MARKER"));

    // Hard physical privacy isolation: no private memory of Alice, Bob, or Owner.
    assert!(!full.contains("PRIV_LT_ALICE_SECRET"));
    assert!(!full.contains("PRIV_RC_ALICE_SECRET"));
    assert!(!full.contains("PRIV_LT_BOB_SECRET"));
    assert!(!full.contains("PRIV_LT_OWNER_SECRET"));
    assert!(!full.contains("PRIV_RC_OWNER_SECRET"));

    // Directory includes the Group experience, strictly excludes Direct(Alice) and Direct(Owner).
    assert!(full.contains("EXP_GROUP_ALICE_BOB"));
    assert!(!full.contains("EXP_DIRECT_ALICE"));
    assert!(!full.contains("EXP_DIRECT_OWNER"));
}

#[test]
fn owner_direct_context_includes_owner_private_social_circle_relationships_and_full_directory() {
    let (_char_uuid, policy, state, direct_owner_id, _direct_alice_id, _group_ab_id) =
        build_multi_user_fixture(false);

    let ctx = LocalContext::build_for_experience(
        &state,
        "Base instructions.",
        direct_owner_id,
        &policy,
        20,
        std::iter::empty(),
    );

    let sys = all_system_text(&ctx);
    let full = all_text(&ctx);

    assert!(sys.contains("SOUL_MARKER"));
    assert!(sys.contains("REL_OWNER_MARKER"));
    assert!(sys.contains("PRIV_LT_OWNER_SECRET"));
    assert!(sys.contains("PRIV_RC_OWNER_SECRET"));

    // Social circle non-private relationships are visible to Owner.
    assert!(sys.contains("REL_ALICE_MARKER"));
    assert!(sys.contains("REL_BOB_MARKER"));

    // Other people's private memories are NEVER loaded into Owner's Direct context.
    assert!(!full.contains("PRIV_LT_ALICE_SECRET"));
    assert!(!full.contains("PRIV_RC_ALICE_SECRET"));
    assert!(!full.contains("PRIV_LT_BOB_SECRET"));

    // Full experience directory is visible to Owner.
    assert!(full.contains("EXP_DIRECT_OWNER"));
    assert!(full.contains("EXP_DIRECT_ALICE"));
    assert!(full.contains("EXP_GROUP_ALICE_BOB"));
}

#[test]
fn friend_direct_context_respects_share_owner_private_memory_externally_flag() {
    // Flag = false
    let (_char_uuid, policy_off, state_off, _direct_owner_id, direct_alice_id, _group_ab_id) =
        build_multi_user_fixture(false);
    let ctx_off = LocalContext::build_for_experience(
        &state_off,
        "Base instructions.",
        direct_alice_id,
        &policy_off,
        20,
        std::iter::empty(),
    );
    let full_off = all_text(&ctx_off);
    assert!(full_off.contains("SOUL_MARKER"));
    assert!(full_off.contains("REL_ALICE_MARKER"));
    assert!(full_off.contains("PRIV_LT_ALICE_SECRET"));
    assert!(full_off.contains("PRIV_RC_ALICE_SECRET"));
    assert!(!full_off.contains("PRIV_LT_OWNER_SECRET"));
    assert!(!full_off.contains("PRIV_RC_OWNER_SECRET"));
    assert!(!full_off.contains("PRIV_LT_BOB_SECRET"));
    assert!(full_off.contains("EXP_DIRECT_ALICE"));
    assert!(full_off.contains("EXP_GROUP_ALICE_BOB"));
    assert!(!full_off.contains("EXP_DIRECT_OWNER"));

    // Flag = true
    let (_char_uuid, policy_on, state_on, _direct_owner_id, direct_alice_id, _group_ab_id) =
        build_multi_user_fixture(true);
    let ctx_on = LocalContext::build_for_experience(
        &state_on,
        "Base instructions.",
        direct_alice_id,
        &policy_on,
        20,
        std::iter::empty(),
    );
    let full_on = all_text(&ctx_on);
    assert!(full_on.contains("SOUL_MARKER"));
    assert!(full_on.contains("PRIV_LT_ALICE_SECRET"));
    assert!(full_on.contains("PRIV_LT_OWNER_SECRET"));
    assert!(full_on.contains("PRIV_RC_OWNER_SECRET"));
    assert!(!full_on.contains("PRIV_LT_BOB_SECRET"));
}

#[test]
fn dream_checkpoint_recorded_advances_digested_events_without_bumping_memory_revisions() {
    let char_uuid = Uuid::now_v7();
    let exp_id = Uuid::now_v7();
    let digested_1 = Uuid::now_v7();
    let digested_2 = Uuid::now_v7();

    let events = vec![
        make_event(
            char_uuid,
            1000,
            "mac",
            EventPayload::MemoryUpdated {
                slot: MemorySlot::Soul,
                source: MemoryUpdateSource::Manual,
                content: "Soul v1".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            },
        ),
        make_event(
            char_uuid,
            2000,
            "vps",
            EventPayload::DreamCheckpointRecorded {
                experience_id: exp_id,
                digested_event_ids: vec![digested_1, digested_2],
            },
        ),
    ];

    let state = CoreState::fold(char_uuid, &events);
    assert_eq!(state.memory_revision(&MemorySlot::Soul), 1);
    assert_eq!(state.last_dreamed_at, Some(2000));
    let digested = state.all_digested_event_ids();
    assert!(digested.contains(&digested_1));
    assert!(digested.contains(&digested_2));
}

#[test]
fn owner_key_rotated_updates_owner_user_id_while_preserving_character_uuid() {
    let char_uuid = Uuid::now_v7();
    let old_owner_sk = HybridSigningKey::generate().expect("generate old owner key");
    let new_owner_sk = HybridSigningKey::generate().expect("generate new owner key");
    let old_owner_id = old_owner_sk.user_id();
    let new_owner_id = new_owner_sk.user_id();
    let new_owner_pk = new_owner_sk.verify_key().clone();

    let initial_policy = CharacterPolicy {
        owner_user_id: old_owner_id.clone(),
        direct_chat_users: BTreeSet::new(),
        group_members: BTreeMap::new(),
        share_owner_private_memory_externally: false,
        sync_device_ids: BTreeSet::from(["mac".into()]),
        territory_grants: BTreeMap::new(),
        revoked_device_ids: BTreeSet::new(),
        active_dek_version: 1,
    };

    let rotation_sig = old_owner_sk.sign(
        format!("owner-rotate:{char_uuid}:{old_owner_id}:{new_owner_id}").as_bytes(),
    );

    let events = vec![
        make_event(
            char_uuid,
            1000,
            "mac",
            EventPayload::CharacterPolicyUpdated {
                policy: initial_policy,
                base_revision: 0,
                auth_claim: None,
            },
        ),
        make_event(
            char_uuid,
            2000,
            "mac",
            EventPayload::OwnerKeyRotated {
                previous_owner_user_id: old_owner_id,
                new_owner_user_id: new_owner_id.clone(),
                new_owner_public_key: new_owner_pk.clone(),
                rotation_signature: rotation_sig,
            },
        ),
    ];

    let state = CoreState::fold(char_uuid, &events);
    assert_eq!(state.character_uuid, char_uuid);
    assert_eq!(state.policy.owner_user_id, new_owner_id);
    assert_eq!(state.owner_public_key, Some(new_owner_pk));
}

#[test]
fn input_recorded_requires_non_empty_speaker_for_new_user_client_but_allows_legacy_none() {
    let char_uuid = Uuid::now_v7();
    let exp_id = Uuid::now_v7();

    // Newly constructed UserClient input with speaker_user_id: None must fail.
    let missing_speaker = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        1000,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            content: "hello".into(),
            speaker_user_id: None,
        },
    );
    assert_eq!(missing_speaker, Err(CoreError::EmptyField("speaker_user_id")));

    // Deserializing legacy JSON without speaker_user_id succeeds with None and validates.
    let legacy_json = serde_json::json!({
        "event_id": Uuid::now_v7(),
        "character_uuid": char_uuid,
        "occurred_at": 1000,
        "source_device_id": "mac",
        "payload": {
            "type": "input_recorded",
            "experience_id": exp_id,
            "origin": "user_client",
            "content": "legacy hi"
        }
    });
    let legacy_env: EventEnvelope =
        serde_json::from_value(legacy_json).expect("legacy InputRecorded deserializes");
    assert!(legacy_env.validate().is_ok());
    assert!(matches!(
        legacy_env.payload,
        EventPayload::InputRecorded {
            speaker_user_id: None,
            ..
        }
    ));

    // Verify context rendering marks Owner, Peer, and legacy UnknownSpeaker explicitly.
    let policy = CharacterPolicy::new("u1:owner");
    let exp_created = make_event(
        char_uuid,
        900,
        "mac",
        EventPayload::ExperienceCreated {
            experience_id: exp_id,
            title: Some("Speaker test".into()),
            kind: ExperienceKind::Direct {
                peer_user_id: "u1:owner".into(),
            },
            participants: BTreeSet::from(["u1:owner".into()]),
        },
    );
    let owner_msg = make_event(
        char_uuid,
        1000,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            content: "from owner".into(),
            speaker_user_id: Some("u1:owner".into()),
        },
    );
    let peer_msg = make_event(
        char_uuid,
        1010,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            content: "from alice".into(),
            speaker_user_id: Some("u1:alice".into()),
        },
    );

    let state = CoreState::fold(char_uuid, &[exp_created]);
    let ctx = LocalContext::build_for_experience(
        &state,
        "Base.",
        exp_id,
        &policy,
        10,
        &[owner_msg, peer_msg, legacy_env],
    );
    let rendered = all_text(&ctx);
    assert!(rendered.contains("[Owner:u1:owner] from owner"));
    assert!(rendered.contains("[Peer:u1:alice] from alice"));
    assert!(rendered.contains("[UnknownSpeaker] legacy hi"));
}
