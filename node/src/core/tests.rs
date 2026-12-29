use std::collections::{BTreeMap, BTreeSet};

use animus_crypto::{CharacterAuthClaim, HybridSigningKey};
use uuid::Uuid;

use super::{
    CharacterPolicy, ContextItem, ContextRole, CoreError, CoreState, EventEnvelope, EventPayload,
    ExperienceKind, ExperienceStatus, GroupAccessRole, InputOrigin, LocalContext, MemorySlot,
    MemoryUpdateSource, owner_key_rotation_signing_bytes,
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
                locked: None,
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
                locked: None,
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
                locked: None,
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
                locked: None,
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
            category: crate::core::ExperienceCategory::Conversation,
            experience_id: Uuid::now_v7(),
            title: Some("Bad direct".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: alice.clone(),
            },
            participants: BTreeSet::from([alice.clone(), bob.clone()]),
            tags: BTreeSet::new(),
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
            category: crate::core::ExperienceCategory::Conversation,
            experience_id: direct_alice_id,
            title: Some("Alice 1:1".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: alice.clone(),
            },
            participants: BTreeSet::from([alice.clone()]),
            tags: BTreeSet::new(),
        },
    );
    let e2 = make_event(
        char_uuid,
        1010,
        "mac",
        EventPayload::ExperienceCreated {
            category: crate::core::ExperienceCategory::Conversation,
            experience_id: group_ab_id,
            title: Some("Alice + Bob Group".into()),
            summary: None,
            kind: ExperienceKind::Group,
            participants: BTreeSet::from([alice.clone(), bob.clone()]),
            tags: BTreeSet::new(),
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
            category: crate::core::ExperienceCategory::Conversation,
            experience_id: direct_alice_id,
            title: Some("Hijacked group".into()),
            summary: None,
            kind: ExperienceKind::Group,
            participants: BTreeSet::from([alice.clone(), bob.clone()]),
            tags: BTreeSet::new(),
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
    assert_eq!(
        exp_after_recreate.participants,
        BTreeSet::from([alice.clone()])
    );

    let attempt_add_bob = make_event(
        char_uuid,
        1030,
        "mac",
        EventPayload::ExperienceUpdated {
            stream_tip: None,
            source_endpoint: None,
            experience_id: direct_alice_id,
            title: None,
            summary: None,
            status: Some(ExperienceStatus::Active),
            participants: Some(BTreeSet::from([alice.clone(), bob.clone()])),
            tags: None,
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
    assert_eq!(
        exp_after_update.participants,
        BTreeSet::from([alice.clone()])
    );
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
                locked: None,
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
                locked: None,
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
                locked: None,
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
                locked: None,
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
                locked: None,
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
                locked: None,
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
                locked: None,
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
                locked: None,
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
                locked: None,
                resolves_conflict_id: None,
            },
        ),
        make_event(
            char_uuid,
            1010,
            "mac",
            EventPayload::ExperienceCreated {
                category: crate::core::ExperienceCategory::Conversation,
                experience_id: direct_owner_id,
                title: Some("EXP_DIRECT_OWNER".into()),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: owner.clone(),
                },
                participants: BTreeSet::from([owner.clone()]),
                tags: BTreeSet::new(),
            },
        ),
        make_event(
            char_uuid,
            1011,
            "mac",
            EventPayload::ExperienceCreated {
                category: crate::core::ExperienceCategory::Conversation,
                experience_id: direct_alice_id,
                title: Some("EXP_DIRECT_ALICE".into()),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: alice.clone(),
                },
                participants: BTreeSet::from([alice.clone()]),
                tags: BTreeSet::new(),
            },
        ),
        make_event(
            char_uuid,
            1012,
            "mac",
            EventPayload::ExperienceCreated {
                category: crate::core::ExperienceCategory::Conversation,
                experience_id: group_ab_id,
                title: Some("EXP_GROUP_ALICE_BOB".into()),
                summary: None,
                kind: ExperienceKind::Group,
                participants: BTreeSet::from([alice.clone(), bob.clone()]),
                tags: BTreeSet::new(),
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
                locked: None,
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
fn group_with_owner_and_alice_excludes_direct_alice_from_directory() {
    let (char_uuid, policy, mut state, _direct_owner_id, _direct_alice_id, _group_ab_id) =
        build_multi_user_fixture(false);

    let group_owner_alice_id = Uuid::now_v7();
    let create_group = make_event(
        char_uuid,
        1020,
        "mac",
        EventPayload::ExperienceCreated {
            category: crate::core::ExperienceCategory::Conversation,
            experience_id: group_owner_alice_id,
            title: Some("EXP_GROUP_OWNER_ALICE".into()),
            summary: None,
            kind: ExperienceKind::Group,
            participants: BTreeSet::from(["u1:owner".into(), "u1:alice".into()]),
            tags: BTreeSet::new(),
        },
    );
    state.apply_in_place(&create_group);

    let ctx = LocalContext::build_for_experience(
        &state,
        "Base instructions.",
        group_owner_alice_id,
        &policy,
        20,
        std::iter::empty(),
    );
    let full = all_text(&ctx);
    assert!(full.contains("EXP_GROUP_OWNER_ALICE"));
    assert!(!full.contains("EXP_DIRECT_ALICE"));
    assert!(!full.contains("EXP_DIRECT_OWNER"));
}

#[test]
fn owner_key_rotated_updates_owner_user_id_clears_auth_claim_and_verifies_signature() {
    let char_uuid = Uuid::now_v7();
    let old_owner_sk = HybridSigningKey::generate().expect("generate old owner key");
    let new_owner_sk = HybridSigningKey::generate().expect("generate new owner key");
    let third_owner_sk = HybridSigningKey::generate().expect("generate third owner key");
    let old_owner_id = old_owner_sk.user_id();
    let new_owner_id = new_owner_sk.user_id();
    let third_owner_id = third_owner_sk.user_id();
    let new_owner_pk = new_owner_sk.verify_key().clone();
    let third_owner_pk = third_owner_sk.verify_key().clone();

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

    let valid_claim = CharacterAuthClaim::sign_with_default_expiry(
        &old_owner_sk,
        char_uuid,
        1,
        1,
        initial_policy.sync_device_ids.clone(),
        initial_policy.territory_grants.clone(),
        1000,
    )
    .expect("sign valid claim");

    // Mismatched auth_claim (wrong policy_revision) must be rejected by EventEnvelope::validate.
    let bad_claim = CharacterAuthClaim::sign_with_default_expiry(
        &old_owner_sk,
        char_uuid,
        99,
        1,
        initial_policy.sync_device_ids.clone(),
        initial_policy.territory_grants.clone(),
        1000,
    )
    .expect("sign bad claim");
    let bad_policy_event = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        1000,
        "mac",
        EventPayload::CharacterPolicyUpdated {
            policy: initial_policy.clone(),
            base_revision: 0,
            auth_claim: Some(bad_claim),
        },
    );
    assert!(matches!(
        bad_policy_event,
        Err(CoreError::InvalidAuthClaim(_))
    ));

    let transcript_1 = owner_key_rotation_signing_bytes(
        char_uuid,
        &old_owner_id,
        &new_owner_id,
        &new_owner_pk,
        2000,
    );
    let rotation_sig_1 = old_owner_sk.sign(&transcript_1);

    let events = vec![
        make_event(
            char_uuid,
            1000,
            "mac",
            EventPayload::CharacterPolicyUpdated {
                policy: initial_policy,
                base_revision: 0,
                auth_claim: Some(valid_claim),
            },
        ),
        make_event(
            char_uuid,
            2000,
            "mac",
            EventPayload::OwnerKeyRotated {
                previous_owner_user_id: old_owner_id.clone(),
                new_owner_user_id: new_owner_id.clone(),
                new_owner_public_key: new_owner_pk.clone(),
                rotation_signature: rotation_sig_1,
            },
        ),
    ];

    let state = CoreState::fold(char_uuid, &events);
    assert_eq!(state.character_uuid, char_uuid);
    assert_eq!(state.policy.owner_user_id, new_owner_id);
    assert_eq!(state.owner_public_key, Some(new_owner_pk.clone()));
    // Previous owner's auth_claim must be cleared on rotation.
    assert_eq!(state.latest_auth_claim, None);

    // Second rotation with wrong previous_owner_user_id must fail validate_event.
    let wrong_prev = make_event(
        char_uuid,
        3000,
        "mac",
        EventPayload::OwnerKeyRotated {
            previous_owner_user_id: old_owner_id.clone(),
            new_owner_user_id: third_owner_id.clone(),
            new_owner_public_key: third_owner_pk.clone(),
            rotation_signature: old_owner_sk.sign(b"stale"),
        },
    );
    assert!(matches!(
        state.validate_event(&wrong_prev),
        Err(CoreError::InvalidOwnerKeyRotation(_))
    ));

    // Second rotation signed by wrong key (old_owner_sk instead of new_owner_sk) must fail signature check.
    let transcript_2 = owner_key_rotation_signing_bytes(
        char_uuid,
        &new_owner_id,
        &third_owner_id,
        &third_owner_pk,
        3000,
    );
    let forged_rot = make_event(
        char_uuid,
        3000,
        "mac",
        EventPayload::OwnerKeyRotated {
            previous_owner_user_id: new_owner_id.clone(),
            new_owner_user_id: third_owner_id.clone(),
            new_owner_public_key: third_owner_pk.clone(),
            rotation_signature: old_owner_sk.sign(&transcript_2),
        },
    );
    assert!(matches!(
        state.validate_event(&forged_rot),
        Err(CoreError::InvalidOwnerKeyRotation(_))
    ));
    let after_forged = state.apply(&forged_rot);
    assert_eq!(after_forged.policy.owner_user_id, new_owner_id);

    // Properly signed second rotation succeeds.
    let valid_rot_2 = make_event(
        char_uuid,
        3000,
        "mac",
        EventPayload::OwnerKeyRotated {
            previous_owner_user_id: new_owner_id,
            new_owner_user_id: third_owner_id.clone(),
            new_owner_public_key: third_owner_pk.clone(),
            rotation_signature: new_owner_sk.sign(&transcript_2),
        },
    );
    assert!(state.validate_event(&valid_rot_2).is_ok());
    let after_valid_2 = state.apply(&valid_rot_2);
    assert_eq!(after_valid_2.policy.owner_user_id, third_owner_id);
    assert_eq!(after_valid_2.character_uuid, char_uuid);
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
    assert_eq!(
        missing_speaker,
        Err(CoreError::EmptyField("speaker_user_id"))
    );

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
            category: crate::core::ExperienceCategory::Conversation,
            experience_id: exp_id,
            title: Some("Speaker test".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "u1:owner".into(),
            },
            participants: BTreeSet::from(["u1:owner".into()]),
            tags: BTreeSet::new(),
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

#[tokio::test]
async fn locked_memory_slot_blocks_automatic_overwrites_and_rejects_stale_commits() {
    let dir = std::env::temp_dir().join(format!("animus-memlock-test-{}", Uuid::new_v4()));
    let paths = crate::storage::DataPaths::from_root(&dir);
    paths.ensure_dirs().unwrap();
    let store = crate::storage::StoreHandle::spawn(
        crate::storage::SqliteStore::open_in_data_dir(&paths).unwrap(),
    );
    let char_uuid = Uuid::now_v7();
    store
        .vault()
        .await
        .unwrap()
        .write()
        .unwrap()
        .ensure_character_dek(char_uuid)
        .unwrap();

    // Non-manual update cannot set `locked`.
    assert!(
        EventEnvelope::new(
            Uuid::now_v7(),
            char_uuid,
            1_700_000_000_000,
            "mac",
            EventPayload::MemoryUpdated {
                slot: MemorySlot::Soul,
                source: MemoryUpdateSource::Dreaming,
                content: "hack".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                locked: Some(false),
                resolves_conflict_id: None,
            },
        )
        .is_err()
    );

    // Manual lock succeeds at base_revision 0.
    let lock_ev = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        1_700_000_000_001,
        "mac",
        EventPayload::MemoryUpdated {
            slot: MemorySlot::Soul,
            source: MemoryUpdateSource::Manual,
            content: "Protected soul".into(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: Some(true),
            resolves_conflict_id: None,
        },
    )
    .unwrap();
    assert!(store.commit_memory(vec![lock_ev]).await.unwrap());

    // Dreaming write against locked slot at revision 1 must be rejected.
    let auto_ev = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        1_700_000_000_002,
        "vps",
        EventPayload::MemoryUpdated {
            slot: MemorySlot::Soul,
            source: MemoryUpdateSource::Dreaming,
            content: "Overwritten".into(),
            base_revision: 1,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    )
    .unwrap();
    assert!(!store.commit_memory(vec![auto_ev]).await.unwrap());

    // Manual stale revision 0 must be rejected; revision 1 unlock succeeds.
    let stale_manual = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        1_700_000_000_003,
        "mac",
        EventPayload::MemoryUpdated {
            slot: MemorySlot::Soul,
            source: MemoryUpdateSource::Manual,
            content: "Stale".into(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: Some(false),
            resolves_conflict_id: None,
        },
    )
    .unwrap();
    assert!(!store.commit_memory(vec![stale_manual]).await.unwrap());

    let unlock_ev = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        1_700_000_000_004,
        "mac",
        EventPayload::MemoryUpdated {
            slot: MemorySlot::Soul,
            source: MemoryUpdateSource::Manual,
            content: "Unlocked soul".into(),
            base_revision: 1,
            digested_event_ids: vec![],
            locked: Some(false),
            resolves_conflict_id: None,
        },
    )
    .unwrap();
    assert!(store.commit_memory(vec![unlock_ev]).await.unwrap());

    let events = store.load_events(char_uuid).await.unwrap();
    let folded = CoreState::fold(char_uuid, &events);
    let doc = folded.memory(&MemorySlot::Soul).unwrap();
    assert_eq!(doc.content, "Unlocked soul");
    assert_eq!(doc.revision, 2);
    assert!(!doc.locked);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn chat_system_message_is_byte_identical_to_legacy_identity_layout() {
    let character_uuid = Uuid::now_v7();
    let experience_id = Uuid::now_v7();
    let state = CoreState::fold(character_uuid, []);
    let base = "Base instructions.";

    let expected_sections = vec![
        include_str!("letter.md").trim().to_owned(),
        base.to_string(),
        format!("# Soul\n{}", super::DEFAULT_SOUL_BOOTSTRAP),
    ];
    assert_eq!(
        super::build_identity_sections(&state, base),
        expected_sections
    );
    let expected_system = expected_sections.join("\n\n");

    let ctx = LocalContext::build_for_experience(
        &state,
        base,
        experience_id,
        &CharacterPolicy::new("owner"),
        10,
        [],
    );
    match &ctx.items()[0] {
        ContextItem::Message {
            role: ContextRole::System,
            content,
        } => {
            assert_eq!(content, &expected_system);
            let legacy_json = serde_json::to_string(&ContextItem::Message {
                role: ContextRole::System,
                content: expected_system.clone(),
            })
            .unwrap();
            assert_eq!(
                serde_json::to_string(&ctx.items()[0]).unwrap(),
                legacy_json,
                "chat system message serialization must stay byte-for-byte identical"
            );
        }
        other => panic!("expected system message, got {other:?}"),
    }
}

#[test]
fn append_step_outputs_and_results_pairs_multiple_calls_and_multimodal_attachments() {
    use super::{
        FunctionCallOutputContent, InputContentPart, MediaAttachment, MediaKind, ModelOutputItem,
        ToolCallResult, append_step_outputs_and_results,
    };

    let outputs = vec![
        ModelOutputItem::Reasoning {
            item_id: Some("rs_1".into()),
            summary: vec!["think".into()],
            encrypted_content: Some("enc_1".into()),
        },
        ModelOutputItem::Message {
            text: "calling two tools".into(),
        },
        ModelOutputItem::ToolCall {
            call_id: "call_a".into(),
            tool_name: "run_js".into(),
            arguments_json: "{}".into(),
        },
        ModelOutputItem::ToolCall {
            call_id: "call_b".into(),
            tool_name: "run_js".into(),
            arguments_json: "{\"code\":\"return 2\"}".into(),
        },
    ];
    let results = vec![
        ToolCallResult {
            call_id: "call_a".into(),
            output: r#"{"attached":true}"#.into(),
            is_error: false,
            attachments: vec![MediaAttachment {
                kind: MediaKind::Image,
                mime_type: "image/png".into(),
                bytes: 8,
                source_path: "/tmp/a.png".into(),
                source_device_id: Some("mac".into()),
                inline_data_url: Some("data:image/png;base64,AA==".into()),
            }],
        
            receipts: Vec::new(),
        },
        ToolCallResult {
            call_id: "call_b".into(),
            output: "boom".into(),
            is_error: true,
            attachments: Vec::new(),
        
            receipts: Vec::new(),
        },
        // Stray result for an unrequested call must be ignored.
        ToolCallResult {
            call_id: "call_ghost".into(),
            output: "ghost".into(),
            is_error: false,
            attachments: Vec::new(),
        
            receipts: Vec::new(),
        },
    ];
    let mut items = Vec::new();
    append_step_outputs_and_results(&mut items, &outputs, &results);
    assert_eq!(items.len(), outputs.len() + 2);
    assert!(matches!(&items[0], ContextItem::Reasoning { .. }));
    assert!(
        matches!(&items[1], ContextItem::Message { content, .. } if content == "calling two tools")
    );
    assert!(matches!(&items[2], ContextItem::FunctionCall { call_id, .. } if call_id == "call_a"));
    assert!(matches!(&items[3], ContextItem::FunctionCall { call_id, .. } if call_id == "call_b"));
    match &items[4] {
        ContextItem::FunctionCallOutput { call_id, output } => {
            assert_eq!(call_id, "call_a");
            match output {
                FunctionCallOutputContent::Parts(parts) => {
                    assert!(
                        matches!(&parts[0], InputContentPart::InputText { text } if text == r#"{"attached":true}"#)
                    );
                    assert!(
                        matches!(&parts[1], InputContentPart::InputImage { image_url } if image_url == "data:image/png;base64,AA==")
                    );
                }
                other => panic!("expected multimodal parts, got {other:?}"),
            }
        }
        other => panic!("expected function_call_output, got {other:?}"),
    }
    assert!(matches!(
        &items[5],
        ContextItem::FunctionCallOutput { call_id, output: FunctionCallOutputContent::Text(text) }
            if call_id == "call_b" && text == "[tool_error] boom"
    ));
    assert_eq!(
        items
            .iter()
            .filter(|item| matches!(item, ContextItem::FunctionCallOutput { .. }))
            .count(),
        2
    );

    // A tool call with no matching result still receives exactly one error output.
    let mut missing = Vec::new();
    let only_calls = vec![
        ModelOutputItem::ToolCall {
            call_id: "call_missing".into(),
            tool_name: "run_js".into(),
            arguments_json: "{}".into(),
        },
        ModelOutputItem::ToolCall {
            call_id: "call_missing_second".into(),
            tool_name: "run_js".into(),
            arguments_json: "\"{}\": 1".into(),
        },
    ];
    append_step_outputs_and_results(&mut missing, &only_calls, &[]);
    let output_count = missing
        .iter()
        .filter(|item| matches!(item, ContextItem::FunctionCallOutput { .. }))
        .count();
    assert_eq!(output_count, 2, "each requested call gets one error output");
}

#[test]
fn snapshot_replays_every_split_and_rejects_foreign_character() {
    let cid = Uuid::now_v7();
    let mut events: Vec<_> = (1..10)
        .map(|i| {
            make_event(
                cid,
                i,
                "mac",
                EventPayload::DreamCheckpointRecorded {
                    experience_id: Uuid::now_v7(),
                    digested_event_ids: vec![Uuid::now_v7()],
                },
            )
        })
        .collect();
    events.push(events[0].clone());
    let mut base = CoreState::new(cid);
    base.memories.insert(
        MemorySlot::PrivateRecent { user_id:"alice".into() },
        Default::default(),
    );
    for i in 0..=events.len() {
        let snap = super::CoreStateSnapshot {
            schema_version: super::CORE_STATE_SNAPSHOT_VERSION,
            character_uuid: cid,
            cutoff_cloud_seq: i as u64,
            local_cutoff_seq: None,
            state: CoreState::fold_from(base.clone(), &events[..i]),
        };
        let decoded: super::CoreStateSnapshot =
            serde_json::from_slice(&serde_json::to_vec(&snap).unwrap()).unwrap();
        assert!(!decoded.matches(Uuid::now_v7(), i as u64));
        assert_eq!(
            CoreState::fold_from(decoded.state, &events[i..]),
            CoreState::fold_from(base.clone(), &events)
        );
    }
}

#[test]
fn live_dream_memory_write_without_digestion_does_not_advance_daily_cooldown() {
    let char_uuid = Uuid::now_v7();
    let live = make_event(
        char_uuid,
        1000,
        "mac",
        EventPayload::MemoryUpdated {
            slot: MemorySlot::Soul,
            source: MemoryUpdateSource::Dreaming,
            content: "Live dream update".into(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    );
    let state = CoreState::fold(char_uuid, &[live.clone()]);
    assert_eq!(state.memory_content(&MemorySlot::Soul), "Live dream update");
    assert_eq!(
        state.last_dreamed_at, None,
        "an in-progress Dream tool write must not start the 24h cooldown"
    );

    let digested = Uuid::now_v7();
    let legacy = make_event(
        char_uuid,
        2000,
        "vps",
        EventPayload::MemoryUpdated {
            slot: MemorySlot::Soul,
            source: MemoryUpdateSource::Dreaming,
            content: "Legacy dream update".into(),
            base_revision: 1,
            digested_event_ids: vec![digested],
            locked: None,
            resolves_conflict_id: None,
        },
    );
    let state = CoreState::fold(char_uuid, &[live, legacy]);
    assert_eq!(state.last_dreamed_at, Some(2000));
}
