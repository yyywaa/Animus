    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use uuid::Uuid;

    #[path = "../../tests/common/dream_fixture.rs"]
    mod dream_fixture;

    use dream_fixture::{DreamFixture, message, semantic_llm};

    use super::{
        DreamPrivacyScope, DreamRunConfig, DreamStopReason, DreamToolHost, DreamingEngine,
        build_scope_manifest, scan_dream_scopes,
    };
    use crate::core::{
        CharacterPolicy, CoreState, EventEnvelope, EventPayload, ExperienceCategory,
        ExperienceKind, ExperienceStatus, InputOrigin, MemorySlot, MemoryUpdateSource,
        ModelOutputItem,
    };
    use crate::runtime::RuntimeStreamEvent;
    use crate::storage::{DataPaths, SqliteStore, StoreHandle};

    fn open_store(character_uuid: Uuid) -> (PathBuf, StoreHandle) {
        let dir = std::env::temp_dir().join(format!("animus-dream-draft-{}", Uuid::now_v7()));
        let paths = DataPaths::from_root(&dir);
        let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
        sqlite
            .vault()
            .write()
            .unwrap()
            .ensure_character_dek(character_uuid)
            .unwrap();
        (dir, StoreHandle::spawn(sqlite))
    }

    fn scope_event(
        character_uuid: Uuid,
        occurred_at: i64,
        payload: EventPayload,
    ) -> EventEnvelope {
        EventEnvelope::new(
            Uuid::now_v7(),
            character_uuid,
            occurred_at,
            "test-device",
            payload,
        )
        .expect("valid event")
    }

    fn conversation_created(
        experience_id: Uuid,
        title: &str,
        kind: ExperienceKind,
        participants: BTreeSet<String>,
    ) -> EventPayload {
        EventPayload::ExperienceCreated {
            experience_id,
            title: Some(title.into()),
            summary: None,
            kind,
            participants,
            tags: BTreeSet::new(),
            category: ExperienceCategory::Conversation,
        }
    }

    #[test]
    fn scope_scan_groups_owner_directs_and_splits_peer_and_group() {
        let fixture = DreamFixture::new();
        let mut events = fixture.events_a.clone();
        let third_owner = Uuid::now_v7();
        events.push(scope_event(
            fixture.character_a,
            1_733_600_000_900,
            conversation_created(
                third_owner,
                "Third owner chat",
                ExperienceKind::Direct {
                    peer_user_id: fixture.owner.clone(),
                },
                BTreeSet::from([fixture.owner.clone()]),
            ),
        ));
        events.push(scope_event(
            fixture.character_a,
            1_733_600_000_910,
            EventPayload::InputRecorded {
                experience_id: third_owner,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(fixture.owner.clone()),
                content: "THIRD_OWNER_MSG".into(),
            },
        ));
        let state = CoreState::fold(fixture.character_a, &events);
        let scan = scan_dream_scopes(&state, &events);

        assert_eq!(scan.units.len(), 3, "one unit per privacy scope");
        let owner = scan
            .units
            .iter()
            .find(|unit| matches!(unit.scope, DreamPrivacyScope::OwnerDirect { .. }))
            .expect("owner direct scope");
        let mut owner_ids = owner.experience_ids.clone();
        owner_ids.sort();
        let mut expected = vec![fixture.exp_owner_1, fixture.exp_owner_2, third_owner];
        expected.sort();
        assert_eq!(owner_ids, expected);
        assert_eq!(
            owner
                .new_events
                .iter()
                .filter(|event| {
                    event.payload.experience_id() == Some(third_owner)
                })
                .count(),
            1
        );
        assert!(owner.active_new_speakers.contains(&fixture.owner));

        let peer = scan
            .units
            .iter()
            .find(|unit| matches!(unit.scope, DreamPrivacyScope::PeerDirect { .. }))
            .expect("peer direct scope");
        assert_eq!(peer.experience_ids, vec![fixture.exp_friend]);
        let group = scan
            .units
            .iter()
            .find(|unit| matches!(unit.scope, DreamPrivacyScope::Group { .. }))
            .expect("group scope");
        assert_eq!(group.experience_ids, vec![fixture.exp_group]);
        assert!(group.active_new_speakers.contains(&fixture.owner));
        assert!(group.active_new_speakers.contains(&fixture.friend));

        let mut streams: BTreeMap<Uuid, Vec<EventEnvelope>> = BTreeMap::new();
        for event in &events {
            if let Some(experience_id) = event.payload.experience_id() {
                streams
                    .entry(experience_id)
                    .or_default()
                    .push(event.clone());
            }
        }
        let manifest = build_scope_manifest(&state, owner, &streams);
        assert!(manifest.contains(&fixture.checkpoint_event_id.to_string()));
        assert!(manifest.contains("covered_time_range="));
        assert!(manifest.contains("new_count="));
    }

    #[test]
    fn scope_scan_never_requeues_dream_experiences() {
        let fixture = DreamFixture::new();
        let mut events = fixture.events_a.clone();
        let dream_experience = Uuid::now_v7();
        events.push(scope_event(
            fixture.character_a,
            1_733_600_001_000,
            EventPayload::ExperienceCreated {
                experience_id: dream_experience,
                title: Some("Dream".into()),
                summary: Some("A dream note".into()),
                kind: ExperienceKind::Direct {
                    peer_user_id: fixture.owner.clone(),
                },
                participants: BTreeSet::from([fixture.owner.clone()]),
                tags: BTreeSet::new(),
                category: ExperienceCategory::Dream,
            },
        ));
        events.push(scope_event(
            fixture.character_a,
            1_733_600_001_010,
            EventPayload::InputRecorded {
                experience_id: dream_experience,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(fixture.owner.clone()),
                content: "DREAM_SELF_CONTENT".into(),
            },
        ));
        let state = CoreState::fold(fixture.character_a, &events);
        let scan = scan_dream_scopes(&state, &events);

        assert!(
            scan.units
                .iter()
                .all(|unit| !unit.experience_ids.contains(&dream_experience)),
            "Dream experiences must never be scanned for recursion"
        );
        assert!(
            scan.orphan_events.iter().all(|event| {
                event.payload.experience_id() != Some(dream_experience)
            }),
            "Dream events must not escape into fail-closed orphan processing"
        );
    }

    fn manifest_fixture(count: usize) -> (CoreState, super::DreamScopeUnit) {
        let character_uuid = Uuid::now_v7();
        let experience_id = Uuid::now_v7();
        let owner = "owner".to_string();
        let mut events = vec![scope_event(
            character_uuid,
            1,
            EventPayload::CharacterPolicyUpdated {
                policy: CharacterPolicy::new(owner.clone()),
                base_revision: 0,
                auth_claim: None,
            },
        )];
        events.push(scope_event(
            character_uuid,
            2,
            conversation_created(
                experience_id,
                "Manifest chat",
                ExperienceKind::Direct {
                    peer_user_id: owner.clone(),
                },
                BTreeSet::from([owner.clone()]),
            ),
        ));
        for index in 0..count {
            events.push(scope_event(
                character_uuid,
                100 + index as i64,
                EventPayload::InputRecorded {
                    experience_id,
                    origin: InputOrigin::UserClient,
                    speaker_user_id: Some(owner.clone()),
                    content: format!("INLINE_MARKER_{index}"),
                },
            ));
        }
        let state = CoreState::fold(character_uuid, &events);
        let scan = scan_dream_scopes(&state, &events);
        assert_eq!(scan.units.len(), 1);
        let unit = scan.units.into_iter().next().unwrap();
        (state, unit)
    }

    #[test]
    fn scope_manifest_inlines_at_most_20_new_events() {
        let (state, unit) = manifest_fixture(20);
        let manifest = build_scope_manifest(&state, &unit, &BTreeMap::new());
        assert!(manifest.contains("new_count=20"));
        assert!(manifest.contains("inline; 20 total"));
        assert!(manifest.contains("[NEW]"));
        assert!(!manifest.contains("character_uuid"));
        assert!(!manifest.contains("source_device_id"));
        assert!(manifest.contains("INLINE_MARKER_0"));
        assert!(manifest.contains("INLINE_MARKER_19"));
    }

    #[test]
    fn scope_manifest_above_20_events_is_directory_only() {
        let (state, unit) = manifest_fixture(21);
        let manifest = build_scope_manifest(&state, &unit, &BTreeMap::new());
        assert!(manifest.contains("new_count=21"));
        assert!(manifest.contains("21 total; manifest only"));
        assert!(manifest.contains("experience_open"));
        assert!(manifest.contains("experience_expand_compact"));
        assert!(manifest.contains("experience_search"));
        assert!(!manifest.contains("INLINE_MARKER_0"));
        assert!(!manifest.contains("INLINE_MARKER_20"));
    }

    fn tool_names(tools: &[serde_json::Value]) -> BTreeSet<String> {
        tools
            .iter()
            .filter_map(|tool| tool.get("name").and_then(|name| name.as_str()))
            .map(str::to_string)
            .collect()
    }

    async fn open_scope_host_fixture(
        scope: DreamPrivacyScope,
        extra: Vec<EventEnvelope>,
    ) -> (PathBuf, StoreHandle, Uuid, Uuid, BTreeSet<String>) {
        let fixture = DreamFixture::new();
        let (dir, store) = open_store(fixture.character_a);
        let dream_experience_id = Uuid::now_v7();
        let (kind, participants) = match &scope {
            DreamPrivacyScope::OwnerDirect { owner_user_id } => (
                ExperienceKind::Direct {
                    peer_user_id: owner_user_id.clone(),
                },
                BTreeSet::from([owner_user_id.clone()]),
            ),
            DreamPrivacyScope::PeerDirect { peer_user_id } => (
                ExperienceKind::Direct {
                    peer_user_id: peer_user_id.clone(),
                },
                BTreeSet::from([peer_user_id.clone()]),
            ),
            DreamPrivacyScope::Group { participants } => {
                (ExperienceKind::Group, participants.clone())
            }
        };
        let mut events = fixture.events_a.clone();
        events.push(scope_event(
            fixture.character_a,
            1_733_600_002_000,
            EventPayload::ExperienceCreated {
                experience_id: dream_experience_id,
                title: Some("Dream".into()),
                summary: None,
                kind,
                participants: participants.clone(),
                tags: BTreeSet::from(["dream".to_string()]),
                category: ExperienceCategory::Dream,
            },
        ));
        events.extend(extra);
        store.append_local_batch(events).await.unwrap();
        (
            dir,
            store,
            fixture.character_a,
            dream_experience_id,
            participants,
        )
    }

    #[tokio::test]
    async fn dream_tool_schema_is_restricted_per_privacy_scope() {
        let owner_scope = DreamPrivacyScope::OwnerDirect {
            owner_user_id: "usr_owner".into(),
        };
        let (dir, store, cid, dream_id, speakers) =
            open_scope_host_fixture(owner_scope.clone(), vec![]).await;
        let mut state = store.load_core_state(cid).await.unwrap();
        let host = DreamToolHost {
            state: &mut state,
            character_uuid: cid,
            device_id: "test-device",
            dream_experience_id: dream_id,
            scope: owner_scope,
            active_new_speakers: speakers,
            store: &store,
            peer: None,
            cloud: None,
        };
        let owner_tools = tool_names(&host.definitions());
        for required in [
            "experience_list",
            "experience_search",
            "experience_open",
            "experience_expand_compact",
            "memory_update_soul",
            "memory_update_relationship",
            "memory_update_private",
            "skill_upsert_file",
            "skill_delete_file",
            "skill_delete",
            "dream_leave_note",
        ] {
            assert!(owner_tools.contains(required), "owner tool missing {required}");
        }
        for forbidden in ["run_js", "bash", "memory_read", "wake_rule_upsert"] {
            assert!(!owner_tools.contains(forbidden));
        }
        drop(host);
        let _ = std::fs::remove_dir_all(dir);

        let peer_scope = DreamPrivacyScope::PeerDirect {
            peer_user_id: "usr_friend".into(),
        };
        let (dir, store, cid, dream_id, speakers) =
            open_scope_host_fixture(peer_scope.clone(), vec![]).await;
        let mut state = store.load_core_state(cid).await.unwrap();
        let host = DreamToolHost {
            state: &mut state,
            character_uuid: cid,
            device_id: "test-device",
            dream_experience_id: dream_id,
            scope: peer_scope,
            active_new_speakers: speakers,
            store: &store,
            peer: None,
            cloud: None,
        };
        let peer_tools = tool_names(&host.definitions());
        assert!(peer_tools.contains("memory_update_private"));
        assert!(!peer_tools.contains("skill_upsert_file"));
        assert!(!peer_tools.contains("skill_delete"));
        drop(host);
        let _ = std::fs::remove_dir_all(dir);

        let group_scope = DreamPrivacyScope::Group {
            participants: BTreeSet::from(["usr_owner".to_string(), "usr_friend".to_string()]),
        };
        let (dir, store, cid, dream_id, speakers) =
            open_scope_host_fixture(group_scope.clone(), vec![]).await;
        let mut state = store.load_core_state(cid).await.unwrap();
        let host = DreamToolHost {
            state: &mut state,
            character_uuid: cid,
            device_id: "test-device",
            dream_experience_id: dream_id,
            scope: group_scope,
            active_new_speakers: speakers,
            store: &store,
            peer: None,
            cloud: None,
        };
        let group_tools = tool_names(&host.definitions());
        assert!(!group_tools.contains("memory_update_private"));
        assert!(!group_tools.contains("skill_upsert_file"));
        assert!(!group_tools.contains("skill_delete_file"));
        assert!(!group_tools.contains("skill_delete"));
        assert!(group_tools.contains("memory_update_relationship"));
        assert!(group_tools.contains("dream_leave_note"));
        drop(host);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn dream_dispatch_enforces_scope_pinning_and_live_state_sync() {
        let owner_scope = DreamPrivacyScope::OwnerDirect {
            owner_user_id: "usr_owner".into(),
        };
        let (dir, store, cid, dream_id, speakers) =
            open_scope_host_fixture(owner_scope.clone(), vec![]).await;
        let mut state = store.load_core_state(cid).await.unwrap();
        let mut host = DreamToolHost {
            state: &mut state,
            character_uuid: cid,
            device_id: "test-device",
            dream_experience_id: dream_id,
            scope: owner_scope,
            active_new_speakers: speakers,
            store: &store,
            peer: None,
            cloud: None,
        };
        assert!(
            host.dispatch("memory_update_relationship", &serde_json::json!({"user_id": "usr_other", "content": "x"}))
                .await
                .unwrap_err()
                .contains("forbidden")
        );
        host.dispatch(
            "memory_update_soul",
            &serde_json::json!({"content": "DREAM_SOUL_V2"}),
        )
        .await
        .unwrap();
        assert_eq!(
            host.state.memory_content(&MemorySlot::Soul),
            "DREAM_SOUL_V2"
        );
        assert_eq!(host.state.memory_revision(&MemorySlot::Soul), 1);
        // The in-memory state advanced, so a second live write uses revision 1.
        host.dispatch(
            "memory_update_soul",
            &serde_json::json!({"content": "DREAM_SOUL_V3"}),
        )
        .await
        .unwrap();
        assert_eq!(
            host.state.memory_content(&MemorySlot::Soul),
            "DREAM_SOUL_V3"
        );
        assert_eq!(host.state.memory_revision(&MemorySlot::Soul), 2);
        assert!(
            host.dispatch("run_js", &serde_json::json!({"code": "return 1"}))
                .await
                .is_err()
        );
        drop(host);
        let _ = std::fs::remove_dir_all(dir);

        let peer_scope = DreamPrivacyScope::PeerDirect {
            peer_user_id: "usr_friend".into(),
        };
        let (dir, store, cid, dream_id, speakers) =
            open_scope_host_fixture(peer_scope.clone(), vec![]).await;
        let mut state = store.load_core_state(cid).await.unwrap();
        let mut host = DreamToolHost {
            state: &mut state,
            character_uuid: cid,
            device_id: "test-device",
            dream_experience_id: dream_id,
            scope: peer_scope,
            active_new_speakers: speakers,
            store: &store,
            peer: None,
            cloud: None,
        };
        assert!(
            host.dispatch("skill_upsert_file", &serde_json::json!({"slug": "x", "content": "x", "reason": "x"}))
                .await
                .unwrap_err()
                .contains("forbidden")
        );
        assert!(
            host.dispatch("memory_update_private", &serde_json::json!({"user_id": "usr_owner", "layer": "recent", "content": "x"}))
                .await
                .unwrap_err()
                .contains("forbidden")
        );
        host.dispatch(
            "memory_update_private",
            &serde_json::json!({"layer": "recent", "content": "FRIEND_RECENT"}),
        )
        .await
        .unwrap();
        assert_eq!(
            host.state
                .memory_content(&MemorySlot::PrivateRecent {
                    user_id: "usr_friend".into()
                }),
            "FRIEND_RECENT"
        );
        drop(host);
        let _ = std::fs::remove_dir_all(dir);

        let group_scope = DreamPrivacyScope::Group {
            participants: BTreeSet::from(["usr_owner".to_string(), "usr_friend".to_string()]),
        };
        let (dir, store, cid, dream_id, _speakers) =
            open_scope_host_fixture(group_scope.clone(), vec![]).await;
        let mut state = store.load_core_state(cid).await.unwrap();
        let mut host = DreamToolHost {
            state: &mut state,
            character_uuid: cid,
            device_id: "test-device",
            dream_experience_id: dream_id,
            scope: group_scope,
            active_new_speakers: BTreeSet::from(["usr_owner".to_string()]),
            store: &store,
            peer: None,
            cloud: None,
        };
        assert!(
            host.dispatch("memory_update_private", &serde_json::json!({"layer": "recent", "content": "x"}))
                .await
                .unwrap_err()
                .contains("forbidden")
        );
        assert!(
            host.dispatch("memory_update_relationship", &serde_json::json!({"user_id": "usr_friend", "content": "x"}))
                .await
                .unwrap_err()
                .contains("forbidden")
        );
        host.dispatch(
            "memory_update_relationship",
            &serde_json::json!({"user_id": "usr_owner", "content": "GROUP_OWNER_REL"}),
        )
        .await
        .unwrap();
        assert_eq!(
            host.state.memory_content(&MemorySlot::Relationship {
                user_id: "usr_owner".into()
            }),
            "GROUP_OWNER_REL"
        );
        drop(host);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn locked_memory_pages_reject_dream_writes() {
        let fixture = DreamFixture::new();
        let owner_scope = DreamPrivacyScope::OwnerDirect {
            owner_user_id: fixture.owner.clone(),
        };
        let extra = vec![
            scope_event(
                fixture.character_a,
                1_733_600_001_000,
                EventPayload::MemoryUpdated {
                    slot: MemorySlot::Soul,
                    source: MemoryUpdateSource::Manual,
                    content: "LOCKED_SOUL".into(),
                    base_revision: 0,
                    digested_event_ids: vec![],
                    locked: Some(true),
                    resolves_conflict_id: None,
                },
            ),
            scope_event(
                fixture.character_a,
                1_733_600_001_001,
                EventPayload::MemoryUpdated {
                    slot: MemorySlot::PrivateRecent {
                        user_id: fixture.owner.clone(),
                    },
                    source: MemoryUpdateSource::Manual,
                    content: "LOCKED_RECENT".into(),
                    base_revision: 0,
                    digested_event_ids: vec![],
                    locked: Some(true),
                    resolves_conflict_id: None,
                },
            ),
        ];
        let (dir, store, cid, dream_id, speakers) =
            open_scope_host_fixture(owner_scope.clone(), extra).await;
        let mut state = store.load_core_state(cid).await.unwrap();
        let mut host = DreamToolHost {
            state: &mut state,
            character_uuid: cid,
            device_id: "test-device",
            dream_experience_id: dream_id,
            scope: owner_scope,
            active_new_speakers: speakers,
            store: &store,
            peer: None,
            cloud: None,
        };
        assert!(
            host.dispatch("memory_update_soul", &serde_json::json!({"content": "NEW"}))
                .await
                .unwrap_err()
                .contains("locked")
        );
        assert!(
            host.dispatch("memory_update_private", &serde_json::json!({"layer": "recent", "content": "NEW"}))
                .await
                .unwrap_err()
                .contains("locked")
        );
        drop(host);
        let events = store.load_events(cid).await.unwrap();
        assert!(
            events.iter().all(|event| !matches!(
                &event.payload,
                EventPayload::MemoryUpdated { source: MemoryUpdateSource::Dreaming, .. }
            )),
            "locked slots must not receive Dreaming writes"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn habitat_notebook_slug_bypasses_are_rejected_in_owner_dreams() {
        let owner_scope = DreamPrivacyScope::OwnerDirect {
            owner_user_id: "usr_owner".into(),
        };
        let (dir, store, cid, dream_id, speakers) =
            open_scope_host_fixture(owner_scope.clone(), vec![]).await;
        let mut state = store.load_core_state(cid).await.unwrap();
        let mut host = DreamToolHost {
            state: &mut state,
            character_uuid: cid,
            device_id: "test-device",
            dream_experience_id: dream_id,
            scope: owner_scope,
            active_new_speakers: speakers,
            store: &store,
            peer: None,
            cloud: None,
        };
        let habitat = "nest-0123456789abcdef0123456789abcdef";
        for (name, args) in [
            (
                "skill_upsert_file",
                serde_json::json!({
                    "slug": format!("skill://{}", habitat.to_uppercase()),
                    "content": "x",
                    "reason": "bypass"
                }),
            ),
            (
                "skill_delete_file",
                serde_json::json!({
                    "slug": format!("  {}  ", habitat.to_uppercase()),
                    "path": "refs/a.md",
                    "reason": "bypass"
                }),
            ),
            (
                "skill_delete",
                serde_json::json!({"slug": habitat.to_uppercase(), "reason": "bypass"}),
            ),
        ] {
            let error = host.dispatch(name, &args).await.unwrap_err();
            assert!(
                error.contains("forbidden") || error.contains("habitat"),
                "{name} should reject habitat notebook, got {error}"
            );
        }
        drop(host);
        let events = store.load_events(cid).await.unwrap();
        assert!(
            events
                .iter()
                .all(|event| !matches!(event.payload, EventPayload::SkillChanged { .. })),
            "rejected habitat attempts must not append SkillChanged"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn dream_leave_note_returns_length_error_and_recovers() {
        let owner_scope = DreamPrivacyScope::OwnerDirect {
            owner_user_id: "usr_owner".into(),
        };
        let (dir, store, cid, dream_id, speakers) =
            open_scope_host_fixture(owner_scope.clone(), vec![]).await;
        let mut state = store.load_core_state(cid).await.unwrap();
        let mut host = DreamToolHost {
            state: &mut state,
            character_uuid: cid,
            device_id: "test-device",
            dream_experience_id: dream_id,
            scope: owner_scope,
            active_new_speakers: speakers,
            store: &store,
            peer: None,
            cloud: None,
        };
        let too_long = "x".repeat(1001);
        let error = host
            .dispatch("dream_leave_note", &serde_json::json!({"summary": too_long}))
            .await
            .unwrap_err();
        assert!(error.contains("1000") || error.contains("too long"), "{error}");
        assert_eq!(
            host.state
                .experiences
                .get(&dream_id)
                .and_then(|exp| exp.summary.as_deref()),
            None
        );
        host.dispatch(
            "dream_leave_note",
            &serde_json::json!({"summary": "A short note to my waking self."}),
        )
        .await
        .unwrap();
        assert_eq!(
            host.state
                .experiences
                .get(&dream_id)
                .and_then(|exp| exp.summary.as_deref()),
            Some("A short note to my waking self.")
        );
        drop(host);
        let reloaded = store.load_core_state(cid).await.unwrap();
        assert_eq!(
            reloaded
                .experiences
                .get(&dream_id)
                .and_then(|exp| exp.summary.as_deref()),
            Some("A short note to my waking self.")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    fn three_owner_direct_events() -> (Uuid, String, Vec<EventEnvelope>, Vec<Uuid>) {
        let cid = Uuid::now_v7();
        let owner = "usr_owner".to_string();
        let mut events = vec![scope_event(
            cid,
            1,
            EventPayload::CharacterPolicyUpdated {
                policy: CharacterPolicy::new(owner.clone()),
                base_revision: 0,
                auth_claim: None,
            },
        )];
        let mut input_ids = Vec::new();
        for index in 0..3 {
            let experience_id = Uuid::now_v7();
            events.push(scope_event(
                cid,
                100 + index,
                conversation_created(
                    experience_id,
                    &format!("Owner chat {index}"),
                    ExperienceKind::Direct {
                        peer_user_id: owner.clone(),
                    },
                    BTreeSet::from([owner.clone()]),
                ),
            ));
            let input = scope_event(
                cid,
                200 + index,
                EventPayload::InputRecorded {
                    experience_id,
                    origin: InputOrigin::UserClient,
                    speaker_user_id: Some(owner.clone()),
                    content: format!("OWNER_MSG_{index}"),
                },
            );
            input_ids.push(input.event_id);
            events.push(input);
        }
        (cid, owner, events, input_ids)
    }

    #[tokio::test]
    async fn continuous_dream_merges_three_owner_experiences_into_one_streaming_dream() {
        let (cid, owner, events, input_ids) = three_owner_direct_events();
        let (dir, store) = open_store(cid);
        store.append_local_batch(events).await.unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let call_counter = calls.clone();
        let (_concrete, llm) = semantic_llm(move |_call| {
            match call_counter.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "soul_call".into(),
                    tool_name: "memory_update_soul".into(),
                    arguments_json: r#"{"content":"CONTINUOUS_DREAM_SOUL"}"#.into(),
                }]),
                1 => Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "private_call".into(),
                    tool_name: "memory_update_private".into(),
                    arguments_json: r#"{"layer":"recent","content":"CONTINUOUS_DREAM_RECENT"}"#
                        .into(),
                }]),
                _ => Ok(vec![message("dream complete")]),
            }
        });

        let stream_events = Arc::new(Mutex::new(Vec::<RuntimeStreamEvent>::new()));
        let stream_sink = stream_events.clone();
        let state_events = Arc::new(Mutex::new(Vec::<(bool, Option<Uuid>)>::new()));
        let state_sink = state_events.clone();
        let result = DreamingEngine::run(
            DreamRunConfig {
                character_uuid: cid,
                character_id: "test-char",
                base_instructions: "BASE_IDENTITY_MARKER",
                device_id: "test-device",
                model: "test-model",
                reasoning_effort: None,
                emit_stream: Some(Arc::new(move |event| {
                    stream_sink.lock().unwrap().push(event);
                })),
                emit_state: Some(Arc::new(move |running, dream_id| {
                    state_sink.lock().unwrap().push((running, dream_id));
                })),
            },
            &store,
            &llm,
            None,
            None,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
        match result.outcome {
            super::DreamOutcome::Updated {
                digested_count,
                experiences_processed,
                updated_layers,
            } => {
                assert_eq!(digested_count, 3);
                assert_eq!(experiences_processed, 3);
                assert!(updated_layers.contains(&MemorySlot::Soul));
                assert!(updated_layers.contains(&MemorySlot::PrivateRecent {
                    user_id: owner.clone()
                }));
            }
            other => panic!("expected Updated outcome, got {other:?}"),
        }
        assert_eq!(result.stop_reason, DreamStopReason::Completed);
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        let (state, stored_events) = store.load_state_and_events(cid).await.unwrap();
        let dreams: Vec<_> = state
            .experiences
            .values()
            .filter(|exp| exp.category == ExperienceCategory::Dream)
            .collect();
        assert_eq!(dreams.len(), 1);
        let dream = dreams[0];
        assert_eq!(dream.status, ExperienceStatus::Completed);
        assert_eq!(dream.participants, BTreeSet::from([owner.clone()]));
        assert!(dream.tags.contains("dream"));
        assert_eq!(
            state.memory_content(&MemorySlot::Soul),
            "CONTINUOUS_DREAM_SOUL"
        );
        assert_eq!(
            state.memory_content(&MemorySlot::PrivateRecent {
                user_id: owner.clone()
            }),
            "CONTINUOUS_DREAM_RECENT"
        );
        let digested = state.all_digested_event_ids();
        for input in &input_ids {
            assert!(digested.contains(input));
        }
        let step_count = stored_events
            .iter()
            .filter(|event| {
                matches!(
                    &event.payload,
                    EventPayload::AgentStepCompleted { experience_id, .. }
                        if *experience_id == dream.experience_id
                )
            })
            .count();
        assert_eq!(step_count, 3, "every model step is persisted to the dream stream");
        assert!(
            stored_events.iter().all(|event| !matches!(
                &event.payload,
                EventPayload::ExperienceCreated { title: Some(title), .. }
                    if title == "给醒来的自己"
            )),
            "continuous dreaming must not emit the old waking-letter duplicate"
        );
        let recorded_streams = stream_events.lock().unwrap();
        assert!(recorded_streams.iter().any(|event| matches!(
            event,
            RuntimeStreamEvent::TurnStarted { experience_id, .. }
                if *experience_id == dream.experience_id
        )));
        assert!(recorded_streams.iter().any(|event| matches!(
            event,
            RuntimeStreamEvent::StepCommitted { step: 0, .. }
        )));
        assert!(recorded_streams.iter().any(|event| matches!(
            event,
            RuntimeStreamEvent::TurnCompleted { experience_id, final_message: Some(_), .. }
                if *experience_id == dream.experience_id
        )));
        let recorded_states = state_events.lock().unwrap();
        assert!(recorded_states.contains(&(true, Some(dream.experience_id))));
        assert!(recorded_states.contains(&(false, Some(dream.experience_id))));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn continuous_dream_isolates_owner_peer_and_group_scopes() {
        let fixture = DreamFixture::new();
        let (dir, store) = open_store(fixture.character_a);
        store
            .append_local_batch(fixture.events_a.clone())
            .await
            .unwrap();
        let (concrete, llm) = semantic_llm(|_call| Ok(vec![message("scope complete")]));
        let result = DreamingEngine::run(
            DreamRunConfig {
                character_uuid: fixture.character_a,
                character_id: "test-char",
                base_instructions: "BASE",
                device_id: "test-device",
                model: "test-model",
                reasoning_effort: None,
                emit_stream: None,
                emit_state: None,
            },
            &store,
            &llm,
            None,
            None,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
        assert_eq!(result.stop_reason, DreamStopReason::Completed);
        let calls = concrete.calls();
        assert_eq!(calls.len(), 3, "one continuous session per privacy scope");

        let owner_call = calls
            .iter()
            .find(|call| call.text().contains("Changed Experiences (owner_direct)"))
            .expect("owner scope call");
        assert!(owner_call.text().contains("E1_POST_COMPACT_SYNC_MSG"));
        assert!(!owner_call.text().contains("FRIEND_ONLY_SECRET_TOKEN"));
        assert!(!owner_call.text().contains("GROUP_OWNER_MSG"));
        let owner_tools = tool_names(&owner_call.tools);
        assert!(owner_tools.contains("memory_update_private"));
        assert!(owner_tools.contains("skill_upsert_file"));

        let peer_call = calls
            .iter()
            .find(|call| call.text().contains("Changed Experiences (peer_direct)"))
            .expect("peer scope call");
        assert!(peer_call.text().contains("FRIEND_ONLY_SECRET_TOKEN"));
        assert!(!peer_call.text().contains("E1_POST_COMPACT_SYNC_MSG"));
        assert!(!peer_call.text().contains("GROUP_OWNER_MSG"));
        let peer_tools = tool_names(&peer_call.tools);
        assert!(peer_tools.contains("memory_update_private"));
        assert!(!peer_tools.contains("skill_upsert_file"));

        let group_call = calls
            .iter()
            .find(|call| call.text().contains("Changed Experiences (group)"))
            .expect("group scope call");
        assert!(group_call.text().contains("GROUP_OWNER_MSG"));
        assert!(group_call.text().contains("GROUP_FRIEND_MSG"));
        assert!(!group_call.text().contains("FRIEND_ONLY_SECRET_TOKEN"));
        assert!(!group_call.text().contains("E1_POST_COMPACT_SYNC_MSG"));
        let group_tools = tool_names(&group_call.tools);
        assert!(!group_tools.contains("memory_update_private"));
        assert!(!group_tools.contains("skill_upsert_file"));

        let (state, _) = store.load_state_and_events(fixture.character_a).await.unwrap();
        let dreams: Vec<_> = state
            .experiences
            .values()
            .filter(|exp| exp.category == ExperienceCategory::Dream)
            .collect();
        assert_eq!(dreams.len(), 3);
        assert!(dreams.iter().all(|exp| exp.status == ExperienceStatus::Completed));
        assert_eq!(
            dreams
                .iter()
                .filter(|exp| matches!(
                    exp.kind,
                    ExperienceKind::Direct { ref peer_user_id } if peer_user_id == &fixture.owner
                ))
                .count(),
            1
        );
        assert_eq!(
            dreams
                .iter()
                .filter(|exp| matches!(
                    exp.kind,
                    ExperienceKind::Direct { ref peer_user_id } if peer_user_id == &fixture.friend
                ))
                .count(),
            1
        );
        assert_eq!(
            dreams
                .iter()
                .filter(|exp| matches!(exp.kind, ExperienceKind::Group))
                .count(),
            1
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cancelled_dream_keeps_live_memory_but_writes_no_checkpoint() {
        let (cid, _owner, events, input_ids) = three_owner_direct_events();
        let (dir, store) = open_store(cid);
        store.append_local_batch(events).await.unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_handler = cancel.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let call_counter = calls.clone();
        let (_concrete, llm) = semantic_llm(move |_call| {
            match call_counter.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "soul_call".into(),
                    tool_name: "memory_update_soul".into(),
                    arguments_json: r#"{"content":"CANCELLED_DREAM_SOUL"}"#.into(),
                }]),
                _ => {
                    cancel_handler.store(true, Ordering::SeqCst);
                    Ok(vec![message("stop here")])
                }
            }
        });
        let result = DreamingEngine::run(
            DreamRunConfig {
                character_uuid: cid,
                character_id: "test-char",
                base_instructions: "BASE",
                device_id: "test-device",
                model: "test-model",
                reasoning_effort: None,
                emit_stream: None,
                emit_state: None,
            },
            &store,
            &llm,
            None,
            None,
            cancel,
        )
        .await
        .unwrap();
        assert_eq!(result.stop_reason, DreamStopReason::Cancelled);
        assert_eq!(
            result.outcome,
            super::DreamOutcome::Updated {
                digested_count: 0,
                experiences_processed: 0,
                updated_layers: vec![MemorySlot::Soul],
            }
        );
        let (state, stored_events) = store.load_state_and_events(cid).await.unwrap();
        assert_eq!(
            state.memory_content(&MemorySlot::Soul),
            "CANCELLED_DREAM_SOUL"
        );
        let digested = state.all_digested_event_ids();
        for input in &input_ids {
            assert!(!digested.contains(input), "cancelled dream must not digest sources");
        }
        assert!(!stored_events.iter().any(|event| matches!(
            event.payload,
            EventPayload::DreamCheckpointRecorded { .. }
        )));
        let dream = state
            .experiences
            .values()
            .find(|exp| exp.category == ExperienceCategory::Dream)
            .expect("dream experience");
        assert_eq!(dream.status, ExperienceStatus::Completed);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn rerunning_dream_immediately_makes_zero_llm_calls() {
        let (cid, _owner, events, _input_ids) = three_owner_direct_events();
        let (dir, store) = open_store(cid);
        store.append_local_batch(events).await.unwrap();
        let (concrete, llm) = semantic_llm(|_call| Ok(vec![message("done")]));
        let config = || DreamRunConfig {
            character_uuid: cid,
            character_id: "test-char",
            base_instructions: "BASE",
            device_id: "test-device",
            model: "test-model",
            reasoning_effort: None,
            emit_stream: None,
            emit_state: None,
        };
        let first = DreamingEngine::run(
            config(),
            &store,
            &llm,
            None,
            None,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
        assert_eq!(first.stop_reason, DreamStopReason::Completed);
        assert_eq!(concrete.call_count(), 1);
        let second = DreamingEngine::run(
            config(),
            &store,
            &llm,
            None,
            None,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
        assert_eq!(second.stop_reason, DreamStopReason::Completed);
        assert!(matches!(second.outcome, super::DreamOutcome::SkippedNoNewEvents));
        assert_eq!(
            concrete.call_count(),
            1,
            "the Dream experience itself must never be re-queued"
        );
        let (state, _) = store.load_state_and_events(cid).await.unwrap();
        assert_eq!(
            state
                .experiences
                .values()
                .filter(|exp| exp.category == ExperienceCategory::Dream)
                .count(),
            1
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn fatal_dream_error_marks_dream_completed_without_checkpoint() {
        let (cid, _owner, events, input_ids) = three_owner_direct_events();
        let (dir, store) = open_store(cid);
        store.append_local_batch(events).await.unwrap();
        let (_concrete, llm) = semantic_llm(|_call| Err("provider exploded".to_string()));
        let result = DreamingEngine::run(
            DreamRunConfig {
                character_uuid: cid,
                character_id: "test-char",
                base_instructions: "BASE",
                device_id: "test-device",
                model: "test-model",
                reasoning_effort: None,
                emit_stream: None,
                emit_state: None,
            },
            &store,
            &llm,
            None,
            None,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
        assert!(matches!(result.stop_reason, DreamStopReason::Failed(_)));
        let (state, stored_events) = store.load_state_and_events(cid).await.unwrap();
        for input in &input_ids {
            assert!(!state.all_digested_event_ids().contains(input));
        }
        assert!(!stored_events.iter().any(|event| matches!(
            event.payload,
            EventPayload::DreamCheckpointRecorded { .. }
        )));
        let dream = state
            .experiences
            .values()
            .find(|exp| exp.category == ExperienceCategory::Dream)
            .expect("failed dream should still be recorded");
        assert_eq!(dream.status, ExperienceStatus::Completed);
        let _ = std::fs::remove_dir_all(dir);
    }

#[test]
fn dream_pages_resume_after_last_whole_event() {
    let large = "中".repeat(9000);
    let page = super::dream_tool_output(serde_json::json!({
        "offset": 5, "total": 7, "events": [large, "next"]
    }));
    let result: serde_json::Value = serde_json::from_str(&page).unwrap();
    assert_eq!(result["events"], serde_json::json!([large]));
    assert_eq!(result["next_offset"], 6);
    let other = serde_json::json!({"hits": [large]});
    assert_eq!(super::dream_tool_output(other.clone()), other.to_string());
}
