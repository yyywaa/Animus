use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use animus_node::core::{
    ChannelAction, ChannelKind, ChannelMessage, CoreState, EventEnvelope, EventPayload,
    ModelOutputItem, NotifyPolicy, PhoneAction, SyncChannel, validate_readonly_bash_command,
};
use animus_node::network::{ApiState, ServerPushEvent, build_api_router};
use animus_node::runtime::{
    BoxFuture, CharacterConfig, LlmProvider, LocalCharacterResolver, ModelRequest, NodeConfig,
    PhoneRouter, PhoneRouterConfig, PhoneWakeDispatcher, PluginRegistry, RuntimeStreamEvent,
    WakeLeaseAcquirer, validate_wake_poll_command,
};
use animus_node::storage::{DataPaths, SqliteStore, StoreHandle};
use tokio::time::sleep;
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
    let phone = plugins
        .invoke("phone.list_chats", json!({}), Some("endra".to_string()))
        .await
        .expect("core.phone must be registered on the production runtime path");
    assert!(phone["chats"].as_array().unwrap().is_empty());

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
    assert!(mac_hook.get("webhook_token").is_none());

    let listed = plugins
        .invoke("wake.list", json!({}), Some("endra".into()))
        .await
        .unwrap();
    assert!(listed.to_string().contains("github-push"));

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
    assert!(vps_hook.get("webhook_token").is_none());

    let mut events_rx = state.subscribe_events();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_api_router(state);
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}");

    let url = format!("{base}/api/v1/characters/endra/wake-webhooks");
    assert_eq!(http.get(&url).send().await.unwrap().status(), 401);
    let hooks: Vec<Value> = http
        .get(url)
        .bearer_auth("node-master-secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = |path: &str| {
        hooks.iter().find(|h| h["path"] == path).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let mac_token = token(&mac_path);
    let vps_token = token(&vps_path);
    assert!(!listed.to_string().contains(&mac_token));
    assert!(!mac_hook.to_string().contains(&mac_token));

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

fn phone_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

struct RecordingLease {
    calls: Mutex<Vec<(Uuid, String)>>,
    allow: bool,
}

impl RecordingLease {
    fn new(allow: bool) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            allow,
        }
    }
}

impl WakeLeaseAcquirer for RecordingLease {
    fn try_acquire<'a>(
        &'a self,
        character_uuid: Uuid,
        lease_key: &'a str,
        _ttl_secs: u64,
    ) -> BoxFuture<'a, Result<bool, String>> {
        self.calls
            .lock()
            .unwrap()
            .push((character_uuid, lease_key.to_string()));
        let allow = self.allow;
        Box::pin(async move { Ok(allow) })
    }
}

struct RecordingDispatcher {
    pushes: Mutex<Vec<(String, String)>>,
}

impl RecordingDispatcher {
    fn new() -> Self {
        Self {
            pushes: Mutex::new(Vec::new()),
        }
    }

    fn take(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.pushes.lock().unwrap())
    }
}

impl PhoneWakeDispatcher for RecordingDispatcher {
    fn dispatch_push<'a>(
        &'a self,
        character_id: &'a str,
        push_prompt: String,
    ) -> BoxFuture<'a, Result<(), String>> {
        self.pushes
            .lock()
            .unwrap()
            .push((character_id.to_string(), push_prompt));
        Box::pin(async { Ok(()) })
    }
}

async fn phone_test_store(
    label: &str,
    characters: &[(&str, Uuid)],
) -> (TempDir, StoreHandle) {
    let dir = TempDir::new(label);
    let paths = DataPaths::from_root(&dir.path);
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    {
        let vault = sqlite.vault();
        let mut guard = vault.write().unwrap();
        for (_, character_uuid) in characters {
            guard.ensure_character_dek(*character_uuid).unwrap();
        }
    }
    (dir, StoreHandle::spawn(sqlite))
}

async fn phone_channel_dek(store: &StoreHandle, channel_id: Uuid) {
    let vault = store.vault().await.unwrap();
    vault
        .write()
        .unwrap()
        .put_dek(channel_id, 1, [0x77u8; 32])
        .unwrap();
}

async fn create_phone_group(
    store: &StoreHandle,
    channel_id: Uuid,
    name: &str,
    creator: &str,
    members: Vec<&str>,
) {
    let event = EventEnvelope::new(
        Uuid::now_v7(),
        channel_id,
        phone_now_ms(),
        "mac",
        EventPayload::Channel {
            action: ChannelAction::Created {
                channel_kind: ChannelKind::Group,
                name: Some(name.to_string()),
                creator: creator.to_string(),
                members: members.into_iter().map(str::to_string).collect(),
            },
        },
    )
    .unwrap();
    store.append_local(event).await.unwrap();
}

async fn track_phone_channel(
    store: &StoreHandle,
    character_uuid: Uuid,
    channel_id: Uuid,
    policy: NotifyPolicy,
) {
    let now = phone_now_ms();
    let event = EventEnvelope::new(
        Uuid::now_v7(),
        character_uuid,
        now,
        "mac",
        EventPayload::Phone {
            action: PhoneAction::ChannelTracked {
                channel_id,
                channel_kind: ChannelKind::Group,
                dek_version: 1,
                channel_dek: [0x77u8; 32],
            },
        },
    )
    .unwrap();
    store.append_local(event).await.unwrap();
    if policy != NotifyPolicy::Normal {
        let event = EventEnvelope::new(
            Uuid::now_v7(),
            character_uuid,
            now + 1,
            "mac",
            EventPayload::Phone {
                action: PhoneAction::PolicyUpdated {
                    channel_id,
                    policy,
                },
            },
        )
        .unwrap();
        store.append_local(event).await.unwrap();
    }
}

async fn post_phone_message(
    store: &StoreHandle,
    channel_id: Uuid,
    sender: &str,
    text: &str,
    mentions: &[&str],
    mention_all: bool,
    occurred_at: i64,
) -> ChannelMessage {
    let mentions: Vec<String> = mentions.iter().map(|mention| mention.to_string()).collect();
    let event = EventEnvelope::new(
        Uuid::now_v7(),
        channel_id,
        occurred_at,
        "mac",
        EventPayload::Channel {
            action: ChannelAction::MessagePosted {
                sender: sender.to_string(),
                text: text.to_string(),
                mentions: mentions.clone(),
                mention_all,
                attachments: vec![],
            },
        },
    )
    .unwrap();
    let message = ChannelMessage {
        event_id: event.event_id,
        occurred_at,
        sender: sender.to_string(),
        text: text.to_string(),
        mentions,
        mention_all,
        attachments: vec![],
    };
    store.append_local(event).await.unwrap();
    message
}

#[tokio::test]
async fn phone_router_respects_policies_debounces_and_ignores_historical_replay() {
    let alice_uuid = Uuid::now_v7();
    let bob_uuid = Uuid::now_v7();
    let carol_uuid = Uuid::now_v7();
    let dave_uuid = Uuid::now_v7();
    let (_dir, store) = phone_test_store(
        "phone-policy",
        &[
            ("alice", alice_uuid),
            ("bob", bob_uuid),
            ("carol", carol_uuid),
            ("dave", dave_uuid),
        ],
    )
    .await;
    let channel_id = Uuid::now_v7();
    phone_channel_dek(&store, channel_id).await;
    create_phone_group(
        &store,
        channel_id,
        "Policy Room",
        "user:owner",
        vec![
            "user:owner",
            "character:alice",
            "character:bob",
            "character:carol",
            "character:dave",
        ],
    )
    .await;
    track_phone_channel(&store, alice_uuid, channel_id, NotifyPolicy::SpecialCare).await;
    track_phone_channel(&store, bob_uuid, channel_id, NotifyPolicy::Normal).await;
    track_phone_channel(&store, carol_uuid, channel_id, NotifyPolicy::DoNotDisturb).await;
    track_phone_channel(&store, dave_uuid, channel_id, NotifyPolicy::Muted).await;

    let lease = Arc::new(RecordingLease::new(true));
    let dispatcher = Arc::new(RecordingDispatcher::new());
    let resolver: LocalCharacterResolver = Arc::new(move |character_id| match character_id {
        "alice" => Some(alice_uuid),
        "bob" => Some(bob_uuid),
        "carol" => Some(carol_uuid),
        "dave" => Some(dave_uuid),
        _ => None,
    });
    let started_at = phone_now_ms();
    let router = PhoneRouter::new(
        store.clone(),
        resolver,
        lease.clone(),
        dispatcher.clone(),
        PhoneRouterConfig {
            debounce: Duration::from_millis(50),
            max_wait: Duration::from_millis(150),
            long_chat_reminder_threshold: 8,
            started_at_ms: Some(started_at),
        },
    );

    // A message older than router startup must never wake anyone.
    let historical = post_phone_message(
        &store,
        channel_id,
        "user:owner",
        "old history",
        &[],
        false,
        started_at - 1_000,
    )
    .await;
    router.handle_message(channel_id, historical).await.unwrap();
    sleep(Duration::from_millis(120)).await;
    assert!(dispatcher.take().is_empty());

    // Two messages inside the debounce window produce one batched push for the
    // SpecialCare character only.
    let first = post_phone_message(
        &store,
        channel_id,
        "user:owner",
        "hello one",
        &[],
        false,
        phone_now_ms(),
    )
    .await;
    let second = post_phone_message(
        &store,
        channel_id,
        "user:owner",
        "hello two",
        &[],
        false,
        phone_now_ms(),
    )
    .await;
    router.handle_message(channel_id, first).await.unwrap();
    router.handle_message(channel_id, second).await.unwrap();
    sleep(Duration::from_millis(120)).await;
    let pushes = dispatcher.take();
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0].0, "alice");
    assert!(pushes[0].1.contains("hello one"));
    assert!(pushes[0].1.contains("hello two"));
    assert!(pushes[0].1.contains("收到 2 条新消息"));
    assert!(lease.calls.lock().unwrap().iter().any(|(cid, key)| {
        *cid == alice_uuid && key == &format!("phone-wake:{alice_uuid}:{channel_id}")
    }));

    // Normal policy wakes only on an explicit mention.
    let mention = post_phone_message(
        &store,
        channel_id,
        "user:owner",
        "hey @bob",
        &["character:bob"],
        false,
        phone_now_ms(),
    )
    .await;
    router.handle_message(channel_id, mention).await.unwrap();
    sleep(Duration::from_millis(120)).await;
    let pushes = dispatcher.take();
    let bob_push = pushes
        .iter()
        .find(|(character_id, _)| character_id == "bob")
        .expect("bob must be notified by a mention");
    assert!(bob_push.1.contains("hey @bob"));
    assert!(pushes.iter().any(|(character_id, _)| character_id == "alice"));
    assert!(
        !pushes
            .iter()
            .any(|(character_id, _)| character_id == "carol" || character_id == "dave")
    );
}

#[tokio::test]
async fn phone_router_character_to_character_mention_triggers_peer() {
    let alice_uuid = Uuid::now_v7();
    let bob_uuid = Uuid::now_v7();
    let (_dir, store) =
        phone_test_store("phone-char-mention", &[("alice", alice_uuid), ("bob", bob_uuid)]).await;
    let channel_id = Uuid::now_v7();
    phone_channel_dek(&store, channel_id).await;
    create_phone_group(
        &store,
        channel_id,
        "Character Room",
        "character:alice",
        vec!["character:alice", "character:bob"],
    )
    .await;
    track_phone_channel(&store, alice_uuid, channel_id, NotifyPolicy::Normal).await;
    track_phone_channel(&store, bob_uuid, channel_id, NotifyPolicy::Normal).await;

    let lease = Arc::new(RecordingLease::new(true));
    let dispatcher = Arc::new(RecordingDispatcher::new());
    let resolver: LocalCharacterResolver = Arc::new(move |character_id| match character_id {
        "alice" => Some(alice_uuid),
        "bob" => Some(bob_uuid),
        _ => None,
    });
    let router = PhoneRouter::new(
        store.clone(),
        resolver,
        lease,
        dispatcher.clone(),
        PhoneRouterConfig {
            debounce: Duration::from_millis(30),
            max_wait: Duration::from_millis(100),
            long_chat_reminder_threshold: 8,
            started_at_ms: Some(phone_now_ms()),
        },
    );

    let message = post_phone_message(
        &store,
        channel_id,
        "character:alice",
        "hey @bob",
        &["character:bob"],
        false,
        phone_now_ms(),
    )
    .await;
    router.handle_message(channel_id, message).await.unwrap();
    sleep(Duration::from_millis(100)).await;
    let pushes = dispatcher.take();
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0].0, "bob");
    assert!(pushes[0].1.contains("hey @bob"));
}

#[tokio::test]
async fn phone_router_inserts_gentle_farewell_reminder_after_long_agent_chat() {
    let alice_uuid = Uuid::now_v7();
    let bob_uuid = Uuid::now_v7();
    let (_dir, store) =
        phone_test_store("phone-long-chat", &[("alice", alice_uuid), ("bob", bob_uuid)]).await;
    let channel_id = Uuid::now_v7();
    phone_channel_dek(&store, channel_id).await;
    create_phone_group(
        &store,
        channel_id,
        "Chatter Box",
        "user:owner",
        vec!["user:owner", "character:alice", "character:bob"],
    )
    .await;
    track_phone_channel(&store, alice_uuid, channel_id, NotifyPolicy::SpecialCare).await;
    track_phone_channel(&store, bob_uuid, channel_id, NotifyPolicy::SpecialCare).await;

    let lease = Arc::new(RecordingLease::new(true));
    let dispatcher = Arc::new(RecordingDispatcher::new());
    let resolver: LocalCharacterResolver = Arc::new(move |character_id| match character_id {
        "alice" => Some(alice_uuid),
        "bob" => Some(bob_uuid),
        _ => None,
    });
    let router = PhoneRouter::new(
        store.clone(),
        resolver,
        lease,
        dispatcher.clone(),
        PhoneRouterConfig {
            debounce: Duration::from_millis(20),
            max_wait: Duration::from_millis(50),
            long_chat_reminder_threshold: 3,
            started_at_ms: Some(phone_now_ms()),
        },
    );
    let reminder = "你们聊了很多轮了，如果想说的已经说完了就道别吧";

    let mut agent_messages = Vec::new();
    for text in ["one", "two", "three"] {
        agent_messages.push(
            post_phone_message(
                &store,
                channel_id,
                "character:alice",
                text,
                &[],
                false,
                phone_now_ms(),
            )
            .await,
        );
    }
    for message in agent_messages {
        router.handle_message(channel_id, message).await.unwrap();
    }
    sleep(Duration::from_millis(80)).await;
    let pushes = dispatcher.take();
    let bob_push = pushes
        .iter()
        .find(|(character_id, _)| character_id == "bob")
        .expect("bob should still be woken");
    assert!(bob_push.1.contains(reminder));

    let human = post_phone_message(
        &store,
        channel_id,
        "user:owner",
        "human interjection",
        &[],
        false,
        phone_now_ms(),
    )
    .await;
    router.handle_message(channel_id, human).await.unwrap();
    sleep(Duration::from_millis(80)).await;
    let pushes = dispatcher.take();
    assert!(
        !pushes.iter().any(|(_, prompt)| prompt.contains(reminder)),
        "human speech must reset the consecutive-agent counter"
    );

    let next_agent = post_phone_message(
        &store,
        channel_id,
        "character:alice",
        "after human",
        &[],
        false,
        phone_now_ms(),
    )
    .await;
    router.handle_message(channel_id, next_agent).await.unwrap();
    sleep(Duration::from_millis(80)).await;
    let pushes = dispatcher.take();
    let bob_push = pushes
        .iter()
        .find(|(character_id, _)| character_id == "bob")
        .expect("bob still receives the next message");
    assert!(!bob_push.1.contains(reminder));
    assert!(bob_push.1.contains("after human"));
}
