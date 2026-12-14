use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use animus_node::core::{
    CoreState, ModelOutputItem, SyncChannel, validate_readonly_bash_command,
};
use animus_node::network::{ApiState, ServerPushEvent, build_api_router};
use animus_node::runtime::{
    BoxFuture, CharacterConfig, LlmProvider, ModelRequest, NodeConfig, PluginRegistry,
    RuntimeStreamEvent, validate_wake_poll_command,
};
use animus_node::storage::{DataPaths, SqliteStore, StoreHandle};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("animus-{label}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct CountingWakeLlm {
    calls: AtomicUsize,
}

impl LlmProvider for CountingWakeLlm {
    fn complete<'a>(
        &'a self,
        _request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        Box::pin(async move {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(vec![ModelOutputItem::Message {
                text: format!("Awake #{n}"),
            }])
        })
    }
}

#[test]
fn readonly_bash_guard_blocks_mutations_and_allows_readonly_probes() {
    assert!(validate_readonly_bash_command("echo READY").is_ok());
    assert!(validate_readonly_bash_command("git status --short").is_ok());
    assert!(validate_readonly_bash_command("uptime | awk '{print $1}'").is_ok());
    assert!(validate_wake_poll_command("echo 'a > b'").is_ok());

    assert!(validate_readonly_bash_command("echo hi > /tmp/out.txt").is_err());
    assert!(validate_readonly_bash_command("rm -rf /tmp/foo").is_err());
    assert!(validate_readonly_bash_command("sed -i 's/a/b/' file.txt").is_err());
    assert!(validate_readonly_bash_command("git push origin main").is_err());
    assert!(validate_readonly_bash_command("sleep 1 &").is_err());
}

#[tokio::test]
async fn wake_tools_persist_priority_events_and_evaluate_bash_edge_and_once_timers() {
    let dir = TempDir::new("wake-scheduler");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    let char_cfg = CharacterConfig {
        character_uuid: Uuid::now_v7(),
        ..CharacterConfig::new("endra", "Endra", "You are Endra.", "deepseek-v4")
    };
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(char_cfg.character_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    let plugins = PluginRegistry::new();
    let mut cfg = NodeConfig::default_for_root(dir.path.clone());
    cfg.device_id = "ws".to_string();

    let llm_concrete = Arc::new(CountingWakeLlm {
        calls: AtomicUsize::new(0),
    });
    let state = ApiState::new(paths.clone(), store.clone(), plugins.clone(), cfg)
        .with_llm_override(llm_concrete.clone());

    state.save_character(&char_cfg).unwrap();

    state.open_character_runtime("endra").await.unwrap();

    // 1. Create a read-only bash condition pinned to `ws`.
    let created = plugins
        .invoke(
            "wake.create",
            json!({
                "name": "watch-ready",
                "prompt": "Check why READY appeared",
                "kind": "bash_condition",
                "command": "echo READY",
                "interval_secs": 30,
                "match_mode": "contains",
                "pattern": "READY",
                "edge_triggered": true,
                "target_device": "ws",
                "cooldown_secs": 30
            }),
            Some("endra".to_string()),
        )
        .await
        .expect("create bash wake rule");
    let bash_rule_id = created["rule_id"].as_str().unwrap().to_string();

    // Verify it is recorded as a Priority event for cloud sync.
    let events = store.load_events(char_cfg.character_uuid).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload.sync_channel(), SyncChannel::Priority);
    let folded = CoreState::fold(events[0].character_uuid, &events);
    assert_eq!(folded.wake_rules.len(), 1);

    // 2. First evaluation transitions false -> true and fires once.
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let fired1 = state.evaluate_wake_rules_at(now_ms).await.unwrap();
    assert_eq!(fired1, 1);

    // 3. Next evaluation after interval stays matched (true -> true): edge trigger does NOT refire.
    let fired2 = state
        .evaluate_wake_rules_at(now_ms + 60_000)
        .await
        .unwrap();
    assert_eq!(fired2, 0);

    // 4. Create a one-shot timer and verify it fires once and deletes itself.
    let once_created = plugins
        .invoke(
            "wake.create",
            json!({
                "name": "short-reminder",
                "prompt": "Time to check in",
                "kind": "once",
                "fire_at_ms": now_ms + 5_000
            }),
            Some("endra".to_string()),
        )
        .await
        .expect("create once rule");
    let once_id = Uuid::parse_str(once_created["rule_id"].as_str().unwrap()).unwrap();

    let fired_once = state
        .evaluate_wake_rules_at(now_ms + 10_000)
        .await
        .unwrap();
    assert_eq!(fired_once, 1);

    let events_after = store.load_events(char_cfg.character_uuid).await.unwrap();
    let folded_after = CoreState::fold(events_after[0].character_uuid, &events_after);
    assert!(!folded_after.wake_rules.contains_key(&once_id));

    // Delete remaining bash rule via tool.
    let deleted = plugins
        .invoke(
            "wake.delete",
            json!({ "rule_id": bash_rule_id }),
            Some("endra".to_string()),
        )
        .await
        .unwrap();
    assert_eq!(deleted["deleted"], json!(true));

    let list = plugins
        .invoke("wake.list", json!({}), Some("endra".to_string()))
        .await
        .unwrap();
    assert_eq!(list["rules"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn webhook_endpoint_respects_peer_target_device_per_rule_token_and_cooldown() {
    let dir = TempDir::new("wake-webhook");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    let char_cfg = CharacterConfig {
        character_uuid: Uuid::now_v7(),
        ..CharacterConfig::new("endra", "Endra", "You are Endra.", "deepseek-v4")
    };
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(char_cfg.character_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    let plugins = PluginRegistry::new();
    let mut cfg = NodeConfig::default_for_root(dir.path.clone());
    cfg.device_id = "mac".to_string();

    let llm_concrete = Arc::new(CountingWakeLlm {
        calls: AtomicUsize::new(0),
    });
    let state = ApiState::new(paths.clone(), store.clone(), plugins.clone(), cfg)
        .with_api_token("node-master-secret")
        .with_llm_override(llm_concrete.clone());

    state.save_character(&char_cfg).unwrap();
    state.open_character_runtime("endra").await.unwrap();

    // Webhook 1: targeted to `mac` (this peer).
    let mac_hook = plugins
        .invoke(
            "wake.create",
            json!({
                "name": "github-push",
                "prompt": "React to incoming GitHub webhook",
                "kind": "webhook",
                "target_device": "mac",
                "cooldown_secs": 60
            }),
            Some("endra".to_string()),
        )
        .await
        .unwrap();
    let mac_path = mac_hook["webhook_path"].as_str().unwrap().to_string();
    assert!(mac_path.starts_with("/api/v1/webhooks/endra/"));
    let mac_token = mac_hook["webhook_token"].as_str().unwrap().to_string();

    // Webhook 2: targeted to `vps` (a different peer) -> must 404 on `mac`.
    let vps_hook = plugins
        .invoke(
            "wake.create",
            json!({
                "name": "vps-only-hook",
                "prompt": "Only VPS should accept this",
                "kind": "webhook",
                "target_device": "vps"
            }),
            Some("endra".to_string()),
        )
        .await
        .unwrap();
    let vps_path = vps_hook["webhook_path"].as_str().unwrap().to_string();
    let vps_token = vps_hook["webhook_token"].as_str().unwrap().to_string();

    let mut events_rx = state.subscribe_events();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_api_router(state);
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}");

    // Wrong token -> 401 (bypasses master node token, uses per-rule secret).
    let unauth = http
        .post(format!("{base}{mac_path}"))
        .header("Authorization", "Bearer wrong-token")
        .body("hello")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Peer mismatch (`target_device = vps` hit on `mac`) -> 404.
    let wrong_peer = http
        .post(format!("{base}{vps_path}"))
        .header("X-Wake-Token", &vps_token)
        .body("hello")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_peer.status(), reqwest::StatusCode::NOT_FOUND);

    // Valid per-rule token on matching peer -> 202 Accepted and wakes character!
    let ok_res = http
        .post(format!("{base}{mac_path}"))
        .header("Authorization", format!("Bearer {mac_token}"))
        .body(r#"{"event":"push","repo":"Animus"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_res.status(), reqwest::StatusCode::ACCEPTED);
    let ok_body: Value = ok_res.json().await.unwrap();
    assert_eq!(ok_body["accepted"], json!(true));
    assert_eq!(ok_body["device_id"], json!("mac"));

    // Immediate second hit inside cooldown -> 429 Too Many Requests.
    let rate_limited = http
        .post(format!("{base}{mac_path}"))
        .header("X-Wake-Token", &mac_token)
        .body("again")
        .send()
        .await
        .unwrap();
    assert_eq!(rate_limited.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);

    // Wait for pushed CharacterStream TurnCompleted from the woken character.
    let mut saw_reply = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ServerPushEvent::CharacterStream {
            character_id,
            event: RuntimeStreamEvent::TurnCompleted { final_message, .. },
        })) = tokio::time::timeout(std::time::Duration::from_millis(500), events_rx.recv()).await
        {
            if character_id == "endra"
                && final_message
                    .as_deref()
                    .is_some_and(|m| m.contains("Awake #1"))
            {
                saw_reply = true;
                break;
            }
        }
    }
    assert!(saw_reply, "expected character wakeup stream after webhook");
    assert_eq!(llm_concrete.calls.load(Ordering::SeqCst), 1);
}
