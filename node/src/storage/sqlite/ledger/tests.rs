use super::*;
use crate::core::{
    CharacterPolicy, ExperienceCategory, ExperienceKind, ExperienceStatus, InputOrigin,
    ModelOutputItem,
};
use crate::storage::{DataPaths, SyncedAck};
use std::collections::BTreeSet;

struct Fixture {
    paths: DataPaths,
    db: SqliteStore,
    cid: Uuid,
    exp: Uuid,
    events: Vec<EventEnvelope>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.paths.root);
    }
}
impl Fixture {
    fn new() -> Self {
        let paths = DataPaths::from_root(
            std::env::temp_dir().join(format!("ledger-test-{}", Uuid::new_v4())),
        );
        let mut db = SqliteStore::open_in_data_dir(&paths).unwrap();
        let cid = Uuid::now_v7();
        let exp = Uuid::now_v7();
        db.vault.write().unwrap().ensure_character_dek(cid).unwrap();
        let owner = db.vault.read().unwrap().user_id().unwrap();
        let event = |payload| {
            EventEnvelope::new(Uuid::now_v7(), cid, 1700000000000, "mac", payload).unwrap()
        };
        let message = event(EventPayload::InputRecorded {
            experience_id: exp,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some(owner.clone()),
            content: "cold stream private marker".into(),
        });
        let id = message.event_id;
        let events = vec![
            event(EventPayload::CharacterPolicyUpdated {
                policy: CharacterPolicy::new(&owner),
                base_revision: 0,
                auth_claim: None,
            }),
            event(EventPayload::ExperienceCreated {
                category: crate::core::ExperienceCategory::Conversation,
                experience_id: exp,
                title: Some("冬日初雪".into()),
                summary: Some("长沙".into()),
                kind: ExperienceKind::Direct {
                    peer_user_id: owner.clone(),
                },
                participants: BTreeSet::from([owner]),
                tags: BTreeSet::from(["winter".into()]),
            }),
            message,
            event(EventPayload::ExperienceUpdated {
                experience_id: exp,
                title: None,
                summary: None,
                status: Some(ExperienceStatus::Completed),
                participants: None,
                tags: None,
                stream_tip: Some(id),
                source_endpoint: None,
            }),
            event(EventPayload::DreamCheckpointRecorded {
                experience_id: exp,
                digested_event_ids: vec![id],
            }),
        ];
        db.append_local_batch(&events).unwrap();
        Self {
            paths,
            db,
            cid,
            exp,
            events,
        }
    }
    fn sync(&mut self) {
        for channel in [SyncChannel::Priority, SyncChannel::Stream] {
            let acked = self
                .events
                .iter()
                .enumerate()
                .filter(|(_, e)| e.payload.sync_channel() == channel)
                .map(|(i, e)| SyncedAck {
                    event_id: e.event_id,
                    cloud_seq: i as u64 + 1,
                })
                .collect();
            self.db
                .apply_sync_batch(&SyncBatch {
                    channel,
                    acked,
                    rejected_event_ids: vec![],
                    remote_events: vec![],
                    conflicts: Default::default(),
                    new_cursor: Some((self.cid, self.events.len() as u64)),
                })
                .unwrap();
        }
    }
    fn prepare(&self, local: bool, dry_run: bool) -> Preview {
        self.db
            .prepare_ledger(Prepare {
                cid: self.cid,
                local,
                stale_before: None,
                dry_run,
            })
            .unwrap()
    }
}

#[test]
fn offline_adoption_rejects_forgery_preserves_pending_and_directory() {
    let mut f = Fixture::new();
    f.sync();
    assert_eq!(f.prepare(false, true).rows, 5);
    assert!(!f.paths.root.join("archives").exists());
    let p = f.prepare(false, false).package.unwrap();
    let peer_paths = DataPaths::from_root(f.paths.root.join("peer"));
    let mut peer =
        SqliteStore::open_encrypted(&peer_paths.ledger_db, [7; 32], f.db.vault()).unwrap();
    let mut pending = f.events[2].clone();
    pending.event_id = Uuid::now_v7();
    peer.append_local(&pending).unwrap();
    let mut forged = p.clone();
    forged.signed.manifest.cutoff_cloud_seq += 1;
    assert!(peer.adopt_ledger(forged, false).is_err());
    let mut corrupt = p.clone();
    corrupt.archive[0] ^= 1;
    assert!(peer.adopt_ledger(corrupt, false).is_err());
    assert_eq!(peer.get_cursor(f.cid, SyncChannel::Stream).unwrap(), 0);
    peer.adopt_ledger(p.clone(), false).unwrap();
    peer.adopt_ledger(p, false).unwrap();
    assert_eq!(peer.load_events(f.cid).unwrap(), vec![pending]);
    assert_eq!(peer.get_cursor(f.cid, SyncChannel::Priority).unwrap(), 5);
    assert!(peer.load_core_state(f.cid).unwrap().experiences[&f.exp].stream_archived);
    for query in ["冬日初雪", "长沙", "winter"] {
        let hits = peer
            .search_experiences(
                f.cid,
                ExperienceQuery {
                    query: query.into(),
                    tags: vec!["winter".into()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
    }
}

#[tokio::test]
async fn worker_sqlcipher_offline_round_trip() {
    use animus_crypto::{CharacterAuthClaim, DeviceDelegation, DeviceTrustTier};
    use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
    use serde_json::json;
    use std::process::{Command, Stdio};
    let mut f = Fixture::new();
    // Cross the real 5,000-row Worker transaction boundary.
    let tail: Vec<_> = (0..4996)
        .map(|_| {
            let mut e = f.events[4].clone();
            e.event_id = Uuid::now_v7();
            e
        })
        .collect();
    f.db.append_local_batch(&tail).unwrap();
    f.events.extend(tail);
    let mut records = vec![];
    for event in &f.events {
        let row=f.db.conn.query_row("SELECT local_seq,event_id,character_uuid,channel,event_type,experience_id,slot_key,base_revision,resolves_conflict_id,occurred_at,source_device_id,dek_version,payload_enc,cloud_seq,sync_state FROM events WHERE event_id=?",[event.event_id.to_string()],read_raw_event_row).unwrap();
        records.push(EncryptedEventWire::from_stored(
            &f.db.decrypt_raw_row(row).unwrap(),
        ));
    }
    f.sync();
    let p = f.prepare(false, false).package.unwrap();
    f.db.conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let before = f.paths.ledger_db.metadata().unwrap().len();
    let now = p.signed.manifest.issued_at;
    let input = {
        let v = f.db.vault.read().unwrap();
        let owner = v.user_signing_key().unwrap();
        let device = v.device_sig_key();
        let delegation = DeviceDelegation::sign(
            owner,
            "mac",
            device.verify_key().clone(),
            v.device_kem_key().public_key(),
            DeviceTrustTier::FullTerritory,
            now - 1,
            None,
        )
        .unwrap();
        let claim = CharacterAuthClaim::sign(
            owner,
            f.cid,
            1,
            1,
            BTreeSet::from(["mac".into()]),
            Default::default(),
            now - 1,
            None,
        )
        .unwrap();
        json!({"events":records,"now":now,"claim":claim,"pk":owner.verify_key(),"device":B64.encode(&*device.to_bytes()),"delegation":delegation,"signed":p.signed,"snapshot":B64.encode(&p.snapshot),"archive":B64.encode(&p.archive),"exp":f.exp})
    };
    let mut child = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../cloud/tests/helpers/ledger_roundtrip.ts"
        ))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), &input).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let response: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let peer =
        SqliteStore::open_encrypted(&f.paths.root.join("peer/ledger.db"), [8; 32], f.db.vault())
            .unwrap();
    let store = crate::storage::StoreHandle::spawn(peer);
    let package = Package {
        signed: serde_json::from_value(response["signed"].clone()).unwrap(),
        archive: B64.decode(response["archive"].as_str().unwrap()).unwrap(),
        snapshot: B64.decode(response["snapshot"].as_str().unwrap()).unwrap(),
    };
    f.db.adopt_ledger(package.clone(), false).unwrap();
    assert_eq!(
        f.db.conn
            .query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    f.db.conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let after = f.paths.ledger_db.metadata().unwrap().len();
    eprintln!("ledger.db {before} -> {after}");
    assert!(after < before);
    assert_eq!(
        f.db.search_experiences(
            f.cid,
            ExperienceQuery {
                query: "长沙".into(),
                ..Default::default()
            }
        )
        .unwrap()
        .len(),
        1
    );
    store.adopt_ledger(package, false).await.unwrap();
    let opened = crate::runtime::tools::memory::read_experience_open(
        &store,
        None,
        None,
        f.cid,
        Some(f.exp),
        crate::core::ExperienceVisibilityScope::Chat,
        &json!({"experience_id":f.exp}),
    )
    .await
    .unwrap();
    assert_eq!(opened["archived"], true);
    assert_eq!(opened["events"], json!([]));
}

#[test]
fn standalone_atomic_truncation_and_first_cloud_bootstrap() {
    let mut f = Fixture::new();
    let raw = f.db.load_events(f.cid).unwrap();
    let p = f.prepare(true, false).package.unwrap();
    let count = |db: &SqliteStore| {
        db.conn
            .query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    f.db.conn.execute_batch("CREATE TRIGGER interrupt BEFORE DELETE ON events WHEN OLD.local_seq=3 BEGIN SELECT RAISE(ABORT,'power loss'); END;").unwrap();
    assert!(f.db.adopt_ledger(p.clone(), true).is_err());
    assert_eq!(count(&f.db), 5);
    assert_eq!(f.db.load_events(f.cid).unwrap(), raw);
    f.db.conn.execute_batch("DROP TRIGGER interrupt").unwrap();
    f.db.adopt_ledger(p, true).unwrap();
    assert_eq!(count(&f.db), 0);
    assert_eq!(
        f.db.load_core_state(f.cid).unwrap().experiences[&f.exp].status,
        ExperienceStatus::Completed
    );
    assert_eq!(f.db.ledger_cutoff(f.cid).unwrap(), 0);
    assert_eq!(f.db.load_events(f.cid).unwrap(), raw);
    assert_eq!(count(&f.db), 5);
}

#[test]
fn pending_completion_never_authorizes_synced_stream_truncation() {
    let mut f = Fixture::new();
    f.events.truncate(3);
    f.sync();
    let preview = f.prepare(false, false);
    assert!(preview.rows <= 1);
    if let Some(p) = preview.package {
        f.db.adopt_ledger(p, false).unwrap();
    }
    assert_eq!(
        f.db.load_experience_stream(&f.cid.to_string(), f.exp)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        f.db.list_pending(SyncChannel::Priority, 100).unwrap().len(),
        2
    );
}

#[tokio::test]
async fn http_preview_confirmation_restart_and_portable_recovery() {
    use crate::network::{ApiState, build_api_router};
    use crate::runtime::{CharacterConfig, NodeConfig, PluginRegistry};
    use crate::storage::StoreHandle;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    let f = Fixture::new();
    let key = f.db.db_key();
    let vault = f.db.vault();
    let store = StoreHandle::spawn(
        SqliteStore::open_encrypted(&f.paths.ledger_db, key, vault.clone()).unwrap(),
    );
    let state = ApiState::new(
        f.paths.clone(),
        store.clone(),
        PluginRegistry::new(),
        NodeConfig::default_for_root(f.paths.root.clone()),
    );
    state
        .save_character(&CharacterConfig::new_with_uuid(
            f.cid, "Test", "hello", "mock",
        ))
        .unwrap();
    let router = build_api_router(state.clone());
    let request = |payload: Value| {
        let app = router.clone();
        async move {
            let r = app
                .oneshot(
                    axum::http::Request::post("/api/v1/storage/compact-ledger")
                        .header("host", "localhost")
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(payload.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = r.status().as_u16();
            let bytes = axum::body::to_bytes(r.into_body(), 65536).await.unwrap();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or_default(),
            )
        }
    };
    assert_eq!(request(json!({})).await.0, 400);
    assert_eq!(
        request(json!({"confirm":true,"force_include_stale_active_days":0}))
            .await
            .0,
        400
    );
    let (status, preview) = request(json!({"dry_run":true})).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["characters"][0]["rows"], 5, "{preview}");
    assert_eq!(preview["local_only"], true);
    assert_eq!(
        request(json!({"confirm":true,"expected_cutoffs":{f.cid.to_string():4}}))
            .await
            .0,
        409
    );
    assert_eq!(store.load_events(f.cid).await.unwrap().len(), 5);
    assert!(!f.paths.root.join("archives").exists());
    let (status, committed) =
        request(json!({"confirm":true,"expected_cutoffs":{f.cid.to_string():5}})).await;
    assert_eq!(status, 200, "{committed}");
    assert!(store.load_events(f.cid).await.unwrap().is_empty());
    let reopened = SqliteStore::open_encrypted(&f.paths.ledger_db, key, vault.clone()).unwrap();
    let state = reopened.load_core_state(f.cid).unwrap();
    assert!(state.experiences[&f.exp].stream_archived);
    let password = Some("portable-ledger-test".to_owned());
    let backup = archive::create(f.paths.clone(), store.clone(), password.clone())
        .await
        .unwrap();
    let report = archive::restore(
        &f.paths,
        Some(&key),
        backup.file_name().unwrap().to_str().unwrap(),
        password,
        false,
    )
    .unwrap();
    let root = report.directory.unwrap();
    let mut restored = SqliteStore::open_encrypted(&root.join("ledger.db"), key, vault).unwrap();
    assert_eq!(restored.load_core_state(f.cid).unwrap(), state);
    restored.ledger_cutoff(f.cid).unwrap();
    assert_eq!(restored.load_events(f.cid).unwrap(), f.events);
}


fn seed_cleanup_store() -> (
    DataPaths,
    SqliteStore,
    Uuid,
    Vec<Uuid>,
    Uuid,
    Vec<Uuid>,
    Vec<Uuid>,
) {
    let paths = DataPaths::from_root(
        std::env::temp_dir().join(format!("ledger-dream-cleanup-{}", Uuid::now_v7())),
    );
    let mut db = SqliteStore::open_in_data_dir(&paths).unwrap();
    let cid = Uuid::now_v7();
    db.vault.write().unwrap().ensure_character_dek(cid).unwrap();
    let owner = db.vault.read().unwrap().user_id().unwrap();
    let make = |ts: i64, payload| {
        EventEnvelope::new(Uuid::now_v7(), cid, ts, "mac", payload).unwrap()
    };
    let mut events = vec![make(
        1,
        EventPayload::CharacterPolicyUpdated {
            policy: CharacterPolicy::new(&owner),
            base_revision: 0,
            auth_claim: None,
        },
    )];
    let mut dreams = Vec::new();
    let mut dream_stream_ids = Vec::new();
    for index in 0..2i64 {
        let experience_id = Uuid::now_v7();
        dreams.push(experience_id);
        events.push(make(
            100 + index * 100,
            EventPayload::ExperienceCreated {
                category: ExperienceCategory::Dream,
                experience_id,
                title: Some(format!("Dream archive {index}")),
                summary: Some(format!("Dream summary marker {index}")),
                kind: ExperienceKind::Direct {
                    peer_user_id: owner.clone(),
                },
                participants: BTreeSet::from([owner.clone()]),
                tags: BTreeSet::from(["dream".to_string()]),
            },
        ));
        let stream = make(
            110 + index * 100,
            EventPayload::agent_step_completed(
                experience_id,
                "mock",
                vec![ModelOutputItem::Message {
                    text: format!("dream trace {index}"),
                }],
                vec![],
            )
            .unwrap(),
        );
        dream_stream_ids.push(stream.event_id);
        events.push(stream);
        events.push(make(
            120 + index * 100,
            EventPayload::ExperienceUpdated {
                experience_id,
                stream_tip: Some(dream_stream_ids.last().copied().unwrap()),
                source_endpoint: None,
                title: None,
                summary: None,
                status: Some(ExperienceStatus::Completed),
                participants: None,
                tags: None,
            },
        ));
    }
    let conversation = Uuid::now_v7();
    events.push(make(
        500,
        EventPayload::ExperienceCreated {
            category: ExperienceCategory::Conversation,
            experience_id: conversation,
            title: Some("Daytime conversation".into()),
            summary: Some("Conversation summary".into()),
            kind: ExperienceKind::Direct {
                peer_user_id: owner.clone(),
            },
            participants: BTreeSet::from([owner.clone()]),
            tags: BTreeSet::new(),
        },
    ));
    let conversation_stream = make(
        510,
        EventPayload::InputRecorded {
            experience_id: conversation,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some(owner.clone()),
            content: "conversation hot message".into(),
        },
    );
    let conversation_stream_id = conversation_stream.event_id;
    events.push(conversation_stream);
    events.push(make(
        520,
        EventPayload::ExperienceUpdated {
            experience_id: conversation,
            stream_tip: Some(conversation_stream_id),
            source_endpoint: None,
            title: None,
            summary: None,
            status: Some(ExperienceStatus::Completed),
            participants: None,
            tags: None,
        },
    ));
    db.append_local_batch(&events).unwrap();
    (
        paths,
        db,
        cid,
        dreams,
        conversation,
        dream_stream_ids,
        vec![conversation_stream_id],
    )
}

#[test]
fn dream_streams_are_selected_before_conversation_streams_for_auto_cleanup() {
    let (_paths, db, cid, dreams, conversation, _dream_ids, _conversation_ids) =
        seed_cleanup_store();
    let candidates = db.dream_stream_eviction_candidates(cid).unwrap();
    assert_eq!(
        candidates, dreams,
        "completed Dream experiences must be selected oldest-first and never include conversations"
    );
    assert!(!candidates.contains(&conversation));
}

#[test]
fn selective_dream_cleanup_removes_only_selected_streams_and_keeps_summary_searchable() {
    let (paths, mut db, cid, dreams, conversation, dream_stream_ids, conversation_stream_ids) =
        seed_cleanup_store();
    let selected = dreams[0];
    let before = db
        .load_experience_stream(&cid.to_string(), selected)
        .unwrap();
    assert!(!before.is_empty());
    assert!(
        before
            .iter()
            .any(|event| dream_stream_ids.contains(&event.event_id))
    );

    let dry = db
        .evict_dream_streams(cid, &[selected], "mac", true, true)
        .unwrap();
    assert!(dry.blocked.is_none(), "{dry:?}");
    assert_eq!(dry.experiences, vec![selected]);
    assert!(dry.rows >= 1);
    assert!(!paths.root.join("archives").exists());
    assert_eq!(
        db.load_experience_stream(&cid.to_string(), selected)
            .unwrap(),
        before,
        "dry-run must not delete stream rows"
    );

    let preview = db
        .evict_dream_streams(cid, &[selected], "mac", true, false)
        .unwrap();
    assert!(preview.blocked.is_none(), "{preview:?}");
    assert_eq!(preview.experiences, vec![selected]);

    assert!(
        db.load_experience_stream(&cid.to_string(), selected)
            .unwrap()
            .is_empty(),
        "selected Dream stream must be evicted from the hot ledger"
    );
    assert_eq!(
        db.load_experience_stream(&cid.to_string(), conversation)
            .unwrap()
            .len(),
        1,
        "conversation streams must remain untouched"
    );
    assert!(
        !db.load_experience_stream(&cid.to_string(), dreams[1])
            .unwrap()
            .is_empty(),
        "unselected Dream streams must remain hot"
    );
    let events = db.load_events(cid).unwrap();
    assert!(events
        .iter()
        .any(|event| matches!(
            event.payload,
            EventPayload::ExperienceStreamArchived { experience_id }
                if experience_id == selected
        )));
    assert!(events
        .iter()
        .any(|event| event.event_id == conversation_stream_ids[0]));
    assert!(paths
        .root
        .join("archives")
        .join(cid.to_string())
        .exists());

    let state = db.load_core_state(cid).unwrap();
    assert!(state.experiences[&selected].stream_archived);
    assert_eq!(
        state.experiences[&selected].summary.as_deref(),
        Some("Dream summary marker 0")
    );
    assert_eq!(
        state.experiences[&selected].status,
        ExperienceStatus::Completed
    );
    let hits = db
        .search_experiences(
            cid,
            ExperienceQuery {
                query: "Dream summary marker 0".into(),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(hits.len(), 1, "archived Dream summary must stay searchable");
    assert_eq!(hits[0].experience_id, selected.to_string());

    let blocked = db
        .evict_dream_streams(cid, &[conversation], "mac", true, true)
        .unwrap();
    assert!(
        blocked.blocked.is_some(),
        "only completed Dream experiences may be selectively cleaned"
    );
}

#[tokio::test]
async fn http_selective_dream_cleanup_preview_and_confirm() {
    use crate::network::{ApiState, build_api_router};
    use crate::runtime::{CharacterConfig, NodeConfig, PluginRegistry};
    use crate::storage::StoreHandle;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    let (paths, db, cid, dreams, conversation, _dream_ids, _conversation_ids) =
        seed_cleanup_store();
    let key = db.db_key();
    let vault = db.vault();
    let store = StoreHandle::spawn(
        SqliteStore::open_encrypted(&paths.ledger_db, key, vault.clone()).unwrap(),
    );
    let state = ApiState::new(
        paths.clone(),
        store.clone(),
        PluginRegistry::new(),
        NodeConfig::default_for_root(paths.root.clone()),
    );
    state
        .save_character(&CharacterConfig::new_with_uuid(cid, "Test", "hello", "mock"))
        .unwrap();
    let router = build_api_router(state.clone());
    let request = |payload: Value| {
        let app = router.clone();
        async move {
            let r = app
                .oneshot(
                    axum::http::Request::post("/api/v1/storage/compact-ledger")
                        .header("host", "localhost")
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(payload.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = r.status().as_u16();
            let bytes = axum::body::to_bytes(r.into_body(), 65536).await.unwrap();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or_default(),
            )
        }
    };

    let (status, preview) = request(json!({
        "dry_run": true,
        "experience_ids": [dreams[0].to_string()]
    }))
    .await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["selective"], true);
    assert_eq!(preview["characters"][0]["character_uuid"], cid.to_string());
    assert_eq!(
        preview["characters"][0]["experiences"][0],
        dreams[0].to_string()
    );
    assert!(preview["characters"][0]["rows"].as_u64().unwrap() >= 1);
    assert!(!store
        .load_experience_stream(&cid.to_string(), dreams[0])
        .await
        .unwrap()
        .is_empty());

    let (status, confirmed) = request(json!({
        "confirm": true,
        "experience_ids": [dreams[0].to_string()]
    }))
    .await;
    assert_eq!(status, 200, "{confirmed}");
    assert!(store
        .load_experience_stream(&cid.to_string(), dreams[0])
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        store
            .load_experience_stream(&cid.to_string(), conversation)
            .await
            .unwrap()
            .len(),
        1
    );
    let state = store.load_core_state(cid).await.unwrap();
    assert!(state.experiences[&dreams[0]].stream_archived);
    assert_eq!(
        state.experiences[&dreams[0]].summary.as_deref(),
        Some("Dream summary marker 0")
    );
}
