use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use animus_node::core::{EventPayload, InputOrigin, ModelOutputItem};
use animus_node::network::{ApiState, build_api_router};
use animus_node::runtime::plugin_loader::access::Access;
use animus_node::runtime::{
    BoxFuture, CharacterConfig, LlmProvider, ModelRequest, NodeConfig, PluginPatch,
    PluginRegistry,
};
use animus_node::storage::{DataPaths, SqliteStore, StoreHandle};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("animus-{prefix}-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct SilentLlm;

impl LlmProvider for SilentLlm {
    fn complete<'a>(
        &'a self,
        _request: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        Box::pin(async move {
            Ok(vec![ModelOutputItem::Message {
                text: "[NO_REPLY]".into(),
            }])
        })
    }
}

async fn injected_count(
    state: &ApiState,
    character_uuid: Uuid,
    needle: &str,
) -> usize {
    let core = state.store.load_core_state(character_uuid).await.unwrap();
    let mut count = 0;
    for experience in core.experiences.values() {
        let stream = state
            .store
            .load_experience_stream(character_uuid.to_string(), experience.experience_id)
            .await
            .unwrap();
        count += stream
            .iter()
            .filter(|event| {
                matches!(
                    &event.payload,
                    EventPayload::InputRecorded {
                        origin: InputOrigin::ExternalTrigger,
                        content,
                        ..
                    } if content.contains(needle)
                )
            })
            .count();
    }
    count
}

#[tokio::test]
async fn plugin_injection_api_dispatches_to_authorized_character_and_dedups() {
    let dir = TempDir::new("plugin-inject");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    let character_uuid = Uuid::now_v7();
    let character = CharacterConfig {
        character_uuid,
        ..CharacterConfig::new("cloudra", "Cloudra", "You are Cloudra.", "deepseek-v4")
    };
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(character_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    let plugins = PluginRegistry::new();
    let mut cfg = NodeConfig::default_for_root(dir.path.clone());
    cfg.device_id = "ws".to_string();
    let state = ApiState::new(paths.clone(), store.clone(), plugins.clone(), cfg)
        .with_llm_override(Arc::new(SilentLlm));
    state.save_character(&character).unwrap();
    state.plugin_manager.reload_all().await;
    let record = state
        .plugin_manager
        .list_plugins()
        .into_iter()
        .find(|plugin| plugin.id == "qq")
        .expect("bundled QQ plugin");
    let access: Access = serde_json::from_value(json!({
        "accounts": [{
            "account": {
                "id": "10001",
                "label": "10001",
                "devices": [],
                "grants": { character_uuid.to_string(): ["read"] }
            },
            "local_account_id": "10001",
            "enabled": true
        }],
        "device_grants": {}
    }))
    .unwrap();
    let patched = state
        .plugin_manager
        .patch_plugin(
            "qq",
            PluginPatch {
                enabled: Some(true),
                settings: Some(json!({
                    "managed": false,
                    "protocol": "onebot11",
                    "bound_uin": "10001",
                    "endpoint": "http://127.0.0.1:3000",
                    "token": "t"
                })),
                permissions: Some([("read".into(), true)].into()),
                access: Some(access),
                expected_revision: Some(record.revision),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(patched.enabled);

    let token = state.plugin_manager.runtime_token("qq");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = build_api_router(state.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{address}/api/v1/plugins/qq/inject");
    let body = json!({
        "event_type": "qq.message.at",
        "text": "[QQ消息提醒] hello",
        "account": "10001",
        "dedup_key": "10001:55"
    });

    let response = client
        .post(&url)
        .bearer_auth(&token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let result: Value = response.json().await.unwrap();
    assert_eq!(result["accepted"], true);
    assert_eq!(result["injected"], 1);
    assert_eq!(result["deduped"], 0);

    let mut triggered = false;
    for _ in 0..60 {
        if injected_count(&state, character_uuid, "[QQ消息提醒] hello").await > 0 {
            triggered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(triggered, "external trigger was not injected into the active experience");

    let response = client
        .post(&url)
        .bearer_auth(&token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let result: Value = response.json().await.unwrap();
    assert_eq!(result["injected"], 0);
    assert_eq!(result["deduped"], 1);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        injected_count(&state, character_uuid, "[QQ消息提醒] hello").await,
        1
    );

    let response = client
        .post(&url)
        .bearer_auth("wrong")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn qq_webhook_event_injects_via_plugin_and_runtime_api() {
    let dir = TempDir::new("qq-webhook");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    let character_uuid = Uuid::now_v7();
    let character = CharacterConfig {
        character_uuid,
        ..CharacterConfig::new("cloudra", "Cloudra", "You are Cloudra.", "deepseek-v4")
    };
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(character_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    let plugins = PluginRegistry::new();
    let mut cfg = NodeConfig::default_for_root(dir.path.clone());
    cfg.device_id = "ws".to_string();
    let state = ApiState::new(paths.clone(), store.clone(), plugins.clone(), cfg)
        .with_llm_override(Arc::new(SilentLlm));
    state.save_character(&character).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    state
        .plugin_manager
        .set_runtime_url(format!("http://{address}"));
    state.plugin_manager.reload_all().await;
    let record = state
        .plugin_manager
        .list_plugins()
        .into_iter()
        .find(|plugin| plugin.id == "qq")
        .expect("bundled QQ plugin");
    let access: Access = serde_json::from_value(json!({
        "accounts": [{
            "account": {
                "id": "10001",
                "label": "10001",
                "devices": [],
                "grants": { character_uuid.to_string(): ["read"] }
            },
            "local_account_id": "10001",
            "enabled": true
        }],
        "device_grants": {}
    }))
    .unwrap();
    state
        .plugin_manager
        .patch_plugin(
            "qq",
            PluginPatch {
                enabled: Some(true),
                settings: Some(json!({
                    "managed": false,
                    "protocol": "onebot11",
                    "bound_uin": "10001",
                    "endpoint": "http://127.0.0.1:3000",
                    "token": "test-token"
                })),
                permissions: Some([("read".into(), true), ("webhook".into(), true)].into()),
                access: Some(access),
                expected_revision: Some(record.revision),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let app = build_api_router(state.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let event = json!({
        "post_type": "message",
        "message_type": "group",
        "self_id": 10001,
        "group_id": 42,
        "group_name": "Test Group",
        "user_id": 7,
        "message_id": 55,
        "time": 100,
        "sender": {"user_id": 7, "nickname": "Ada"},
        "message": [
            {"type": "at", "data": {"qq": "10001"}},
            {"type": "text", "data": {"text": " hello"}}
        ]
    });
    let response = client
        .post(format!("http://{address}/api/v1/plugins/qq/webhook"))
        .bearer_auth("test-token")
        .json(&event)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let mut triggered = false;
    for _ in 0..60 {
        if injected_count(&state, character_uuid, "[QQ消息提醒]").await > 0 {
            triggered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        triggered,
        "QQ webhook did not inject an external trigger through the runtime API"
    );
    let core = state.store.load_core_state(character_uuid).await.unwrap();
    let mut content = String::new();
    for experience in core.experiences.values() {
        let stream = state
            .store
            .load_experience_stream(character_uuid.to_string(), experience.experience_id)
            .await
            .unwrap();
        for event in stream {
            if let EventPayload::InputRecorded {
                origin: InputOrigin::ExternalTrigger,
                content: text,
                ..
            } = event.payload
            {
                content.push_str(&text);
            }
        }
    }
    assert!(content.contains("[QQ消息提醒]"));
    assert!(content.contains("Test Group"));
    assert!(content.contains(" hello"));
}
