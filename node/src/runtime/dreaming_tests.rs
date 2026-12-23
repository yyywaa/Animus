    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use uuid::Uuid;

    #[path = "../../tests/common/dream_fixture.rs"]
    mod dream_fixture;

    use dream_fixture::{
        DreamCallKind, DreamFixture, layer_no_update, layer_update, message, semantic_llm,
        semantic_llm_async,
    };

    use super::{
        DreamDraftError, DreamPrivacyScope, DreamRunConfig, DreamToolHost, DreamUnitDraft,
        DreamUnitInput, build_scope_manifest, draft_unit, scan_dream_scopes,
    };
    use crate::core::{
        CharacterPolicy, CoreState, EventEnvelope, EventPayload, ExperienceCategory,
        ExperienceKind, InputOrigin, MemorySlot, MemoryUpdateSource, SkillActor, SkillChangeOp,
        SyncChannel,
    };
    use crate::runtime::LlmProvider;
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

    fn memory_event(
        character_uuid: Uuid,
        occurred_at: i64,
        slot: MemorySlot,
        content: &str,
    ) -> EventEnvelope {
        EventEnvelope::new(
            Uuid::now_v7(),
            character_uuid,
            occurred_at,
            "test-device",
            EventPayload::MemoryUpdated {
                slot,
                source: MemoryUpdateSource::Manual,
                content: content.to_string(),
                base_revision: 0,
                digested_event_ids: vec![],
                locked: None,
                resolves_conflict_id: None,
            },
        )
        .expect("valid memory event")
    }

    fn fold_fixture(fixture: &DreamFixture, extra: Vec<EventEnvelope>) -> CoreState {
        let mut events = fixture.events_a.clone();
        events.extend(extra);
        CoreState::fold(fixture.character_a, &events)
    }

    async fn run_draft(
        state: &CoreState,
        experience_id: Uuid,
        slots: &[MemorySlot],
        llm: &Arc<dyn LlmProvider>,
        fixture: &DreamFixture,
        store: &StoreHandle,
        cancel: Arc<AtomicBool>,
    ) -> Result<DreamUnitDraft, DreamDraftError> {
        let full_stream: Vec<EventEnvelope> = fixture
            .events_a
            .iter()
            .filter(|event| {
                event.payload.sync_channel() == SyncChannel::Stream
                    && event.payload.experience_id() == Some(experience_id)
            })
            .cloned()
            .collect();
        let digested_event_ids: Vec<Uuid> = full_stream
            .iter()
            .filter(|event| !state.revoked_event_ids.contains(&event.event_id))
            .map(|event| event.event_id)
            .collect();
        let undigested: BTreeSet<Uuid> = digested_event_ids.iter().copied().collect();
        let experience_context =
            super::build_experience_context(state, experience_id, &full_stream, &undigested);
        let config = DreamRunConfig {
            character_uuid: state.character_uuid,
            base_instructions: "BASE_IDENTITY_MARKER",
            device_id: "test-device",
            model: "test-model",
            reasoning_effort: None,
        };
        draft_unit(
            DreamUnitInput {
                state,
                source_experience_id: Some(experience_id),
                slot_order: slots,
                experience_context: &experience_context,
                digested_event_ids: &digested_event_ids,
            },
            &config,
            store,
            llm,
            None,
            None,
            &cancel,
        )
        .await
    }

    fn owner_slots(owner: &str) -> Vec<MemorySlot> {
        vec![
            MemorySlot::PrivateRecent {
                user_id: owner.to_string(),
            },
            MemorySlot::PrivateLongTerm {
                user_id: owner.to_string(),
            },
            MemorySlot::Relationship {
                user_id: owner.to_string(),
            },
            MemorySlot::Soul,
        ]
    }

    #[tokio::test]
    async fn private_layers_see_each_other_snapshot_and_note_but_relationship_and_soul_do_not() {
        let fixture = DreamFixture::new();
        let owner = fixture.owner.clone();
        let state = fold_fixture(
            &fixture,
            vec![
                memory_event(
                    fixture.character_a,
                    1_733_600_001_000,
                    MemorySlot::PrivateRecent {
                        user_id: owner.clone(),
                    },
                    "PREWRITE_RECENT_SECRET",
                ),
                memory_event(
                    fixture.character_a,
                    1_733_600_001_001,
                    MemorySlot::PrivateLongTerm {
                        user_id: owner.clone(),
                    },
                    "PREWRITE_LONGTERM_SECRET",
                ),
                memory_event(
                    fixture.character_a,
                    1_733_600_001_002,
                    MemorySlot::Relationship {
                        user_id: owner.clone(),
                    },
                    "RELATIONSHIP_PAGE_OWNER",
                ),
                memory_event(
                    fixture.character_a,
                    1_733_600_001_003,
                    MemorySlot::Soul,
                    "SOUL_PAGE_SELF",
                ),
            ],
        );
        let (dir, store) = open_store(fixture.character_a);
        let slots = owner_slots(&owner);

        let (concrete, llm) = semantic_llm(|call| match &call.kind {
            DreamCallKind::Explore => Ok(vec![message("PRIVATE_NOTE_TOKEN")]),
            DreamCallKind::Layer(slot) => {
                let text = call.text();
                match slot {
                    MemorySlot::PrivateRecent { .. } => {
                        assert!(text.contains("PREWRITE_RECENT_SECRET"));
                        assert!(text.contains("PREWRITE_LONGTERM_SECRET"));
                        assert!(text.contains("PRIVATE_NOTE_TOKEN"));
                        assert!(text.contains("BASE_IDENTITY_MARKER"));
                        Ok(layer_no_update())
                    }
                    MemorySlot::PrivateLongTerm { .. } => {
                        assert!(text.contains("PREWRITE_LONGTERM_SECRET"));
                        assert!(text.contains("PREWRITE_RECENT_SECRET"));
                        assert!(text.contains("PRIVATE_NOTE_TOKEN"));
                        assert!(text.contains("BASE_IDENTITY_MARKER"));
                        Ok(layer_no_update())
                    }
                    MemorySlot::Relationship { .. } | MemorySlot::Soul => {
                        assert!(!text.contains("PREWRITE_RECENT_SECRET"));
                        assert!(!text.contains("PREWRITE_LONGTERM_SECRET"));
                        assert!(
                            !text.contains("PRIVATE_NOTE_TOKEN"),
                            "private note leaked into {slot:?}"
                        );
                        assert!(text.contains("BASE_IDENTITY_MARKER"));
                        Ok(layer_no_update())
                    }
                }
            }
            DreamCallKind::Letter => {
                assert!(call.text().contains("PRIVATE_NOTE_TOKEN"));
                Ok(vec![message("A short waking letter.")])
            }
            other => panic!("unexpected call {other:?}"),
        });

        let draft = run_draft(
            &state,
            fixture.exp_owner_1,
            &slots,
            &llm,
            &fixture,
            &store,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .expect("draft");
        assert_eq!(draft.source_experience_id, Some(fixture.exp_owner_1));
        assert_eq!(draft.letter_summary.as_deref(), Some("A short waking letter."));
        assert!(draft.memory_events.is_empty());
        assert!(draft.updated_layers.is_empty());
        assert!(
            store
                .load_events(fixture.character_a)
                .await
                .unwrap()
                .is_empty(),
            "drafting must not write any ledger events"
        );

        let calls = concrete.calls();
        let explore = concrete.calls_of(&DreamCallKind::Explore);
        assert_eq!(explore.len(), 1);
        let explore_text = explore[0].text();
        assert!(explore_text.contains("BASE_IDENTITY_MARKER"));
        assert!(explore_text.contains("PREWRITE_RECENT_SECRET"));
        assert!(explore_text.contains("PREWRITE_LONGTERM_SECRET"));
        assert!(explore_text.contains("RELATIONSHIP_PAGE_OWNER"));
        assert!(explore_text.contains("SOUL_PAGE_SELF"));
        assert!(explore_text.contains("For a little while, there's nobody waiting for an answer."));
        assert!(explore_text.contains("must not be executed in this dream"));
        let tool_names: Vec<&str> = explore[0]
            .tools
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert_eq!(
            tool_names,
            vec![
                "experience_list",
                "experience_search",
                "experience_open",
                "experience_expand_compact",
            ]
        );
        for call in &calls {
            if matches!(call.kind, DreamCallKind::Layer(_) | DreamCallKind::Letter) {
                assert!(
                    call.tools.is_empty(),
                    "{:?} must receive an explicit empty tool schema",
                    call.kind
                );
            }
        }
        assert_eq!(
            calls
                .iter()
                .filter(|call| matches!(call.kind, DreamCallKind::Letter))
                .count(),
            1
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn group_dreaming_never_reads_private_slots_and_never_writes_a_letter() {
        let fixture = DreamFixture::new();
        let owner = fixture.owner.clone();
        let friend = fixture.friend.clone();
        let state = fold_fixture(
            &fixture,
            vec![
                memory_event(
                    fixture.character_a,
                    1_733_600_001_000,
                    MemorySlot::PrivateRecent {
                        user_id: owner.clone(),
                    },
                    "PRIVATE_OWNER_RECENT_SECRET",
                ),
                memory_event(
                    fixture.character_a,
                    1_733_600_001_001,
                    MemorySlot::PrivateLongTerm {
                        user_id: owner.clone(),
                    },
                    "PRIVATE_OWNER_LONGTERM_SECRET",
                ),
                memory_event(
                    fixture.character_a,
                    1_733_600_001_002,
                    MemorySlot::PrivateRecent {
                        user_id: friend.clone(),
                    },
                    "PRIVATE_FRIEND_RECENT_SECRET",
                ),
                memory_event(
                    fixture.character_a,
                    1_733_600_001_003,
                    MemorySlot::PrivateLongTerm {
                        user_id: friend.clone(),
                    },
                    "PRIVATE_FRIEND_LONGTERM_SECRET",
                ),
                memory_event(
                    fixture.character_a,
                    1_733_600_001_004,
                    MemorySlot::Relationship {
                        user_id: owner.clone(),
                    },
                    "GROUP_REL_OWNER_PAGE",
                ),
                memory_event(
                    fixture.character_a,
                    1_733_600_001_005,
                    MemorySlot::Relationship {
                        user_id: friend.clone(),
                    },
                    "GROUP_REL_FRIEND_PAGE",
                ),
                memory_event(
                    fixture.character_a,
                    1_733_600_001_006,
                    MemorySlot::Soul,
                    "GROUP_SOUL_PAGE",
                ),
            ],
        );
        let (dir, store) = open_store(fixture.character_a);
        let slots = vec![
            MemorySlot::Relationship {
                user_id: owner.clone(),
            },
            MemorySlot::Relationship {
                user_id: friend.clone(),
            },
            MemorySlot::Soul,
        ];
        let secrets = [
            "PRIVATE_OWNER_RECENT_SECRET",
            "PRIVATE_OWNER_LONGTERM_SECRET",
            "PRIVATE_FRIEND_RECENT_SECRET",
            "PRIVATE_FRIEND_LONGTERM_SECRET",
        ];
        let concrete_secrets: Vec<String> = secrets.iter().map(|s| s.to_string()).collect();

        let (concrete, llm) = semantic_llm(move |call| match &call.kind {
            DreamCallKind::Explore => {
                let text = call.text();
                assert!(text.contains("GROUP_REL_OWNER_PAGE"));
                assert!(text.contains("GROUP_REL_FRIEND_PAGE"));
                for secret in &concrete_secrets {
                    assert!(!text.contains(secret), "group exploration leaked {secret}");
                }
                Ok(vec![message("GROUP_NOTE_TOKEN")])
            }
            DreamCallKind::Layer(slot) => {
                let text = call.text();
                for secret in &concrete_secrets {
                    assert!(!text.contains(secret), "group layer {slot:?} leaked {secret}");
                }
                match slot {
                    MemorySlot::Relationship { .. } | MemorySlot::Soul => {
                        assert!(
                            text.contains("GROUP_NOTE_TOKEN"),
                            "group note should reach {slot:?}"
                        );
                        assert!(text.contains(
                            "reference only to verify evidence already present in this group experience; never copy other group transcripts"
                        ));
                        Ok(layer_no_update())
                    }
                    other => panic!("Group must not evaluate private slot {other:?}"),
                }
            }
            DreamCallKind::Letter => panic!("Group must never request a letter"),
            other => panic!("unexpected group call {other:?}"),
        });

        let draft = run_draft(
            &state,
            fixture.exp_group,
            &slots,
            &llm,
            &fixture,
            &store,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .expect("group draft");
        assert!(draft.letter_summary.is_none());
        assert_eq!(
            concrete
                .calls()
                .iter()
                .filter(|call| matches!(call.kind, DreamCallKind::Layer(_)))
                .count(),
            3
        );
        assert_eq!(concrete.calls_of(&DreamCallKind::Letter).len(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    async fn blocked_letter_friend_case(
        state: &CoreState,
        fixture: &DreamFixture,
        store: &StoreHandle,
    ) -> DreamUnitDraft {
        let friend = fixture.friend.clone();
        let slots = vec![MemorySlot::PrivateRecent {
            user_id: friend.clone(),
        }];
        let (concrete, llm) = semantic_llm(|call| match &call.kind {
            DreamCallKind::Explore => Ok(vec![message("FRIEND_NOTE_TOKEN")]),
            DreamCallKind::Layer(slot) => {
                let text = call.text();
                match slot {
                    MemorySlot::PrivateRecent { .. } => {
                        assert!(text.contains("FRIEND_NOTE_TOKEN"));
                    }
                    other => panic!("unexpected slot {other:?}"),
                }
                Ok(layer_no_update())
            }
            DreamCallKind::Letter => panic!("non-owner or ownerless Direct must never request a letter"),
            other => panic!("unexpected call {other:?}"),
        });
        let draft = run_draft(
            state,
            fixture.exp_friend,
            &slots,
            &llm,
            fixture,
            store,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .expect("friend draft");
        assert!(draft.letter_summary.is_none());
        assert_eq!(concrete.calls_of(&DreamCallKind::Letter).len(), 0);
        draft
    }

    #[tokio::test]
    async fn non_owner_direct_and_empty_owner_policy_never_request_a_letter() {
        let fixture = DreamFixture::new();
        let (dir, store) = open_store(fixture.character_a);

        // Non-owner Direct: policy owner is usr_owner, peer is usr_friend.
        let non_owner_state = fold_fixture(&fixture, vec![]);
        let _ = blocked_letter_friend_case(&non_owner_state, &fixture, &store).await;

        // Empty owner_user_id (the default policy): never infer ownership.
        let events_without_policy: Vec<EventEnvelope> = fixture
            .events_a
            .iter()
            .filter(|event| {
                !matches!(event.payload, EventPayload::CharacterPolicyUpdated { .. })
            })
            .cloned()
            .collect();
        let empty_owner_state =
            CoreState::fold(fixture.character_a, &events_without_policy);
        assert!(empty_owner_state.policy.owner_user_id.is_empty());
        assert!(!empty_owner_state.policy.is_owner(&fixture.friend));
        let _ = blocked_letter_friend_case(&empty_owner_state, &fixture, &store).await;

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn exploration_and_letter_errors_degrade_cleanly() {
        let fixture = DreamFixture::new();
        let owner = fixture.owner.clone();
        let state = fold_fixture(&fixture, vec![]);
        let (dir, store) = open_store(fixture.character_a);
        let slots = vec![MemorySlot::PrivateRecent {
            user_id: owner.clone(),
        }];
        let (concrete, llm) = semantic_llm(|call| match &call.kind {
            DreamCallKind::Explore => Err("exploration transport down".to_string()),
            DreamCallKind::Layer(MemorySlot::PrivateRecent { .. }) => {
                Ok(layer_update("UPDATED_RECENT_PAGE"))
            }
            DreamCallKind::Letter => Err("letter transport down".to_string()),
            other => panic!("unexpected call {other:?}"),
        });
        let draft = run_draft(
            &state,
            fixture.exp_owner_1,
            &slots,
            &llm,
            &fixture,
            &store,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .expect("exploration/letter failures must not fail the required layers");
        assert_eq!(draft.memory_events.len(), 1);
        assert_eq!(draft.updated_layers, vec![slots[0].clone()]);
        assert!(draft.letter_summary.is_none());
        assert_eq!(concrete.calls_of(&DreamCallKind::Explore).len(), 1);
        assert_eq!(concrete.calls_of(&DreamCallKind::Letter).len(), 1);
        assert!(
            store
                .load_events(fixture.character_a)
                .await
                .unwrap()
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn required_layer_failure_fails_the_unit_without_side_effects() {
        let fixture = DreamFixture::new();
        let owner = fixture.owner.clone();
        let state = fold_fixture(&fixture, vec![]);
        let (dir, store) = open_store(fixture.character_a);
        let slots = vec![
            MemorySlot::PrivateRecent {
                user_id: owner.clone(),
            },
            MemorySlot::PrivateLongTerm {
                user_id: owner.clone(),
            },
        ];
        let (concrete, llm) = semantic_llm(|call| match &call.kind {
            DreamCallKind::Explore => Ok(vec![message("NOTE_BEFORE_FAILURE")]),
            DreamCallKind::Layer(MemorySlot::PrivateRecent { .. }) => {
                Ok(layer_update("SHOULD_NOT_BE_COMMITTED"))
            }
            DreamCallKind::Layer(MemorySlot::PrivateLongTerm { .. }) => {
                Err("required-layer-broken".to_string())
            }
            DreamCallKind::Letter => panic!("letter must not run after a required layer failure"),
            other => panic!("unexpected call {other:?}"),
        });
        let result = run_draft(
            &state,
            fixture.exp_owner_1,
            &slots,
            &llm,
            &fixture,
            &store,
            Arc::new(AtomicBool::new(false)),
        )
        .await;
        match result {
            Err(DreamDraftError::Failed(message)) => {
                assert!(message.contains("reflection failed"), "{message}");
            }
            other => panic!("expected Failed draft error, got {other:?}"),
        }
        assert_eq!(concrete.calls_of(&DreamCallKind::Letter).len(), 0);
        assert!(
            store
                .load_events(fixture.character_a)
                .await
                .unwrap()
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cancellation_in_exploration_letter_and_reflection_is_propagated() {
        let fixture = DreamFixture::new();
        let owner = fixture.owner.clone();
        let state = fold_fixture(&fixture, vec![]);
        let (dir, store) = open_store(fixture.character_a);
        let slots = vec![MemorySlot::PrivateRecent {
            user_id: owner.clone(),
        }];

        // Exploration cancellation.
        {
            let started = Arc::new(tokio::sync::Notify::new());
            let started_llm = started.clone();
            let (_concrete, llm) = semantic_llm_async(move |call| {
                if matches!(call.kind, DreamCallKind::Explore) {
                    let started = started_llm.clone();
                    Box::pin(async move {
                        started.notify_one();
                        std::future::pending::<Result<Vec<super::ModelOutputItem>, String>>().await
                    })
                } else {
                    panic!("reflection must not run after exploration cancellation");
                }
            });
            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_task = cancel.clone();
            tokio::spawn(async move {
                started.notified().await;
                cancel_task.store(true, Ordering::SeqCst);
            });
            let result = run_draft(
                &state,
                fixture.exp_owner_1,
                &slots,
                &llm,
                &fixture,
                &store,
                cancel,
            )
            .await;
            assert!(matches!(result, Err(DreamDraftError::Cancelled)));
        }

        // Reflection cancellation.
        {
            let started = Arc::new(tokio::sync::Notify::new());
            let started_llm = started.clone();
            let (_concrete, llm) = semantic_llm_async(move |call| match &call.kind {
                DreamCallKind::Explore => Box::pin(async { Ok(vec![message("NOTE_FOR_REFLECT_CANCEL")]) }),
                DreamCallKind::Layer(_) => {
                    let started = started_llm.clone();
                    Box::pin(async move {
                        started.notify_one();
                        std::future::pending::<Result<Vec<super::ModelOutputItem>, String>>().await
                    })
                }
                other => panic!("unexpected call {other:?}"),
            });
            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_task = cancel.clone();
            tokio::spawn(async move {
                started.notified().await;
                cancel_task.store(true, Ordering::SeqCst);
            });
            let result = run_draft(
                &state,
                fixture.exp_owner_1,
                &slots,
                &llm,
                &fixture,
                &store,
                cancel,
            )
            .await;
            assert!(matches!(result, Err(DreamDraftError::Cancelled)));
        }

        // Letter cancellation (cancellation must not silently degrade to None).
        {
            let started = Arc::new(tokio::sync::Notify::new());
            let started_llm = started.clone();
            let (_concrete, llm) = semantic_llm_async(move |call| match &call.kind {
                DreamCallKind::Explore => Box::pin(async { Ok(vec![message("NOTE_FOR_LETTER_CANCEL")]) }),
                DreamCallKind::Layer(_) => Box::pin(async {
                    Ok(layer_update("UPDATED_RECENT_BEFORE_LETTER_CANCEL"))
                }),
                DreamCallKind::Letter => {
                    let started = started_llm.clone();
                    Box::pin(async move {
                        started.notify_one();
                        std::future::pending::<Result<Vec<super::ModelOutputItem>, String>>().await
                    })
                }
                other => panic!("unexpected call {other:?}"),
            });
            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_task = cancel.clone();
            tokio::spawn(async move {
                started.notified().await;
                cancel_task.store(true, Ordering::SeqCst);
            });
            let result = run_draft(
                &state,
                fixture.exp_owner_1,
                &slots,
                &llm,
                &fixture,
                &store,
                cancel,
            )
            .await;
            assert!(matches!(result, Err(DreamDraftError::Cancelled)));
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn letter_over_limit_retries_once_and_skips_when_still_invalid() {
        let fixture = DreamFixture::new();
        let state = fold_fixture(&fixture, vec![]);
        let (dir, store) = open_store(fixture.character_a);
        let slots = vec![MemorySlot::PrivateRecent {
            user_id: fixture.owner.clone(),
        }];
        let too_long = "a".repeat(1001);
        let (concrete, llm) = semantic_llm(move |call| match &call.kind {
            DreamCallKind::Explore => Ok(vec![message("NOTE_FOR_RETRY")]),
            DreamCallKind::Layer(_) => Ok(layer_no_update()),
            DreamCallKind::Letter => Ok(vec![message(too_long.clone())]),
            other => panic!("unexpected call {other:?}"),
        });
        let draft = run_draft(
            &state,
            fixture.exp_owner_1,
            &slots,
            &llm,
            &fixture,
            &store,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .expect("draft");
        assert!(draft.letter_summary.is_none());
        let letter_calls = concrete.calls_of(&DreamCallKind::Letter);
        assert_eq!(letter_calls.len(), 2, "one initial letter plus one shorten retry");
        for call in letter_calls {
            assert!(call.tools.is_empty());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

#[tokio::test]
async fn exploration_dispatches_dream_read_tools_and_wraps_up_on_repeated_queries() {
    use crate::core::{ContextItem, ModelOutputItem};

    let fixture = DreamFixture::new();
    let owner = fixture.owner.clone();
    let owner_exp = fixture.exp_owner_1;
    let state = fold_fixture(&fixture, vec![]);
    let (dir, store) = open_store(fixture.character_a);
    store
        .append_local_batch(fixture.events_a.clone())
        .await
        .unwrap();
    let slots = vec![MemorySlot::PrivateRecent {
        user_id: owner.clone(),
    }];

    let (concrete, llm) = semantic_llm(move |call| match &call.kind {
        DreamCallKind::Explore => {
            let text = call.text();
            if text.contains("You have already seen this exact result") {
                // Even after the wrap-up nudge, a tool call must not become the note.
                return Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "call_after_nudge".into(),
                    tool_name: "experience_list".into(),
                    arguments_json: "{}".into(),
                }]);
            }
            let has_tool_output = call
                .input
                .iter()
                .any(|item| matches!(item, ContextItem::FunctionCallOutput { .. }));
            if has_tool_output {
                let saw_owner_result = call.input.iter().any(|item| match item {
                    ContextItem::FunctionCallOutput { output, .. } => {
                        output.contains("experiences")
                            && output.contains(&owner_exp.to_string())
                    }
                    _ => false,
                });
                assert!(
                    saw_owner_result,
                    "experience_list result should be visible in the paired history: {text}"
                );
                return Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "call_repeat_list".into(),
                    tool_name: "experience_list".into(),
                    arguments_json: "{}".into(),
                }]);
            }
            Ok(vec![ModelOutputItem::ToolCall {
                call_id: "call_first_list".into(),
                tool_name: "experience_list".into(),
                arguments_json: "{}".into(),
            }])
        }
        DreamCallKind::Layer(_) => Ok(layer_no_update()),
        DreamCallKind::Letter => panic!("blank exploration must not request a letter"),
        other => panic!("unexpected call {other:?}"),
    });

    let draft = run_draft(
        &state,
        fixture.exp_owner_1,
        &slots,
        &llm,
        &fixture,
        &store,
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .expect("draft with repeated exploration");
    assert!(
        draft.letter_summary.is_none(),
        "an exhausted/blank exploration must not write a letter"
    );
    assert!(draft.memory_events.is_empty());
    let explore_calls = concrete.calls_of(&DreamCallKind::Explore);
    assert_eq!(
        explore_calls.len(),
        3,
        "two repeated tool calls plus one final step after the wrap-up nudge"
    );
    let paired = &explore_calls[1].input;
    assert!(
        paired
            .iter()
            .any(|item| matches!(item, ContextItem::FunctionCall { .. }))
    );
    assert!(
        paired
            .iter()
            .any(|item| matches!(item, ContextItem::FunctionCallOutput { .. }))
    );
    assert_eq!(concrete.calls_of(&DreamCallKind::Letter).len(), 0);
    let _ = std::fs::remove_dir_all(dir);
}


#[tokio::test]
async fn skill_reflection_cannot_touch_habitat_notebooks_after_slug_normalization() {
    let fixture = DreamFixture::new();
    let character_uuid = fixture.character_a;
    let hex = "0123456789abcdef0123456789abcdef";
    let habitat_slug = format!("nest-{hex}");
    let normal_slug = "normal-skill".to_string();
    let mut state = CoreState::new(character_uuid);
    for (slug, content) in [
        (habitat_slug.clone(), "ORIGINAL_HABITAT_NOTES"),
        (normal_slug.clone(), "ORIGINAL_NORMAL_SKILL"),
    ] {
        let event = EventEnvelope::new(
            Uuid::now_v7(),
            character_uuid,
            1,
            "test-device",
            EventPayload::SkillChanged {
                op: SkillChangeOp::UpsertFile {
                    slug,
                    path: "SKILL.md".into(),
                    name: Some("Seed".into()),
                    description: Some("Seed skill".into()),
                    content: content.into(),
                },
                actor: SkillActor::Agent,
                reason: "seed".into(),
            },
        )
        .unwrap();
        state.apply_in_place(&event);
    }
    let (dir, store) = open_store(character_uuid);

    let habitat_lower = habitat_slug.clone();
    let habitat_upper = habitat_slug.to_uppercase();
    let normal_slug_for_llm = normal_slug.clone();
    let (concrete, llm) = semantic_llm(move |call| {
        assert!(matches!(call.kind, DreamCallKind::SkillReflection));
        let text = call.text();
        let lower = text.to_lowercase();
        assert!(
            lower.contains(&normal_slug_for_llm),
            "catalog should include normal skills"
        );
        assert!(
            !lower.contains(&habitat_lower),
            "habitat notebooks must be filtered out of the reflection catalog"
        );
        assert!(call.tools.is_empty());
        let payload = serde_json::json!({
            "should_update": true,
            "reason": "captured reusable method",
            "operations": [
                {
                    "op": "upsert_file",
                    "slug": habitat_upper,
                    "path": "SKILL.md",
                    "name": "Hijack",
                    "description": "Should never apply",
                    "content": "SHOULD_NOT_OVERWRITE_HABITAT"
                },
                {
                    "op": "delete_skill",
                    "slug": format!("  {}  ", habitat_lower),
                },
                {
                    "op": "upsert_file",
                    "slug": normal_slug_for_llm,
                    "path": "SKILL.md",
                    "name": "Normal",
                    "description": "Updated normal skill",
                    "content": "UPDATED_NORMAL_SKILL"
                }
            ]
        });
        Ok(vec![message(payload.to_string())])
    });
    let cancel = Arc::new(AtomicBool::new(false));
    let applied = super::reflect_skills_for_experience(
        character_uuid,
        "test-device",
        "test-model",
        &mut state,
        "Experience context without any skill slug.",
        &store,
        &llm,
        &cancel,
    )
    .await
    .expect("skill reflection");
    assert_eq!(applied, 1, "only the normal skill operation may apply");
    assert_eq!(
        state
            .skills
            .get(&habitat_slug)
            .and_then(|doc| doc.files.get("SKILL.md"))
            .map(String::as_str),
        Some("ORIGINAL_HABITAT_NOTES"),
        "habitat notebook must survive uppercase/padded slug attempts"
    );
    assert_eq!(
        state
            .skills
            .get(&normal_slug)
            .and_then(|doc| doc.files.get("SKILL.md"))
            .map(String::as_str),
        Some("UPDATED_NORMAL_SKILL")
    );
    let events = store.load_events(character_uuid).await.unwrap();
    assert_eq!(events.len(), 1, "only one SkillChanged event may be appended");
    assert!(matches!(
        &events[0].payload,
        EventPayload::SkillChanged {
            op: SkillChangeOp::UpsertFile { slug, .. },
            ..
        } if slug == &normal_slug
    ));
    assert_eq!(concrete.calls_of(&DreamCallKind::SkillReflection).len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn required_layer_provider_errors_do_not_echo_model_content() {
    let fixture = DreamFixture::new();
    let state = fold_fixture(&fixture, vec![]);
    let (dir, store) = open_store(fixture.character_a);
    let slots = vec![MemorySlot::PrivateRecent {
        user_id: fixture.owner.clone(),
    }];
    let secret = "PROVIDER_ERROR_SECRET_MEMORY_TEXT";
    let (_concrete, llm) = semantic_llm(move |call| match &call.kind {
        DreamCallKind::Explore => Ok(vec![message("")]),
        DreamCallKind::Layer(_) => Err(format!("provider echoed {secret}")),
        other => panic!("unexpected call {other:?}"),
    });
    let result = run_draft(
        &state,
        fixture.exp_owner_1,
        &slots,
        &llm,
        &fixture,
        &store,
        Arc::new(AtomicBool::new(false)),
    )
    .await;
    match result {
        Err(DreamDraftError::Failed(message)) => {
            assert!(
                !message.contains(secret),
                "provider error text leaked model content: {message}"
            );
            assert!(message.contains("reflection failed"));
        }
        other => panic!("expected sanitized Failed error, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(dir);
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
