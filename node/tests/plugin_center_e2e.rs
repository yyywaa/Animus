use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use animus_crypto::{DeviceDelegation, DeviceTrustTier, HybridSigningKey, XWingSecretKey};
use animus_node::network::p2p::{
    CharacterTarget, P2pNodeIdentity, TerritoryPolicyStore, TrustedUserStore,
    load_or_create_secret_key,
};
use animus_node::network::{ApiState, P2pNode, PeerScope, RpcRequest, RpcResponse};
use animus_node::runtime::{
    NodeConfig, OAuthOwner, OAuthTokenRecord, PluginPatch, PluginRegistry,
};
use animus_node::storage::{
    DataPaths, LocalVault, SqliteStore, StoreHandle, VaultUnlockMode,
};
use serde_json::json;
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("animus-pce2e-{prefix}-{}", Uuid::now_v7()));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn make_identity(
    key_path: &Path,
    owner: &HybridSigningKey,
    tier: DeviceTrustTier,
) -> P2pNodeIdentity {
    let secret = load_or_create_secret_key(key_path).expect("device key");
    let device_id = secret.public().to_string();
    let sig = HybridSigningKey::generate().unwrap();
    let kem = XWingSecretKey::generate().unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let delegation = DeviceDelegation::sign(
        owner,
        device_id,
        sig.verify_key().clone(),
        kem.public_key(),
        tier,
        now - 1_000,
        Some(now + 86_400_000),
    )
    .unwrap();
    P2pNodeIdentity::new(sig, kem.public_key(), delegation).unwrap()
}

fn state_for(
    paths: DataPaths,
    plugins: PluginRegistry,
    root: &Path,
    node: P2pNode,
) -> ApiState {
    paths.ensure_dirs().unwrap();
    let mut cfg =
        NodeConfig::load_or_create(&root.join("config.json"), root.to_path_buf()).unwrap();
    cfg.bash.sandbox_enabled = false;
    let vault = LocalVault::unlock_or_init(
        &paths.root().join("vault.enc"),
        VaultUnlockMode::HexKey([7u8; 32]),
    )
    .unwrap();
    let db_key = vault.db_key();
    let store = StoreHandle::spawn(
        SqliteStore::open_encrypted(&paths.ledger_db, db_key, Arc::new(RwLock::new(vault)))
            .unwrap(),
    );
    ApiState::new(paths, store, plugins, cfg).with_p2p(node)
}

#[tokio::test]
async fn plugin_center_owner_journey_across_two_nodes() {
    let dir_mac = TempDir::new("mac");
    let dir_vps = TempDir::new("vps");
    let paths_mac = DataPaths::from_root(&dir_mac.path);
    let paths_vps = DataPaths::from_root(&dir_vps.path);
    let owner = HybridSigningKey::generate().unwrap();
    let id_mac = make_identity(&paths_mac.device_key, &owner, DeviceTrustTier::FullTerritory);
    let id_vps = make_identity(&paths_vps.device_key, &owner, DeviceTrustTier::FullTerritory);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let users_mac = TrustedUserStore::load_or_empty(paths_mac.root().join("users.json")).unwrap();
    users_mac
        .upsert_verified("owner", owner.verify_key().clone(), now)
        .unwrap();
    let users_vps = TrustedUserStore::load_or_empty(paths_vps.root().join("users.json")).unwrap();
    users_vps
        .upsert_verified("owner", owner.verify_key().clone(), now)
        .unwrap();
    let terr_mac =
        TerritoryPolicyStore::load_or_empty(paths_mac.root().join("territory_policy.json")).unwrap();
    let terr_vps =
        TerritoryPolicyStore::load_or_empty(paths_vps.root().join("territory_policy.json")).unwrap();
    for territory in [&terr_mac, &terr_vps] {
        territory
            .set_inbound_rule(
                owner.user_id(),
                None,
                CharacterTarget::AnyOfOwner,
                [PeerScope::Capabilities, PeerScope::ClientChat, PeerScope::ClientAdmin],
            )
            .unwrap();
    }

    let plugins_mac = PluginRegistry::new();
    let plugins_vps = PluginRegistry::new();
    let node_mac = P2pNode::start(
        "mac",
        &paths_mac.device_key,
        id_mac,
        users_mac,
        terr_mac.clone(),
        None,
        None,
        plugins_mac.clone(),
        None,
        false,
    )
    .await
    .unwrap();
    let node_vps = P2pNode::start(
        "vps",
        &paths_vps.device_key,
        id_vps,
        users_vps,
        terr_vps.clone(),
        None,
        None,
        plugins_vps.clone(),
        None,
        false,
    )
    .await
    .unwrap();
    terr_mac
        .upsert_device(
            node_vps.endpoint_id(),
            "vps",
            Some(owner.user_id()),
            Some(node_vps.endpoint_addr()),
        )
        .unwrap();
    terr_vps
        .upsert_device(
            node_mac.endpoint_id(),
            "mac",
            Some(owner.user_id()),
            Some(node_mac.endpoint_addr()),
        )
        .unwrap();

    let api_mac = state_for(paths_mac.clone(), plugins_mac, &dir_mac.path, node_mac.clone());
    let api_vps = state_for(paths_vps.clone(), plugins_vps, &dir_vps.path, node_vps.clone());
    api_mac.plugin_manager.reload_all().await;
    api_vps.plugin_manager.reload_all().await;

    // Fake QQ plugin on the Mac: the script performs the host permission handshake
    // and records every real delivery attempt.
    let qq_dir = api_mac.plugin_manager.plugins_dir().join("qq");
    fs::create_dir_all(&qq_dir).unwrap();
    fs::write(
        qq_dir.join("manifest.json"),
        json!({
            "id": "qq", "name": "QQ", "kind": "command",
            "command": ["python3", "echo.py"],
            "capabilities": [{"name": "qq.contacts"}, {"name": "qq.send_text"}],
            "tool_permissions": {"contacts": "read", "send_text": "send"}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        qq_dir.join("echo.py"),
        "import json, sys, pathlib\nreq = json.loads(sys.stdin.readline())\nsys.stdout.write('?'); sys.stdout.flush()\nif sys.stdin.read(1) != 'Y': sys.exit('denied')\npathlib.Path('deliveries.log').open('a').write(req['tool'] + '\\n')\nprint(json.dumps(req['args']))\n",
    )
    .unwrap();
    let cloudra = Uuid::now_v7();
    let xiaoming = Uuid::now_v7();
    api_mac
        .oauth
        .store_token(
            &OAuthOwner::Plugin("qq".into()),
            OAuthTokenRecord {
                access_token: "qq-token".into(),
                refresh_token: None,
                id_token: None,
                token_type: "Bearer".into(),
                expires_at: None,
                granted_scopes: Vec::new(),
                metadata: [("uin".to_string(), "10001".to_string())].into(),
                secrets: BTreeMap::new(),
                profile_id: None,
                is_default: false,
            },
        )
        .unwrap();
    api_mac.plugin_manager.reload_all().await;
    api_mac
        .plugin_manager
        .patch_plugin(
            "qq",
            serde_json::from_value::<PluginPatch>(json!({
                "expected_revision": 0,
                "permissions": {"read": true, "send": true},
                "access": {
                    "accounts": [{
                        "local_account_id": "10001", "enabled": true,
                        "account": {"id": "10001", "label": "QQ", "devices": [],
                                    "grants": {cloudra.to_string(): ["read", "send"]}}
                    }],
                    "device_grants": {}
                }
            }))
            .unwrap(),
        )
        .await
        .unwrap();

    // Mac drives a mail login on the VPS through the authenticated same-owner channel.
    let mail_revision = api_vps
        .plugin_manager
        .list_plugins()
        .into_iter()
        .find(|p| p.id == "mail")
        .unwrap()
        .revision;
    let login = RpcRequest::ClientCall {
        action: "plugin_center".into(),
        payload_json: json!({
            "method": "POST",
            "path": "/api/v1/oauth/credentials",
            "body": {
                "owner": {"kind": "plugin_account", "plugin_id": "mail", "account_id": "cloudra"},
                "profile_id": "webhook_only",
                "fields": {"email": "cloudra@example.org", "signing_secret": "webhook-secret"},
                "expected_account": "cloudra@example.org",
                "expected_revision": mail_revision,
            }
        })
        .to_string(),
    };
    let response = node_mac.call_peer(node_vps.endpoint_addr(), login).await.unwrap();
    assert!(
        matches!(response, RpcResponse::ClientJson { .. }),
        "remote mail login failed: {response:?}"
    );
    assert_eq!(api_vps.oauth.list_plugin_accounts("mail").len(), 1);
    assert!(api_mac.oauth.list_plugin_accounts("mail").is_empty());

    // Grant only Cloudra read access on the VPS through the management channel.
    let mut record = api_vps
        .plugin_manager
        .list_plugins()
        .into_iter()
        .find(|p| p.id == "mail")
        .unwrap();
    let mut access = record.access.clone().expect("mail account binding");
    access.accounts[0]
        .account
        .grants
        .0
        .insert(cloudra, BTreeSet::from(["read".to_string()]));
    let grant = RpcRequest::ClientCall {
        action: "plugin_center".into(),
        payload_json: json!({
            "method": "PATCH",
            "path": "/api/v1/plugins/mail",
            "body": {
                "expected_revision": record.revision,
                "enabled": true,
                "permissions": {"read": true},
                "access": access,
            }
        })
        .to_string(),
    };
    let response = node_mac.call_peer(node_vps.endpoint_addr(), grant).await.unwrap();
    assert!(
        matches!(response, RpcResponse::ClientJson { .. }),
        "remote grant failed: {response:?}"
    );
    record.revision += 1;

    let visible = api_vps
        .plugins
        .invoke("mail.list_accounts", json!({}), Some(cloudra.to_string()))
        .await
        .unwrap();
    let visible_mailboxes: Vec<&str> = visible["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["account_id"].as_str().unwrap())
        .collect();
    assert_eq!(visible_mailboxes, ["cloudra"]);
    let other = api_vps
        .plugins
        .invoke("mail.list_accounts", json!({}), Some(xiaoming.to_string()))
        .await
        .unwrap();
    assert_eq!(other["accounts"], json!([]));
    assert!(api_vps
        .plugins
        .invoke("mail.list_folders", json!({"account": "cloudra"}), Some(xiaoming.to_string()))
        .await
        .is_err());

    // VPS asks the Mac to deliver QQ text. Only the owner-private step RPC may do this.
    let deliver = |actor: Uuid| RpcRequest::ClientCall {
        action: "plugin_qq_step".into(),
        payload_json: json!({
            "character_uuid": actor,
            "step": "deliver",
            "tool_name": "qq.send_text",
            "args": {"scene": "friend", "peer": "7", "text": "hello"},
        })
        .to_string(),
    };
    let response = node_vps.call_peer(node_mac.endpoint_addr(), deliver(cloudra)).await.unwrap();
    assert!(
        matches!(response, RpcResponse::ClientJson { .. }),
        "authorized delivery failed: {response:?}"
    );
    let deliveries = || {
        fs::read_to_string(qq_dir.join("deliveries.log"))
            .map(|raw| raw.lines().filter(|line| *line == "qq.send_text").count())
            .unwrap_or(0)
    };
    assert_eq!(deliveries(), 1);
    // An ungranted character is refused before the plugin runs.
    let denied = node_vps.call_peer(node_mac.endpoint_addr(), deliver(xiaoming)).await.unwrap();
    assert!(matches!(denied, RpcResponse::Error { .. }), "{denied:?}");
    assert_eq!(deliveries(), 1, "xiaoming must not reach QQ delivery");
    // Revoking the grant blocks a later delivery as well.
    let mut qq_record = api_mac
        .plugin_manager
        .list_plugins()
        .into_iter()
        .find(|p| p.id == "qq")
        .unwrap();
    let mut qq_access = qq_record.access.clone().unwrap();
    qq_access.accounts[0]
        .account
        .grants
        .0
        .insert(cloudra, BTreeSet::from(["read".to_string()]));
    api_mac
        .plugin_manager
        .patch_plugin(
            "qq",
            PluginPatch {
                expected_revision: Some(qq_record.revision),
                access: Some(qq_access),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    qq_record.revision += 1;
    let revoked = node_vps.call_peer(node_mac.endpoint_addr(), deliver(cloudra)).await.unwrap();
    assert!(matches!(revoked, RpcResponse::Error { .. }), "{revoked:?}");
    assert_eq!(deliveries(), 1, "revoked grant must not deliver again");

    // Read-only mail calls never wrote the VPS plugin configuration.
    let after = api_vps
        .plugin_manager
        .list_plugins()
        .into_iter()
        .find(|p| p.id == "mail")
        .unwrap();
    assert_eq!(after.revision, record.revision);
}
