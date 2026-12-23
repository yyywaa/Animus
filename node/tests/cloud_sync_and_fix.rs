mod common;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::dream_fixture::{
    DreamCallKind, layer_no_update, message, semantic_llm, semantic_llm_async, skill_no_update,
};
use animus_crypto::{DeviceTrustTier, EventHeader};
use animus_node::core::{
    CharacterPolicy, CoreState, EventEnvelope, EventPayload, ExperienceCategory, ExperienceKind,
    ExperienceStatus, InputOrigin, MemorySlot, MemoryUpdateSource, ModelOutputItem, SyncChannel,
};
use animus_node::runtime::{
    BoxFuture, CharacterConfig, ConflictFixEngine, LlmProvider, ModelRequest,
};
use animus_node::storage::{
    CloudSyncClient, DataPaths, EncryptedEventWire, SqliteStore, StoreHandle,
};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use uuid::Uuid;

const CLOUD_SCHEMA_SQL: &str =
    include_str!("../../cloud/migrations/0002_pqc_encrypted_ghost_ledger.sql");
const TEST_SHARED_DEK: [u8; 32] = [0x42u8; 32];

fn char_uuid(character_id: &str) -> Uuid {
    CharacterConfig::new(character_id, character_id, "", "gpt-5").character_uuid
}

// ---- Local SQLite-backed test server running the exact D1 v2 encrypted ledger SQL ----

#[derive(Clone)]
struct TestCloudState {
    conn: Arc<Mutex<Connection>>,
    fail_with_503: Arc<AtomicBool>,
    clock_offset_ms: Arc<Mutex<i64>>,
}

impl TestCloudState {
    fn new() -> Self {
        let conn = Connection::open_in_memory().expect("open in-memory cloud sqlite");
        conn.execute_batch(CLOUD_SCHEMA_SQL)
            .expect("apply cloud/migrations/0002_pqc_encrypted_ghost_ledger.sql");
        Self {
            conn: Arc::new(Mutex::new(conn)),
            fail_with_503: Arc::new(AtomicBool::new(false)),
            clock_offset_ms: Arc::new(Mutex::new(0)),
        }
    }

    fn now_ms(&self) -> i64 {
        let base = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        base + *self.clock_offset_ms.lock().unwrap()
    }
}

#[derive(Deserialize)]
struct SyncReq {
    #[allow(dead_code)]
    device_id: String,
    channel: String,
    since_cloud_seq: u64,
    limit: Option<usize>,
    pending_events: Vec<EncryptedEventWire>,
}

#[derive(Serialize)]
struct SyncAck {
    event_id: Uuid,
    cloud_seq: u64,
}

#[derive(Serialize)]
struct CloudEvRec {
    cloud_seq: u64,
    event: EncryptedEventWire,
}

#[derive(Serialize)]
struct SyncResp {
    channel: String,
    acked: Vec<SyncAck>,
    rejected_event_ids: Vec<Uuid>,
    conflicts: Vec<serde_json::Value>,
    remote_events: Vec<CloudEvRec>,
    next_cursor: u64,
}

#[derive(Deserialize)]
struct LeaseReq {
    lease_key: String,
    device_id: String,
    ttl_ms: i64,
}

#[derive(Serialize)]
struct LeaseResp {
    acquired: bool,
    lease_key: String,
    holder_device_id: String,
    expires_at: i64,
}

fn channel_str(channel: SyncChannel) -> &'static str {
    match channel {
        SyncChannel::Priority => "priority",
        SyncChannel::Stream => "stream",
    }
}

fn parse_channel(raw: &str) -> SyncChannel {
    match raw {
        "priority" => SyncChannel::Priority,
        _ => SyncChannel::Stream,
    }
}

async fn cloud_sync_handler(
    State(state): State<TestCloudState>,
    Json(req): Json<SyncReq>,
) -> Result<Json<SyncResp>, (StatusCode, String)> {
    if state.fail_with_503.load(Ordering::SeqCst) {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "simulated outage".into()));
    }

    let now_ms = state.now_ms();
    let conn = state.conn.lock().unwrap();
    let limit = req.limit.unwrap_or(200).clamp(1, 500) as i64;

    let mut acked = Vec::new();
    let mut rejected_event_ids = Vec::new();
    let mut conflicts = Vec::new();

    for ev in &req.pending_events {
        let h = &ev.header;
        let payload_enc = B64.decode(&ev.payload_enc_b64).unwrap();

        // 1. Idempotent dedup.
        let existing: Option<i64> = conn
            .query_row(
                "SELECT cloud_seq FROM cloud_events WHERE event_id = ?1",
                params![h.event_id.to_string()],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        if let Some(seq) = existing {
            acked.push(SyncAck {
                event_id: h.event_id,
                cloud_seq: seq as u64,
            });
            continue;
        }

        let ev_channel = channel_str(h.channel);
        let exp_id = h.experience_id.map(|u| u.to_string());
        let char_uuid_str = h.character_uuid.to_string();

        if h.event_type == "memory_updated" {
            let slot_key = h.slot_key.as_deref().expect("memory_updated slot_key");
            let base_revision = h.base_revision.expect("memory_updated base_revision");
            conn.execute(
                "INSERT OR IGNORE INTO memory_revisions (character_uuid, slot_key, current_revision)
                 VALUES (?1, ?2, 0)",
                params![char_uuid_str, slot_key],
            )
            .unwrap();

            // Single-resolution guard: reject duplicate resolution of an already-resolved conflict.
            if let Some(cid) = h.resolves_conflict_id {
                let already: Option<String> = conn
                    .query_row(
                        "SELECT conflict_event_id FROM resolved_conflicts WHERE conflict_event_id = ?1",
                        params![cid.to_string()],
                        |r| r.get(0),
                    )
                    .optional()
                    .unwrap();
                if already.is_some() {
                    rejected_event_ids.push(h.event_id);
                    continue;
                }
            }

            let updated = conn
                .execute(
                    "UPDATE memory_revisions
                     SET current_revision = current_revision + 1
                     WHERE character_uuid = ?1 AND slot_key = ?2 AND current_revision = ?3",
                    params![char_uuid_str, slot_key, base_revision as i64],
                )
                .unwrap();

            if updated == 0 {
                let current_rev: i64 = conn
                    .query_row(
                        "SELECT current_revision FROM memory_revisions
                         WHERE character_uuid = ?1 AND slot_key = ?2",
                        params![char_uuid_str, slot_key],
                        |r| r.get(0),
                    )
                    .unwrap();

                // The Worker sees only headers and ciphertext.
                conflicts.push(serde_json::json!({
                    "rejected_event_id": h.event_id,
                    "character_uuid": h.character_uuid,
                    "slot_key": slot_key,
                    "base_revision": base_revision,
                    "cloud_revision": current_rev,
                }));
                rejected_event_ids.push(h.event_id);
                continue;
            }

            if let Some(cid) = h.resolves_conflict_id {
                conn.execute(
                    "INSERT INTO resolved_conflicts (conflict_event_id, resolved_by_event_id, resolved_at)
                     VALUES (?1, ?2, ?3)",
                    params![cid.to_string(), h.event_id.to_string(), now_ms],
                )
                .unwrap();
            }
        }

        let seq: i64 = conn
            .query_row(
                "INSERT INTO cloud_events (
                    event_id, character_uuid, channel, event_type, experience_id,
                    slot_key, base_revision, resolves_conflict_id, occurred_at,
                    source_device_id, dek_version, payload_enc
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 RETURNING cloud_seq",
                params![
                    h.event_id.to_string(),
                    char_uuid_str,
                    ev_channel,
                    h.event_type,
                    exp_id,
                    h.slot_key,
                    h.base_revision.map(|r| r as i64),
                    h.resolves_conflict_id.map(|u| u.to_string()),
                    h.occurred_at,
                    h.source_device_id,
                    h.dek_version as i64,
                    payload_enc,
                ],
                |r| r.get(0),
            )
            .unwrap();
        acked.push(SyncAck {
            event_id: h.event_id,
            cloud_seq: seq as u64,
        });
    }

    let mut stmt = conn
        .prepare(
            "SELECT cloud_seq, event_id, character_uuid, channel, event_type, experience_id,
                    slot_key, base_revision, resolves_conflict_id, occurred_at,
                    source_device_id, dek_version, payload_enc
             FROM cloud_events
             WHERE channel = ?1 AND cloud_seq > ?2
             ORDER BY cloud_seq ASC
             LIMIT ?3",
        )
        .unwrap();
    let rows = stmt
        .query_map(params![req.channel, req.since_cloud_seq as i64, limit], |r| {
            let seq: i64 = r.get(0)?;
            let ev_id: String = r.get(1)?;
            let character_uuid: String = r.get(2)?;
            let channel: String = r.get(3)?;
            let event_type: String = r.get(4)?;
            let experience_id: Option<String> = r.get(5)?;
            let slot_key: Option<String> = r.get(6)?;
            let base_revision: Option<i64> = r.get(7)?;
            let resolves_conflict_id: Option<String> = r.get(8)?;
            let occurred_at: i64 = r.get(9)?;
            let source_device_id: String = r.get(10)?;
            let dek_version: i64 = r.get(11)?;
            let payload_enc: Vec<u8> = r.get(12)?;
            Ok(CloudEvRec {
                cloud_seq: seq as u64,
                event: EncryptedEventWire {
                    header: EventHeader {
                        event_id: Uuid::parse_str(&ev_id).unwrap(),
                        character_uuid: Uuid::parse_str(&character_uuid).unwrap(),
                        channel: parse_channel(&channel),
                        event_type,
                        experience_id: experience_id.map(|s| Uuid::parse_str(&s).unwrap()),
                        slot_key,
                        base_revision: base_revision.map(|v| v as u64),
                        resolves_conflict_id: resolves_conflict_id
                            .map(|s| Uuid::parse_str(&s).unwrap()),
                        occurred_at,
                        source_device_id,
                        dek_version: dek_version as u32,
                    },
                    payload_enc_b64: B64.encode(payload_enc),
                    auth_claim: None,
                    owner_policy_signature: None,
                    owner_public_key: None,
                },
            })
        })
        .unwrap();

    let mut remote_events = Vec::new();
    let mut next_cursor = req.since_cloud_seq;
    for row in rows {
        let rec = row.unwrap();
        next_cursor = rec.cloud_seq;
        remote_events.push(rec);
    }

    Ok(Json(SyncResp {
        channel: req.channel,
        acked,
        rejected_event_ids,
        conflicts,
        remote_events,
        next_cursor,
    }))
}

async fn cloud_lease_handler(
    State(state): State<TestCloudState>,
    Json(req): Json<LeaseReq>,
) -> Result<Json<LeaseResp>, (StatusCode, String)> {
    if state.fail_with_503.load(Ordering::SeqCst) {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "simulated outage".into()));
    }
    let now = state.now_ms();
    let new_expires = now + req.ttl_ms.clamp(1_000, 3_600_000);
    let char_id = req
        .lease_key
        .split_once(':')
        .map(|(_, c)| c)
        .unwrap_or("default");
    let conn = state.conn.lock().unwrap();

    conn.execute(
        "INSERT INTO task_leases (lease_key, character_uuid, holder_device_id, expires_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(lease_key) DO UPDATE SET
           holder_device_id = excluded.holder_device_id,
           expires_at = excluded.expires_at
         WHERE task_leases.expires_at <= ?5 OR task_leases.holder_device_id = excluded.holder_device_id",
        params![req.lease_key, char_id, req.device_id, new_expires, now],
    )
    .unwrap();

    let (holder, expires_at): (String, i64) = conn
        .query_row(
            "SELECT holder_device_id, expires_at FROM task_leases WHERE lease_key = ?1",
            params![req.lease_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();

    Ok(Json(LeaseResp {
        acquired: holder == req.device_id,
        lease_key: req.lease_key,
        holder_device_id: holder,
        expires_at,
    }))
}

async fn cloud_pull_experience_handler(
    State(state): State<TestCloudState>,
    Path((character_uuid, experience_id)): Path<(String, String)>,
) -> Json<serde_json::Value> {
    let conn = state.conn.lock().unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT cloud_seq, event_id, character_uuid, channel, event_type, experience_id,
                    slot_key, base_revision, resolves_conflict_id, occurred_at,
                    source_device_id, dek_version, payload_enc
             FROM cloud_events
             WHERE character_uuid = ?1 AND experience_id = ?2 AND channel = 'stream'
             ORDER BY cloud_seq ASC
             LIMIT 500",
        )
        .unwrap();
    let rows = stmt
        .query_map(params![character_uuid, experience_id], |r| {
            let seq: i64 = r.get(0)?;
            let ev_id: String = r.get(1)?;
            let cid: String = r.get(2)?;
            let channel: String = r.get(3)?;
            let event_type: String = r.get(4)?;
            let exp_id: Option<String> = r.get(5)?;
            let slot_key: Option<String> = r.get(6)?;
            let base_revision: Option<i64> = r.get(7)?;
            let resolves_conflict_id: Option<String> = r.get(8)?;
            let occurred_at: i64 = r.get(9)?;
            let source_device_id: String = r.get(10)?;
            let dek_version: i64 = r.get(11)?;
            let payload_enc: Vec<u8> = r.get(12)?;
            Ok(CloudEvRec {
                cloud_seq: seq as u64,
                event: EncryptedEventWire {
                    header: EventHeader {
                        event_id: Uuid::parse_str(&ev_id).unwrap(),
                        character_uuid: Uuid::parse_str(&cid).unwrap(),
                        channel: parse_channel(&channel),
                        event_type,
                        experience_id: exp_id.map(|s| Uuid::parse_str(&s).unwrap()),
                        slot_key,
                        base_revision: base_revision.map(|v| v as u64),
                        resolves_conflict_id: resolves_conflict_id
                            .map(|s| Uuid::parse_str(&s).unwrap()),
                        occurred_at,
                        source_device_id,
                        dek_version: dek_version as u32,
                    },
                    payload_enc_b64: B64.encode(payload_enc),
                    auth_claim: None,
                    owner_policy_signature: None,
                    owner_public_key: None,
                },
            })
        })
        .unwrap();

    let events: Vec<CloudEvRec> = rows.map(|r| r.unwrap()).collect();

    Json(serde_json::json!({
        "experience_id": experience_id,
        "events": events,
    }))
}

async fn spawn_test_cloud() -> (String, TestCloudState) {
    let state = TestCloudState::new();
    let app = Router::new()
        .route("/api/v1/sync", post(cloud_sync_handler))
        .route("/api/v1/leases/acquire", post(cloud_lease_handler))
        .route(
            "/api/v1/characters/{cid}/experiences/{exp_id}/stream",
            get(cloud_pull_experience_handler),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    (format!("http://{addr}"), state)
}

fn loopback_sync_client(base_url: &str) -> CloudSyncClient {
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    CloudSyncClient::with_http_client(http, base_url, None)
}

struct TempStore {
    dir: std::path::PathBuf,
    handle: StoreHandle,
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl std::ops::Deref for TempStore {
    type Target = StoreHandle;
    fn deref(&self) -> &Self::Target {
        &self.handle
    }
}

fn open_temp_store() -> TempStore {
    let dir = std::env::temp_dir().join(format!("animus-sync-test-{}", Uuid::now_v7()));
    let paths = DataPaths::from_root(&dir);
    paths.ensure_dirs().unwrap();
    let db = SqliteStore::open_in_data_dir(&paths).unwrap();
    db.vault()
        .write()
        .unwrap()
        .put_dek(char_uuid("cloudra"), 1, TEST_SHARED_DEK)
        .unwrap();
    TempStore {
        dir,
        handle: StoreHandle::spawn(db),
    }
}

struct MockMergerLlm {
    merged_text: String,
}

impl LlmProvider for MockMergerLlm {
    fn complete<'a>(
        &'a self,
        _request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        let out = self.merged_text.clone();
        Box::pin(async move { Ok(vec![ModelOutputItem::Message { text: out }]) })
    }
}

#[tokio::test]
async fn scoped_pull_keeps_each_characters_cursor_across_rounds() {
    let store = open_temp_store();
    let vault = store.vault().await.unwrap();
    let (_, identity) = animus_node::network::load_or_create_node_identity(
        &store.dir.join("device.key"),
        &store.dir.join("device_delegation.json"),
        &vault.read().unwrap(),
    ).unwrap();
    let a = Uuid::from_u128(1);
    let b = Uuid::from_u128(2);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let requests = seen.clone();
    let app = Router::new().route("/api/v1/sync", post(
        move |headers: axum::http::HeaderMap, Json(req): Json<SyncReq>| {
            let requests = requests.clone();
            async move {
                let id = Uuid::parse_str(headers["x-animus-character-uuid"].to_str().unwrap()).unwrap();
                requests.lock().unwrap().push((id, req.since_cloud_seq));
                if id == Uuid::from_u128(3) {
                    return (StatusCode::FORBIDDEN, Json(serde_json::json!({"error":"device_not_whitelisted"})));
                }
                let acked: Vec<_> = req.pending_events.iter().enumerate().map(|(i, event)| SyncAck {
                    event_id: event.header.event_id,
                    cloud_seq: 105 + i as u64,
                }).collect();
                (StatusCode::OK, Json(serde_json::json!({
                    "acked": acked, "rejected_event_ids": [], "remote_events": [],
                    "next_cursor": if id == a { 104 } else { 102 }
                })))
            }
        },
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = loopback_sync_client(&format!("http://{addr}"))
        .with_pqc_auth(vault, identity.delegation);
    for ids in [&[][..], &[a, b], &[a, b]] {
        client.sync_channel_for_characters(&store, "pc", SyncChannel::Priority, 200, ids)
            .await.unwrap();
    }
    assert_eq!(*seen.lock().unwrap(), [(a, 0), (b, 0), (a, 104), (b, 102)]);
    let denied = Uuid::from_u128(3);
    let report = client.sync_channel_for_characters(&store, "pc", SyncChannel::Priority, 200, &[a, denied])
        .await.unwrap();
    assert_eq!(report.failures.len(), 1);
    assert!(report.failures[0].contains(&denied.to_string()));
    assert!(report.failures[0].contains("device_not_whitelisted"));
    // The denied character fills an entire page before the healthy character.
    for id in [denied, denied, a] {
        store
            .vault()
            .await
            .unwrap()
            .write()
            .unwrap()
            .put_dek(id, 1, TEST_SHARED_DEK)
            .unwrap();
        store
            .append_local(
                EventEnvelope::new(
                    Uuid::now_v7(),
                    id,
                    1_700_000_000_000,
                    "pc",
                    EventPayload::ExperienceCreated {
                        category: animus_node::core::ExperienceCategory::Conversation,
                        experience_id: Uuid::now_v7(),
                        title: None,
                        summary: None,
                        kind: ExperienceKind::Group,
                        participants: BTreeSet::new(),
                        tags: BTreeSet::new(),
                    },
                )
                .unwrap(),
            )
            .await
            .unwrap();
    }
    let report = client
        .sync_channel_for_characters(&store, "pc", SyncChannel::Priority, 2, &[a, denied])
        .await
        .unwrap();
    assert_eq!(report.acked_count, 1);
    assert_eq!(report.failures.len(), 1);
    let pending = store.list_pending(SyncChannel::Priority, 10).await.unwrap();
    assert_eq!(pending.len(), 2);
    assert!(pending.iter().all(|e| e.header.character_uuid == denied));
    server.abort();
}

#[tokio::test]
async fn bidirectional_sync_and_independent_channel_cursors() {
    let (base_url, _cloud) = spawn_test_cloud().await;
    let client = loopback_sync_client(&base_url);

    let mac_store = open_temp_store();
    let vps_store = open_temp_store();

    let cid = char_uuid("cloudra");
    let exp_id = Uuid::now_v7();
    let created = EventEnvelope::new(
        Uuid::now_v7(),
        cid,
        1_700_000_000_000,
        "mac",
        EventPayload::ExperienceCreated {
            category: animus_node::core::ExperienceCategory::Conversation,
            experience_id: exp_id,
            title: Some("Debug sync".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "owner".into(),
            },
            participants: BTreeSet::from(["owner".to_string()]),
            tags: BTreeSet::new(),
        },
    )
    .unwrap();
    let msg = EventEnvelope::new(
        Uuid::now_v7(),
        cid,
        1_700_000_001_000,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
            content: "Check cloud ledger".into(),
        },
    )
    .unwrap();

    mac_store.append_local(created).await.unwrap();
    mac_store.append_local(msg).await.unwrap();

    // Mac pushes both channels.
    let (p_mac, s_mac) = client.sync_all(&mac_store, "mac", 100).await.unwrap();
    assert_eq!(p_mac.acked_count, 1);
    assert_eq!(s_mac.acked_count, 1);

    // VPS pulls Priority ONLY -> stream cursor must remain 0 so stream events are NOT skipped.
    let p_vps = client
        .sync_channel(&vps_store, "vps", SyncChannel::Priority, 100)
        .await
        .unwrap();
    assert_eq!(p_vps.pulled_count, 1);
    assert_eq!(vps_store.get_cursor(Uuid::nil(), SyncChannel::Stream).await.unwrap(), 0);
    assert_eq!(
        vps_store
            .load_experience_stream("cloudra", exp_id)
            .await
            .unwrap()
            .len(),
        0
    );

    // VPS now pulls Stream -> gets the message cleanly.
    let s_vps = client
        .sync_channel(&vps_store, "vps", SyncChannel::Stream, 100)
        .await
        .unwrap();
    assert_eq!(s_vps.pulled_count, 1);
    assert_eq!(
        vps_store
            .load_experience_stream("cloudra", exp_id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn optimistic_lock_conflict_fix_and_single_resolution_guard() {
    let (base_url, _cloud) = spawn_test_cloud().await;
    let client = loopback_sync_client(&base_url);

    let mac_store = open_temp_store();
    let vps_store = open_temp_store();
    let cid = char_uuid("cloudra");
    let slot_recent = MemorySlot::PrivateRecent {
        user_id: "owner".into(),
    };

    // Both VPS and Mac edit PrivateRecent(owner) offline from base_revision = 0.
    let vps_edit = EventEnvelope::new(
        Uuid::now_v7(),
        cid,
        1_700_000_010_000,
        "vps",
        EventPayload::MemoryUpdated {
            slot: slot_recent.clone(),
            content: "VPS fact: running nightly backup".into(),
            base_revision: 0,
            source: MemoryUpdateSource::Dreaming,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    )
    .unwrap();
    let mac_edit = EventEnvelope::new(
        Uuid::now_v7(),
        cid,
        1_700_000_011_000,
        "mac",
        EventPayload::MemoryUpdated {
            slot: slot_recent.clone(),
            content: "Mac fact: debugging Iroh relay".into(),
            base_revision: 0,
            source: MemoryUpdateSource::AgentTool,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    )
    .unwrap();

    vps_store.append_local(vps_edit).await.unwrap();
    mac_store.append_local(mac_edit).await.unwrap();

    // 1. VPS syncs first -> succeeds, cloud PrivateRecent moves to revision 1.
    let vps_r1 = client
        .sync_channel(&vps_store, "vps", SyncChannel::Priority, 100)
        .await
        .unwrap();
    assert_eq!(vps_r1.acked_count, 1);
    assert_eq!(vps_r1.rejected_count, 0);

    // 2. Mac syncs -> rejected by optimistic lock, receives VPS's event and creates C1 locally.
    let mac_r1 = client
        .sync_channel(&mac_store, "mac", SyncChannel::Priority, 100)
        .await
        .unwrap();
    assert_eq!(mac_r1.acked_count, 0);
    assert_eq!(mac_r1.rejected_count, 1);
    assert_eq!(mac_r1.pulled_count, 1);

    let mac_state_after_conflict = CoreState::fold(
        cid,
        &mac_store.load_for_fold("cloudra").await.unwrap(),
    );
    assert_eq!(
        mac_state_after_conflict
            .memory(&slot_recent)
            .unwrap()
            .revision,
        1
    );
    assert_eq!(mac_state_after_conflict.open_conflicts.len(), 1);
    let conflict_id = *mac_state_after_conflict.open_conflicts.keys().next().unwrap();

    assert_eq!(
        mac_state_after_conflict.open_conflicts[&conflict_id].local_content,
        "Mac fact: debugging Iroh relay"
    );

    // 3. Mac runs independent ConflictFixEngine -> emits single atomic fix event.
    let merger: Arc<dyn LlmProvider> = Arc::new(MockMergerLlm {
        merged_text: "Merged: running nightly backup + debugging Iroh relay".into(),
    });
    let fix_out = ConflictFixEngine::resolve_open_conflicts(
        "cloudra",
        "mac",
        "mock-merger",
        &mac_store,
        &merger,
    )
    .await
    .unwrap();
    assert_eq!(fix_out.resolved_conflict_ids, vec![conflict_id]);

    // 4. Mac syncs fix event -> succeeds atomically, revision moves to 2.
    let mac_r2 = client
        .sync_channel(&mac_store, "mac", SyncChannel::Priority, 100)
        .await
        .unwrap();
    assert_eq!(mac_r2.acked_count, 2); // C1 and its resolution
    assert_eq!(mac_r2.rejected_count, 0);

    // 5. Duplicate attempt to resolve the SAME conflict_id (even with matching base_revision=2) must be rejected.
    let dup_fix = EventEnvelope::new(
        Uuid::now_v7(),
        cid,
        1_700_000_020_000,
        "mac",
        EventPayload::MemoryUpdated {
            slot: slot_recent.clone(),
            content: "Duplicate overwrite".into(),
            base_revision: 2,
            source: MemoryUpdateSource::ConflictFix,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: Some(conflict_id),
        },
    )
    .unwrap();
    mac_store.append_local(dup_fix).await.unwrap();
    let mac_r3 = client
        .sync_channel(&mac_store, "mac", SyncChannel::Priority, 100)
        .await
        .unwrap();
    assert_eq!(mac_r3.acked_count, 0);
    assert_eq!(mac_r3.rejected_count, 1);

    // 6. VPS syncs and both nodes fold to the exact same CoreState with zero open conflicts.
    client
        .sync_channel(&vps_store, "vps", SyncChannel::Priority, 100)
        .await
        .unwrap();

    let mac_final = CoreState::fold(
        cid,
        &mac_store.load_for_fold("cloudra").await.unwrap(),
    );
    let vps_final = CoreState::fold(
        cid,
        &vps_store.load_for_fold("cloudra").await.unwrap(),
    );

    assert_eq!(mac_final, vps_final);
    assert!(mac_final.open_conflicts.is_empty());
    assert_eq!(mac_final.memory(&slot_recent).unwrap().revision, 2);
    assert_eq!(
        mac_final.memory(&slot_recent).unwrap().content,
        "Merged: running nightly backup + debugging Iroh relay"
    );
}

#[tokio::test]
async fn cloud_outage_preserves_pending_events_and_recovers() {
    let (base_url, cloud) = spawn_test_cloud().await;
    let client = loopback_sync_client(&base_url);
    let mac_store = open_temp_store();
    let cid = char_uuid("cloudra");

    let ev = EventEnvelope::new(
        Uuid::now_v7(),
        cid,
        1_700_000_030_000,
        "mac",
        EventPayload::ExperienceCreated {
            category: animus_node::core::ExperienceCategory::Conversation,
            experience_id: Uuid::now_v7(),
            title: Some("Offline work".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "owner".into(),
            },
            participants: BTreeSet::from(["owner".to_string()]),
            tags: BTreeSet::new(),
        },
    )
    .unwrap();
    mac_store.append_local(ev).await.unwrap();

    // Cloud goes down (503).
    cloud.fail_with_503.store(true, Ordering::SeqCst);
    let err = client
        .sync_channel(&mac_store, "mac", SyncChannel::Priority, 100)
        .await
        .unwrap_err();
    assert!(err.contains("503"));

    // Pending event must still be intact locally.
    assert_eq!(
        mac_store
            .list_pending(SyncChannel::Priority, 10)
            .await
            .unwrap()
            .len(),
        1
    );

    // Cloud recovers -> retry succeeds cleanly.
    cloud.fail_with_503.store(false, Ordering::SeqCst);
    let report = client
        .sync_channel(&mac_store, "mac", SyncChannel::Priority, 100)
        .await
        .unwrap();
    assert_eq!(report.acked_count, 1);
    assert_eq!(
        mac_store
            .list_pending(SyncChannel::Priority, 10)
            .await
            .unwrap()
            .len(),
        0
    );
}

#[tokio::test]
async fn exclusive_lease_acquisition_rejection_and_expiry_takeover() {
    let (base_url, cloud) = spawn_test_cloud().await;
    let client = loopback_sync_client(&base_url);

    // VPS acquires the dreaming lease for 30s.
    let vps_lease = client
        .acquire_lease(
            char_uuid("cloudra"),
            &format!("dream:{}", char_uuid("cloudra")),
            "vps",
            30_000,
        )
        .await
        .unwrap();
    assert!(vps_lease.acquired);
    assert_eq!(vps_lease.holder_device_id, "vps");

    // Mac tries immediately -> rejected while VPS lease is still active.
    let mac_denied = client
        .acquire_lease(
            char_uuid("cloudra"),
            &format!("dream:{}", char_uuid("cloudra")),
            "mac",
            30_000,
        )
        .await
        .unwrap();
    assert!(!mac_denied.acquired);
    assert_eq!(mac_denied.holder_device_id, "vps");

    // Advance cloud clock by 31 seconds -> VPS lease expires, Mac takes over.
    *cloud.clock_offset_ms.lock().unwrap() = 31_000;
    let mac_takeover = client
        .acquire_lease(
            char_uuid("cloudra"),
            &format!("dream:{}", char_uuid("cloudra")),
            "mac",
            30_000,
        )
        .await
        .unwrap();
    assert!(mac_takeover.acquired);
    assert_eq!(mac_takeover.holder_device_id, "mac");
}

#[tokio::test]
async fn lease_watchdog_renews_while_healthy_and_cancels_when_lost() {
    use std::time::Duration;

    let (base_url, cloud) = spawn_test_cloud().await;
    let client = loopback_sync_client(&base_url);

    // VPS grabs a 1s lease with 100ms watchdog renewal.
    let mut guard = client
        .acquire_lease_with_watchdog(
            char_uuid("cloudra"),
            format!("dream:{}", char_uuid("cloudra")),
            "vps",
            Duration::from_secs(1),
            Duration::from_millis(100),
        )
        .await
        .unwrap()
        .expect("vps should acquire lease");

    // Let watchdog renew a couple of times -> must stay alive.
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!guard.is_cancelled());

    // Simulate VPS pause: cloud clock jumps past expiry and Mac legitimately takes over.
    *cloud.clock_offset_ms.lock().unwrap() = 5_000;
    let mac = client
        .acquire_lease(
            char_uuid("cloudra"),
            &format!("dream:{}", char_uuid("cloudra")),
            "mac",
            30_000,
        )
        .await
        .unwrap();
    assert!(mac.acquired);

    // On the very next watchdog tick (~100ms), VPS detects acquired=false and fires cancel.
    tokio::time::timeout(Duration::from_secs(1), guard.cancelled())
        .await
        .expect("watchdog must fire cancellation promptly when lease is lost");
    assert!(guard.is_cancelled());
}

#[tokio::test]
async fn experience_open_pulls_from_cloud_d1_on_demand_without_advancing_global_stream_cursor() {
    use animus_node::runtime::{PluginRegistry, register_memory_tools};

    let (base_url, _cloud) = spawn_test_cloud().await;
    let client = loopback_sync_client(&base_url);

    let mac_store = open_temp_store();
    let pc_store = open_temp_store();
    let cid = char_uuid("cloudra");

    let exp_id = Uuid::now_v7();
    mac_store
        .append_local_batch(vec![
            EventEnvelope::new(
                Uuid::now_v7(),
                cid,
                1_699_999_999_000,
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
                cid,
                1_700_000_000_000,
                "mac",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_id,
                    title: Some("Archived Mac session".into()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: "owner".into(),
                    },
                    participants: BTreeSet::from(["owner".to_string()]),
                    tags: BTreeSet::new(),
                },
            )
            .unwrap(),
            EventEnvelope::new(
                Uuid::now_v7(),
                cid,
                1_700_000_001_000,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: exp_id,
                    origin: InputOrigin::UserClient,
                    speaker_user_id: Some("owner".into()),
                    content: "CLOUD_ARCHIVED_SECRET_LINE".into(),
                },
            )
            .unwrap(),
        ])
        .await
        .unwrap();

    // Mac backs up both Priority & Stream to cloud D1.
    client.sync_all(&mac_store, "mac", 100).await.unwrap();

    // PC syncs Priority ONLY (gets directory, zero local stream events, stream cursor == 0).
    client
        .sync_channel(&pc_store, "pc", SyncChannel::Priority, 100)
        .await
        .unwrap();
    assert_eq!(pc_store.get_cursor(Uuid::nil(), SyncChannel::Stream).await.unwrap(), 0);
    assert!(
        pc_store
            .load_experience_stream("cloudra", exp_id)
            .await
            .unwrap()
            .is_empty()
    );

    // PC opens the experience via `experience.open` -> Tier 2 pulls on demand from cloud D1!
    let plugins_pc = PluginRegistry::new();
    register_memory_tools(
        &plugins_pc,
        "cloudra",
        "pc",
        (*pc_store).clone(),
        None,
        Some(client),
    )
    .unwrap();

    let opened = plugins_pc
        .invoke_in_experience(
            "experience.open",
            serde_json::json!({ "experience_id": exp_id }),
            Some("cloudra".into()),
            Some(exp_id),
        )
        .await
        .unwrap();
    assert_eq!(opened["fetched_from_cloud"], serde_json::json!(true));
    assert_eq!(opened["total"], serde_json::json!(1));
    assert!(
        opened["events"][0]["payload"]["content"]
            .as_str()
            .unwrap()
            .contains("CLOUD_ARCHIVED_SECRET_LINE")
    );

    // Cached locally now, AND global stream cursor must still be 0!
    assert_eq!(
        pc_store
            .load_experience_stream("cloudra", exp_id)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(pc_store.get_cursor(Uuid::nil(), SyncChannel::Stream).await.unwrap(), 0);
}

#[tokio::test]
async fn api_state_auto_fixes_conflicts_and_runs_lease_guarded_dreaming() {
    use animus_node::network::ApiState;
    use animus_node::runtime::{NodeConfig, PluginRegistry};

    let (base_url, _cloud) = spawn_test_cloud().await;
    let loopback_http = reqwest::Client::builder().no_proxy().build().unwrap();
    let cid = Uuid::now_v7();
    let slot_recent = MemorySlot::PrivateRecent {
        user_id: "owner".into(),
    };

    let make_state = |device: &str, llm: Arc<dyn LlmProvider>| {
        let dir = std::env::temp_dir().join(format!("animus-bg-{device}-{}", Uuid::now_v7()));
        let paths = DataPaths::from_root(&dir);
        paths.ensure_dirs().unwrap();
        let mut cfg = NodeConfig::default_for_root(dir.clone());
        cfg.device_id = device.into();
        cfg.cloud.sync_url = Some(base_url.clone());
        cfg.save_atomic(&paths.root().join("config.json")).unwrap();
        let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
        sqlite
            .vault()
            .write()
            .unwrap()
            .put_dek(cid, 1, TEST_SHARED_DEK)
            .unwrap();
        let store = StoreHandle::spawn(sqlite);
        let state = ApiState::new(paths, store, PluginRegistry::new(), cfg)
            .with_cloud_http_client(loopback_http.clone())
            .with_llm_override(llm);
        state
            .save_character(&CharacterConfig {
                character_uuid: cid,
                ..CharacterConfig::new(device, "Cloudra", "Be direct.", "mock")
            })
            .unwrap();
        (dir, state)
    };

    let (_merger_concrete, merger_llm) = semantic_llm(|call| match &call.kind {
        DreamCallKind::Fix => Ok(vec![ModelOutputItem::Message {
            text: "Merged summary from VPS and Mac".to_string(),
        }]),
        DreamCallKind::Explore => {
            if call.text().contains("\"updated\":true") {
                Ok(vec![message("")])
            } else {
                Ok(vec![ModelOutputItem::ToolCall {
                    call_id: "dream_private".into(),
                    tool_name: "memory_update_private".into(),
                    arguments_json: serde_json::json!({
                        "layer": "recent",
                        "content": "Dreamed summary from VPS"
                    })
                    .to_string(),
                }])
            }
        }
        DreamCallKind::Layer(_) => Ok(layer_no_update()),
        DreamCallKind::SkillReflection => Ok(skill_no_update()),
        other => panic!("unexpected dream-or-merge call: {other:?}"),
    });
    let (dir_vps, vps_state) = make_state("vps", merger_llm.clone());
    let (dir_mac, mac_state) = make_state("mac", merger_llm);

    // 1. Seed a Direct experience + Stream event on both nodes so both would want to run Dreaming.
    let exp_id = Uuid::now_v7();
    let created = EventEnvelope::new(
        Uuid::now_v7(),
        cid,
        1_700_000_049_000,
        "vps",
        EventPayload::ExperienceCreated {
            category: animus_node::core::ExperienceCategory::Conversation,
            experience_id: exp_id,
            title: Some("VPS chat".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "owner".into(),
            },
            participants: BTreeSet::from(["owner".to_string()]),
            tags: BTreeSet::new(),
        },
    )
    .unwrap();
    let ev = EventEnvelope::new(
        Uuid::now_v7(),
        cid,
        1_700_000_050_000,
        "vps",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("owner".into()),
            content: "Need to remember this fact".into(),
        },
    )
    .unwrap();
    vps_state
        .store
        .append_local_batch(vec![created.clone(), ev.clone()])
        .await
        .unwrap();
    mac_state
        .store
        .append_local_batch(vec![created, ev])
        .await
        .unwrap();

    // VPS holds the dream lease while Mac tries to run scheduled dreaming -> Mac skips cleanly.
    let vps_updated = vps_state.run_scheduled_dreaming_once().await.unwrap();
    assert_eq!(vps_updated, 1);

    // Immediately appending another Stream event on VPS must NOT re-trigger scheduled
    // Dreaming within the 24-hour daily cooldown.
    vps_state
        .store
        .append_local(
            EventEnvelope::new(
                Uuid::now_v7(),
                cid,
                1_700_000_055_000,
                "vps",
                EventPayload::InputRecorded {
                    experience_id: exp_id,
                    origin: InputOrigin::UserClient,
                    speaker_user_id: Some("owner".into()),
                    content: "Follow-up message within same day".into(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let vps_cooldown_updated = vps_state.run_scheduled_dreaming_once().await.unwrap();
    assert_eq!(vps_cooldown_updated, 0);

    // Hold lease explicitly for VPS to prove Mac skips when another device holds it.
    let cloud_client = loopback_sync_client(&base_url);
    let lease = cloud_client
        .acquire_lease(cid, &format!("dream:{cid}"), "vps", 30_000)
        .await
        .unwrap();
    assert!(lease.acquired);
    let mac_updated = mac_state.run_scheduled_dreaming_once().await.unwrap();
    assert_eq!(mac_updated, 0);

    // 2. Create an offline PrivateRecent conflict: VPS pushes rev 0->1, Mac edits rev 0->1 offline,
    //    then Mac calls `sync_priority_and_fix_once` -> automatically merges and pushes rev 2!
    vps_state.sync_priority_and_fix_once().await.unwrap();
    mac_state
        .store
        .append_local(
            EventEnvelope::new(
                Uuid::now_v7(),
                cid,
                1_700_000_060_000,
                "mac",
                EventPayload::MemoryUpdated {
                    slot: slot_recent.clone(),
                    content: "Mac offline conflicting edit".into(),
                    base_revision: 0,
                    source: MemoryUpdateSource::AgentTool,
                    digested_event_ids: vec![],
                    locked: None,
                    resolves_conflict_id: None,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();

    let mut updates = mac_state.subscribe_events();
    let resolved = mac_state.sync_priority_and_fix_once().await.unwrap();
    assert_eq!(resolved, 1);

    assert!(matches!(
        updates.try_recv().unwrap(),
        animus_node::network::ServerPushEvent::StateChanged { character_id: None }
    ));

    let mac_folded = CoreState::fold(
        cid,
        &mac_state.store.load_events(cid).await.unwrap(),
    );
    assert!(mac_folded.open_conflicts.is_empty());
    assert_eq!(mac_folded.memory(&slot_recent).unwrap().revision, 2);

    let _ = std::fs::remove_dir_all(dir_vps);
    let _ = std::fs::remove_dir_all(dir_mac);
}

// ---- Task 2: unified Dreaming entrypoint tests ----

#[derive(Clone, Copy)]
enum DreamEntryPoint {
    Scheduler,
    Http,
    P2p,
}

fn open_dream_state(
    device: &str,
    sync_url: Option<String>,
    llm: Arc<dyn LlmProvider>,
    characters: &[(Uuid, &str, &str, &str)],
) -> (std::path::PathBuf, animus_node::network::ApiState) {
    let dir = std::env::temp_dir().join(format!("animus-dream-entry-{device}-{}", Uuid::now_v7()));
    let paths = DataPaths::from_root(&dir);
    paths.ensure_dirs().unwrap();
    let mut cfg = animus_node::runtime::NodeConfig::default_for_root(dir.clone());
    cfg.device_id = device.into();
    cfg.cloud.sync_url = sync_url;
    cfg.save_atomic(&paths.root().join("config.json")).unwrap();
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    for (cid, _, _, _) in characters {
        sqlite
            .vault()
            .write()
            .unwrap()
            .put_dek(*cid, 1, TEST_SHARED_DEK)
            .unwrap();
    }
    let store = StoreHandle::spawn(sqlite);
    let state = animus_node::network::ApiState::new(
        paths,
        store,
        animus_node::runtime::PluginRegistry::new(),
        cfg,
    )
    .with_cloud_http_client(reqwest::Client::builder().no_proxy().build().unwrap())
    .with_llm_override(llm);
    for (cid, character_id, base, model) in characters {
        state
            .save_character(&CharacterConfig {
                character_uuid: *cid,
                ..CharacterConfig::new(*character_id, "Cloudra", *base, *model)
            })
            .unwrap();
    }
    (dir, state)
}

/// Seeds a policy owned by `owner`, then one Direct(owner) experience per
/// `(content, title)` with increasing last-active timestamps.
async fn seed_dream_events(
    state: &animus_node::network::ApiState,
    cid: Uuid,
    owner: &str,
    experiences: &[(&str, &str)],
) -> Vec<Uuid> {
    let base = 1_700_000_000_000i64;
    let mut events = vec![
        EventEnvelope::new(
            Uuid::now_v7(),
            cid,
            base,
            "mac",
            EventPayload::CharacterPolicyUpdated {
                policy: CharacterPolicy::new(owner),
                base_revision: 0,
                auth_claim: None,
            },
        )
        .unwrap(),
    ];
    let mut message_ids = Vec::new();
    for (idx, (content, title)) in experiences.iter().enumerate() {
        let exp_id = Uuid::now_v7();
        let created_at = base + 1_000 * (idx as i64 + 1);
        events.push(
            EventEnvelope::new(
                Uuid::now_v7(),
                cid,
                created_at,
                "mac",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_id,
                    title: Some((*title).to_string()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: owner.to_string(),
                    },
                    participants: BTreeSet::from([owner.to_string()]),
                    tags: BTreeSet::new(),
                },
            )
            .unwrap(),
        );
        let msg = EventEnvelope::new(
            Uuid::now_v7(),
            cid,
            created_at + 10,
            "mac",
            EventPayload::InputRecorded {
                experience_id: exp_id,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(owner.to_string()),
                content: (*content).to_string(),
            },
        )
        .unwrap();
        message_ids.push(msg.event_id);
        events.push(msg);
    }
    state.store.append_local_batch(events).await.unwrap();
    message_ids
}

fn steal_dream_lease(cloud: &TestCloudState, lease_key: &str, holder: &str) {
    let char_id = lease_key
        .split_once(':')
        .map(|(_, c)| c)
        .unwrap_or("default");
    let conn = cloud.conn.lock().unwrap();
    let expires = cloud.now_ms() + 3_600_000;
    conn.execute(
        "INSERT INTO task_leases (lease_key, character_uuid, holder_device_id, expires_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(lease_key) DO UPDATE SET
           holder_device_id = excluded.holder_device_id,
           expires_at = excluded.expires_at",
        params![lease_key, char_id, holder, expires],
    )
    .unwrap();
}

fn assert_state_changed_event(updates: &mut tokio::sync::broadcast::Receiver<animus_node::network::ServerPushEvent>) {
    let mut saw = false;
    while let Ok(event) = updates.try_recv() {
        if matches!(
            event,
            animus_node::network::ServerPushEvent::StateChanged {
                character_id: Some(ref id)
            } if id == "cloudra"
        ) {
            saw = true;
        }
    }
    assert!(
        saw,
        "a committed Dreaming unit must publish StateChanged for the character scope"
    );
}

async fn trigger_entrypoint(
    entry: DreamEntryPoint,
    state: &animus_node::network::ApiState,
    cid: Uuid,
) -> Result<(), String> {
    match entry {
        DreamEntryPoint::Scheduler => {
            let updated = state.run_scheduled_dreaming_once().await?;
            assert_eq!(updated, 1, "scheduler should report one updated character");
            Ok(())
        }
        DreamEntryPoint::Http => {
            let app = animus_node::network::build_api_router(state.clone());
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            let resp = reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .post(format!("http://{addr}/api/v1/characters/cloudra/dream"))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            assert_eq!(resp.status(), StatusCode::OK, "HTTP dream should succeed");
            Ok(())
        }
        DreamEntryPoint::P2p => {
            let caller = animus_node::network::CallerIdentity {
                user_id: "owner".into(),
                device_id: "phone".into(),
                tier: DeviceTrustTier::FullTerritory,
            };
            animus_node::network::p2p::ClientRpcHandler::handle_call(
                state,
                &caller,
                "trigger_dream",
                &serde_json::json!({ "character_uuid": cid.to_string() }).to_string(),
            )
            .await
            .map(|_| ())
        }
    }
}

async fn entrypoint_identity_case(entry: DreamEntryPoint) {
    let cid = Uuid::now_v7();
    let (_concrete, llm) = semantic_llm(move |call| {
        assert_eq!(
            call.model, "dream-model-x",
            "every Dreaming entrypoint must resolve the character's model"
        );
        if matches!(call.kind, DreamCallKind::Explore | DreamCallKind::Layer(_)) {
            assert!(
                call.text().contains("BE_IDENTITY_BASE"),
                "Dreaming identity prompts must carry the resolved base instructions"
            );
        }
        match &call.kind {
            DreamCallKind::Explore => Ok(vec![message("")]),
            DreamCallKind::Layer(_) => Ok(layer_no_update()),
            DreamCallKind::SkillReflection => Ok(skill_no_update()),
            other => panic!("unexpected identity check call: {other:?}"),
        }
    });
    let (dir, state) = open_dream_state(
        "mac",
        None,
        llm,
        &[(cid, "cloudra", "BE_IDENTITY_BASE", "dream-model-x")],
    );
    let message_ids =
        seed_dream_events(&state, cid, "owner", &[("ENTRY_IDENTITY_MARKER", "Identity unit")])
            .await;
    let resolved = state.load_character("cloudra").unwrap();
    assert_eq!(resolved.resolved_uuid(), cid);
    assert_eq!(resolved.base_instructions, "BE_IDENTITY_BASE");
    assert_eq!(resolved.model, "dream-model-x");
    trigger_entrypoint(entry, &state, cid).await.unwrap();
    let folded = CoreState::fold(cid, &state.store.load_events(cid).await.unwrap());
    assert!(
        folded.all_digested_event_ids().contains(&message_ids[0]),
        "the resolved character must be the one whose events were digested"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn scheduler_resolves_the_same_character_model_and_identity_config() {
    entrypoint_identity_case(DreamEntryPoint::Scheduler).await;
}

#[tokio::test]
async fn http_resolves_the_same_character_model_and_identity_config() {
    entrypoint_identity_case(DreamEntryPoint::Http).await;
}

#[tokio::test]
async fn p2p_resolves_the_same_character_model_and_identity_config() {
    entrypoint_identity_case(DreamEntryPoint::P2p).await;
}

#[tokio::test]
async fn switching_characters_and_models_does_not_leak_config_across_runs() {
    let cid_a = Uuid::now_v7();
    let cid_b = Uuid::now_v7();
    let (_concrete, llm) = semantic_llm(move |call| {
        let text = call.text();
        if text.contains("CHAR_A_MARKER") {
            assert_eq!(call.model, "model-a", "character A must use model-a");
        } else if text.contains("CHAR_B_MARKER") {
            assert_eq!(call.model, "model-b", "character B must use model-b");
        } else {
            panic!("unexpected request without a character marker: {:?}", call.kind);
        }
        match &call.kind {
            DreamCallKind::Explore => Ok(vec![message("")]),
            DreamCallKind::Layer(_) => Ok(layer_no_update()),
            DreamCallKind::SkillReflection => Ok(skill_no_update()),
            other => panic!("unexpected cross-character call: {other:?}"),
        }
    });
    let (dir, state) = open_dream_state(
        "mac",
        None,
        llm,
        &[
            (cid_a, "char-a", "BASE_A", "model-a"),
            (cid_b, "char-b", "BASE_B", "model-b"),
        ],
    );
    let a_ids = seed_dream_events(&state, cid_a, "owner", &[("CHAR_A_MARKER", "A unit")]).await;
    let b_ids = seed_dream_events(&state, cid_b, "owner", &[("CHAR_B_MARKER", "B unit")]).await;
    let updated = state.run_scheduled_dreaming_once().await.unwrap();
    assert_eq!(updated, 2);
    for (cid, ids) in [(cid_a, a_ids), (cid_b, b_ids)] {
        let folded = CoreState::fold(cid, &state.store.load_events(cid).await.unwrap());
        assert!(folded.all_digested_event_ids().contains(&ids[0]));
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn required_layer_failure_after_one_commit_still_refreshes_ui() {
    let cid = Uuid::now_v7();
    let (_concrete, llm) = semantic_llm(move |call| {
        let is_owner_scope = call.tools.iter().any(|tool| {
            tool.get("name").and_then(|name| name.as_str()) == Some("skill_upsert_file")
        });
        if is_owner_scope {
            Ok(vec![message("owner scope done")])
        } else {
            Err("simulated dream failure".to_string())
        }
    });
    let (dir, state) =
        open_dream_state("mac", None, llm, &[(cid, "cloudra", "BASE", "mock")]);
    let owner_ids = seed_dream_events(
        &state,
        cid,
        "owner",
        &[("FIRST_UNIT_MARKER", "First owner unit")],
    )
    .await;

    // A different privacy scope (friend Direct) sorts after the owner scope and
    // fails at its first model step, after the owner scope has already committed.
    let friend_exp = Uuid::now_v7();
    let friend_msg = EventEnvelope::new(
        Uuid::now_v7(),
        cid,
        1_700_000_050_000,
        "mac",
        EventPayload::InputRecorded {
            experience_id: friend_exp,
            origin: InputOrigin::UserClient,
            speaker_user_id: Some("friend".into()),
            content: "SECOND_UNIT_MARKER".into(),
        },
    )
    .unwrap();
    let friend_id = friend_msg.event_id;
    let friend_created = EventEnvelope::new(
        Uuid::now_v7(),
        cid,
        1_700_000_049_000,
        "mac",
        EventPayload::ExperienceCreated {
            category: ExperienceCategory::Conversation,
            experience_id: friend_exp,
            title: Some("Friend unit".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: "friend".into(),
            },
            participants: BTreeSet::from(["friend".to_string()]),
            tags: BTreeSet::new(),
        },
    )
    .unwrap();
    state
        .store
        .append_local_batch(vec![friend_created, friend_msg])
        .await
        .unwrap();

    let mut updates = state.subscribe_events();
    let err = state
        .run_scheduled_dreaming_once()
        .await
        .expect_err("scope failure after a committed scope should be reported");
    assert!(err.contains("simulated dream failure"), "{err}");
    assert_state_changed_event(&mut updates);
    let folded = CoreState::fold(cid, &state.store.load_events(cid).await.unwrap());
    let digested = folded.all_digested_event_ids();
    assert!(
        digested.contains(&owner_ids[0]),
        "first committed scope must remain digested"
    );
    assert!(
        !digested.contains(&friend_id),
        "failed scope must not be marked digested"
    );
    let dreams: Vec<_> = folded
        .experiences
        .values()
        .filter(|exp| exp.category == ExperienceCategory::Dream)
        .collect();
    assert_eq!(dreams.len(), 2);
    assert!(dreams
        .iter()
        .all(|dream| dream.status == ExperienceStatus::Completed));
    let _ = std::fs::remove_dir_all(dir);
}

async fn lease_loss_cancellation_case(entry: DreamEntryPoint) {
    let (base_url, cloud) = spawn_test_cloud().await;
    let cid = Uuid::now_v7();
    let started = Arc::new(tokio::sync::Notify::new());
    let dropped = Arc::new(tokio::sync::Notify::new());
    let started_llm = started.clone();
    let dropped_llm = dropped.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_llm = calls.clone();
    let (_concrete, llm) = semantic_llm_async(move |_call| {
        if calls_llm.fetch_add(1, Ordering::SeqCst) == 0 {
            let response = vec![ModelOutputItem::ToolCall {
                call_id: "lease_memory".into(),
                tool_name: "memory_update_private".into(),
                arguments_json: serde_json::json!({
                    "layer": "recent",
                    "content": "LEASE_LOSS_SURVIVES"
                })
                .to_string(),
            }];
            return Box::pin(async move { Ok(response) });
        }
        let started = started_llm.clone();
        let dropped = dropped_llm.clone();
        Box::pin(async move {
            struct DropNotify(Arc<tokio::sync::Notify>);
            impl Drop for DropNotify {
                fn drop(&mut self) {
                    self.0.notify_one();
                }
            }
            let _guard = DropNotify(dropped);
            started.notify_one();
            std::future::pending::<Result<Vec<ModelOutputItem>, String>>().await
        })
    });
    let (dir, state) = open_dream_state(
        "mac",
        Some(base_url.clone()),
        llm,
        &[(cid, "cloudra", "BASE", "mock")],
    );
    let ids = seed_dream_events(
        &state,
        cid,
        "owner",
        &[
            ("FIRST_UNIT_MARKER", "First unit"),
            ("SECOND_UNIT_MARKER", "Second unit"),
        ],
    )
    .await;
    let mut _updates = state.subscribe_events();
    let state_for_assert = state.clone();

    let entry_state = state.clone();
    let running: animus_node::runtime::BoxFuture<'static, ()> = match entry {
        DreamEntryPoint::Scheduler => Box::pin(async move {
            let updated = entry_state.run_scheduled_dreaming_once().await.unwrap();
            assert_eq!(
                updated, 0,
                "cancelled scheduled Dreaming skips without reporting an update"
            );
        }),
        DreamEntryPoint::Http => Box::pin(async move {
            let app = animus_node::network::build_api_router(entry_state.clone());
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            let resp = reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .post(format!("http://{addr}/api/v1/characters/cloudra/dream"))
                .send()
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::SERVICE_UNAVAILABLE,
                "cancelled HTTP Dreaming maps to 503"
            );
        }),
        DreamEntryPoint::P2p => Box::pin(async move {
            let caller = animus_node::network::CallerIdentity {
                user_id: "owner".into(),
                device_id: "phone".into(),
                tier: DeviceTrustTier::FullTerritory,
            };
            let err = animus_node::network::p2p::ClientRpcHandler::handle_call(
                &entry_state,
                &caller,
                "trigger_dream",
                &serde_json::json!({ "character_uuid": cid.to_string() }).to_string(),
            )
            .await
            .expect_err("cancelled P2P Dreaming returns an error");
            assert_eq!(err, "dreaming was cancelled");
        }),
    };
    let entry_task = tokio::spawn(running);

    tokio::time::timeout(Duration::from_secs(15), started.notified())
        .await
        .expect("second model call should start after the live memory write");
    steal_dream_lease(&cloud, &format!("dream:{cid}"), "other-device");
    tokio::time::timeout(Duration::from_secs(30), dropped.notified())
        .await
        .expect("lease loss should interrupt the in-flight model await");
    tokio::time::timeout(Duration::from_secs(10), entry_task)
        .await
        .expect("entrypoint should return promptly after cancellation")
        .unwrap();

    let events = state_for_assert.store.load_events(cid).await.unwrap();
    let folded = CoreState::fold(cid, &events);
    assert_eq!(
        folded.memory_content(&MemorySlot::PrivateRecent {
            user_id: "owner".into()
        }),
        "LEASE_LOSS_SURVIVES",
        "already-committed live memory update must survive cancellation"
    );
    let digested = folded.all_digested_event_ids();
    for id in &ids {
        assert!(
            !digested.contains(id),
            "a cancelled dream must not mark its source events digested"
        );
    }
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::DreamCheckpointRecorded { .. })),
        "a cancelled dream must not write DreamCheckpointRecorded"
    );
    let dream = folded
        .experiences
        .values()
        .find(|exp| exp.category == ExperienceCategory::Dream)
        .expect("dream should be recorded");
    assert_eq!(dream.status, ExperienceStatus::Completed);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn lease_loss_cancels_dreaming_promptly_via_scheduler() {
    lease_loss_cancellation_case(DreamEntryPoint::Scheduler).await;
}

#[tokio::test]
async fn lease_loss_cancels_dreaming_promptly_via_http() {
    lease_loss_cancellation_case(DreamEntryPoint::Http).await;
}

#[tokio::test]
async fn lease_loss_cancels_dreaming_promptly_via_p2p() {
    lease_loss_cancellation_case(DreamEntryPoint::P2p).await;
}

#[tokio::test]
async fn renew_expiring_auth_claims_renews_expired_claim_and_prioritizes_policy_head() {
    let cid = Uuid::now_v7();
    let (_concrete, llm) = semantic_llm(|call| panic!("unexpected llm call: {:?}", call.kind));
    let (dir, state) = open_dream_state("mac", None, llm, &[(cid, "endra", "BASE", "mock")]);

    let (owner_sk, owner_uid, dek_ver) = {
        let vault = state.store.vault().await.unwrap();
        let mut guard = vault.write().unwrap();
        let sk = guard.user_signing_key().expect("vault has user signing key").clone();
        let uid = sk.user_id();
        let dek = guard.ensure_character_dek(cid).unwrap().0;
        (sk, uid, dek)
    };

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let expired_claim = animus_crypto::CharacterAuthClaim::sign(
        &owner_sk,
        cid,
        1,
        dek_ver,
        BTreeSet::from(["mac".to_string()]),
        std::collections::BTreeMap::new(),
        now_ms - 8 * 24 * 60 * 60 * 1000,
        Some(now_ms - 1_000),
    )
    .unwrap();
    let mut policy = animus_node::core::CharacterPolicy::new(owner_uid.clone());
    policy.sync_device_ids = BTreeSet::from(["mac".to_string()]);
    policy.active_dek_version = dek_ver;
    let initial_policy = EventEnvelope::new(
        Uuid::now_v7(),
        cid,
        now_ms - 8 * 24 * 60 * 60 * 1000,
        "mac",
        EventPayload::CharacterPolicyUpdated {
            policy,
            base_revision: 0,
            auth_claim: Some(expired_claim),
        },
    )
    .unwrap();
    state.store.append_local(initial_policy).await.unwrap();

    // Seed several ordinary priority events before the renewal so the renewal has a larger local_seq.
    for idx in 0..4 {
        let exp = EventEnvelope::new(
            Uuid::now_v7(),
            cid,
            now_ms - 100 + idx,
            "mac",
            EventPayload::ExperienceCreated {
                category: animus_node::core::ExperienceCategory::Conversation,
                experience_id: Uuid::now_v7(),
                title: Some(format!("backlog-{idx}")),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: owner_uid.clone(),
                },
                participants: BTreeSet::from([owner_uid.clone()]),
                tags: BTreeSet::new(),
            },
        )
        .unwrap();
        state.store.append_local(exp).await.unwrap();
    }

    assert_eq!(state.renew_expiring_auth_claims().await.unwrap(), 1);
    // Second pass must be a no-op because the freshly signed claim is valid for 7 days.
    assert_eq!(state.renew_expiring_auth_claims().await.unwrap(), 0);

    let folded = CoreState::fold(cid, &state.store.load_events(cid).await.unwrap());
    assert_eq!(folded.policy_revision, 2);
    let renewed = folded.latest_auth_claim.expect("renewed auth claim");
    assert_eq!(renewed.expires_at, None);

    // Policy updates must sort ahead of backlog priority events even under a tight page limit.
    let pending_head = state
        .store
        .list_pending(SyncChannel::Priority, 2)
        .await
        .unwrap();
    assert_eq!(pending_head.len(), 2);
    assert!(pending_head.iter().all(|ev| matches!(
        ev.envelope.payload,
        EventPayload::CharacterPolicyUpdated { .. }
    )));

    let _ = std::fs::remove_dir_all(dir);
}
