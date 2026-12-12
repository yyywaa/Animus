use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use animus_node::core::{EventEnvelope, EventPayload, InputOrigin};
use animus_node::network::{ApiState, build_api_router};
use animus_node::runtime::{
    BackupSyncStatus, FullBackupOutcome, MeteredStreamPolicy, NodeConfig, PluginRegistry,
    StreamUploadOutcome,
};
use animus_node::storage::{DataPaths, SqliteStore, StoreHandle};
use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::net::TcpListener;
use uuid::Uuid;

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Deserialize)]
struct MockSyncReq {
    channel: String,
    since_cloud_seq: u64,
    pending_events: Vec<EventEnvelope>,
}

#[derive(Serialize)]
struct MockAck {
    event_id: Uuid,
    cloud_seq: u64,
}

#[derive(Serialize)]
struct MockSyncResp {
    channel: String,
    acked: Vec<MockAck>,
    rejected_event_ids: Vec<Uuid>,
    remote_events: Vec<serde_json::Value>,
    next_cursor: u64,
}

#[derive(Clone, Default)]
struct MockCloud {
    received_ids: Arc<Mutex<Vec<Uuid>>>,
    seq: Arc<Mutex<u64>>,
}

async fn mock_cloud_sync(
    State(cloud): State<MockCloud>,
    Json(req): Json<MockSyncReq>,
) -> Json<MockSyncResp> {
    let mut seq = cloud.seq.lock().unwrap();
    let mut rec = cloud.received_ids.lock().unwrap();
    let mut acked = Vec::new();
    for ev in req.pending_events {
        *seq += 1;
        rec.push(ev.event_id);
        acked.push(MockAck {
            event_id: ev.event_id,
            cloud_seq: *seq,
        });
    }
    Json(MockSyncResp {
        channel: req.channel,
        acked,
        rejected_event_ids: Vec::new(),
        remote_events: Vec::new(),
        next_cursor: (*seq).max(req.since_cloud_seq),
    })
}

async fn spawn_mock_cloud() -> (String, MockCloud) {
    let cloud = MockCloud::default();
    let app = Router::new()
        .route("/api/v1/sync", post(mock_cloud_sync))
        .with_state(cloud.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), cloud)
}

#[tokio::test]
async fn per_experience_upload_and_metered_backup_prompt_flow_end_to_end() {
    let (cloud_url, cloud) = spawn_mock_cloud().await;

    let root = std::env::temp_dir().join(format!("animus-sync-api-{}", Uuid::now_v7()));
    let _guard = TempDirGuard(root.clone());
    let paths = DataPaths::from_root(root.clone());
    paths.ensure_dirs().unwrap();

    let mut cfg = NodeConfig::default_for_root(root.clone());
    cfg.device_id = "mac-test".into();
    cfg.cloud.sync_url = Some(cloud_url);
    cfg.cloud.metered_network_override = Some(false);
    cfg.cloud.metered_stream_policy = MeteredStreamPolicy::Ask;
    cfg.cloud.backup_retention_count = 2;
    cfg.save_atomic(&root.join("config.json")).unwrap();

    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let plugins = PluginRegistry::new();
    let loopback_http = reqwest::Client::builder().no_proxy().build().unwrap();
    let state = ApiState::new(paths.clone(), store.clone(), plugins, cfg)
        .with_cloud_http_client(loopback_http.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, build_api_router(state))
            .await
            .unwrap();
    });
    let api = format!("http://{api_addr}");

    // Seed two distinct experiences with stream events.
    let exp_a = Uuid::now_v7();
    let exp_b = Uuid::now_v7();
    for (exp_id, title, msg) in [
        (exp_a, "Rust Sync Engine", "Debugging priority channel"),
        (exp_b, "Chem DFT Notes", "Checking transition state barrier"),
    ] {
        store
            .append_local(
                EventEnvelope::new(
                    Uuid::now_v7(),
                    "cloudra",
                    1_700_000_000_000,
                    "mac-test",
                    EventPayload::ExperienceCreated {
                        experience_id: exp_id,
                        title: Some(title.into()),
                    },
                )
                .unwrap(),
            )
            .await
            .unwrap();
        store
            .append_local(
                EventEnvelope::new(
                    Uuid::now_v7(),
                    "cloudra",
                    1_700_000_001_000,
                    "mac-test",
                    EventPayload::InputRecorded {
                        experience_id: exp_id,
                        origin: InputOrigin::UserClient,
                        content: msg.into(),
                    },
                )
                .unwrap(),
            )
            .await
            .unwrap();
    }

    // 1. Status lists both pending experiences with titles.
    let status: BackupSyncStatus = loopback_http
        .get(format!("{api}/api/v1/sync/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status.pending_experiences.len(), 2);
    assert!(status.last_full_backup_at_ms.is_none());

    // 2. Upload ONLY exp_a -> exp_b stays local, and 24h full backup timer is NOT reset.
    let upload_a: StreamUploadOutcome = loopback_http
        .post(format!("{api}/api/v1/sync/experiences"))
        .json(&json!({ "experience_ids": [exp_a] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    match upload_a {
        StreamUploadOutcome::Uploaded { acked_count, .. } => assert_eq!(acked_count, 1),
        other => panic!("expected Uploaded for exp_a, got {other:?}"),
    }

    let status_after_a: BackupSyncStatus = loopback_http
        .get(format!("{api}/api/v1/sync/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_after_a.pending_experiences.len(), 1);
    assert_eq!(status_after_a.pending_experiences[0].experience_id, exp_b);
    assert_eq!(
        status_after_a.pending_experiences[0].title.as_deref(),
        Some("Chem DFT Notes")
    );
    assert!(status_after_a.last_full_backup_at_ms.is_none());

    // 3. Switch to metered network -> full backup writes local SQLite snapshot & resets 24h timer,
    //    but pauses cloud Stream upload awaiting user confirmation.
    loopback_http
        .patch(format!("{api}/api/v1/config"))
        .json(&json!({ "cloud": { "metered_network_override": true } }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let backup_res: FullBackupOutcome = loopback_http
        .post(format!("{api}/api/v1/backup/full"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(std::path::Path::new(&backup_res.backup_path).is_file());
    match backup_res.stream_upload {
        StreamUploadOutcome::AwaitingMeteredConfirmation { prompt } => {
            assert_eq!(prompt.pending_event_count, 1);
        }
        other => panic!("expected AwaitingMeteredConfirmation, got {other:?}"),
    }

    // 4. User clicks Allow + "Don't remind me again" (remember: true).
    let decision_res: StreamUploadOutcome = loopback_http
        .post(format!("{api}/api/v1/backup/metered-decision"))
        .json(&json!({ "decision": "allow", "remember": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    match decision_res {
        StreamUploadOutcome::Uploaded { acked_count, .. } => assert_eq!(acked_count, 1),
        other => panic!("expected Uploaded after approval, got {other:?}"),
    }

    // Verify all pending streams drained, prompt cleared, 24h timer set, and policy persisted as Allow.
    let final_status: BackupSyncStatus = loopback_http
        .get(format!("{api}/api/v1/sync/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(final_status.pending_experiences.is_empty());
    assert!(final_status.pending_metered_prompt.is_none());
    assert!(final_status.last_full_backup_at_ms.is_some());
    assert_eq!(final_status.metered_stream_policy, MeteredStreamPolicy::Allow);
    assert_eq!(cloud.received_ids.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn encrypted_archives_restore_pending_rows_roles_media_and_reject_tampering() {
    use animus_node::runtime::CharacterConfig;
    use animus_node::storage::archive;
    use std::fs;
    let root = std::env::temp_dir().join(format!("animus-recovery-{}", Uuid::now_v7()));
    let _guard = TempDirGuard(root.clone());
    let paths = DataPaths::from_root(&root);
    paths.ensure_dirs().unwrap();
    let mut cfg = NodeConfig::default_for_root(root.clone());
    cfg.llm.api_key = "secret-value".into();
    cfg.cloud.sync_token = Some("cloud-secret".into());
    cfg.save_atomic(&root.join("config.json")).unwrap();
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let event = EventEnvelope::new(Uuid::now_v7(), "a", 14, "mac", EventPayload::InputRecorded {
        experience_id: Uuid::now_v7(), origin: InputOrigin::UserClient, content: "private-text".into(),
    }).unwrap();
    store.append_local(event.clone()).await.unwrap();
    CharacterConfig::new("a", "Sample", "role prompt", "test")
        .save_to_file(&root.join("characters/a.json")).unwrap();
    fs::create_dir_all(root.join("media")).unwrap();
    let data = vec![23; 1024 * 1024 + 15];
    fs::write(root.join("media/image"), &data).unwrap();
    fs::write(root.join("blobs/result.log"), "task result").unwrap();
    let pass = Some("portable password".to_string());
    let file = archive::create(paths.clone(), store.clone(), pass.clone()).await.unwrap();
    let name = file.file_name().unwrap().to_str().unwrap();
    assert!(!fs::read(&file).unwrap().windows(12).any(|v| v == b"private-text"));
    assert!(archive::restore(&paths, name, Some("incorrect".into()), false).is_err());
    assert!(archive::restore(&paths, "../ledger.db", pass.clone(), false).is_err());
    let checked = archive::restore(&paths, name, pass.clone(), true).unwrap();
    assert!(checked.directory.is_none());
    assert_eq!(fs::read_dir(root.join("restores")).unwrap().count(), 0);
    let recovered = archive::restore(&paths, name, pass.clone(), false).unwrap().directory.unwrap();
    assert_ne!(recovered, root);
    let fresh = SqliteStore::open(&recovered.join("ledger.db")).unwrap();
    assert_eq!(fresh.load_for_fold("a").unwrap(), vec![event]);
    assert_eq!(fresh.list_pending(animus_node::core::SyncChannel::Stream, 5).unwrap().len(), 1);
    assert_eq!(fs::read(recovered.join("media/image")).unwrap(), data);
    assert_eq!(fs::read(recovered.join("blobs/result.log")).unwrap(), b"task result");
    assert!(recovered.join("characters/a.json").is_file());
    let redacted = fs::read_to_string(recovered.join("config.json")).unwrap();
    assert!(!redacted.contains("secret"));
    let mut bytes = fs::read(&file).unwrap();
    bytes[64] ^= 1;
    fs::write(&file, &bytes).unwrap();
    assert!(archive::restore(&paths, name, pass.clone(), false).is_err());
    bytes[64] ^= 1;
    fs::write(&file, &bytes[..bytes.len()-20]).unwrap();
    assert!(archive::restore(&paths, name, pass, false).is_err());
    assert_eq!(fs::read_dir(root.join("restores")).unwrap().count(), 1);
    store.backup_to(paths.backups_dir.join("animus-legacy.db")).await.unwrap();
    let legacy = archive::restore(&paths, "animus-legacy.db", None, false).unwrap();
    assert_eq!(legacy.files, 1);
    assert!(legacy.directory.unwrap().join("ledger.db").exists());
    let auto = archive::create(paths.clone(), store, None).await.unwrap();
    assert!(archive::restore(&paths, auto.file_name().unwrap().to_str().unwrap(), None, true).is_ok());
}
