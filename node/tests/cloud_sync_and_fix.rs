use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use animus_node::core::{
    CoreState, EventEnvelope, EventPayload, InputOrigin, MemoryLayer, MemoryUpdateSource,
    ModelOutputItem, SyncChannel,
};
use animus_node::runtime::{BoxFuture, ConflictFixEngine, LlmProvider, ModelRequest};
use animus_node::storage::{CloudSyncClient, SqliteStore, StoreHandle};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use uuid::Uuid;

const CLOUD_SCHEMA_SQL: &str = include_str!("../../cloud/migrations/0001_init.sql");

// ---- Local SQLite-backed test server running the exact D1 migration & ledger SQL ----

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
            .expect("apply cloud/migrations/0001_init.sql");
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
    pending_events: Vec<EventEnvelope>,
}

#[derive(Serialize)]
struct SyncAck {
    event_id: Uuid,
    cloud_seq: u64,
}

#[derive(Serialize)]
struct CloudEvRec {
    cloud_seq: u64,
    event: EventEnvelope,
}

#[derive(Serialize)]
struct SyncResp {
    channel: String,
    acked: Vec<SyncAck>,
    rejected_event_ids: Vec<Uuid>,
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

fn layer_str(layer: MemoryLayer) -> &'static str {
    match layer {
        MemoryLayer::Soul => "soul",
        MemoryLayer::UserLongTerm => "user_long_term",
        MemoryLayer::UserRecent => "user_recent",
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

    for ev in &req.pending_events {
        // 1. Idempotent dedup.
        let existing: Option<i64> = conn
            .query_row(
                "SELECT cloud_seq FROM cloud_events WHERE event_id = ?1",
                params![ev.event_id.to_string()],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        if let Some(seq) = existing {
            acked.push(SyncAck {
                event_id: ev.event_id,
                cloud_seq: seq as u64,
            });
            continue;
        }

        let ev_channel = channel_str(ev.payload.sync_channel());
        let exp_id = ev.payload.experience_id().map(|u| u.to_string());
        let payload_json = serde_json::to_string(&ev.payload).unwrap();

        if let EventPayload::MemoryUpdated {
            layer,
            content,
            base_revision,
            resolves_conflict_id,
            ..
        } = &ev.payload
        {
            let layer_name = layer_str(*layer);
            conn.execute(
                "INSERT OR IGNORE INTO memory_revisions (character_id, layer, current_revision)
                 VALUES (?1, ?2, 0)",
                params![ev.character_id, layer_name],
            )
            .unwrap();

            // Single-resolution guard: reject duplicate resolution of an already-resolved conflict.
            if let Some(cid) = resolves_conflict_id {
                let already: Option<String> = conn
                    .query_row(
                        "SELECT conflict_event_id FROM resolved_conflicts WHERE conflict_event_id = ?1",
                        params![cid.to_string()],
                        |r| r.get(0),
                    )
                    .optional()
                    .unwrap();
                if already.is_some() {
                    rejected_event_ids.push(ev.event_id);
                    continue;
                }
            }

            let updated = conn
                .execute(
                    "UPDATE memory_revisions
                     SET current_revision = current_revision + 1
                     WHERE character_id = ?1 AND layer = ?2 AND current_revision = ?3",
                    params![ev.character_id, layer_name, *base_revision as i64],
                )
                .unwrap();

            if updated == 0 {
                let current_rev: i64 = conn
                    .query_row(
                        "SELECT current_revision FROM memory_revisions
                         WHERE character_id = ?1 AND layer = ?2",
                        params![ev.character_id, layer_name],
                        |r| r.get(0),
                    )
                    .unwrap();

                let conflict_ev = EventEnvelope::new(
                    Uuid::now_v7(),
                    ev.character_id.clone(),
                    now_ms,
                    ev.source_device_id.clone(),
                    EventPayload::ConflictRecorded {
                        layer: *layer,
                        rejected_event_id: ev.event_id,
                        base_revision: *base_revision,
                        cloud_revision: current_rev as u64,
                        local_content: content.clone(),
                    },
                )
                .unwrap();
                let conflict_json = serde_json::to_string(&conflict_ev.payload).unwrap();
                conn.execute(
                    "INSERT INTO cloud_events (
                        event_id, character_id, channel, experience_id,
                        occurred_at, source_device_id, payload_json
                     ) VALUES (?1, ?2, 'priority', NULL, ?3, ?4, ?5)",
                    params![
                        conflict_ev.event_id.to_string(),
                        conflict_ev.character_id,
                        conflict_ev.occurred_at,
                        conflict_ev.source_device_id,
                        conflict_json,
                    ],
                )
                .unwrap();
                rejected_event_ids.push(ev.event_id);
                continue;
            }

            if let Some(cid) = resolves_conflict_id {
                conn.execute(
                    "INSERT INTO resolved_conflicts (conflict_event_id, resolved_by_event_id, resolved_at)
                     VALUES (?1, ?2, ?3)",
                    params![cid.to_string(), ev.event_id.to_string(), now_ms],
                )
                .unwrap();
            }

            let seq: i64 = conn
                .query_row(
                    "INSERT INTO cloud_events (
                        event_id, character_id, channel, experience_id,
                        occurred_at, source_device_id, payload_json
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     RETURNING cloud_seq",
                    params![
                        ev.event_id.to_string(),
                        ev.character_id,
                        ev_channel,
                        exp_id,
                        ev.occurred_at,
                        ev.source_device_id,
                        payload_json,
                    ],
                    |r| r.get(0),
                )
                .unwrap();
            acked.push(SyncAck {
                event_id: ev.event_id,
                cloud_seq: seq as u64,
            });
            continue;
        }

        // Append-only event.
        let seq: i64 = conn
            .query_row(
                "INSERT INTO cloud_events (
                    event_id, character_id, channel, experience_id,
                    occurred_at, source_device_id, payload_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 RETURNING cloud_seq",
                params![
                    ev.event_id.to_string(),
                    ev.character_id,
                    ev_channel,
                    exp_id,
                    ev.occurred_at,
                    ev.source_device_id,
                    payload_json,
                ],
                |r| r.get(0),
            )
            .unwrap();
        acked.push(SyncAck {
            event_id: ev.event_id,
            cloud_seq: seq as u64,
        });
    }

    let mut stmt = conn
        .prepare(
            "SELECT cloud_seq, event_id, character_id, occurred_at, source_device_id, payload_json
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
            let character_id: String = r.get(2)?;
            let occurred_at: i64 = r.get(3)?;
            let source_device_id: String = r.get(4)?;
            let payload_json: String = r.get(5)?;
            Ok((
                seq as u64,
                ev_id,
                character_id,
                occurred_at,
                source_device_id,
                payload_json,
            ))
        })
        .unwrap();

    let mut remote_events = Vec::new();
    let mut next_cursor = req.since_cloud_seq;
    for row in rows {
        let (seq, ev_id, character_id, occurred_at, source_device_id, payload_json) = row.unwrap();
        let payload: EventPayload = serde_json::from_str(&payload_json).unwrap();
        remote_events.push(CloudEvRec {
            cloud_seq: seq,
            event: EventEnvelope {
                event_id: Uuid::parse_str(&ev_id).unwrap(),
                character_id,
                occurred_at,
                source_device_id,
                payload,
            },
        });
        next_cursor = seq;
    }

    Ok(Json(SyncResp {
        channel: req.channel,
        acked,
        rejected_event_ids,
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
    let conn = state.conn.lock().unwrap();

    conn.execute(
        "INSERT INTO task_leases (lease_key, holder_device_id, expires_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(lease_key) DO UPDATE SET
           holder_device_id = excluded.holder_device_id,
           expires_at = excluded.expires_at
         WHERE task_leases.expires_at <= ?4 OR task_leases.holder_device_id = excluded.holder_device_id",
        params![req.lease_key, req.device_id, new_expires, now],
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
    Path((character_id, experience_id)): Path<(String, String)>,
) -> Json<serde_json::Value> {
    let conn = state.conn.lock().unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT cloud_seq, event_id, character_id, occurred_at, source_device_id, payload_json
             FROM cloud_events
             WHERE character_id = ?1 AND experience_id = ?2 AND channel = 'stream'
             ORDER BY cloud_seq ASC
             LIMIT 500",
        )
        .unwrap();
    let rows = stmt
        .query_map(params![character_id, experience_id], |r| {
            let seq: i64 = r.get(0)?;
            let ev_id: String = r.get(1)?;
            let cid: String = r.get(2)?;
            let occurred_at: i64 = r.get(3)?;
            let source_device_id: String = r.get(4)?;
            let payload_json: String = r.get(5)?;
            Ok((seq as u64, ev_id, cid, occurred_at, source_device_id, payload_json))
        })
        .unwrap();

    let mut events = Vec::new();
    for row in rows {
        let (seq, ev_id, cid, occurred_at, source_device_id, payload_json) = row.unwrap();
        let payload: EventPayload = serde_json::from_str(&payload_json).unwrap();
        events.push(CloudEvRec {
            cloud_seq: seq,
            event: EventEnvelope {
                event_id: Uuid::parse_str(&ev_id).unwrap(),
                character_id: cid,
                occurred_at,
                source_device_id,
                payload,
            },
        });
    }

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
    std::fs::create_dir_all(&dir).unwrap();
    let db = SqliteStore::open(&dir.join("ledger.db")).unwrap();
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
async fn bidirectional_sync_and_independent_channel_cursors() {
    let (base_url, _cloud) = spawn_test_cloud().await;
    let client = loopback_sync_client(&base_url);

    let mac_store = open_temp_store();
    let vps_store = open_temp_store();

    let exp_id = Uuid::now_v7();
    let created = EventEnvelope::new(
        Uuid::now_v7(),
        "cloudra",
        1_700_000_000_000,
        "mac",
        EventPayload::ExperienceCreated {
            experience_id: exp_id,
            title: Some("Debug sync".into()),
        },
    )
    .unwrap();
    let msg = EventEnvelope::new(
        Uuid::now_v7(),
        "cloudra",
        1_700_000_001_000,
        "mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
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
    assert_eq!(vps_store.get_cursor(SyncChannel::Stream).await.unwrap(), 0);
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

    // Both VPS and Mac edit UserRecent offline from base_revision = 0.
    let vps_edit = EventEnvelope::new(
        Uuid::now_v7(),
        "cloudra",
        1_700_000_010_000,
        "vps",
        EventPayload::MemoryUpdated {
            layer: MemoryLayer::UserRecent,
            content: "VPS fact: running nightly backup".into(),
            base_revision: 0,
            source: MemoryUpdateSource::Dreaming,
            digested_event_ids: vec![],
            resolves_conflict_id: None,
        },
    )
    .unwrap();
    let mac_edit = EventEnvelope::new(
        Uuid::now_v7(),
        "cloudra",
        1_700_000_011_000,
        "mac",
        EventPayload::MemoryUpdated {
            layer: MemoryLayer::UserRecent,
            content: "Mac fact: debugging Iroh relay".into(),
            base_revision: 0,
            source: MemoryUpdateSource::AgentTool,
            digested_event_ids: vec![],
            resolves_conflict_id: None,
        },
    )
    .unwrap();

    vps_store.append_local(vps_edit).await.unwrap();
    mac_store.append_local(mac_edit).await.unwrap();

    // 1. VPS syncs first -> succeeds, cloud UserRecent moves to revision 1.
    let vps_r1 = client
        .sync_channel(&vps_store, "vps", SyncChannel::Priority, 100)
        .await
        .unwrap();
    assert_eq!(vps_r1.acked_count, 1);
    assert_eq!(vps_r1.rejected_count, 0);

    // 2. Mac syncs -> rejected by optimistic lock, receives VPS's event + ConflictRecorded(C1).
    let mac_r1 = client
        .sync_channel(&mac_store, "mac", SyncChannel::Priority, 100)
        .await
        .unwrap();
    assert_eq!(mac_r1.acked_count, 0);
    assert_eq!(mac_r1.rejected_count, 1);
    assert_eq!(mac_r1.pulled_count, 2);

    let mac_state_after_conflict = CoreState::fold(
        "cloudra",
        &mac_store.load_for_fold("cloudra").await.unwrap(),
    );
    assert_eq!(mac_state_after_conflict.memory(MemoryLayer::UserRecent).revision, 1);
    assert_eq!(mac_state_after_conflict.open_conflicts.len(), 1);
    let conflict_id = *mac_state_after_conflict.open_conflicts.keys().next().unwrap();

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
    assert_eq!(mac_r2.acked_count, 1);
    assert_eq!(mac_r2.rejected_count, 0);

    // 5. Duplicate attempt to resolve the SAME conflict_id (even with matching base_revision=2) must be rejected.
    let dup_fix = EventEnvelope::new(
        Uuid::now_v7(),
        "cloudra",
        1_700_000_020_000,
        "mac",
        EventPayload::MemoryUpdated {
            layer: MemoryLayer::UserRecent,
            content: "Duplicate overwrite".into(),
            base_revision: 2,
            source: MemoryUpdateSource::ConflictFix,
            digested_event_ids: vec![],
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
        "cloudra",
        &mac_store.load_for_fold("cloudra").await.unwrap(),
    );
    let vps_final = CoreState::fold(
        "cloudra",
        &vps_store.load_for_fold("cloudra").await.unwrap(),
    );

    assert_eq!(mac_final, vps_final);
    assert!(mac_final.open_conflicts.is_empty());
    assert_eq!(mac_final.memory(MemoryLayer::UserRecent).revision, 2);
    assert_eq!(
        mac_final.memory(MemoryLayer::UserRecent).content,
        "Merged: running nightly backup + debugging Iroh relay"
    );
}

#[tokio::test]
async fn cloud_outage_preserves_pending_events_and_recovers() {
    let (base_url, cloud) = spawn_test_cloud().await;
    let client = loopback_sync_client(&base_url);
    let mac_store = open_temp_store();

    let ev = EventEnvelope::new(
        Uuid::now_v7(),
        "cloudra",
        1_700_000_030_000,
        "mac",
        EventPayload::ExperienceCreated {
            experience_id: Uuid::now_v7(),
            title: Some("Offline work".into()),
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
        .acquire_lease("dream:cloudra", "vps", 30_000)
        .await
        .unwrap();
    assert!(vps_lease.acquired);
    assert_eq!(vps_lease.holder_device_id, "vps");

    // Mac tries immediately -> rejected while VPS lease is still active.
    let mac_denied = client
        .acquire_lease("dream:cloudra", "mac", 30_000)
        .await
        .unwrap();
    assert!(!mac_denied.acquired);
    assert_eq!(mac_denied.holder_device_id, "vps");

    // Advance cloud clock by 31 seconds -> VPS lease expires, Mac takes over.
    *cloud.clock_offset_ms.lock().unwrap() = 31_000;
    let mac_takeover = client
        .acquire_lease("dream:cloudra", "mac", 30_000)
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
            "dream:cloudra",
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
        .acquire_lease("dream:cloudra", "mac", 30_000)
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

    let exp_id = Uuid::now_v7();
    mac_store
        .append_local_batch(vec![
            EventEnvelope::new(
                Uuid::now_v7(),
                "cloudra",
                1_700_000_000_000,
                "mac",
                EventPayload::ExperienceCreated {
                    experience_id: exp_id,
                    title: Some("Archived Mac session".into()),
                },
            )
            .unwrap(),
            EventEnvelope::new(
                Uuid::now_v7(),
                "cloudra",
                1_700_000_001_000,
                "mac",
                EventPayload::InputRecorded {
                    experience_id: exp_id,
                    origin: InputOrigin::UserClient,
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
    assert_eq!(pc_store.get_cursor(SyncChannel::Stream).await.unwrap(), 0);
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
        .invoke(
            "experience.open",
            serde_json::json!({ "experience_id": exp_id }),
            Some("cloudra".into()),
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
    assert_eq!(pc_store.get_cursor(SyncChannel::Stream).await.unwrap(), 0);
}

#[tokio::test]
async fn api_state_auto_fixes_conflicts_and_runs_lease_guarded_dreaming() {
    use animus_node::network::ApiState;
    use animus_node::runtime::{CharacterConfig, NodeConfig, PluginRegistry};
    use animus_node::storage::DataPaths;

    let (base_url, _cloud) = spawn_test_cloud().await;
    let loopback_http = reqwest::Client::builder().no_proxy().build().unwrap();

    let make_state = |device: &str, llm: Arc<dyn LlmProvider>| {
        let dir = std::env::temp_dir().join(format!("animus-bg-{device}-{}", Uuid::now_v7()));
        let paths = DataPaths::from_root(&dir);
        paths.ensure_dirs().unwrap();
        let mut cfg = NodeConfig::default_for_root(dir.clone());
        cfg.device_id = device.into();
        cfg.cloud.sync_url = Some(base_url.clone());
        cfg.save_atomic(&paths.root().join("config.json")).unwrap();
        let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
        let state = ApiState::new(paths, store, PluginRegistry::new(), cfg)
            .with_cloud_http_client(loopback_http.clone())
            .with_llm_override(llm);
        state
            .save_character(&CharacterConfig::new("cloudra", "Cloudra", "Be direct.", "mock"))
            .unwrap();
        (dir, state)
    };

    let merger_llm: Arc<dyn LlmProvider> = Arc::new(MockMergerLlm {
        merged_text: r#"{"should_update":true,"content":"Dreamed summary from VPS"}"#.into(),
    });
    let (dir_vps, vps_state) = make_state("vps", merger_llm.clone());
    let (dir_mac, mac_state) = make_state("mac", merger_llm);

    // 1. Seed a Stream event on both nodes so both would want to run Dreaming.
    let exp_id = Uuid::now_v7();
    let ev = EventEnvelope::new(
        Uuid::now_v7(),
        "cloudra",
        1_700_000_050_000,
        "vps",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            content: "Need to remember this fact".into(),
        },
    )
    .unwrap();
    vps_state.store.append_local(ev.clone()).await.unwrap();
    mac_state.store.append_local(ev).await.unwrap();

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
                "cloudra",
                1_700_000_055_000,
                "vps",
                EventPayload::InputRecorded {
                    experience_id: exp_id,
                    origin: InputOrigin::UserClient,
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
        .acquire_lease("dream:cloudra", "vps", 30_000)
        .await
        .unwrap();
    assert!(lease.acquired);
    let mac_updated = mac_state.run_scheduled_dreaming_once().await.unwrap();
    assert_eq!(mac_updated, 0);

    // 2. Create an offline UserRecent conflict: VPS pushes rev 0->1, Mac edits rev 0->1 offline,
    //    then Mac calls `sync_priority_and_fix_once` -> automatically merges and pushes rev 2!
    vps_state.sync_priority_and_fix_once().await.unwrap();
    mac_state
        .store
        .append_local(
            EventEnvelope::new(
                Uuid::now_v7(),
                "cloudra",
                1_700_000_060_000,
                "mac",
                EventPayload::MemoryUpdated {
                    layer: MemoryLayer::UserRecent,
                    content: "Mac offline conflicting edit".into(),
                    base_revision: 0,
                    source: MemoryUpdateSource::AgentTool,
                    digested_event_ids: vec![],
                    resolves_conflict_id: None,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();

    let resolved = mac_state.sync_priority_and_fix_once().await.unwrap();
    assert_eq!(resolved, 1);

    let mac_folded = CoreState::fold(
        "cloudra",
        &mac_state.store.load_for_fold("cloudra").await.unwrap(),
    );
    assert!(mac_folded.open_conflicts.is_empty());
    assert_eq!(mac_folded.memory(MemoryLayer::UserRecent).revision, 2);

    let _ = std::fs::remove_dir_all(dir_vps);
    let _ = std::fs::remove_dir_all(dir_mac);
}
