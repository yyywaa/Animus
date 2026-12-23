use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use animus_crypto::encrypt_payload;
use animus_node::core::{
    CharacterPolicy, CoreState, EventEnvelope, EventPayload, ExperienceKind, ExperienceStatus,
    InputOrigin, MemorySlot, MemoryUpdateSource, ModelOutputItem, SyncChannel,
};
use animus_node::runtime::CharacterConfig;
use animus_node::storage::sqlite::ExperienceQuery;
use animus_node::storage::{
    AppendOutcome, DataPaths, DreamCommitOutcome, DreamCommitRequest, EncryptedEventRecord,
    SqliteStore, StorageError, StoreHandle, SyncBatch, SyncedAck, event_header_for_envelope,
    resolve_root_from_env,
};
use uuid::Uuid;

fn seal_remote(store: &SqliteStore, ev: &EventEnvelope) -> EncryptedEventRecord {
    let (dek_version, dek) = store
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(ev.character_uuid)
        .expect("ensure dek");
    let header = event_header_for_envelope(ev, dek_version);
    let pt = serde_json::to_vec(&ev.payload).expect("serialize payload");
    let payload_enc = encrypt_payload(&dek, &header, &pt).expect("encrypt payload");
    EncryptedEventRecord {
        header,
        payload_enc,
    }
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
fn data_paths_resolution_priority() {
    let explicit = resolve_root_from_env(
        Some(PathBuf::from("/custom/animus")),
        Some(PathBuf::from("/xdg")),
        Some(PathBuf::from("/home/u")),
        None,
        false,
    )
    .unwrap();
    assert_eq!(explicit, PathBuf::from("/custom/animus"));

    let xdg = resolve_root_from_env(
        None,
        Some(PathBuf::from("/xdg")),
        Some(PathBuf::from("/home/u")),
        None,
        false,
    )
    .unwrap();
    assert_eq!(xdg, PathBuf::from("/xdg/animus"));

    let unix_default = resolve_root_from_env(
        None,
        None,
        Some(PathBuf::from("/Users/alice")),
        None,
        false,
    )
    .unwrap();
    assert_eq!(
        unix_default,
        PathBuf::from("/Users/alice/.local/share/animus")
    );

    let win_default = resolve_root_from_env(
        None,
        None,
        None,
        Some(PathBuf::from("C:\\Users\\alice\\AppData\\Local")),
        true,
    )
    .unwrap();
    assert_eq!(
        win_default,
        PathBuf::from("C:\\Users\\alice\\AppData\\Local").join("animus")
    );
}

#[test]
fn local_append_is_idempotent_validates_and_survives_reopen() {
    let dir = TempDir::new("reopen");
    let paths = DataPaths::from_root(&dir.path);

    let exp_id = Uuid::now_v7();
    let e_exp = env(
        100,
        "mac",
        EventPayload::ExperienceCreated {
            category: animus_node::core::ExperienceCategory::Conversation,
            experience_id: exp_id,
            title: Some("SQLite test".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "owner".into(),
            },
            participants: BTreeSet::from(["owner".to_string()]),
            tags: BTreeSet::new(),
        },
    );
    let e_input = env(
        200,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
            content: "hello sqlite".into(),
        },
    );

    {
        let mut store = SqliteStore::open_in_data_dir(&paths).expect("open store");
        store
            .vault()
            .write()
            .unwrap()
            .ensure_character_dek(char_uuid("cloudra"))
            .unwrap();
        assert!(paths.blobs_dir.is_dir());
        assert!(paths.backups_dir.is_dir());

        assert!(matches!(
            store.append_local(&e_exp).unwrap(),
            AppendOutcome::Inserted { .. }
        ));
        assert_eq!(
            store.append_local(&e_exp).unwrap(),
            AppendOutcome::AlreadyExists
        );
        assert!(matches!(
            store.append_local(&e_input).unwrap(),
            AppendOutcome::Inserted { .. }
        ));

        // Invalid event (missing tool result) must be rejected without touching DB.
        let invalid = EventEnvelope {
            event_id: Uuid::now_v7(),
            character_uuid: char_uuid("cloudra"),
            occurred_at: 300,
            source_device_id: "mac".into(),
            payload: EventPayload::AgentStepCompleted {
                experience_id: exp_id,
                model: "gpt-5".into(),
                outputs: vec![ModelOutputItem::ToolCall {
                    call_id: "missing_call".into(),
                    tool_name: "read".into(),
                    arguments_json: "{}".into(),
                }],
                tool_results: vec![],
            },
        };
        assert!(matches!(
            store.append_local(&invalid),
            Err(StorageError::Core(_))
        ));
    }

    // Reopen from disk and verify exact fold state and experience stream.
    let reopened = SqliteStore::open_in_data_dir(&paths).expect("reopen store");
    let events = reopened.load_for_fold("cloudra").expect("load_for_fold");
    assert_eq!(events, vec![e_exp.clone(), e_input.clone()]);
    assert!(reopened.load_for_fold("other-character").unwrap().is_empty());

    let state = CoreState::fold(char_uuid("cloudra"), &events);
    assert_eq!(state.resolve_target_experience(), Some(exp_id));

    let stream = reopened
        .load_experience_stream("cloudra", exp_id)
        .expect("load stream");
    assert_eq!(stream, vec![e_input]);
}

#[test]
fn sync_batch_is_atomic_separates_channel_cursors_and_orders_synced_before_pending() {
    let dir = TempDir::new("sync");
    let paths = DataPaths::from_root(&dir.path);
    let mut store = SqliteStore::open_in_data_dir(&paths).expect("open store");
    store
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(char_uuid("cloudra"))
        .unwrap();

    let slot_recent = MemorySlot::PrivateRecent {
        user_id: "owner".into(),
    };
    let slot_long = MemorySlot::PrivateLongTerm {
        user_id: "owner".into(),
    };
    let e_local_acked = env(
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
    let e_local_rejected = env(
        150,
        "mac",
        EventPayload::MemoryUpdated {
            slot: slot_recent.clone(),
            source: MemoryUpdateSource::Dreaming,
            content: "stale local recent".into(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    );
    let e_local_still_pending = env(
        200,
        "mac",
        EventPayload::MemoryUpdated {
            slot: slot_long.clone(),
            source: MemoryUpdateSource::Manual,
            content: "local pending long term".into(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    );

    store.append_local(&e_local_acked).unwrap();
    store.append_local(&e_local_rejected).unwrap();
    store.append_local(&e_local_still_pending).unwrap();

    // A batch containing an invalid remote event must roll back completely.
    let bad_remote = EventEnvelope {
        event_id: Uuid::now_v7(),
        character_uuid: char_uuid("cloudra"),
        occurred_at: 180,
        source_device_id: "".into(), // invalid empty device id
        payload: EventPayload::MemoryUpdated {
            slot: slot_recent.clone(),
            source: MemoryUpdateSource::Dreaming,
            content: "bad".into(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    };
    let bad_batch = SyncBatch {
        channel: SyncChannel::Priority,
        acked: vec![SyncedAck {
            event_id: e_local_acked.event_id,
            cloud_seq: 10,
        }],
        conflicts: Default::default(),
        rejected_event_ids: vec![e_local_rejected.event_id],
        remote_events: vec![(11, seal_remote(&store, &bad_remote))],
        new_cursor: Some((char_uuid("cloudra"), 11)),
    };
    assert!(store.apply_sync_batch(&bad_batch).is_err());
    assert_eq!(store.get_cursor(char_uuid("cloudra"), SyncChannel::Priority).unwrap(), 0);
    assert_eq!(store.list_pending(SyncChannel::Priority, 10).unwrap().len(), 3);

    // Valid batch succeeds atomically.
    let e_remote_recent = env(
        120,
        "vps",
        EventPayload::MemoryUpdated {
            slot: slot_recent.clone(),
            source: MemoryUpdateSource::Dreaming,
            content: "authoritative cloud recent".into(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    );
    let good_batch = SyncBatch {
        channel: SyncChannel::Priority,
        acked: vec![SyncedAck {
            event_id: e_local_acked.event_id,
            cloud_seq: 10,
        }],
        conflicts: Default::default(),
        rejected_event_ids: vec![e_local_rejected.event_id],
        remote_events: vec![(11, seal_remote(&store, &e_remote_recent))],
        new_cursor: Some((char_uuid("cloudra"), 11)),
    };
    store.apply_sync_batch(&good_batch).unwrap();

    assert_eq!(store.load_core_state(char_uuid("cloudra")).unwrap(),CoreState::fold(char_uuid("cloudra"),&store.load_events(char_uuid("cloudra")).unwrap()));
    // Priority cursor advanced; Stream cursor untouched.
    assert_eq!(store.get_cursor(char_uuid("cloudra"), SyncChannel::Priority).unwrap(), 11);
    assert_eq!(store.get_cursor(char_uuid("cloudra"), SyncChannel::Stream).unwrap(), 0);

    assert_eq!(store.get_cursor(char_uuid("other"), SyncChannel::Priority).unwrap(), 0);

    // Fold order: synced (cloud_seq 10, 11) first, then pending; rejected excluded.
    let loaded = store.load_for_fold("cloudra").unwrap();
    assert_eq!(
        loaded,
        vec![e_local_acked, e_remote_recent, e_local_still_pending]
    );

    let state = CoreState::fold(char_uuid("cloudra"), &loaded);
    assert_eq!(
        state.memory(&slot_recent).unwrap().content,
        "authoritative cloud recent"
    );
    assert_eq!(
        state.memory(&slot_long).unwrap().content,
        "local pending long term"
    );
    let cid=char_uuid("cloudra");
    let mut batch=SyncBatch{channel:SyncChannel::Stream,acked:vec![],conflicts:Default::default(),rejected_event_ids:vec![],remote_events:vec![],new_cursor:Some((cid,11))};
    store.apply_sync_batch(&batch).unwrap();
    assert_eq!(store.load_core_state(cid).unwrap(),state);
    assert_eq!(store.load_core_state(cid).unwrap(),state);
    let mut late=loaded[0].clone();
    late.event_id=Uuid::now_v7();
    batch.channel=SyncChannel::Priority;
    batch.remote_events.push((9,seal_remote(&store,&late)));
    store.apply_sync_batch(&batch).unwrap();
    assert_eq!(store.load_core_state(cid).unwrap(),CoreState::fold(cid,&store.load_events(cid).unwrap()));
}

#[test]
fn online_backup_restores_synced_pending_and_cursors_identically() {
    let dir = TempDir::new("backup");
    let paths = DataPaths::from_root(&dir.path);
    let mut store = SqliteStore::open_in_data_dir(&paths).expect("open store");

    let exp_id = Uuid::now_v7();
    let e_synced = env(
        10,
        "vps",
        EventPayload::ExperienceCreated {
            category: animus_node::core::ExperienceCategory::Conversation,
            experience_id: exp_id,
            title: Some("Backup check".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "owner".into(),
            },
            participants: BTreeSet::from(["owner".to_string()]),
            tags: BTreeSet::new(),
        },
    );
    let e_pending = env(
        20,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
            content: "pending message included in backup".into(),
        },
    );

    store
        .apply_sync_batch(&SyncBatch {
            channel: SyncChannel::Priority,
            acked: vec![],
            conflicts: Default::default(),
            rejected_event_ids: vec![],
            remote_events: vec![(42, seal_remote(&store, &e_synced))],
            new_cursor: Some((char_uuid("cloudra"), 42)),
        })
        .unwrap();
    store.append_local(&e_pending).unwrap();

    let backup_path = paths.backups_dir.join("snapshot-001.db");
    store.backup_to(&backup_path).expect("create online backup");
    assert!(backup_path.is_file());

    let db_key = store.vault().read().unwrap().db_key();
    let restored =
        SqliteStore::open_encrypted(&backup_path, db_key, store.vault()).expect("open backup as fresh store");
    assert_eq!(restored.get_cursor(char_uuid("cloudra"), SyncChannel::Priority).unwrap(), 42);
    assert_eq!(restored.get_cursor(char_uuid("cloudra"), SyncChannel::Stream).unwrap(), 0);
    assert_eq!(
        CoreState::fold(char_uuid("cloudra"), &restored.load_for_fold("cloudra").unwrap()),
        CoreState::fold(char_uuid("cloudra"), &store.load_for_fold("cloudra").unwrap())
    );
    assert_eq!(
        restored.list_pending(SyncChannel::Stream, 10).unwrap().len(),
        1
    );
    assert_eq!(
        restored.load_experience_stream("cloudra", exp_id).unwrap(),
        vec![e_pending]
    );
}

#[tokio::test]
async fn store_handle_serializes_concurrent_async_writes_without_lock_errors() {
    let dir = TempDir::new("handle-concurrent");
    let paths = DataPaths::from_root(&dir.path);
    let store = SqliteStore::open_in_data_dir(&paths).expect("open store");
    store
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(char_uuid("alpha"))
        .unwrap();
    let handle = StoreHandle::spawn(store);

    let exp_id = Uuid::now_v7();
    handle
        .append_local(env_for(
            "alpha",
            1,
            "mac",
            EventPayload::ExperienceCreated {
                category: animus_node::core::ExperienceCategory::Conversation,
                experience_id: exp_id,
                title: Some("Concurrent writes".into()),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: "owner".into(),
                },
                participants: BTreeSet::from(["owner".to_string()]),
                tags: BTreeSet::new(),
            },
        ))
        .await
        .expect("create experience");

    let mut tasks = Vec::new();
    for i in 0..16 {
        let h = handle.clone();
        tasks.push(tokio::spawn(async move {
            h.append_local(env_for(
                "alpha",
                100 + i,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: exp_id,
                    origin: InputOrigin::UserClient,
                    speaker_user_id: Some("owner".into()),
                    content: format!("msg-{i}"),
                },
            ))
            .await
            .expect("concurrent append should succeed")
        }));
    }

    for t in tasks {
        assert!(matches!(
            t.await.expect("task join"),
            AppendOutcome::Inserted { .. }
        ));
    }

    let stream = handle
        .load_experience_stream("alpha", exp_id)
        .await
        .expect("load stream");
    assert_eq!(stream.len(), 16);
    assert!(
        handle
            .load_experience_stream("beta", exp_id)
            .await
            .unwrap()
            .is_empty()
    );
}

async fn open_dream_handle(dir: &TempDir, character_uuid: Uuid) -> StoreHandle {
    let paths = DataPaths::from_root(&dir.path);
    let store = SqliteStore::open_in_data_dir(&paths).expect("open store");
    store
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(character_uuid)
        .unwrap();
    StoreHandle::spawn(store)
}

async fn seed_dream_source(
    handle: &StoreHandle,
    character_uuid: Uuid,
    content: &str,
) -> (Uuid, Uuid) {
    let exp_id = Uuid::now_v7();
    let msg = EventEnvelope::new(
        Uuid::now_v7(),
        character_uuid,
        1_700_000_001_000,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
            content: content.into(),
        },
    )
    .unwrap();
    let events = vec![
        EventEnvelope::new(
            Uuid::now_v7(),
            character_uuid,
            1_700_000_000_000,
            "mac",
            EventPayload::CharacterPolicyUpdated {
                policy: CharacterPolicy::new("owner"),
                base_revision: 0,
                auth_claim: None,
            },
        )
        .unwrap(),
        EventEnvelope::new(
            Uuid::now_v7(),
            character_uuid,
            1_700_000_000_500,
            "mac",
            EventPayload::ExperienceCreated {
                category: animus_node::core::ExperienceCategory::Conversation,
                experience_id: exp_id,
                title: Some("Dream source".into()),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: "owner".into(),
                },
                participants: BTreeSet::from(["owner".to_string()]),
                tags: BTreeSet::new(),
            },
        )
        .unwrap(),
        msg.clone(),
    ];
    handle.append_local_batch(events).await.unwrap();
    (exp_id, msg.event_id)
}

fn dream_memory_event(
    character_uuid: Uuid,
    occurred_at: i64,
    slot: MemorySlot,
    content: &str,
    base_revision: u64,
    digested_event_ids: &[Uuid],
) -> EventEnvelope {
    EventEnvelope::new(
        Uuid::now_v7(),
        character_uuid,
        occurred_at,
        "mac",
        EventPayload::MemoryUpdated {
            slot,
            source: MemoryUpdateSource::Dreaming,
            content: content.to_string(),
            base_revision,
            digested_event_ids: digested_event_ids.to_vec(),
            locked: None,
            resolves_conflict_id: None,
        },
    )
    .unwrap()
}

fn dream_commit_request(
    character_uuid: Uuid,
    source_experience_id: Option<Uuid>,
    digested_event_ids: Vec<Uuid>,
    memory_events: Vec<EventEnvelope>,
    letter_summary: Option<&str>,
    cancel: Arc<AtomicBool>,
) -> DreamCommitRequest {
    DreamCommitRequest {
        character_uuid,
        source_experience_id,
        device_id: "mac".into(),
        digested_event_ids,
        memory_events,
        letter_summary: letter_summary.map(str::to_string),
        cancel,
    }
}

#[tokio::test]
async fn commit_dream_unit_pure_progress_is_atomic_and_idempotent() {
    let dir = TempDir::new("dream-progress");
    let cid = char_uuid("cloudra");
    let handle = open_dream_handle(&dir, cid).await;
    let (exp_id, msg_id) = seed_dream_source(&handle, cid, "PROGRESS_SOURCE").await;
    let before = handle.load_events(cid).await.unwrap().len();
    let request = dream_commit_request(
        cid,
        Some(exp_id),
        vec![msg_id],
        vec![],
        None,
        Arc::new(AtomicBool::new(false)),
    );
    let DreamCommitOutcome::Committed(events) = handle.commit_dream_unit(request.clone()).await.unwrap()
    else {
        panic!("first dream commit should succeed");
    };
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0].payload,
        EventPayload::DreamCheckpointRecorded { experience_id, .. } if *experience_id == exp_id
    ));
    assert_eq!(handle.load_events(cid).await.unwrap().len(), before + 1);
    assert_eq!(
        handle.commit_dream_unit(request).await.unwrap(),
        DreamCommitOutcome::AlreadyDigested
    );
    assert_eq!(handle.load_events(cid).await.unwrap().len(), before + 1);
}

#[tokio::test]
async fn commit_dream_unit_pure_letter_is_written_once_and_survives_restart() {
    let dir = TempDir::new("dream-letter");
    let cid = char_uuid("cloudra");
    let handle = open_dream_handle(&dir, cid).await;
    let (exp_id, msg_id) = seed_dream_source(&handle, cid, "LETTER_SOURCE").await;
    let request = dream_commit_request(
        cid,
        Some(exp_id),
        vec![msg_id],
        vec![],
        Some("Hello WAKING_SELF_MARKER"),
        Arc::new(AtomicBool::new(false)),
    );
    let DreamCommitOutcome::Committed(events) = handle.commit_dream_unit(request.clone()).await.unwrap()
    else {
        panic!("pure letter dream commit should succeed");
    };
    assert_eq!(events.len(), 3, "checkpoint + ExperienceCreated + ExperienceUpdated");
    assert!(matches!(
        &events[0].payload,
        EventPayload::DreamCheckpointRecorded { experience_id, .. } if *experience_id == exp_id
    ));
    let letter_exp_id = match &events[1].payload {
        EventPayload::ExperienceCreated {
            experience_id,
            title,
            summary,
            kind,
            participants,
            tags,
            ..
        } => {
            assert_eq!(title.as_deref(), Some("给醒来的自己"));
            assert_eq!(summary.as_deref(), Some("Hello WAKING_SELF_MARKER"));
            assert_eq!(
                kind,
                &ExperienceKind::Direct {
                    peer_user_id: "owner".into()
                }
            );
            assert_eq!(participants, &BTreeSet::from(["owner".to_string()]));
            assert!(tags.contains("dream"));
            *experience_id
        }
        other => panic!("expected ExperienceCreated, got {other:?}"),
    };
    assert!(matches!(
        &events[2].payload,
        EventPayload::ExperienceUpdated { experience_id, status: Some(ExperienceStatus::Completed), .. }
            if *experience_id == letter_exp_id
    ));
    assert_eq!(
        handle.commit_dream_unit(request).await.unwrap(),
        DreamCommitOutcome::AlreadyDigested,
        "second submission must skip without a second letter"
    );
    assert!(
        handle
            .load_experience_stream("cloudra", letter_exp_id)
            .await
            .unwrap()
            .is_empty(),
        "waking letter must have no stream events"
    );
    let state = CoreState::fold(cid, &handle.load_events(cid).await.unwrap());
    assert_eq!(
        state
            .experiences
            .values()
            .filter(|exp| exp.title.as_deref() == Some("给醒来的自己"))
            .count(),
        1
    );
    let hits = handle
        .search_experiences(
            cid,
            ExperienceQuery {
                query: "Hello WAKING_SELF_MARKER".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(hits.len(), 1, "letter must be indexed exactly once");
    assert_eq!(hits[0].experience_id, letter_exp_id.to_string());

    // Simulated restart: close the worker, reopen SQLite, replay and search again.
    drop(handle);
    let mut reopened = SqliteStore::open_in_data_dir(&DataPaths::from_root(&dir.path)).unwrap();
    let events = reopened.load_events(cid).unwrap();
    let state = CoreState::fold(cid, &events);
    assert_eq!(
        state
            .experiences
            .values()
            .filter(|exp| exp.title.as_deref() == Some("给醒来的自己"))
            .count(),
        1
    );
    assert!(state.all_digested_event_ids().contains(&msg_id));
    let hits = reopened
        .search_experiences(
            cid,
            ExperienceQuery {
                query: "Hello WAKING_SELF_MARKER".into(),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(hits.len(), 1, "restart/replay must not duplicate the letter");
}

#[tokio::test]
async fn commit_dream_unit_rejects_stale_revoked_and_cancelled_units() {
    let dir = TempDir::new("dream-conflicts");
    let cid = char_uuid("cloudra");
    let handle = open_dream_handle(&dir, cid).await;
    let (exp_id, msg_id) = seed_dream_source(&handle, cid, "CONFLICT_SOURCE").await;
    let slot_recent = MemorySlot::PrivateRecent {
        user_id: "owner".into(),
    };
    handle
        .append_local(env_for(
            "cloudra",
            1_700_000_002_000,
            "mac",
            EventPayload::MemoryUpdated {
                slot: slot_recent.clone(),
                source: MemoryUpdateSource::Manual,
                content: "MANUAL_KEEP".into(),
                base_revision: 0,
                digested_event_ids: vec![],
                locked: None,
                resolves_conflict_id: None,
            },
        ))
        .await
        .unwrap();
    let stale_dream_event = dream_memory_event(
        cid,
        1_700_000_002_500,
        slot_recent.clone(),
        "DREAM_OVERWRITE",
        0,
        &[msg_id],
    );
    let stale_request = dream_commit_request(
        cid,
        Some(exp_id),
        vec![msg_id],
        vec![stale_dream_event],
        None,
        Arc::new(AtomicBool::new(false)),
    );
    assert!(matches!(
        handle.commit_dream_unit(stale_request).await.unwrap(),
        DreamCommitOutcome::ConflictOrStale(_)
    ));
    let state = CoreState::fold(cid, &handle.load_events(cid).await.unwrap());
    assert_eq!(state.memory_content(&slot_recent), "MANUAL_KEEP");
    assert!(!state.all_digested_event_ids().contains(&msg_id));

    handle
        .append_local(env_for(
            "cloudra",
            1_700_000_003_000,
            "mac",
            EventPayload::EventRevoked {
                experience_id: exp_id,
                target_event_ids: vec![msg_id],
                reason: None,
            },
        ))
        .await
        .unwrap();
    let revoked_request = dream_commit_request(
        cid,
        Some(exp_id),
        vec![msg_id],
        vec![],
        None,
        Arc::new(AtomicBool::new(false)),
    );
    assert!(matches!(
        handle.commit_dream_unit(revoked_request).await.unwrap(),
        DreamCommitOutcome::ConflictOrStale(_)
    ));

    let before = handle.load_events(cid).await.unwrap().len();
    let cancelled_request = dream_commit_request(
        cid,
        Some(exp_id),
        vec![msg_id],
        vec![],
        Some("SHOULD_NOT_BE_WRITTEN"),
        Arc::new(AtomicBool::new(true)),
    );
    assert_eq!(
        handle.commit_dream_unit(cancelled_request).await.unwrap(),
        DreamCommitOutcome::Cancelled
    );
    assert_eq!(handle.load_events(cid).await.unwrap().len(), before);
}

#[tokio::test]
async fn commit_dream_unit_rejects_missing_rejected_or_foreign_source_events() {
    let dir = TempDir::new("dream-source-validation");
    let cid = char_uuid("cloudra");
    let handle = open_dream_handle(&dir, cid).await;
    let (exp_id, msg_id) = seed_dream_source(&handle, cid, "VALID_SOURCE").await;
    let other_exp = Uuid::now_v7();
    let other_msg = env_for(
        "cloudra",
        1_700_000_004_000,
        "mac",
        EventPayload::InputRecorded {
            experience_id: other_exp,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
            content: "OTHER_EXPERIENCE_SOURCE".into(),
        },
    );
    let rejected_msg = env_for(
        "cloudra",
        1_700_000_004_100,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
            content: "REJECTED_SOURCE".into(),
        },
    );
    handle
        .append_local_batch(vec![other_msg.clone(), rejected_msg.clone()])
        .await
        .unwrap();
    handle
        .apply_sync_batch(SyncBatch {
            channel: SyncChannel::Priority,
            acked: vec![],
            conflicts: Default::default(),
            rejected_event_ids: vec![rejected_msg.event_id],
            remote_events: vec![],
            new_cursor: None,
        })
        .await
        .unwrap();

    for digested in [vec![Uuid::now_v7()], vec![other_msg.event_id], vec![rejected_msg.event_id]] {
        let request = dream_commit_request(
            cid,
            Some(exp_id),
            digested,
            vec![],
            None,
            Arc::new(AtomicBool::new(false)),
        );
        assert!(
            matches!(
                handle.commit_dream_unit(request).await.unwrap(),
                DreamCommitOutcome::ConflictOrStale(_)
            ),
            "missing/rejected/foreign digested events must be rejected"
        );
    }
    let valid = dream_commit_request(
        cid,
        Some(exp_id),
        vec![msg_id],
        vec![],
        None,
        Arc::new(AtomicBool::new(false)),
    );
    assert!(matches!(
        handle.commit_dream_unit(valid).await.unwrap(),
        DreamCommitOutcome::Committed(_)
    ));
}

#[test]
#[ignore = "wall-time benchmark with 10,000 encrypted events"]
fn benchmark_synced_fold() {
    let dir = TempDir::new("fold-bench");
    let mut store = SqliteStore::open_in_data_dir(&DataPaths::from_root(&dir.path)).unwrap();
    let cid = char_uuid("cloudra");
    store.vault().write().unwrap().ensure_character_dek(cid).unwrap();
    let events: Vec<_> = (1..=10000).map(|n| env(n, "mac", EventPayload::DreamCheckpointRecorded {
        experience_id: Uuid::now_v7(), digested_event_ids: vec![Uuid::now_v7()],
    })).collect();
    store.append_local_batch(&events).unwrap();
    let mut batch = SyncBatch {
        channel: SyncChannel::Priority,
        acked: events.iter().enumerate().map(|(i,e)| SyncedAck { event_id:e.event_id, cloud_seq:i as u64+1 }).collect(),
        conflicts: Default::default(), rejected_event_ids: vec![], remote_events: vec![],
        new_cursor: Some((cid,10000)),
    };
    store.apply_sync_batch(&batch).unwrap();
    batch.acked.clear();
    batch.channel = SyncChannel::Stream;
    store.apply_sync_batch(&batch).unwrap();
    let start = std::time::Instant::now();
    let first = store.load_core_state(cid).unwrap();
    let cold = start.elapsed();
    let start = std::time::Instant::now();
    let second = store.load_core_state(cid).unwrap();
    eprintln!("cold {cold:?}, cached {:?}",start.elapsed());
    assert_eq!(first,second);
    assert_eq!(first,CoreState::fold(cid,&events));
}
