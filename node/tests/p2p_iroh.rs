use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use animus_crypto::{
    CharacterAuthClaim, DeviceDelegation, DeviceTrustTier, HybridSigningKey, PqAkeClient,
    XWingSecretKey,
};
use animus_node::core::{
    CharacterPolicy, ContextItem, EventEnvelope, EventPayload, ExperienceKind,
    FunctionCallOutputContent, GroupAccessRole, InputContentPart, InputOrigin, ModelOutputItem,
};
use animus_node::network::p2p::node::phone_action_scope_allowed;
use animus_node::network::p2p::{
    CharacterTarget, P2pNodeIdentity, ServerHandshakeMessage, TerritoryPolicyStore,
    TrustedUserStore, load_or_create_secret_key, participants_update_signing_bytes,
    policy_update_signing_bytes, read_frame, write_frame,
};
use animus_node::network::{
    ANIMUS_RPC_ALPN, ApiState, IncomingNotification, P2pNode, PeerScope, RpcRequest, RpcResponse,
    attach_p2p_routing,
};
use animus_node::runtime::tools::fs::encode_image_data_url;
use animus_node::runtime::{
    BoxFuture, CapabilitySpec, CharacterConfig, CharacterRuntime, HostCapability, JsSandbox,
    LlmProvider, ModelRequest, NodeConfig, PluginManager, PluginRegistry, RUN_JS_TOOL_NAME,
    RuntimeStreamEvent, SandboxConfig, SecurityGuardrails, StreamDelta, StreamDeltaField,
    register_coding_tools, register_memory_tools_for_uuid, register_plugin_reload_tool,
};
use animus_node::storage::{
    DataPaths, KekProvider, LocalVault, SqliteStore, StorageError, StoreHandle, VaultUnlockMode,
};
use iroh::endpoint::presets;
use iroh::{Endpoint, RelayMode};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

struct StaticKekProvider([u8; 32]);

impl KekProvider for StaticKekProvider {
    fn load_or_create_kek(&self, _service: &str, _account: &str) -> Result<[u8; 32], StorageError> {
        Ok(self.0)
    }

    fn load_existing_kek(&self, _service: &str, _account: &str) -> Result<[u8; 32], StorageError> {
        Ok(self.0)
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("animus-p2p2-{prefix}-{}", Uuid::now_v7()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(1_765_000_000_000)
}

fn make_identity(
    key_path: &Path,
    user_signing_key: &HybridSigningKey,
    tier: DeviceTrustTier,
) -> P2pNodeIdentity {
    let secret = load_or_create_secret_key(key_path).expect("load/create iroh secret");
    let device_id = secret.public().to_string();
    let device_sig_key = HybridSigningKey::generate().expect("device sig key");
    let device_kem_key = XWingSecretKey::generate().expect("device kem key");
    let ts = now_ms();
    let delegation = DeviceDelegation::sign(
        user_signing_key,
        device_id,
        device_sig_key.verify_key().clone(),
        device_kem_key.public_key(),
        tier,
        ts - 1_000,
        Some(ts + 86_400_000),
    )
    .expect("sign delegation");
    P2pNodeIdentity {
        device_sig_key,
        device_kem_pk: device_kem_key.public_key(),
        delegation,
    }
}

fn open_test_vault_and_store(
    paths: &DataPaths,
    seed: u8,
) -> (Arc<RwLock<LocalVault>>, StoreHandle) {
    paths.ensure_dirs().expect("ensure dirs");
    let vault = LocalVault::unlock_or_init(
        &paths.root().join("vault.enc"),
        VaultUnlockMode::Custom(Arc::new(StaticKekProvider([seed; 32]))),
    )
    .expect("unlock test vault");
    let db_key = vault.db_key();
    let shared_vault = Arc::new(RwLock::new(vault));
    let sqlite = SqliteStore::open_encrypted(&paths.ledger_db, db_key, Arc::clone(&shared_vault))
        .expect("open encrypted store");
    (shared_vault, StoreHandle::spawn(sqlite))
}

struct EchoTool {
    tag: &'static str,
}

impl HostCapability for EchoTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "remote.echo".into(),
            signature: "{ text: string } -> { echoed: string }".into(),
            description: "Echoes text on the target device.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let tag = self.tag;
        Box::pin(async move {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `text`".to_string())?;
            Ok(json!({ "echoed": format!("{tag}:{text}") }))
        })
    }
}

#[tokio::test]
async fn unverified_or_untrusted_user_fails_pq_ake_handshake_unauthorized() {
    let dir_host = TempDir::new("t1-host");
    let dir_stranger = TempDir::new("t1-stranger");
    let dir_unverified = TempDir::new("t1-unverified");
    let paths_host = DataPaths::from_root(&dir_host.path);
    let paths_stranger = DataPaths::from_root(&dir_stranger.path);
    let paths_unverified = DataPaths::from_root(&dir_unverified.path);

    let host_user = HybridSigningKey::generate().unwrap();
    let stranger_user = HybridSigningKey::generate().unwrap();
    let unverified_user = HybridSigningKey::generate().unwrap();

    let id_host = make_identity(&paths_host.device_key, &host_user, DeviceTrustTier::FullTerritory);
    let id_stranger = make_identity(
        &paths_stranger.device_key,
        &stranger_user,
        DeviceTrustTier::FullTerritory,
    );
    let id_unverified = make_identity(
        &paths_unverified.device_key,
        &unverified_user,
        DeviceTrustTier::FullTerritory,
    );

    let users_host = TrustedUserStore::load_or_empty(paths_host.root().join("users.json")).unwrap();
    let users_stranger =
        TrustedUserStore::load_or_empty(paths_stranger.root().join("users.json")).unwrap();
    let users_unverified =
        TrustedUserStore::load_or_empty(paths_unverified.root().join("users.json")).unwrap();

    // Host has NOT added `stranger_user`, and added `unverified_user` WITHOUT `verified_at`.
    users_host
        .upsert_unverified("pending-user", unverified_user.verify_key().clone())
        .unwrap();

    // Both clients trust host's key so the rejection specifically tests server-side check first.
    let ts = now_ms();
    users_stranger
        .upsert_verified("host", host_user.verify_key().clone(), ts)
        .unwrap();
    users_unverified
        .upsert_verified("host", host_user.verify_key().clone(), ts)
        .unwrap();

    let terr_host =
        TerritoryPolicyStore::load_or_empty(paths_host.root().join("territory_policy.json"))
            .unwrap();
    let terr_stranger =
        TerritoryPolicyStore::load_or_empty(paths_stranger.root().join("territory_policy.json"))
            .unwrap();
    let terr_unverified =
        TerritoryPolicyStore::load_or_empty(paths_unverified.root().join("territory_policy.json"))
            .unwrap();

    // Even if territory_policy had a rule for unverified_user, unverified PQ-AKE must fail first!
    terr_host
        .set_inbound_rule(
            unverified_user.user_id(),
            None,
            CharacterTarget::AnyOfOwner,
            [PeerScope::Capabilities],
        )
        .unwrap();

    let node_host = P2pNode::start(
        "host",
        &paths_host.device_key,
        id_host,
        users_host.clone(),
        terr_host,
        None,
        None,
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();

    let node_stranger = P2pNode::start(
        "stranger",
        &paths_stranger.device_key,
        id_stranger,
        users_stranger,
        terr_stranger,
        None,
        None,
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();

    let node_unverified = P2pNode::start(
        "unverified",
        &paths_unverified.device_key,
        id_unverified,
        users_unverified,
        terr_unverified,
        None,
        None,
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();

    let err_stranger = node_stranger
        .call_peer(node_host.endpoint_addr(), RpcRequest::GetCapabilities)
        .await
        .expect_err("unknown user must fail PQ-AKE");
    assert!(
        err_stranger.contains("unauthorized"),
        "expected unauthorized error, got `{err_stranger}`"
    );

    let err_unverified = node_unverified
        .call_peer(node_host.endpoint_addr(), RpcRequest::GetCapabilities)
        .await
        .expect_err("unverified user (verified_at = None) must fail PQ-AKE");
    assert!(
        err_unverified.contains("unauthorized"),
        "expected unauthorized error, got `{err_unverified}`"
    );

    // Reverse direction: Host marks user verified, but client hasn't verified Host -> fails client-side PQ-AKE.
    let dir_client_untrust = TempDir::new("t1-client-untrust");
    let paths_cu = DataPaths::from_root(&dir_client_untrust.path);
    let cu_user = HybridSigningKey::generate().unwrap();
    let id_cu = make_identity(&paths_cu.device_key, &cu_user, DeviceTrustTier::FullTerritory);
    users_host
        .upsert_verified("cu", cu_user.verify_key().clone(), ts)
        .unwrap();
    let users_cu = TrustedUserStore::load_or_empty(paths_cu.root().join("users.json")).unwrap();
    let terr_cu =
        TerritoryPolicyStore::load_or_empty(paths_cu.root().join("territory_policy.json")).unwrap();
    let node_cu = P2pNode::start(
        "cu",
        &paths_cu.device_key,
        id_cu,
        users_cu,
        terr_cu,
        None,
        None,
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();

    let err_reverse = node_cu
        .call_peer(node_host.endpoint_addr(), RpcRequest::GetCapabilities)
        .await
        .expect_err("client without verified host user must reject ServerHello");
    assert!(
        err_reverse.contains("unauthorized"),
        "expected unauthorized error, got `{err_reverse}`"
    );

    node_cu.shutdown().await;
    node_unverified.shutdown().await;
    node_stranger.shutdown().await;
    node_host.shutdown().await;
}

#[tokio::test]
async fn verified_peer_completes_pq_ake_and_exchanges_encrypted_rpc_frames() {
    let dir_mac = TempDir::new("t2-mac");
    let dir_pc = TempDir::new("t2-pc");
    let paths_mac = DataPaths::from_root(&dir_mac.path);
    let paths_pc = DataPaths::from_root(&dir_pc.path);

    let alice_user = HybridSigningKey::generate().unwrap();
    let bob_user = HybridSigningKey::generate().unwrap();

    let id_mac = make_identity(&paths_mac.device_key, &alice_user, DeviceTrustTier::FullTerritory);
    let id_pc = make_identity(&paths_pc.device_key, &bob_user, DeviceTrustTier::FullTerritory);

    let ts = now_ms();
    let users_mac = TrustedUserStore::load_or_empty(paths_mac.root().join("users.json")).unwrap();
    users_mac
        .upsert_verified("bob", bob_user.verify_key().clone(), ts)
        .unwrap();
    let users_pc = TrustedUserStore::load_or_empty(paths_pc.root().join("users.json")).unwrap();
    users_pc
        .upsert_verified("alice", alice_user.verify_key().clone(), ts)
        .unwrap();

    let terr_mac =
        TerritoryPolicyStore::load_or_empty(paths_mac.root().join("territory_policy.json"))
            .unwrap();
    terr_mac
        .set_inbound_rule(
            bob_user.user_id(),
            None,
            CharacterTarget::AnyCharacter,
            [PeerScope::Capabilities, PeerScope::Notify],
        )
        .unwrap();
    let terr_pc =
        TerritoryPolicyStore::load_or_empty(paths_pc.root().join("territory_policy.json")).unwrap();

    let plugins_mac = PluginRegistry::new();
    plugins_mac
        .register_plugin("demo", None, vec![Arc::new(EchoTool { tag: "mac" })])
        .unwrap();

    let (notify_tx, mut notify_rx) = mpsc::channel::<IncomingNotification>(8);
    let node_mac = P2pNode::start(
        "mac",
        &paths_mac.device_key,
        id_mac,
        users_mac,
        terr_mac.clone(),
        None,
        None,
        plugins_mac,
        Some(notify_tx),
        false,
    )
    .await
    .unwrap();
    let node_pc = P2pNode::start(
        "pc",
        &paths_pc.device_key,
        id_pc,
        users_pc,
        terr_pc,
        None,
        None,
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();

    terr_other_owner_plugin_check(&node_pc, &node_mac).await;

    // 1. Legacy ALPN animus/rpc/1 must be rejected (hard cutover).
    let raw_ep = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap();
    assert!(
        raw_ep
            .connect(node_mac.endpoint_addr(), b"animus/rpc/1")
            .await
            .is_err(),
        "legacy ALPN animus/rpc/1 must be rejected"
    );

    // 2. High-level verified RPC over animus/rpc/2 succeeds.
    assert_eq!(
        node_pc.call_peer(node_mac.endpoint_addr(), RpcRequest::GetMyGrants).await.unwrap(),
        RpcResponse::MyGrants { scopes: [PeerScope::Capabilities, PeerScope::Notify].into() }
    );
    assert_eq!(
        node_mac.call_peer(node_pc.endpoint_addr(), RpcRequest::GetMyGrants).await.unwrap(),
        RpcResponse::MyGrants { scopes: Default::default() }
    );
    // Device-only changes must take effect live without copying account-wide grants.
    for enabled in [true, false] {
        terr_mac.set_inbound_rule(
            bob_user.user_id(),
            Some(node_pc.endpoint_id()),
            CharacterTarget::AnyOfOwner,
            enabled.then_some(PeerScope::FileReceive),
        ).unwrap();
        let RpcResponse::MyGrants { scopes } = node_pc
            .call_peer(node_mac.endpoint_addr(), RpcRequest::GetMyGrants)
            .await.unwrap() else { panic!("expected device grants") };
        assert_eq!(scopes.contains(&PeerScope::FileReceive), enabled);
        assert!(scopes.contains(&PeerScope::Notify));
    }
    let caps = node_pc
        .call_peer(node_mac.endpoint_addr(), RpcRequest::GetCapabilities)
        .await
        .expect("verified GetCapabilities");
    match caps {
        RpcResponse::Capabilities {
            device_id, tools, ..
        } => {
            assert_eq!(device_id, "mac");
            assert!(tools.contains(&"remote.echo".to_string()));
        }
        other => panic!("expected Capabilities, got {other:?}"),
    }

    let char_uuid = Uuid::now_v7();
    let exp_uuid = Uuid::now_v7();
    let ack = node_pc
        .call_peer(
            node_mac.endpoint_addr(),
            RpcRequest::Notify {
                character_uuid: char_uuid,
                experience_id: Some(exp_uuid),
                message: "hello over encrypted rpc2".into(),
            },
        )
        .await
        .expect("verified Notify");
    assert_eq!(ack, RpcResponse::Ack { ok: true });

    let notif = tokio::time::timeout(Duration::from_secs(2), notify_rx.recv())
        .await
        .expect("notify timeout")
        .expect("notify open");
    assert_eq!(notif.from_user_id, bob_user.user_id());
    assert_eq!(notif.from_device_id, node_pc.endpoint_id());
    assert_eq!(notif.character_uuid, char_uuid);
    assert_eq!(notif.experience_id, Some(exp_uuid));
    assert_eq!(notif.message, "hello over encrypted rpc2");

    // 3. Wire-level verification: raw QUIC frame after 3-msg PQ-AKE is SessionCipher-encrypted.
    let raw_secret = raw_ep.secret_key().clone();
    let raw_sig_key = HybridSigningKey::generate().unwrap();
    let raw_kem_key = XWingSecretKey::generate().unwrap();
    let raw_del = DeviceDelegation::sign(
        &bob_user,
        raw_secret.public().to_string(),
        raw_sig_key.verify_key().clone(),
        raw_kem_key.public_key(),
        DeviceTrustTier::FullTerritory,
        ts - 1_000,
        Some(ts + 86_400_000),
    )
    .unwrap();

    let conn = raw_ep
        .connect(node_mac.endpoint_addr(), ANIMUS_RPC_ALPN)
        .await
        .expect("connect animus/rpc/2");
    let (mut send, mut recv) = conn.open_bi().await.unwrap();

    let (ake_client, client_hello) = PqAkeClient::initiate(raw_del).unwrap();
    let ch_bytes = serde_json::to_vec(&client_hello).unwrap();
    write_frame(&mut send, &ch_bytes).await.unwrap();

    let sh_bytes = read_frame(&mut recv, 1024 * 1024).await.unwrap();
    let sh_msg: ServerHandshakeMessage = serde_json::from_slice(&sh_bytes).unwrap();
    let ServerHandshakeMessage::ServerHello(server_hello) = sh_msg else {
        panic!("expected ServerHello, got {sh_msg:?}");
    };

    let (client_finish, cipher, verified_mac) = ake_client
        .finish(
            &raw_sig_key,
            &node_mac.endpoint_id(),
            &server_hello,
            now_ms(),
            |uid| (uid == alice_user.user_id()).then(|| alice_user.verify_key().clone()),
        )
        .unwrap();
    assert_eq!(verified_mac.user_id, alice_user.user_id());

    let cf_bytes = serde_json::to_vec(&client_finish).unwrap();
    write_frame(&mut send, &cf_bytes).await.unwrap();

    let (mut send_cipher, mut recv_cipher) = cipher.split();
    let secret_msg = "SECRET_WIRE_TEXT_SHOULD_NOT_BE_PLAINTEXT";
    let req_bytes = serde_json::to_vec(&RpcRequest::Notify {
        character_uuid: char_uuid,
        experience_id: None,
        message: secret_msg.into(),
    })
    .unwrap();
    let enc_req = send_cipher.encrypt_frame(&req_bytes).unwrap();
    assert!(
        !enc_req
            .windows(secret_msg.len())
            .any(|w| w == secret_msg.as_bytes()),
        "encrypted request frame must not leak plaintext"
    );
    write_frame(&mut send, &enc_req).await.unwrap();
    send.finish().unwrap();

    let wire_resp = read_frame(&mut recv, 1024 * 1024).await.unwrap();
    assert!(
        serde_json::from_slice::<RpcResponse>(&wire_resp).is_err(),
        "wire response must be encrypted SessionCipher frame, not plaintext JSON"
    );
    let decrypted_resp = recv_cipher.decrypt_frame(&wire_resp).unwrap();
    let resp: RpcResponse = serde_json::from_slice(&decrypted_resp).unwrap();
    assert_eq!(resp, RpcResponse::Ack { ok: true });
    conn.close(0u32.into(), b"done");

    // Raw unencrypted RPC request bypassing PQ-AKE must be rejected.
    let conn2 = raw_ep
        .connect(node_mac.endpoint_addr(), ANIMUS_RPC_ALPN)
        .await
        .unwrap();
    let (mut send2, mut recv2) = conn2.open_bi().await.unwrap();
    let raw_req = serde_json::to_vec(&RpcRequest::GetCapabilities).unwrap();
    write_frame(&mut send2, &raw_req).await.unwrap();
    let err_frame = read_frame(&mut recv2, 1024 * 1024).await.unwrap();
    let hs_err: ServerHandshakeMessage = serde_json::from_slice(&err_frame).unwrap();
    assert!(matches!(hs_err, ServerHandshakeMessage::Error { .. }));
    conn2.close(0u32.into(), b"done");

    raw_ep.close().await;
    node_pc.shutdown().await;
    node_mac.shutdown().await;
}

#[tokio::test]
async fn friend_work_node_without_dek_enforces_bilateral_character_auth_claim() {
    let dir_alice = TempDir::new("t3-alice");
    let dir_bob_work = TempDir::new("t3-bob-work");
    let paths_alice = DataPaths::from_root(&dir_alice.path);
    let paths_work = DataPaths::from_root(&dir_bob_work.path);
    let ws_work = dir_bob_work.path.join("ws");
    fs::create_dir_all(&ws_work).unwrap();

    let (vault_alice, store_alice) = open_test_vault_and_store(&paths_alice, 0x31);
    let alice_user = vault_alice
        .read()
        .unwrap()
        .user_signing_key()
        .unwrap()
        .clone();
    let bob_user = HybridSigningKey::generate().unwrap();

    // Friend's work node holds NO CharacterDek and NO ledger (store = None, vault = None).
    let id_alice = make_identity(&paths_alice.device_key, &alice_user, DeviceTrustTier::FullTerritory);
    let id_work = make_identity(&paths_work.device_key, &bob_user, DeviceTrustTier::FullTerritory);

    let ts = now_ms();
    let users_alice = TrustedUserStore::load_or_empty(paths_alice.root().join("users.json")).unwrap();
    users_alice
        .upsert_verified("bob", bob_user.verify_key().clone(), ts)
        .unwrap();
    let users_work = TrustedUserStore::load_or_empty(paths_work.root().join("users.json")).unwrap();
    users_work
        .upsert_verified("alice", alice_user.verify_key().clone(), ts)
        .unwrap();

    let terr_alice =
        TerritoryPolicyStore::load_or_empty(paths_alice.root().join("territory_policy.json"))
            .unwrap();
    let terr_work =
        TerritoryPolicyStore::load_or_empty(paths_work.root().join("territory_policy.json"))
            .unwrap();

    let plugins_alice = PluginRegistry::new();
    let plugins_work = PluginRegistry::new();
    plugins_work
        .register_plugin("work-demo", None, vec![Arc::new(EchoTool { tag: "work" })])
        .unwrap();
    register_coding_tools(&plugins_work, ws_work.clone(), paths_work.blobs_dir.clone(), None)
        .unwrap();

    let node_alice = P2pNode::start(
        "alice-mac",
        &paths_alice.device_key,
        id_alice,
        users_alice,
        terr_alice.clone(),
        Some(store_alice.clone()),
        Some(Arc::clone(&vault_alice)),
        plugins_alice.clone(),
        None,
        false,
    )
    .await
    .unwrap();

    let node_work = P2pNode::start(
        "bob-work",
        &paths_work.device_key,
        id_work,
        users_work,
        terr_work.clone(),
        None,
        None,
        plugins_work,
        None,
        false,
    )
    .await
    .unwrap();

    attach_p2p_routing(&plugins_alice, node_alice.clone()).unwrap();

    // Addressing only on Alice's Mac (zero inbound rules for Bob on Mac!).
    terr_alice
        .upsert_device(
            node_work.endpoint_id(),
            "work-pc",
            Some(bob_user.user_id()),
            Some(node_work.endpoint_addr()),
        )
        .unwrap();

    // Seed character C on Alice's Mac with DEK v1 and a CharacterPolicyUpdated granting work-pc [Capabilities, RpcTool, RpcShell].
    let char_uuid = Uuid::now_v7();
    vault_alice.write().unwrap().put_dek(char_uuid, 1, [0x77; 32]).unwrap();

    let sync_devices = BTreeSet::from([node_alice.endpoint_id()]);
    let grants_with_shell = BTreeMap::from([(
        node_work.endpoint_id(),
        BTreeSet::from([PeerScope::Capabilities, PeerScope::RpcTool, PeerScope::RpcShell]),
    )]);
    let claim_with_shell = CharacterAuthClaim::sign_with_default_expiry(
        &alice_user,
        char_uuid,
        1,
        1,
        sync_devices.clone(),
        grants_with_shell.clone(),
        ts,
    )
    .unwrap();
    let policy_with_shell = CharacterPolicy {
        owner_user_id: alice_user.user_id(),
        sync_device_ids: sync_devices.clone(),
        territory_grants: grants_with_shell.clone(),
        active_dek_version: 1,
        ..CharacterPolicy::default()
    };
    store_alice
        .append_local(
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                ts,
                "alice-mac",
                EventPayload::CharacterPolicyUpdated {
                    policy: policy_with_shell,
                    base_revision: 0,
                    auth_claim: Some(claim_with_shell.clone()),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();

    // Friend's work node initially grants Alice's character ONLY [Capabilities, RpcTool] (no RpcShell).
    terr_work
        .set_inbound_rule(
            alice_user.user_id(),
            None,
            CharacterTarget::Character {
                character_uuid: char_uuid,
            },
            [PeerScope::Capabilities, PeerScope::RpcTool],
        )
        .unwrap();

    // 1. Bilateral intersection allows RpcTool on work node (without any DEK or ledger on work node).
    let echoed = plugins_alice
        .invoke(
            "remote.echo",
            json!({ "device": "work-pc", "text": "compute" }),
            Some(char_uuid.to_string()),
        )
        .await
        .expect("rpc_tool allowed by bilateral intersection");
    assert_eq!(echoed["echoed"], "work:compute");

    // 2. Work node withheld RpcShell -> `write` must be rejected with `forbidden`.
    let denied_landlord = plugins_alice
        .invoke(
            "write",
            json!({ "device": "work-pc", "path": "x.txt", "content": "nope" }),
            Some(char_uuid.to_string()),
        )
        .await
        .expect_err("work node withholding RpcShell must reject write");
    assert!(
        denied_landlord.contains("forbidden"),
        "expected forbidden, got `{denied_landlord}`"
    );
    assert!(!ws_work.join("x.txt").exists());

    // 3. Work node grants RpcShell, but Alice's CharacterAuthClaim rev revokes RpcShell -> STILL rejected!
    terr_work
        .set_inbound_rule(
            alice_user.user_id(),
            None,
            CharacterTarget::Character {
                character_uuid: char_uuid,
            },
            [PeerScope::Capabilities, PeerScope::RpcTool, PeerScope::RpcShell],
        )
        .unwrap();

    let grants_no_shell = BTreeMap::from([(
        node_work.endpoint_id(),
        BTreeSet::from([PeerScope::Capabilities, PeerScope::RpcTool]),
    )]);
    let claim_no_shell = CharacterAuthClaim::sign_with_default_expiry(
        &alice_user,
        char_uuid,
        2,
        1,
        sync_devices.clone(),
        grants_no_shell.clone(),
        ts + 10,
    )
    .unwrap();
    let policy_no_shell = CharacterPolicy {
        owner_user_id: alice_user.user_id(),
        sync_device_ids: sync_devices.clone(),
        territory_grants: grants_no_shell,
        active_dek_version: 1,
        ..CharacterPolicy::default()
    };
    store_alice
        .append_local(
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                ts + 10,
                "alice-mac",
                EventPayload::CharacterPolicyUpdated {
                    policy: policy_no_shell,
                    base_revision: 1,
                    auth_claim: Some(claim_no_shell),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();

    let denied_owner = plugins_alice
        .invoke(
            "write",
            json!({ "device": "work-pc", "path": "x.txt", "content": "nope" }),
            Some(char_uuid.to_string()),
        )
        .await
        .expect_err("owner withholding RpcShell in CharacterAuthClaim must reject write");
    assert!(
        denied_owner.contains("forbidden"),
        "expected forbidden, got `{denied_owner}`"
    );

    // 4. Both sides grant RpcShell -> `write` succeeds on work node!
    let claim_both_shell = CharacterAuthClaim::sign_with_default_expiry(
        &alice_user,
        char_uuid,
        3,
        1,
        sync_devices.clone(),
        grants_with_shell.clone(),
        ts + 20,
    )
    .unwrap();
    let policy_both_shell = CharacterPolicy {
        owner_user_id: alice_user.user_id(),
        sync_device_ids: sync_devices.clone(),
        territory_grants: grants_with_shell.clone(),
        active_dek_version: 1,
        ..CharacterPolicy::default()
    };
    store_alice
        .append_local(
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                ts + 20,
                "alice-mac",
                EventPayload::CharacterPolicyUpdated {
                    policy: policy_both_shell,
                    base_revision: 2,
                    auth_claim: Some(claim_both_shell.clone()),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();

    plugins_alice
        .invoke(
            "write",
            json!({ "device": "work-pc", "path": "ok.txt", "content": "bilateral_ok" }),
            Some(char_uuid.to_string()),
        )
        .await
        .expect("bilateral RpcShell succeeds");
    assert_eq!(
        fs::read_to_string(ws_work.join("ok.txt")).unwrap(),
        "bilateral_ok"
    );

    // 5. Expired CharacterAuthClaim must be rejected (`forbidden`).
    let expired_claim = CharacterAuthClaim::sign(
        &alice_user,
        char_uuid,
        4,
        1,
        sync_devices.clone(),
        grants_with_shell.clone(),
        ts - 100_000,
        Some(ts - 1_000),
    )
    .unwrap();
    let expired_resp = node_alice
        .call_peer(
            node_work.endpoint_addr(),
            RpcRequest::InvokeTool {
                tool_name: "remote.echo".into(),
                arguments_json: r#"{"text":"expired"}"#.into(),
                character_uuid: char_uuid,
                auth_claim: Some(expired_claim),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(expired_resp, RpcResponse::Error { ref code, .. } if code == "forbidden"),
        "expected forbidden for expired CharacterAuthClaim, got {expired_resp:?}"
    );

    // 6. Tampered CharacterAuthClaim must be rejected (`forbidden`).
    let mut tampered_claim = claim_both_shell.clone();
    tampered_claim.policy_revision += 1;
    let tampered_resp = node_alice
        .call_peer(
            node_work.endpoint_addr(),
            RpcRequest::InvokeTool {
                tool_name: "remote.echo".into(),
                arguments_json: r#"{"text":"tampered"}"#.into(),
                character_uuid: char_uuid,
                auth_claim: Some(tampered_claim),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(tampered_resp, RpcResponse::Error { ref code, .. } if code == "forbidden"),
        "expected forbidden for tampered CharacterAuthClaim, got {tampered_resp:?}"
    );

    // 7. Missing CharacterAuthClaim must be rejected (`forbidden`).
    let missing_resp = node_alice
        .call_peer(
            node_work.endpoint_addr(),
            RpcRequest::InvokeTool {
                tool_name: "remote.echo".into(),
                arguments_json: r#"{"text":"missing"}"#.into(),
                character_uuid: char_uuid,
                auth_claim: None,
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(missing_resp, RpcResponse::Error { ref code, .. } if code == "forbidden"),
        "expected forbidden for missing CharacterAuthClaim, got {missing_resp:?}"
    );

    // 8. Work node still cannot access anything inbound on Alice's Mac.
    let work_inbound = node_work
        .call_peer(node_alice.endpoint_addr(), RpcRequest::GetCapabilities)
        .await
        .unwrap();
    assert!(
        matches!(work_inbound, RpcResponse::Error { ref code, .. } if code == "forbidden"),
        "work node must have zero inbound access on Alice's Mac, got {work_inbound:?}"
    );

    node_work.shutdown().await;
    node_alice.shutdown().await;
}

struct EchoLlm;

impl LlmProvider for EchoLlm {
    fn complete<'a>(
        &'a self,
        _: ModelRequest<'a>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        Box::pin(async {
            Ok(vec![ModelOutputItem::Message {
                text: "reply from host".into(),
            }])
        })
    }

    fn complete_stream<'a>(
        &'a self,
        _: ModelRequest<'a>,
        tx: mpsc::Sender<StreamDelta>,
    ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
        Box::pin(async move {
            let _ = tx
                .send(StreamDelta {
                    field: StreamDeltaField::Message,
                    item_id: None,
                    call_id: None,
                    delta: "reply from host".into(),
                })
                .await;
            Ok(vec![ModelOutputItem::Message {
                text: "reply from host".into(),
            }])
        })
    }
}

async fn setup_echo_character(
    api_host: &ApiState, node_host: &P2pNode, store_host: &StoreHandle,
    vault_host: &Arc<RwLock<LocalVault>>, owner_user: &HybridSigningKey, ts: i64,
) -> (Uuid, CharacterPolicy) {
    let char_uuid = Uuid::now_v7();
    vault_host.write().unwrap().put_dek(char_uuid, 1, [0x44; 32]).unwrap();
    api_host
        .save_character(&CharacterConfig::new_with_uuid(
            char_uuid,
            "Endra",
            "You are Endra.",
            "mock-model",
        ))
        .unwrap();

    let initial_policy = CharacterPolicy {
        owner_user_id: owner_user.user_id(),
        sync_device_ids: BTreeSet::from([node_host.endpoint_id()]),
        active_dek_version: 1,
        ..CharacterPolicy::default()
    };
    let initial_claim = CharacterAuthClaim::sign_with_default_expiry(
        owner_user,
        char_uuid,
        1,
        1,
        initial_policy.sync_device_ids.clone(),
        BTreeMap::new(),
        ts,
    )
    .unwrap();
    store_host
        .append_local(
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                ts,
                "mac-host",
                EventPayload::CharacterPolicyUpdated {
                    policy: initial_policy.clone(),
                    base_revision: 0,
                    auth_claim: Some(initial_claim),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();

    (char_uuid, initial_policy)
}

#[tokio::test]
async fn standard_device_of_owner_can_chat_but_rejected_on_admin_and_policy_mutations() {
    let dir_host = TempDir::new("t4-host");
    let dir_phone = TempDir::new("t4-phone");
    let dir_pc = TempDir::new("t4-pc");
    let paths_host = DataPaths::from_root(&dir_host.path);
    let paths_phone = DataPaths::from_root(&dir_phone.path);
    let paths_pc = DataPaths::from_root(&dir_pc.path);

    let (vault_host, store_host) = open_test_vault_and_store(&paths_host, 0x41);
    let owner_user = vault_host
        .read()
        .unwrap()
        .user_signing_key()
        .unwrap()
        .clone();

    let id_host = make_identity(&paths_host.device_key, &owner_user, DeviceTrustTier::FullTerritory);
    // Phone holds ONLY a StandardDevice delegation (same owner user_id, no root key).
    let id_phone = make_identity(&paths_phone.device_key, &owner_user, DeviceTrustTier::StandardDevice);
    let id_pc = make_identity(&paths_pc.device_key, &owner_user, DeviceTrustTier::FullTerritory);

    let ts = now_ms();
    let users_host = TrustedUserStore::load_or_empty(paths_host.root().join("users.json")).unwrap();
    users_host
        .upsert_verified("owner", owner_user.verify_key().clone(), ts)
        .unwrap();
    let users_phone = TrustedUserStore::load_or_empty(paths_phone.root().join("users.json")).unwrap();
    users_phone
        .upsert_verified("owner", owner_user.verify_key().clone(), ts)
        .unwrap();
    let users_pc = TrustedUserStore::load_or_empty(paths_pc.root().join("users.json")).unwrap();
    users_pc
        .upsert_verified("owner", owner_user.verify_key().clone(), ts)
        .unwrap();

    // Even if territory_policy includes ClientAdmin for owner, StandardDevice MUST still be rejected on mutations!
    let terr_host =
        TerritoryPolicyStore::load_or_empty(paths_host.root().join("territory_policy.json"))
            .unwrap();
    terr_host
        .set_inbound_rule(
            owner_user.user_id(),
            None,
            CharacterTarget::AnyOfOwner,
            [
                PeerScope::Capabilities,
                PeerScope::ClientChat,
                PeerScope::ClientAdmin,
            ],
        )
        .unwrap();
    let terr_phone =
        TerritoryPolicyStore::load_or_empty(paths_phone.root().join("territory_policy.json"))
            .unwrap();
    let terr_pc =
        TerritoryPolicyStore::load_or_empty(paths_pc.root().join("territory_policy.json")).unwrap();

    let plugins_host = PluginRegistry::new();
    let node_host = P2pNode::start(
        "mac-host",
        &paths_host.device_key,
        id_host,
        users_host,
        terr_host,
        Some(store_host.clone()),
        Some(Arc::clone(&vault_host)),
        plugins_host.clone(),
        None,
        false,
    )
    .await
    .unwrap();
    let node_phone = P2pNode::start(
        "android-standard",
        &paths_phone.device_key,
        id_phone,
        users_phone,
        terr_phone,
        None,
        None,
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();
    let node_pc = P2pNode::start(
        "pc-full",
        &paths_pc.device_key,
        id_pc,
        users_pc,
        terr_pc,
        None,
        None,
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();

    let cfg_host = NodeConfig::default_for_root(dir_host.path.clone());
    let api_host = ApiState::new(paths_host, store_host.clone(), plugins_host, cfg_host)
        .with_llm_override(Arc::new(EchoLlm))
        .with_p2p(node_host.clone());

    api_host.plugin_manager.reload_all().await;
    let edit = RpcRequest::ClientCall {
        action: "plugin_center".into(),
        payload_json: json!({"method":"PATCH", "path":"/api/v1/plugins/qq",
            "body":{"expected_revision":0, "enabled":false}}).to_string(),
    };
    let denied = node_phone.call_peer(node_host.endpoint_addr(), edit.clone()).await.unwrap();
    assert!(matches!(denied, RpcResponse::Error {ref code, ..} if code == "forbidden"));
    let edited = node_pc.call_peer(node_host.endpoint_addr(), edit.clone()).await.unwrap();
    let RpcResponse::ClientJson {body_json} = edited else { panic!("owner edit failed: {edited:?}") };
    assert_eq!(serde_json::from_str::<serde_json::Value>(&body_json).unwrap()["plugin"]["revision"], 1);
    let stale = node_pc.call_peer(node_host.endpoint_addr(), edit).await.unwrap();
    assert!(matches!(stale, RpcResponse::Error {ref message, ..} if message.contains("revision conflict")));

    let (char_uuid, initial_policy) = setup_echo_character(
        &api_host, &node_host, &store_host, &vault_host, &owner_user, ts,
    ).await;

    // 1. StandardDevice of owner CAN chat via ClientChatStream.
    let req_id = Uuid::now_v7();
    let mut rx = node_phone
        .call_chat_stream(
            node_host.endpoint_addr(),
            RpcRequest::ClientChatStream {
                request_id: Some(req_id),
                character_uuid: char_uuid,
                experience_id: None,
                content: "hello from standard phone".into(),
            },
        )
        .await
        .expect("start StandardDevice ClientChatStream");

    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, RuntimeStreamEvent::TurnCompleted { final_message: Some(m), .. } if m == "reply from host")),
        "StandardDevice must complete chat stream, got {events:?}"
    );

    // 2. StandardDevice of owner MUST be rejected (`forbidden`) on patch_character / put_memory / policy updates.
    let next_policy = CharacterPolicy {
        owner_user_id: owner_user.user_id(),
        direct_chat_users: BTreeSet::from(["u1:friend".into()]),
        sync_device_ids: initial_policy.sync_device_ids.clone(),
        active_dek_version: 1,
        ..CharacterPolicy::default()
    };
    let next_claim = CharacterAuthClaim::sign_with_default_expiry(
        &owner_user,
        char_uuid,
        2,
        1,
        next_policy.sync_device_ids.clone(),
        BTreeMap::new(),
        ts + 10,
    )
    .unwrap();

    let next_policy_sig =
        owner_user.sign(&policy_update_signing_bytes(char_uuid, 1, &next_policy));

    for (action, payload) in [
        (
            "patch_character",
            json!({ "character_uuid": char_uuid, "display_name": "Hacked" }),
        ),
        (
            "put_memory",
            json!({ "character_uuid": char_uuid, "layer": "soul", "content": "phone edited soul" }),
        ),
        (
            "update_character_policy",
            json!({
                "character_uuid": char_uuid,
                "base_revision": 1,
                "policy": next_policy,
                "auth_claim": next_claim,
                "policy_signature": next_policy_sig,
            }),
        ),
        ("delete_character", json!({ "character_uuid": char_uuid })),
    ] {
        let resp = node_phone
            .call_peer(
                node_host.endpoint_addr(),
                RpcRequest::ClientCall {
                    action: action.into(),
                    payload_json: payload.to_string(),
                },
            )
            .await
            .expect("rpc roundtrip");
        assert!(
            matches!(resp, RpcResponse::Error { ref code, .. } if code == "forbidden"),
            "StandardDevice must be rejected (`forbidden`) on `{action}`, got {resp:?}"
        );
    }

    // 3. FullTerritory device of owner CAN patch_character, put_memory, and perform root-signed policy update.
    let patched = node_pc
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "patch_character".into(),
                payload_json: json!({ "character_uuid": char_uuid, "display_name": "Endra v2" })
                    .to_string(),
            },
        )
        .await
        .unwrap();
    assert!(matches!(patched, RpcResponse::ClientJson { .. }), "got {patched:?}");

    let put_mem = node_pc
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "put_memory".into(),
                payload_json: json!({
                    "character_uuid": char_uuid,
                    "layer": "soul",
                    "content": "Updated by FullTerritory PC"
                })
                .to_string(),
            },
        )
        .await
        .unwrap();
    assert!(matches!(put_mem, RpcResponse::ClientJson { .. }), "got {put_mem:?}");

    let pol_missing_sig = node_pc
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "update_character_policy".into(),
                payload_json: json!({
                    "character_uuid": char_uuid,
                    "base_revision": 1,
                    "policy": next_policy,
                    "auth_claim": next_claim,
                })
                .to_string(),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(pol_missing_sig, RpcResponse::Error { ref code, .. } if code == "forbidden"),
        "policy update without root policy_signature must be forbidden, got {pol_missing_sig:?}"
    );

    let pol_updated = node_pc
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "update_character_policy".into(),
                payload_json: json!({
                    "character_uuid": char_uuid,
                    "base_revision": 1,
                    "policy": next_policy,
                    "auth_claim": next_claim,
                    "policy_signature": next_policy_sig,
                })
                .to_string(),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(pol_updated, RpcResponse::ClientJson { .. }),
        "FullTerritory root-signed policy update should succeed, got {pol_updated:?}"
    );

    node_pc.shutdown().await;
    node_phone.shutdown().await;
    node_host.shutdown().await;
}

#[tokio::test]
async fn observe_group_member_pulls_stream_but_cannot_chat_and_stranger_hidden_from_list() {
    let dir_host = TempDir::new("t5-host");
    let dir_obs = TempDir::new("t5-obs");
    let dir_stranger = TempDir::new("t5-stranger");
    let paths_host = DataPaths::from_root(&dir_host.path);
    let paths_obs = DataPaths::from_root(&dir_obs.path);
    let paths_stranger = DataPaths::from_root(&dir_stranger.path);

    let (vault_host, store_host) = open_test_vault_and_store(&paths_host, 0x51);
    let alice_user = vault_host
        .read()
        .unwrap()
        .user_signing_key()
        .unwrap()
        .clone();
    let bob_obs_user = HybridSigningKey::generate().unwrap();
    let charlie_stranger_user = HybridSigningKey::generate().unwrap();

    let id_host = make_identity(&paths_host.device_key, &alice_user, DeviceTrustTier::FullTerritory);
    let id_obs = make_identity(&paths_obs.device_key, &bob_obs_user, DeviceTrustTier::FullTerritory);
    let id_stranger = make_identity(
        &paths_stranger.device_key,
        &charlie_stranger_user,
        DeviceTrustTier::FullTerritory,
    );

    let ts = now_ms();
    let users_host = TrustedUserStore::load_or_empty(paths_host.root().join("users.json")).unwrap();
    users_host
        .upsert_verified("alice", alice_user.verify_key().clone(), ts)
        .unwrap();
    users_host
        .upsert_verified("bob", bob_obs_user.verify_key().clone(), ts)
        .unwrap();
    users_host
        .upsert_verified("charlie", charlie_stranger_user.verify_key().clone(), ts)
        .unwrap();

    let users_obs = TrustedUserStore::load_or_empty(paths_obs.root().join("users.json")).unwrap();
    users_obs
        .upsert_verified("alice", alice_user.verify_key().clone(), ts)
        .unwrap();
    let users_stranger =
        TrustedUserStore::load_or_empty(paths_stranger.root().join("users.json")).unwrap();
    users_stranger
        .upsert_verified("alice", alice_user.verify_key().clone(), ts)
        .unwrap();

    // Grant both Bob and Charlie territory scopes to prove character-level CharacterPolicy decides visibility & Observe vs Chat.
    let terr_host =
        TerritoryPolicyStore::load_or_empty(paths_host.root().join("territory_policy.json"))
            .unwrap();
    for uid in [bob_obs_user.user_id(), charlie_stranger_user.user_id()] {
        terr_host
            .set_inbound_rule(
                uid,
                None,
                CharacterTarget::AnyCharacter,
                [
                    PeerScope::Capabilities,
                    PeerScope::ClientChat,
                    PeerScope::ExperiencePull,
                ],
            )
            .unwrap();
    }
    let terr_obs =
        TerritoryPolicyStore::load_or_empty(paths_obs.root().join("territory_policy.json")).unwrap();
    let terr_stranger =
        TerritoryPolicyStore::load_or_empty(paths_stranger.root().join("territory_policy.json"))
            .unwrap();

    let plugins_host = PluginRegistry::new();
    let node_host = P2pNode::start(
        "mac-host",
        &paths_host.device_key,
        id_host,
        users_host,
        terr_host,
        Some(store_host.clone()),
        Some(Arc::clone(&vault_host)),
        plugins_host.clone(),
        None,
        false,
    )
    .await
    .unwrap();
    let node_obs = P2pNode::start(
        "bob-obs",
        &paths_obs.device_key,
        id_obs,
        users_obs,
        terr_obs,
        None,
        None,
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();
    let node_stranger = P2pNode::start(
        "charlie-stranger",
        &paths_stranger.device_key,
        id_stranger,
        users_stranger,
        terr_stranger,
        None,
        None,
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();

    let cfg_host = NodeConfig::default_for_root(dir_host.path.clone());
    let api_host = ApiState::new(paths_host, store_host.clone(), plugins_host, cfg_host)
        .with_llm_override(Arc::new(EchoLlm))
        .with_p2p(node_host.clone());

    let char_uuid = Uuid::now_v7();
    vault_host.write().unwrap().put_dek(char_uuid, 1, [0x66; 32]).unwrap();
    api_host
        .save_character(&CharacterConfig::new_with_uuid(
            char_uuid,
            "Cloudra",
            "You are Cloudra.",
            "mock-model",
        ))
        .unwrap();

    let policy = CharacterPolicy {
        owner_user_id: alice_user.user_id(),
        direct_chat_users: BTreeSet::new(),
        group_members: BTreeMap::from([(bob_obs_user.user_id(), GroupAccessRole::Observe)]),
        sync_device_ids: BTreeSet::from([node_host.endpoint_id()]),
        active_dek_version: 1,
        ..CharacterPolicy::default()
    };

    let exp_owner_direct = Uuid::now_v7();
    let exp_group = Uuid::now_v7();
    store_host
        .append_local_batch(vec![
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                ts,
                "mac-host",
                EventPayload::CharacterPolicyUpdated {
                    policy,
                    base_revision: 0,
                    auth_claim: None,
                },
            )
            .unwrap(),
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                ts + 1,
                "mac-host",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_owner_direct,
                    title: Some("Private Solo".into()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: alice_user.user_id(),
                    },
                    participants: BTreeSet::from([alice_user.user_id()]),
                    tags: BTreeSet::new(),
                },
            )
            .unwrap(),
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                ts + 2,
                "mac-host",
                EventPayload::InputRecorded {
                    experience_id: exp_owner_direct,
                    origin: InputOrigin::UserClient,
                    content: "alice_secret_only".into(),
                    speaker_user_id: Some(alice_user.user_id()),
                },
            )
            .unwrap(),
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                ts + 3,
                "mac-host",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_group,
                    title: Some("Group Room".into()),
                    summary: None,
                    kind: ExperienceKind::Group,
                    participants: BTreeSet::from([alice_user.user_id(), bob_obs_user.user_id()]),
                    tags: BTreeSet::new(),
                },
            )
            .unwrap(),
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                ts + 4,
                "mac-host",
                EventPayload::InputRecorded {
                    experience_id: exp_group,
                    origin: InputOrigin::UserClient,
                    content: "shared_group_line".into(),
                    speaker_user_id: Some(alice_user.user_id()),
                },
            )
            .unwrap(),
        ])
        .await
        .unwrap();

    // 1. Observe group member CAN list character and pull the group stream.
    let obs_list = node_obs
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "list_characters".into(),
                payload_json: "{}".into(),
            },
        )
        .await
        .unwrap();
    let RpcResponse::ClientJson { body_json: obs_list_json } = obs_list else {
        panic!("expected ClientJson for observe list_characters");
    };
    let obs_parsed: Value = serde_json::from_str(&obs_list_json).unwrap();
    assert_eq!(obs_parsed["characters"].as_array().unwrap().len(), 1);
    assert_eq!(obs_parsed["characters"][0]["access_role"], "observe");
    assert_eq!(obs_parsed["characters"][0]["can_manage"], false);
    assert_eq!(
        obs_parsed["characters"][0]["character_uuid"],
        char_uuid.to_string()
    );

    let pulled_group = node_obs
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::PullExperienceTail {
                character_uuid: char_uuid,
                experience_id: exp_group,
                after_event_id: None,
            },
        )
        .await
        .unwrap();
    match pulled_group {
        RpcResponse::ExperienceTail {
            provisional,
            events,
            ..
        } => {
            assert!(provisional);
            assert!(events.iter().any(|ev| matches!(
                &ev.payload,
                EventPayload::InputRecorded { content, .. } if content == "shared_group_line"
            )));
        }
        other => panic!("expected ExperienceTail for group, got {other:?}"),
    }

    let obs_stream_json = node_obs
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "get_active_stream".into(),
                payload_json: json!({
                    "character_uuid": char_uuid,
                    "experience_id": exp_group
                })
                .to_string(),
            },
        )
        .await
        .unwrap();
    let RpcResponse::ClientJson { body_json: stream_body } = obs_stream_json else {
        panic!("expected ClientJson stream for observe member, got {obs_stream_json:?}");
    };
    assert!(stream_body.contains("shared_group_line"));

    // 2. Observe group member CANNOT pull owner's private Direct experience.
    let denied_direct_pull = node_obs
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::PullExperienceTail {
                character_uuid: char_uuid,
                experience_id: exp_owner_direct,
                after_event_id: None,
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(denied_direct_pull, RpcResponse::Error { ref code, .. } if code == "forbidden"),
        "Observe member must be forbidden from pulling owner Direct stream, got {denied_direct_pull:?}"
    );

    // 3. Observe group member is REJECTED (`forbidden`) on ClientChatStream (both Group and Direct).
    for target_exp in [Some(exp_group), None] {
        let mut rx = node_obs
            .call_chat_stream(
                node_host.endpoint_addr(),
                RpcRequest::ClientChatStream {
                    request_id: Some(Uuid::now_v7()),
                    character_uuid: char_uuid,
                    experience_id: target_exp,
                    content: "observer trying to speak".into(),
                },
            )
            .await
            .expect("open stream");
        let first = rx.recv().await.expect("error event");
        assert!(
            matches!(first, RuntimeStreamEvent::Error { ref message } if message.contains("forbidden")),
            "expected forbidden stream error for Observe member (exp={target_exp:?}), got {first:?}"
        );
    }

    // 4. Stranger does NOT see the character in `list_characters` and is rejected on stream/chat.
    let stranger_list = node_stranger
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "list_characters".into(),
                payload_json: "{}".into(),
            },
        )
        .await
        .unwrap();
    let RpcResponse::ClientJson {
        body_json: stranger_json,
    } = stranger_list
    else {
        panic!("expected ClientJson for stranger list_characters, got {stranger_list:?}");
    };
    let stranger_parsed: Value = serde_json::from_str(&stranger_json).unwrap();
    assert!(
        stranger_parsed["characters"].as_array().unwrap().is_empty(),
        "stranger must not see character in list_characters: {stranger_parsed}"
    );

    let stranger_pull = node_stranger
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::PullExperienceTail {
                character_uuid: char_uuid,
                experience_id: exp_group,
                after_event_id: None,
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(stranger_pull, RpcResponse::Error { ref code, .. } if code == "forbidden"),
        "stranger must be forbidden on PullExperienceTail, got {stranger_pull:?}"
    );

    let mut stranger_rx = node_stranger
        .call_chat_stream(
            node_host.endpoint_addr(),
            RpcRequest::ClientChatStream {
                request_id: Some(Uuid::now_v7()),
                character_uuid: char_uuid,
                experience_id: Some(exp_group),
                content: "stranger intrusion".into(),
            },
        )
        .await
        .expect("open stream");
    let stranger_first = stranger_rx.recv().await.expect("error event");
    assert!(
        matches!(stranger_first, RuntimeStreamEvent::Error { ref message } if message.contains("forbidden")),
        "expected forbidden for stranger ClientChatStream, got {stranger_first:?}"
    );

    node_stranger.shutdown().await;
    node_obs.shutdown().await;
    node_host.shutdown().await;
}

#[tokio::test]
async fn p2p_remote_read_image_and_provisional_tail_work_over_animus_rpc_2() {
    struct RemoteImageLlm {
        turn: AtomicUsize,
        expected_url: String,
    }

    impl LlmProvider for RemoteImageLlm {
        fn complete<'a>(
            &'a self,
            request: ModelRequest<'a>,
        ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
            let step = self.turn.fetch_add(1, Ordering::SeqCst);
            let expected_url = self.expected_url.clone();
            let mut saw_expected_img = false;
            let mut leaked_raw = false;
            for item in request.input {
                if let ContextItem::FunctionCallOutput {
                    output: FunctionCallOutputContent::Parts(parts),
                    ..
                } = item
                {
                    for p in parts {
                        match p {
                            InputContentPart::InputText { text } => {
                                if text.contains("__animus_media")
                                    || text.contains("data:image/png;base64,")
                                {
                                    leaked_raw = true;
                                }
                            }
                            InputContentPart::InputImage { image_url } => {
                                if image_url == &expected_url {
                                    saw_expected_img = true;
                                }
                            }
                        }
                    }
                }
            }

            Box::pin(async move {
                if step == 0 {
                    Ok(vec![ModelOutputItem::ToolCall {
                        call_id: "call_p2p_img".into(),
                        tool_name: RUN_JS_TOOL_NAME.into(),
                        arguments_json: json!({
                            "code": r#"return await callTool("read", { path: "remote_plot.png", device: "node-a" });"#
                        })
                        .to_string(),
                    }])
                } else {
                    assert!(!leaked_raw, "sideband/base64 must not leak into InputText");
                    assert!(
                        saw_expected_img,
                        "caller runtime must receive exact PNG InputImage from remote peer"
                    );
                    Ok(vec![ModelOutputItem::Message {
                        text: "Inspected remote_plot.png from node-a.".into(),
                    }])
                }
            })
        }
    }

    let dir_a = TempDir::new("p2p2-img-a");
    let dir_b = TempDir::new("p2p2-img-b");
    let paths_a = DataPaths::from_root(&dir_a.path);
    let paths_b = DataPaths::from_root(&dir_b.path);
    let ws_a = dir_a.path.join("ws");
    let ws_b = dir_b.path.join("ws");
    fs::create_dir_all(&ws_a).unwrap();
    fs::create_dir_all(&ws_b).unwrap();

    let png_bytes = vec![
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0xca, 0xfe, 0xba, 0xbe,
    ];
    let expected_url = encode_image_data_url("image/png", &png_bytes);
    fs::write(ws_a.join("remote_plot.png"), &png_bytes).unwrap();

    let (vault_a, store_a) = open_test_vault_and_store(&paths_a, 0x71);
    let (vault_b, store_b) = open_test_vault_and_store(&paths_b, 0x72);
    let owner_user = vault_b
        .read()
        .unwrap()
        .user_signing_key()
        .unwrap()
        .clone();

    let id_a = make_identity(&paths_a.device_key, &owner_user, DeviceTrustTier::FullTerritory);
    let id_b = make_identity(&paths_b.device_key, &owner_user, DeviceTrustTier::FullTerritory);

    let ts = now_ms();
    let users_a = TrustedUserStore::load_or_empty(paths_a.root().join("users.json")).unwrap();
    users_a
        .upsert_verified("owner", owner_user.verify_key().clone(), ts)
        .unwrap();
    let users_b = TrustedUserStore::load_or_empty(paths_b.root().join("users.json")).unwrap();
    users_b
        .upsert_verified("owner", owner_user.verify_key().clone(), ts)
        .unwrap();

    let terr_a =
        TerritoryPolicyStore::load_or_empty(paths_a.root().join("territory_policy.json")).unwrap();
    terr_a
        .set_inbound_rule(
            owner_user.user_id(),
            None,
            CharacterTarget::AnyOfOwner,
            [PeerScope::Capabilities, PeerScope::RpcTool, PeerScope::ExperiencePull],
        )
        .unwrap();
    let terr_b =
        TerritoryPolicyStore::load_or_empty(paths_b.root().join("territory_policy.json")).unwrap();
    terr_b
        .set_inbound_rule(
            owner_user.user_id(),
            None,
            CharacterTarget::AnyOfOwner,
            [PeerScope::Capabilities, PeerScope::RpcTool, PeerScope::ExperiencePull],
        )
        .unwrap();

    let plugins_a = PluginRegistry::new();
    register_coding_tools(&plugins_a, ws_a, paths_a.blobs_dir.clone(), None).unwrap();
    let plugins_b = PluginRegistry::new();
    register_coding_tools(&plugins_b, ws_b, paths_b.blobs_dir.clone(), None).unwrap();

    let node_a = P2pNode::start(
        "node-a",
        &paths_a.device_key,
        id_a,
        users_a,
        terr_a,
        Some(store_a.clone()),
        Some(Arc::clone(&vault_a)),
        plugins_a,
        None,
        false,
    )
    .await
    .unwrap();
    let node_b = P2pNode::start(
        "node-b",
        &paths_b.device_key,
        id_b,
        users_b,
        terr_b.clone(),
        Some(store_b.clone()),
        Some(Arc::clone(&vault_b)),
        plugins_b.clone(),
        None,
        false,
    )
    .await
    .unwrap();

    terr_b
        .upsert_device(
            node_a.endpoint_id(),
            "node-a",
            Some(owner_user.user_id()),
            Some(node_a.endpoint_addr()),
        )
        .unwrap();
    attach_p2p_routing(&plugins_b, node_b.clone()).unwrap();

    let char_uuid = Uuid::now_v7();
    vault_a.write().unwrap().put_dek(char_uuid, 1, [0x88; 32]).unwrap();
    vault_b.write().unwrap().put_dek(char_uuid, 1, [0x88; 32]).unwrap();
    let sync_devices = BTreeSet::from([node_b.endpoint_id()]);
    let grants = BTreeMap::from([(
        node_a.endpoint_id(),
        BTreeSet::from([PeerScope::Capabilities, PeerScope::RpcTool]),
    )]);
    let claim = CharacterAuthClaim::sign_with_default_expiry(
        &owner_user,
        char_uuid,
        1,
        1,
        sync_devices.clone(),
        grants.clone(),
        ts,
    )
    .unwrap();
    let policy = CharacterPolicy {
        owner_user_id: owner_user.user_id(),
        sync_device_ids: sync_devices,
        territory_grants: grants,
        active_dek_version: 1,
        ..CharacterPolicy::default()
    };
    let policy_env = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        ts,
        "node-b",
        EventPayload::CharacterPolicyUpdated {
            policy,
            base_revision: 0,
            auth_claim: Some(claim),
        },
    )
    .unwrap();
    let tail_exp_id = Uuid::now_v7();
    let tail_created = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        ts + 1,
        "node-a",
        EventPayload::ExperienceCreated {
            category: animus_node::core::ExperienceCategory::Conversation,
            experience_id: tail_exp_id,
            title: Some("Tail Exp".into()),
            summary: None,
            kind: ExperienceKind::Direct {
                peer_user_id: owner_user.user_id(),
            },
            participants: BTreeSet::from([owner_user.user_id()]),
            tags: BTreeSet::new(),
        },
    )
    .unwrap();
    let tail_e1 = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        ts + 2,
        "node-a",
        EventPayload::InputRecorded {
            experience_id: tail_exp_id,
            origin: InputOrigin::UserClient,
            content: "first synced line".into(),
            speaker_user_id: Some(owner_user.user_id()),
        },
    )
    .unwrap();
    let tail_e2 = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        ts + 3,
        "node-a",
        EventPayload::InputRecorded {
            experience_id: tail_exp_id,
            origin: InputOrigin::UserClient,
            content: "unsynced provisional tail".into(),
            speaker_user_id: Some(owner_user.user_id()),
        },
    )
    .unwrap();
    store_a
        .append_local_batch(vec![
            policy_env.clone(),
            tail_created.clone(),
            tail_e1.clone(),
            tail_e2.clone(),
        ])
        .await
        .unwrap();
    store_b
        .append_local_batch(vec![policy_env, tail_created, tail_e1.clone()])
        .await
        .unwrap();

    let config = CharacterConfig::new_with_uuid(char_uuid, "Cloudra", "Be concise.", "gpt-5");
    register_memory_tools_for_uuid(
        &plugins_b,
        char_uuid,
        config.scope_key(),
        "node-b",
        store_b.clone(),
        Some(node_b.clone()),
        None,
    )
    .unwrap();
    let sandbox = JsSandbox::new(SandboxConfig::default());
    let llm = Arc::new(RemoteImageLlm {
        turn: AtomicUsize::new(0),
        expected_url,
    });

    let mut runtime_b = CharacterRuntime::load(
        config.clone(),
        "node-b",
        store_b.clone(),
        llm.clone(),
        plugins_b.clone(),
        sandbox.clone(),
    )
    .await
    .unwrap();

    let outcome = runtime_b
        .handle_user_input("Check remote_plot.png on node-a")
        .await
        .expect("p2p image read turn");
    assert_eq!(
        outcome.final_message.as_deref(),
        Some("Inspected remote_plot.png from node-a.")
    );
    drop(runtime_b);

    let opened = plugins_b
        .invoke_in_experience(
            "experience.open",
            json!({ "experience_id": tail_exp_id, "source_peer": "node-a" }),
            Some(config.scope_key()),
            Some(tail_exp_id),
        )
        .await
        .expect("experience.open pulls provisional tail over animus/rpc/2");
    assert_eq!(opened["events"][0]["content"], "first synced line");
    assert!(opened["events"][0].get("provisional").is_none());
    assert_eq!(opened["events"][1]["content"], "unsynced provisional tail");
    assert_eq!(opened["events"][1]["provisional"], true);

    let reloaded_b = CharacterRuntime::load(
        config,
        "node-b",
        store_b,
        llm,
        plugins_b,
        sandbox,
    )
    .await
    .unwrap();
    let degraded = reloaded_b
        .context()
        .unwrap()
        .items()
        .iter()
        .any(|item| {
            matches!(
                item,
                ContextItem::FunctionCallOutput {
                    output: FunctionCallOutputContent::Parts(parts),
                    ..
                } if parts.len() == 1
                    && matches!(
                        &parts[0],
                        InputContentPart::InputText { text }
                            if text.contains("[image_unavailable:")
                                && text.contains("remote_plot.png")
                                && text.contains("node-a")
                    )
            )
        });
    assert!(degraded, "reloading remote attachment must degrade gracefully");

    node_b.shutdown().await;
    node_a.shutdown().await;
}

#[tokio::test]
async fn rpc_tool_only_rejects_task_kill_and_plugins_reload_blocked_over_p2p() {
    let dir_alice = TempDir::new("t7-alice");
    let dir_work = TempDir::new("t7-work");
    let paths_alice = DataPaths::from_root(&dir_alice.path);
    let paths_work = DataPaths::from_root(&dir_work.path);
    let ws_work = dir_work.path.join("ws");
    fs::create_dir_all(&ws_work).unwrap();

    let (vault_alice, store_alice) = open_test_vault_and_store(&paths_alice, 0x77);
    let alice_user = vault_alice
        .read()
        .unwrap()
        .user_signing_key()
        .unwrap()
        .clone();
    let bob_user = HybridSigningKey::generate().unwrap();

    let id_alice = make_identity(&paths_alice.device_key, &alice_user, DeviceTrustTier::FullTerritory);
    let id_work = make_identity(&paths_work.device_key, &bob_user, DeviceTrustTier::FullTerritory);

    let ts = now_ms();
    let users_alice = TrustedUserStore::load_or_empty(paths_alice.root().join("users.json")).unwrap();
    users_alice
        .upsert_verified("bob", bob_user.verify_key().clone(), ts)
        .unwrap();
    let users_work = TrustedUserStore::load_or_empty(paths_work.root().join("users.json")).unwrap();
    users_work
        .upsert_verified("alice", alice_user.verify_key().clone(), ts)
        .unwrap();

    let terr_alice =
        TerritoryPolicyStore::load_or_empty(paths_alice.root().join("territory_policy.json")).unwrap();
    let terr_work =
        TerritoryPolicyStore::load_or_empty(paths_work.root().join("territory_policy.json")).unwrap();

    let plugins_work = PluginRegistry::new();
    plugins_work
        .register_plugin("work-demo", None, vec![Arc::new(EchoTool { tag: "work" })])
        .unwrap();
    register_coding_tools(&plugins_work, ws_work, paths_work.blobs_dir.clone(), None).unwrap();
    let guardrails = SecurityGuardrails::default_for_data_dir(
        Some(paths_work.root()),
        &[],
        None,
        false,
    );
    let plugin_mgr = PluginManager::new(paths_work.root(), plugins_work.clone(), guardrails);
    register_plugin_reload_tool(&plugins_work, plugin_mgr).unwrap();

    let node_alice = P2pNode::start(
        "alice-mac",
        &paths_alice.device_key,
        id_alice,
        users_alice,
        terr_alice,
        Some(store_alice),
        Some(Arc::clone(&vault_alice)),
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();
    let node_work = P2pNode::start(
        "bob-work",
        &paths_work.device_key,
        id_work,
        users_work,
        terr_work.clone(),
        None,
        None,
        plugins_work,
        None,
        false,
    )
    .await
    .unwrap();

    let char_uuid = Uuid::now_v7();
    let sync_devices = BTreeSet::from([node_alice.endpoint_id()]);

    // Phase 1: Both sides grant ONLY [Capabilities, RpcTool] (no RpcShell).
    terr_work
        .set_inbound_rule(
            alice_user.user_id(),
            None,
            CharacterTarget::AnyOfOwner,
            [PeerScope::Capabilities, PeerScope::RpcTool],
        )
        .unwrap();
    let claim_tool_only = CharacterAuthClaim::sign_with_default_expiry(
        &alice_user,
        char_uuid,
        1,
        1,
        sync_devices.clone(),
        BTreeMap::from([(
            node_work.endpoint_id(),
            BTreeSet::from([PeerScope::Capabilities, PeerScope::RpcTool]),
        )]),
        ts,
    )
    .unwrap();

    let echo_ok = node_alice
        .call_peer(
            node_work.endpoint_addr(),
            RpcRequest::InvokeTool {
                tool_name: "remote.echo".into(),
                arguments_json: r#"{"text":"hi"}"#.into(),
                character_uuid: char_uuid,
                auth_claim: Some(claim_tool_only.clone()),
            },
        )
        .await
        .unwrap();
    assert!(matches!(echo_ok, RpcResponse::ToolOutput { .. }), "got {echo_ok:?}");

    for tool_name in ["task.kill", "plugins.reload", "bash", "write", "edit"] {
        let resp = node_alice
            .call_peer(
                node_work.endpoint_addr(),
                RpcRequest::InvokeTool {
                    tool_name: tool_name.into(),
                    arguments_json: r#"{"task_id":"nonexistent"}"#.into(),
                    character_uuid: char_uuid,
                    auth_claim: Some(claim_tool_only.clone()),
                },
            )
            .await
            .unwrap();
        assert!(
            matches!(resp, RpcResponse::Error { ref code, .. } if code == "forbidden"),
            "RpcTool-only peer must reject `{tool_name}` with forbidden, got {resp:?}"
        );
    }

    // Phase 2: Grant RpcShell on both sides -> `task.kill` reaches tool execution (`tool_error`),
    // while `plugins.reload` remains blocked (`forbidden`) on the remote P2P control-plane guard.
    terr_work
        .set_inbound_rule(
            alice_user.user_id(),
            None,
            CharacterTarget::AnyOfOwner,
            [PeerScope::Capabilities, PeerScope::RpcTool, PeerScope::RpcShell],
        )
        .unwrap();
    let claim_with_shell = CharacterAuthClaim::sign_with_default_expiry(
        &alice_user,
        char_uuid,
        2,
        1,
        sync_devices,
        BTreeMap::from([(
            node_work.endpoint_id(),
            BTreeSet::from([PeerScope::Capabilities, PeerScope::RpcTool, PeerScope::RpcShell]),
        )]),
        ts + 10,
    )
    .unwrap();

    let reload_still_blocked = node_alice
        .call_peer(
            node_work.endpoint_addr(),
            RpcRequest::InvokeTool {
                tool_name: "plugins.reload".into(),
                arguments_json: "{}".into(),
                character_uuid: char_uuid,
                auth_claim: Some(claim_with_shell.clone()),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(reload_still_blocked, RpcResponse::Error { ref code, .. } if code == "forbidden"),
        "plugins.reload must always be forbidden over P2P even with RpcShell, got {reload_still_blocked:?}"
    );

    let task_kill_with_shell = node_alice
        .call_peer(
            node_work.endpoint_addr(),
            RpcRequest::InvokeTool {
                tool_name: "task.kill".into(),
                arguments_json: r#"{"task_id":"nonexistent"}"#.into(),
                character_uuid: char_uuid,
                auth_claim: Some(claim_with_shell),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(task_kill_with_shell, RpcResponse::Error { ref code, .. } if code == "tool_error"),
        "task.kill should pass RpcShell guard into tool invocation, got {task_kill_with_shell:?}"
    );

    node_work.shutdown().await;
    node_alice.shutdown().await;
}

#[tokio::test]
async fn territory_character_target_filters_list_characters_and_any_of_owner_enforces_ownership() {
    let dir_host = TempDir::new("t8-host");
    let dir_bob = TempDir::new("t8-bob");
    let dir_dave = TempDir::new("t8-dave");
    let paths_host = DataPaths::from_root(&dir_host.path);
    let paths_bob = DataPaths::from_root(&dir_bob.path);
    let paths_dave = DataPaths::from_root(&dir_dave.path);

    let (vault_host, store_host) = open_test_vault_and_store(&paths_host, 0x81);
    let alice_user = vault_host
        .read()
        .unwrap()
        .user_signing_key()
        .unwrap()
        .clone();
    let bob_user = HybridSigningKey::generate().unwrap();
    let dave_user = HybridSigningKey::generate().unwrap();

    let id_host = make_identity(&paths_host.device_key, &alice_user, DeviceTrustTier::FullTerritory);
    let id_bob = make_identity(&paths_bob.device_key, &bob_user, DeviceTrustTier::FullTerritory);
    let id_dave = make_identity(&paths_dave.device_key, &dave_user, DeviceTrustTier::FullTerritory);

    let ts = now_ms();
    let users_host = TrustedUserStore::load_or_empty(paths_host.root().join("users.json")).unwrap();
    users_host.upsert_verified("alice", alice_user.verify_key().clone(), ts).unwrap();
    users_host.upsert_verified("bob", bob_user.verify_key().clone(), ts).unwrap();
    users_host.upsert_verified("dave", dave_user.verify_key().clone(), ts).unwrap();

    let users_bob = TrustedUserStore::load_or_empty(paths_bob.root().join("users.json")).unwrap();
    users_bob.upsert_verified("alice", alice_user.verify_key().clone(), ts).unwrap();
    let users_dave = TrustedUserStore::load_or_empty(paths_dave.root().join("users.json")).unwrap();
    users_dave.upsert_verified("alice", alice_user.verify_key().clone(), ts).unwrap();

    let terr_host =
        TerritoryPolicyStore::load_or_empty(paths_host.root().join("territory_policy.json")).unwrap();
    let terr_bob =
        TerritoryPolicyStore::load_or_empty(paths_bob.root().join("territory_policy.json")).unwrap();
    let terr_dave =
        TerritoryPolicyStore::load_or_empty(paths_dave.root().join("territory_policy.json")).unwrap();

    let plugins_host = PluginRegistry::new();
    let node_host = P2pNode::start(
        "mac-host",
        &paths_host.device_key,
        id_host,
        users_host,
        terr_host.clone(),
        Some(store_host.clone()),
        Some(Arc::clone(&vault_host)),
        plugins_host.clone(),
        None,
        false,
    )
    .await
    .unwrap();
    let node_bob = P2pNode::start(
        "bob-client",
        &paths_bob.device_key,
        id_bob,
        users_bob,
        terr_bob,
        None,
        None,
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();
    let node_dave = P2pNode::start(
        "dave-client",
        &paths_dave.device_key,
        id_dave,
        users_dave,
        terr_dave,
        None,
        None,
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();

    let cfg_host = NodeConfig::default_for_root(dir_host.path.clone());
    let api_host = ApiState::new(paths_host, store_host.clone(), plugins_host, cfg_host)
        .with_llm_override(Arc::new(EchoLlm))
        .with_p2p(node_host.clone());

    let char_a = Uuid::now_v7();
    let char_b = Uuid::now_v7();
    let char_c = Uuid::now_v7();
    {
        let mut guard = vault_host.write().unwrap();
        guard.put_dek(char_a, 1, [0xa1; 32]).unwrap();
        guard.put_dek(char_b, 1, [0xb1; 32]).unwrap();
        guard.put_dek(char_c, 1, [0xc1; 32]).unwrap();
    }
    api_host
        .save_character(&CharacterConfig::new_with_uuid(char_a, "Alpha", "A", "mock-model"))
        .unwrap();
    api_host
        .save_character(&CharacterConfig::new_with_uuid(char_b, "Beta", "B", "mock-model"))
        .unwrap();
    api_host
        .save_character(&CharacterConfig::new_with_uuid(char_c, "Gamma", "C", "mock-model"))
        .unwrap();

    // Policy on char_a (owned by Alice): Bob is allowed in CharacterPolicy.
    // Policy on char_b (owned by Alice): BOTH Bob and Dave are allowed in CharacterPolicy!
    // Policy on char_c (owned by Dave): Dave owns it, Bob is allowed in CharacterPolicy.
    for (uuid, owner, directs) in [
        (char_a, alice_user.user_id(), BTreeSet::from([bob_user.user_id()])),
        (
            char_b,
            alice_user.user_id(),
            BTreeSet::from([bob_user.user_id(), dave_user.user_id()]),
        ),
        (char_c, dave_user.user_id(), BTreeSet::from([bob_user.user_id()])),
    ] {
        store_host
            .append_local(
                EventEnvelope::new(
                    Uuid::now_v7(),
                    uuid,
                    ts,
                    "mac-host",
                    EventPayload::CharacterPolicyUpdated {
                        policy: CharacterPolicy {
                            owner_user_id: owner,
                            direct_chat_users: directs,
                            sync_device_ids: BTreeSet::from([node_host.endpoint_id()]),
                            active_dek_version: 1,
                            ..CharacterPolicy::default()
                        },
                        base_revision: 0,
                        auth_claim: None,
                    },
                )
                .unwrap(),
            )
            .await
            .unwrap();
    }

    // Bob's territory rule is scoped STRICTLY to char_a.
    terr_host
        .set_inbound_rule(
            bob_user.user_id(),
            None,
            CharacterTarget::Character {
                character_uuid: char_a,
            },
            [PeerScope::ClientChat],
        )
        .unwrap();

    // Dave's territory rule is AnyOfOwner: MUST match char_c (owned by Dave) and NOT char_a / char_b (owned by Alice).
    terr_host
        .set_inbound_rule(
            dave_user.user_id(),
            None,
            CharacterTarget::AnyOfOwner,
            [PeerScope::ClientChat],
        )
        .unwrap();

    // 1. Bob sees ONLY char_a in list_characters (char_b and char_c filtered out by TerritoryPolicyStore).
    let bob_list = node_bob
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "list_characters".into(),
                payload_json: "{}".into(),
            },
        )
        .await
        .unwrap();
    let RpcResponse::ClientJson { body_json: bob_body } = bob_list else {
        panic!("expected ClientJson for bob list_characters, got {bob_list:?}");
    };
    let bob_parsed: Value = serde_json::from_str(&bob_body).unwrap();
    let bob_chars = bob_parsed["characters"].as_array().unwrap();
    assert_eq!(bob_chars.len(), 1, "bob should only see char_a: {bob_parsed}");
    assert_eq!(bob_chars[0]["character_uuid"], char_a.to_string());
    assert_eq!(bob_chars[0]["access_role"], "chat");
    assert_eq!(bob_chars[0]["can_manage"], false);

    // Bob cannot query or chat with char_b even though char_b's CharacterPolicy includes Bob.
    let bob_char_b = node_bob
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "get_active_stream".into(),
                payload_json: json!({ "character_uuid": char_b }).to_string(),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(bob_char_b, RpcResponse::Error { ref code, .. } if code == "forbidden"),
        "territory CharacterTarget::Character must block char_b for bob, got {bob_char_b:?}"
    );

    // 2. Dave's AnyOfOwner sees ONLY char_c (owned by Dave), NOT char_b (owned by Alice even though CharacterPolicy allows Dave).
    let dave_list = node_dave
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "list_characters".into(),
                payload_json: "{}".into(),
            },
        )
        .await
        .unwrap();
    let RpcResponse::ClientJson {
        body_json: dave_body,
    } = dave_list
    else {
        panic!("expected ClientJson for dave list_characters, got {dave_list:?}");
    };
    let dave_parsed: Value = serde_json::from_str(&dave_body).unwrap();
    let dave_chars = dave_parsed["characters"].as_array().unwrap();
    assert_eq!(dave_chars.len(), 1, "dave AnyOfOwner must only see own char_c: {dave_parsed}");
    assert_eq!(dave_chars[0]["character_uuid"], char_c.to_string());

    let dave_char_b = node_dave
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "get_active_stream".into(),
                payload_json: json!({ "character_uuid": char_b }).to_string(),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(dave_char_b, RpcResponse::Error { ref code, .. } if code == "forbidden"),
        "AnyOfOwner must deny Dave access to Alice-owned char_b, got {dave_char_b:?}"
    );

    node_dave.shutdown().await;
    node_bob.shutdown().await;
    node_host.shutdown().await;
}

#[tokio::test]
async fn create_character_bootstraps_dek_and_policy_and_resolves_custom_slug_without_legacy_uuid() {
    let dir_host = TempDir::new("t9-host");
    let dir_pc = TempDir::new("t9-pc");
    let dir_phone = TempDir::new("t9-phone");
    let dir_friend = TempDir::new("t9-friend");
    let paths_host = DataPaths::from_root(&dir_host.path);
    let paths_pc = DataPaths::from_root(&dir_pc.path);
    let paths_phone = DataPaths::from_root(&dir_phone.path);
    let paths_friend = DataPaths::from_root(&dir_friend.path);

    let (vault_host, store_host) = open_test_vault_and_store(&paths_host, 0x91);
    let owner_user = vault_host
        .read()
        .unwrap()
        .user_signing_key()
        .unwrap()
        .clone();
    let friend_user = HybridSigningKey::generate().unwrap();

    let id_host = make_identity(&paths_host.device_key, &owner_user, DeviceTrustTier::FullTerritory);
    let (vault_pc, store_pc) = open_test_vault_and_store(&paths_pc, 0x92);
    vault_pc.write().unwrap().clear_user_signing_key().unwrap();
    let id_pc = {
        let vault = vault_pc.read().unwrap();
        let device = load_or_create_secret_key(&paths_pc.device_key).unwrap().public().to_string();
        let delegation = DeviceDelegation::sign(
            &owner_user, device, vault.device_sig_key().verify_key().clone(),
            vault.device_kem_key().public_key(), DeviceTrustTier::FullTerritory,
            now_ms() - 1000, None,
        ).unwrap();
        P2pNodeIdentity::new(
            vault.device_sig_key().clone(), vault.device_kem_key().public_key(), delegation,
        ).unwrap()
    };
    let id_phone = make_identity(&paths_phone.device_key, &owner_user, DeviceTrustTier::StandardDevice);
    let id_friend = make_identity(&paths_friend.device_key, &friend_user, DeviceTrustTier::FullTerritory);

    let ts = now_ms();
    let users_host = TrustedUserStore::load_or_empty(paths_host.root().join("users.json")).unwrap();
    users_host.upsert_verified("owner", owner_user.verify_key().clone(), ts).unwrap();
    users_host.upsert_verified("friend", friend_user.verify_key().clone(), ts).unwrap();
    let users_pc = TrustedUserStore::load_or_empty(paths_pc.root().join("users.json")).unwrap();
    users_pc.upsert_verified("owner", owner_user.verify_key().clone(), ts).unwrap();
    let users_phone = TrustedUserStore::load_or_empty(paths_phone.root().join("users.json")).unwrap();
    users_phone.upsert_verified("owner", owner_user.verify_key().clone(), ts).unwrap();
    let users_friend = TrustedUserStore::load_or_empty(paths_friend.root().join("users.json")).unwrap();
    users_friend.upsert_verified("owner", owner_user.verify_key().clone(), ts).unwrap();

    let terr_host =
        TerritoryPolicyStore::load_or_empty(paths_host.root().join("territory_policy.json")).unwrap();
    terr_host
        .set_inbound_rule(
            owner_user.user_id(),
            None,
            CharacterTarget::AnyOfOwner,
            [PeerScope::Capabilities, PeerScope::ClientChat, PeerScope::ClientAdmin],
        )
        .unwrap();
    terr_host
        .set_inbound_rule(
            friend_user.user_id(),
            None,
            CharacterTarget::AnyCharacter,
            [PeerScope::Capabilities, PeerScope::ClientChat, PeerScope::ClientAdmin],
        )
        .unwrap();
    let terr_pc =
        TerritoryPolicyStore::load_or_empty(paths_pc.root().join("territory_policy.json")).unwrap();
    terr_pc
        .set_inbound_rule(
            owner_user.user_id(),
            None,
            CharacterTarget::AnyOfOwner,
            [PeerScope::Capabilities, PeerScope::RpcTool, PeerScope::ClientAdmin, PeerScope::ClientChat],
        )
        .unwrap();
    let terr_phone =
        TerritoryPolicyStore::load_or_empty(paths_phone.root().join("territory_policy.json")).unwrap();
    let terr_friend =
        TerritoryPolicyStore::load_or_empty(paths_friend.root().join("territory_policy.json")).unwrap();

    let plugins_host = PluginRegistry::new();
    let plugins_pc = PluginRegistry::new();
    plugins_pc
        .register_plugin("pc-echo", None, vec![Arc::new(EchoTool { tag: "pc" })])
        .unwrap();

    let node_host = P2pNode::start(
        "mac-host",
        &paths_host.device_key,
        id_host,
        users_host,
        terr_host.clone(),
        Some(store_host.clone()),
        Some(Arc::clone(&vault_host)),
        plugins_host.clone(),
        None,
        false,
    )
    .await
    .unwrap();
    let node_pc = P2pNode::start(
        "pc-full",
        &paths_pc.device_key,
        id_pc,
        users_pc,
        terr_pc,
        Some(store_pc.clone()),
        Some(vault_pc.clone()),
        plugins_pc.clone(),
        None,
        false,
    )
    .await
    .unwrap();
    let node_phone = P2pNode::start(
        "phone-std",
        &paths_phone.device_key,
        id_phone,
        users_phone,
        terr_phone,
        None,
        None,
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();
    let node_friend = P2pNode::start(
        "friend-full",
        &paths_friend.device_key,
        id_friend,
        users_friend,
        terr_friend,
        None,
        None,
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();

    terr_host
        .upsert_device(
            node_pc.endpoint_id(),
            "pc-full",
            Some(owner_user.user_id()),
            Some(node_pc.endpoint_addr()),
        )
        .unwrap();
    attach_p2p_routing(&plugins_host, node_host.clone()).unwrap();

    let cfg_host = NodeConfig::default_for_root(dir_host.path.clone());
    let _api_host = ApiState::new(paths_host, store_host.clone(), plugins_host.clone(), cfg_host)
        .with_llm_override(Arc::new(EchoLlm))
        .with_p2p(node_host.clone());

    let slug_uuid = Uuid::now_v7();
    let slug_id = "cloudra-dragon";

    // 1. StandardDevice and non-owner FullTerritory peer MUST fail closed on create_character.
    for (label, peer) in [("StandardDevice", &node_phone), ("non-owner FullTerritory", &node_friend)] {
        let denied = peer
            .call_peer(
                node_host.endpoint_addr(),
                RpcRequest::ClientCall {
                    action: "create_character".into(),
                    payload_json: json!({
                        "character_id": slug_id,
                        "character_uuid": slug_uuid,
                        "display_name": "Cloudra"
                    })
                    .to_string(),
                },
            )
            .await
            .unwrap();
        assert!(
            matches!(denied, RpcResponse::Error { ref code, .. } if code == "forbidden"),
            "{label} must be rejected on create_character, got {denied:?}"
        );
    }

    // 2. Owner FullTerritory creates custom-slug character -> DEK + initial policy bootstrapped immediately.
    let created = node_pc
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "create_character".into(),
                payload_json: json!({
                    "character_id": slug_id,
                    "character_uuid": slug_uuid,
                    "display_name": "Cloudra"
                })
                .to_string(),
            },
        )
        .await
        .unwrap();
    let RpcResponse::ClientJson {
        body_json: created_body,
    } = created
    else {
        panic!("expected ClientJson for create_character, got {created:?}");
    };
    let created_val: Value = serde_json::from_str(&created_body).unwrap();
    assert_eq!(created_val["character_uuid"], slug_uuid.to_string());
    assert_eq!(created_val["character_id"], slug_id);
    assert!(
        vault_host.read().unwrap().active_dek(slug_uuid).is_ok(),
        "create_character must provision initial CharacterDek"
    );

    // A blank, explicitly authorized device receives the slug and DEK, never user.key.
    use tower::ServiceExt;
    let pc = ApiState::new(
        paths_pc.clone(), store_pc, plugins_pc, NodeConfig::default_for_root(dir_pc.path.clone()),
    ).with_p2p(node_pc.clone());
    let router = animus_node::network::build_api_router(_api_host.clone());
    let install = || axum::http::Request::post(format!(
        "/api/v1/characters/{slug_id}/host/{}?authorize=true", node_pc.endpoint_id()
    )).body(axum::body::Body::empty()).unwrap();
    terr_host.upsert_device(
        node_phone.endpoint_id(), "phone", Some(owner_user.user_id()), Some(node_phone.endpoint_addr()),
    ).unwrap();
    let phone = axum::http::Request::post(format!(
        "/api/v1/characters/{slug_id}/host/{}?authorize=true", node_phone.endpoint_id()
    )).body(axum::body::Body::empty()).unwrap();
    assert!(!router.clone().oneshot(phone).await.unwrap().status().is_success());
    let response = router.clone().oneshot(install()).await.unwrap();
    assert!(response.status().is_success(), "{:?}",
        axum::body::to_bytes(response.into_body(), 8192).await.unwrap());
    assert_eq!(pc.load_character(slug_id).unwrap().resolved_uuid(), slug_uuid);
    assert!(vault_pc.read().unwrap().user_signing_key().is_none());
    assert!(vault_pc.read().unwrap().active_dek(slug_uuid).unwrap()
        == vault_host.read().unwrap().active_dek(slug_uuid).unwrap());
    let mut local = pc.load_character(slug_id).unwrap();
    assert_eq!(local.connection_id.as_deref(), Some("global"));
    // Following the global connection resolves the model on every read.
    // Pin a destination-specific connection before testing reinstall behavior.
    local.connection_id = Some("vps-local".into());
    local.model = "vps-local-model".into();
    pc.save_character(&local).unwrap();
    assert_eq!(pc.load_character(slug_id).unwrap().model, local.model);
    let retry = || async {
        let response = router.clone().oneshot(install()).await.unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 8192).await.unwrap();
        assert!(status.is_success(), "{status}: {body:?}");
        serde_json::from_slice::<Value>(&body).unwrap()
    };
    let before = retry().await;
    assert_eq!(before["installed"], slug_uuid.to_string());
    assert_eq!(before["policy_ready"], false);
    assert_eq!(before["cloud_configured"], false);
    assert_eq!(pc.load_character(slug_id).unwrap().connection_id, local.connection_id);
    assert_eq!(pc.load_character(slug_id).unwrap().model, local.model);

    // A name collision must not silently bind the other ledger to this UUID.
    let mut other = local.clone();
    other.character_uuid = Uuid::now_v7();
    pc.save_character(&other).unwrap();
    let collision = router.clone().oneshot(install()).await.unwrap();
    assert!(!collision.status().is_success());
    let body = axum::body::to_bytes(collision.into_body(), 8192).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("different UUID"));
    assert_eq!(pc.load_character(slug_id).unwrap().resolved_uuid(), other.character_uuid);
    pc.save_character(&local).unwrap();

    // Even for the same UUID, a conflicting key is never replaced.
    let (version, key) = vault_pc.read().unwrap().active_dek(slug_uuid).unwrap();
    let mut different = key;
    different[0] ^= 1;
    vault_pc.write().unwrap().put_dek(slug_uuid, version, different).unwrap();
    let conflict = router.clone().oneshot(install()).await.unwrap();
    assert!(!conflict.status().is_success());
    assert!(vault_pc.read().unwrap().get_dek(slug_uuid, version).unwrap() == different);
    vault_pc.write().unwrap().put_dek(slug_uuid, version, key).unwrap();

    let events = store_host.load_events(slug_uuid).await.unwrap();
    let authorized = animus_node::core::CoreState::fold(slug_uuid, &events);
    assert!(authorized.policy.sync_device_ids.contains("pc-full"));
    assert!(!authorized.policy.sync_device_ids.contains(&node_phone.endpoint_id()));
    assert_eq!(authorized.policy_revision, 2, "retry must not reissue a grant");

    // Switch a StandardDevice to the receiving node, not the source.
    let list_on_pc = || async {
        let reply = node_phone.call_peer(node_pc.endpoint_addr(), RpcRequest::ClientCall {
            action: "list_characters".into(),
            payload_json: "{}".into(),
        }).await.unwrap();
        let RpcResponse::ClientJson { body_json } = reply else {
            panic!("expected phone list on receiving node, got {reply:?}");
        };
        serde_json::from_str::<Value>(&body_json).unwrap()
    };
    assert_eq!(list_on_pc().await["characters"], json!([]));

    // Simulate the encrypted Priority pull. Config and DEKs alone grant no visibility.
    use animus_node::core::SyncChannel;
    use animus_node::storage::{EncryptedEventRecord, SyncBatch};
    let remote_events = store_host.list_pending(SyncChannel::Priority, 50).await.unwrap()
        .into_iter().enumerate().map(|(index, event)| {
            (index as u64 + 1, EncryptedEventRecord {
                header: event.header,
                payload_enc: event.payload_enc,
            })
        }).collect();
    pc.store.apply_sync_batch(SyncBatch {
        channel: SyncChannel::Priority,
        acked: vec![],
        conflicts: Default::default(),
        rejected_event_ids: vec![],
        remote_events,
        new_cursor: None,
    }).await.unwrap();
    assert_eq!(retry().await["policy_ready"], true);
    let visible = list_on_pc().await;
    assert_eq!(visible["characters"].as_array().unwrap().len(), 1);
    assert_eq!(visible["characters"][0]["character_uuid"], slug_uuid.to_string());

    // 3. Also visible on the source.
    let list_resp = node_pc
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "list_characters".into(),
                payload_json: "{}".into(),
            },
        )
        .await
        .unwrap();
    let RpcResponse::ClientJson {
        body_json: list_body,
    } = list_resp
    else {
        panic!("expected ClientJson for list_characters");
    };
    let list_val: Value = serde_json::from_str(&list_body).unwrap();
    let chars = list_val["characters"].as_array().unwrap();
    assert_eq!(chars.len(), 1);
    assert_eq!(chars[0]["character_uuid"], slug_uuid.to_string());
    assert_eq!(chars[0]["character_id"], slug_id);

    // 4. Immediately chat-capable via accept_mobile_chat using the custom slug `character_id` (not UUID).
    let mobile_ack = node_pc
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "accept_mobile_chat".into(),
                payload_json: json!({
                    "character_id": slug_id,
                    "request_id": Uuid::now_v7(),
                    "content": "hello custom slug"
                })
                .to_string(),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(mobile_ack, RpcResponse::ClientJson { .. }),
        "accept_mobile_chat with custom slug should immediately succeed, got {mobile_ack:?}"
    );

    // 5. P2pNode slug resolution succeeds for `cloudra-dragon` and fails closed for unknown slugs.
    assert_eq!(node_host.resolve_character_uuid(slug_id).unwrap(), slug_uuid);
    assert!(
        node_host
            .resolve_character_uuid("nonexistent-slug")
            .unwrap_err()
            .contains("forbidden")
    );

    // 6. Grant node_pc RpcTool on slug_uuid and invoke remote tool via IrohRemoteRouter with slug scope_key.
    let policy_with_pc_tool = CharacterPolicy {
        owner_user_id: owner_user.user_id(),
        sync_device_ids: BTreeSet::from([node_host.endpoint_id(), node_pc.endpoint_id()]),
        territory_grants: BTreeMap::from([(
            node_pc.endpoint_id(),
            BTreeSet::from([PeerScope::Capabilities, PeerScope::RpcTool]),
        )]),
        active_dek_version: 1,
        ..CharacterPolicy::default()
    };
    let claim_with_pc_tool = CharacterAuthClaim::sign_with_default_expiry(
        &owner_user,
        slug_uuid,
        3,
        1,
        policy_with_pc_tool.sync_device_ids.clone(),
        policy_with_pc_tool.territory_grants.clone(),
        ts + 10,
    )
    .unwrap();
    let policy_sig = owner_user.sign(&policy_update_signing_bytes(
        slug_uuid,
        2,
        &policy_with_pc_tool,
    ));
    let pol_res = node_pc
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "update_character_policy".into(),
                payload_json: json!({
                    "character_id": slug_id,
                    "base_revision": 2,
                    "policy": policy_with_pc_tool,
                    "auth_claim": claim_with_pc_tool,
                    "policy_signature": policy_sig,
                })
                .to_string(),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(pol_res, RpcResponse::ClientJson { .. }),
        "update_character_policy with slug failed: {pol_res:?}"
    );

    let remote_res = plugins_host
        .invoke(
            "remote.echo",
            json!({ "device": "pc-full", "text": "slug-route" }),
            Some(slug_id.into()),
        )
        .await
        .expect("IrohRemoteRouter must resolve custom slug to real character_uuid");
    assert_eq!(remote_res["echoed"], "pc:slug-route");

    node_friend.shutdown().await;
    node_phone.shutdown().await;
    node_pc.shutdown().await;
    node_host.shutdown().await;
}

#[tokio::test]
async fn update_participants_requires_monotonic_seq_and_fresh_root_signature() {
    let dir_host = TempDir::new("t10-host");
    let dir_pc = TempDir::new("t10-pc");
    let paths_host = DataPaths::from_root(&dir_host.path);
    let paths_pc = DataPaths::from_root(&dir_pc.path);

    let (vault_host, store_host) = open_test_vault_and_store(&paths_host, 0xa1);
    let owner_user = vault_host
        .read()
        .unwrap()
        .user_signing_key()
        .unwrap()
        .clone();

    let id_host = make_identity(&paths_host.device_key, &owner_user, DeviceTrustTier::FullTerritory);
    let id_pc = make_identity(&paths_pc.device_key, &owner_user, DeviceTrustTier::FullTerritory);

    let ts = now_ms();
    let users_host = TrustedUserStore::load_or_empty(paths_host.root().join("users.json")).unwrap();
    users_host.upsert_verified("owner", owner_user.verify_key().clone(), ts).unwrap();
    let users_pc = TrustedUserStore::load_or_empty(paths_pc.root().join("users.json")).unwrap();
    users_pc.upsert_verified("owner", owner_user.verify_key().clone(), ts).unwrap();

    let terr_host =
        TerritoryPolicyStore::load_or_empty(paths_host.root().join("territory_policy.json")).unwrap();
    terr_host
        .set_inbound_rule(
            owner_user.user_id(),
            None,
            CharacterTarget::AnyOfOwner,
            [PeerScope::ClientAdmin],
        )
        .unwrap();
    let terr_pc =
        TerritoryPolicyStore::load_or_empty(paths_pc.root().join("territory_policy.json")).unwrap();

    let plugins_host = PluginRegistry::new();
    let node_host = P2pNode::start(
        "mac-host",
        &paths_host.device_key,
        id_host,
        users_host,
        terr_host,
        Some(store_host.clone()),
        Some(Arc::clone(&vault_host)),
        plugins_host.clone(),
        None,
        false,
    )
    .await
    .unwrap();
    let node_pc = P2pNode::start(
        "pc-full",
        &paths_pc.device_key,
        id_pc,
        users_pc,
        terr_pc,
        None,
        None,
        PluginRegistry::new(),
        None,
        false,
    )
    .await
    .unwrap();

    let cfg_host = NodeConfig::default_for_root(dir_host.path.clone());
    let api_host = ApiState::new(paths_host, store_host.clone(), plugins_host, cfg_host)
        .with_p2p(node_host.clone());

    let char_uuid = Uuid::now_v7();
    let exp_group = Uuid::now_v7();
    vault_host.write().unwrap().put_dek(char_uuid, 1, [0xaa; 32]).unwrap();
    api_host
        .save_character(&CharacterConfig::new_with_uuid(
            char_uuid,
            "GroupOwner",
            "Group char",
            "mock-model",
        ))
        .unwrap();

    let initial_set = BTreeSet::from([owner_user.user_id(), "u1:bob".to_string()]);
    store_host
        .append_local_batch(vec![
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                ts,
                "mac-host",
                EventPayload::CharacterPolicyUpdated {
                    policy: CharacterPolicy {
                        owner_user_id: owner_user.user_id(),
                        group_members: BTreeMap::from([
                            ("u1:bob".into(), GroupAccessRole::Chat),
                            ("u1:charlie".into(), GroupAccessRole::Chat),
                        ]),
                        sync_device_ids: BTreeSet::from([node_host.endpoint_id()]),
                        active_dek_version: 1,
                        ..CharacterPolicy::default()
                    },
                    base_revision: 0,
                    auth_claim: None,
                },
            )
            .unwrap(),
            EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                ts + 1,
                "mac-host",
                EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: exp_group,
                    title: Some("Council".into()),
                    summary: None,
                    kind: ExperienceKind::Group,
                    participants: initial_set.clone(),
                    tags: BTreeSet::new(),
                },
            )
            .unwrap(),
        ])
        .await
        .unwrap();

    // 1. Add charlie at base_seq = 0 (initial_set -> with_charlie). Save payload for replay attempt.
    let with_charlie = BTreeSet::from([
        owner_user.user_id(),
        "u1:bob".to_string(),
        "u1:charlie".to_string(),
    ]);
    let expires_ok = Some(ts + 600_000);
    let sig_add_charlie = owner_user.sign(&participants_update_signing_bytes(
        char_uuid,
        exp_group,
        0,
        &initial_set,
        &with_charlie,
        ts,
        expires_ok,
    ));
    let add_charlie_payload = json!({
        "character_uuid": char_uuid,
        "experience_id": exp_group,
        "base_seq": 0,
        "issued_at": ts,
        "expires_at": expires_ok,
        "participants": with_charlie,
        "participants_signature": sig_add_charlie,
    });
    let res1 = node_pc
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "update_participants".into(),
                payload_json: add_charlie_payload.to_string(),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(res1, RpcResponse::ClientJson { ref body_json } if body_json.contains(r#""participants_seq":1"#)),
        "expected seq 1 update to succeed, got {res1:?}"
    );

    // 2. Remove charlie at base_seq = 1 (with_charlie -> initial_set).
    let sig_remove_charlie = owner_user.sign(&participants_update_signing_bytes(
        char_uuid,
        exp_group,
        1,
        &with_charlie,
        &initial_set,
        ts + 5,
        expires_ok,
    ));
    let res2 = node_pc
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "update_participants".into(),
                payload_json: json!({
                    "character_uuid": char_uuid,
                    "experience_id": exp_group,
                    "base_seq": 1,
                    "issued_at": ts + 5,
                    "expires_at": expires_ok,
                    "participants": initial_set,
                    "participants_signature": sig_remove_charlie,
                })
                .to_string(),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(res2, RpcResponse::ClientJson { ref body_json } if body_json.contains(r#""participants_seq":2"#)),
        "expected seq 2 update to succeed, got {res2:?}"
    );

    // 3. Replaying old `add_charlie_payload` (seq 0) MUST fail even though participants returned to `initial_set`.
    let replay_seq0 = node_pc
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "update_participants".into(),
                payload_json: add_charlie_payload.to_string(),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(replay_seq0, RpcResponse::Error { ref code, .. } if code == "forbidden"),
        "replaying old participants_signature (seq 0) must be forbidden, got {replay_seq0:?}"
    );

    // 4. Bumping `base_seq` to 2 with old seq-0 signature MUST fail signature verification.
    let mut bumped_payload = add_charlie_payload.clone();
    bumped_payload["base_seq"] = json!(2);
    let replay_bumped = node_pc
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "update_participants".into(),
                payload_json: bumped_payload.to_string(),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(replay_bumped, RpcResponse::Error { ref code, .. } if code == "forbidden"),
        "reusing seq-0 signature with bumped base_seq must fail, got {replay_bumped:?}"
    );

    // 5. Expired signature with valid base_seq = 2 MUST be rejected.
    let expired_ts = ts - 10_000;
    let sig_expired = owner_user.sign(&participants_update_signing_bytes(
        char_uuid,
        exp_group,
        2,
        &initial_set,
        &with_charlie,
        expired_ts - 60_000,
        Some(expired_ts),
    ));
    let expired_res = node_pc
        .call_peer(
            node_host.endpoint_addr(),
            RpcRequest::ClientCall {
                action: "update_participants".into(),
                payload_json: json!({
                    "character_uuid": char_uuid,
                    "experience_id": exp_group,
                    "base_seq": 2,
                    "issued_at": expired_ts - 60_000,
                    "expires_at": Some(expired_ts),
                    "participants": with_charlie,
                    "participants_signature": sig_expired,
                })
                .to_string(),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(expired_res, RpcResponse::Error { ref code, .. } if code == "forbidden"),
        "expired participants_signature must be forbidden, got {expired_res:?}"
    );

    // 6. Verify ledger still excludes removed `u1:charlie`.
    let events = store_host.load_events(char_uuid).await.unwrap();
    let folded = animus_node::core::CoreState::fold(char_uuid, &events);
    assert_eq!(folded.experiences[&exp_group].participants, initial_set);

    node_pc.shutdown().await;
    node_host.shutdown().await;
}

#[test]
fn phone_rpc_scope_checks() {
    for action in [
        "phone_list_chats",
        "phone_create_group",
        "phone_get_chat",
        "phone_send_message",
        "phone_upload_attachment",
        "phone_mark_read",
        "phone_set_policy",
        "phone_manage_group",
        "phone_list_approvals",
        "phone_resolve_approval",
        "phone_wait_updates",
        "phone_deliver_invite",
    ] {
        let request = RpcRequest::ClientCall {
            action: action.to_string(),
            payload_json: String::new(),
        };
        assert_eq!(
            request.required_scope(),
            PeerScope::ClientChat,
            "{action} must stay in ClientChat, not ClientAdmin"
        );
    }

    let dir = TempDir::new("phone-scope");
    let territory =
        TerritoryPolicyStore::load_or_empty(dir.path.join("territory_policy.json")).unwrap();
    territory
        .set_inbound_rule(
            "usr_phone",
            Some("dev_phone".into()),
            CharacterTarget::AnyCharacter,
            [PeerScope::ClientInbox],
        )
        .unwrap();
    assert!(
        phone_action_scope_allowed(
            &territory,
            "usr_phone",
            "dev_phone",
            "phone_wait_updates",
            PeerScope::ClientChat,
        ),
        "wait_updates is allowed through ClientInbox"
    );
    assert!(
        !phone_action_scope_allowed(
            &territory,
            "usr_phone",
            "dev_phone",
            "phone_list_chats",
            PeerScope::ClientChat,
        ),
        "other phone actions still require ClientChat"
    );

    territory
        .set_inbound_rule(
            "usr_phone",
            Some("dev_phone".into()),
            CharacterTarget::AnyCharacter,
            [PeerScope::ClientChat, PeerScope::ClientInbox],
        )
        .unwrap();
    assert!(phone_action_scope_allowed(
        &territory,
        "usr_phone",
        "dev_phone",
        "phone_list_chats",
        PeerScope::ClientChat,
    ));
    let can_attach = || phone_action_scope_allowed(
        &territory, "usr_phone", "dev_phone", "phone_upload_attachment", PeerScope::ClientChat,
    );
    assert!(!can_attach());
    territory.set_inbound_rule(
        "usr_phone", Some("dev_phone".into()), CharacterTarget::AnyCharacter,
        [PeerScope::ClientChat, PeerScope::FileReceive],
    ).unwrap();
    assert!(can_attach());
}

async fn terr_other_owner_plugin_check(caller: &P2pNode, target: &P2pNode) {
    let response = caller.call_peer(target.endpoint_addr(), RpcRequest::ClientCall {
        action: "plugin_center".into(), payload_json: "{}".into(),
    }).await.unwrap();
    assert!(matches!(response, RpcResponse::Error { ref code, .. } if code == "forbidden"), "{response:?}");
}

#[tokio::test]
async fn plugin_account_reconcile_reports_unknown_and_partial_results() {
    use animus_node::network::plugin_center::{SaveStatus, save_account};
    use animus_node::runtime::PluginPatch;
    use animus_node::runtime::plugin_loader::access::{
        Access, Account, Binding, Candidate, Grants, choose_route,
    };

    let dir_mac = TempDir::new("acct-mac");
    let dir_vps = TempDir::new("acct-vps");
    let dir_pc = TempDir::new("acct-pc");
    let paths_mac = DataPaths::from_root(&dir_mac.path);
    let paths_vps = DataPaths::from_root(&dir_vps.path);
    let paths_pc = DataPaths::from_root(&dir_pc.path);
    let (vault_mac, store_mac) = open_test_vault_and_store(&paths_mac, 0x61);
    let (_vault_vps, store_vps) = open_test_vault_and_store(&paths_vps, 0x62);
    let (_vault_pc, store_pc) = open_test_vault_and_store(&paths_pc, 0x63);
    let owner_user = vault_mac.read().unwrap().user_signing_key().unwrap().clone();

    let id_mac = make_identity(&paths_mac.device_key, &owner_user, DeviceTrustTier::FullTerritory);
    let id_vps = make_identity(&paths_vps.device_key, &owner_user, DeviceTrustTier::FullTerritory);
    let id_pc = make_identity(&paths_pc.device_key, &owner_user, DeviceTrustTier::FullTerritory);
    let ts = now_ms();
    let users_mac = TrustedUserStore::load_or_empty(paths_mac.root().join("users.json")).unwrap();
    users_mac.upsert_verified("owner", owner_user.verify_key().clone(), ts).unwrap();
    let users_vps = TrustedUserStore::load_or_empty(paths_vps.root().join("users.json")).unwrap();
    users_vps.upsert_verified("owner", owner_user.verify_key().clone(), ts).unwrap();
    let users_pc = TrustedUserStore::load_or_empty(paths_pc.root().join("users.json")).unwrap();
    users_pc.upsert_verified("owner", owner_user.verify_key().clone(), ts).unwrap();

    let terr_mac = TerritoryPolicyStore::load_or_empty(paths_mac.root().join("territory_policy.json")).unwrap();
    let terr_vps = TerritoryPolicyStore::load_or_empty(paths_vps.root().join("territory_policy.json")).unwrap();
    let terr_pc = TerritoryPolicyStore::load_or_empty(paths_pc.root().join("territory_policy.json")).unwrap();
    for territory in [&terr_mac, &terr_vps, &terr_pc] {
        territory.set_inbound_rule(
            owner_user.user_id(), None, CharacterTarget::AnyOfOwner,
            [PeerScope::Capabilities, PeerScope::ClientChat, PeerScope::ClientAdmin],
        ).unwrap();
    }

    let plugins_mac = PluginRegistry::new();
    let plugins_vps = PluginRegistry::new();
    let plugins_pc = PluginRegistry::new();
    let node_mac = P2pNode::start("mac", &paths_mac.device_key, id_mac, users_mac,
        terr_mac.clone(), None, None, plugins_mac.clone(), None, false).await.unwrap();
    let node_vps = P2pNode::start("vps", &paths_vps.device_key, id_vps, users_vps,
        terr_vps.clone(), None, None, plugins_vps.clone(), None, false).await.unwrap();
    let node_pc = P2pNode::start("pc", &paths_pc.device_key, id_pc, users_pc,
        terr_pc.clone(), None, None, plugins_pc.clone(), None, false).await.unwrap();

    let keys = vec![
        node_mac.endpoint_id().to_string(),
        node_vps.endpoint_id().to_string(),
        node_pc.endpoint_id().to_string(),
    ];
    for (territory, peer) in [
        (&terr_mac, &node_vps), (&terr_mac, &node_pc),
        (&terr_vps, &node_mac), (&terr_vps, &node_pc),
        (&terr_pc, &node_mac), (&terr_pc, &node_vps),
    ] {
        territory.upsert_device(
            peer.endpoint_id(),
            peer.device_id(),
            Some(owner_user.user_id()),
            Some(peer.endpoint_addr()),
        ).unwrap();
    }

    let api_mac = ApiState::new(paths_mac.clone(), store_mac, plugins_mac, NodeConfig::default_for_root(dir_mac.path.clone()))
        .with_p2p(node_mac.clone());
    let api_vps = ApiState::new(paths_vps.clone(), store_vps, plugins_vps, NodeConfig::default_for_root(dir_vps.path.clone()))
        .with_p2p(node_vps.clone());
    let api_pc = ApiState::new(paths_pc.clone(), store_pc, plugins_pc, NodeConfig::default_for_root(dir_pc.path.clone()))
        .with_p2p(node_pc.clone());

    for api in [&api_mac, &api_vps, &api_pc] {
        let dir = api.plugin_manager.plugins_dir().join("sample");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("manifest.json"), json!({
            "schema_version": 1, "id": "sample", "name": "Sample", "version": "0.1.0",
            "description": "Sample", "scope": "node", "kind": "js", "entry": "index.js",
            "capabilities": [{"name": "sample.send", "signature": "{} -> bool", "description": "send", "export": "send"}],
            "tool_permissions": {"send": "send"}
        }).to_string()).unwrap();
        fs::write(dir.join("index.js"), "module.exports = { send: async () => true };").unwrap();
        api.plugin_manager.reload_all().await;
    }

    let actor = Uuid::now_v7();
    let grants = Grants(BTreeMap::from([(actor, BTreeSet::from(["send".to_string()]))]));
    let account = Account {
        id: "acct".into(), label: "Sample".into(),
        devices: keys.iter().cloned().collect(), grants: grants.clone(),
    };
    let access = Access {
        accounts: vec![Binding { account: account.clone(), local_account_id: "acct".into(), enabled: true }],
        device_grants: Default::default(),
    };
    let mut expected = BTreeMap::new();
    for (key, api) in [(&keys[0], &api_mac), (&keys[1], &api_vps), (&keys[2], &api_pc)] {
        let record = api.plugin_manager.patch_plugin("sample", PluginPatch {
            access: Some(access.clone()), ..Default::default()
        }).await.unwrap();
        expected.insert(key.clone(), record.revision);
    }
    let revision_of = |api: &ApiState| {
        api.plugin_manager.list_plugins().into_iter().find(|p| p.id == "sample").unwrap().revision
    };
    let before = (revision_of(&api_mac), revision_of(&api_vps), revision_of(&api_pc));

    // PC cannot be reached: its inbound management rule is temporarily removed.
    terr_pc.set_inbound_rule(owner_user.user_id(), None, CharacterTarget::AnyOfOwner,
        Vec::<PeerScope>::new()).unwrap();
    let next = Account { grants: Grants::default(), ..account.clone() };
    let statuses = save_account(&api_mac, "sample", next.clone(), &expected).await.unwrap();
    let unknown: Vec<&String> = statuses.iter().filter(|(_, s)| **s == SaveStatus::Unknown).map(|(k, _)| k).collect();
    assert_eq!(unknown, [&keys[2]], "{statuses:?}");
    let writes_when_member_offline =
        (revision_of(&api_mac) != before.0) as usize
            + (revision_of(&api_vps) != before.1) as usize
            + (revision_of(&api_pc) != before.2) as usize;
    assert_eq!(writes_when_member_offline, 0);

    // Reconnect only reads the real state: no queued write is applied.
    terr_pc.set_inbound_rule(owner_user.user_id(), None, CharacterTarget::AnyOfOwner,
        [PeerScope::Capabilities, PeerScope::ClientChat, PeerScope::ClientAdmin]).unwrap();
    let _ = animus_node::network::plugin_center::list_devices(&api_mac).await;
    let reconnect_writes =
        (revision_of(&api_mac) != before.0) as usize
            + (revision_of(&api_vps) != before.1) as usize
            + (revision_of(&api_pc) != before.2) as usize;
    assert_eq!(reconnect_writes, 0);

    // All members online and at the expected revision: every device is saved.
    let unified = Account {
        grants: Grants(BTreeMap::from([(actor, BTreeSet::from(["read".to_string()]))])),
        ..account.clone()
    };
    let statuses = save_account(&api_mac, "sample", unified, &expected).await.unwrap();
    assert!(statuses.values().all(|s| *s == SaveStatus::Saved), "{statuses:?}");
    for (key, api) in [(&keys[0], &api_mac), (&keys[1], &api_vps), (&keys[2], &api_pc)] {
        let record = api.plugin_manager.list_plugins().into_iter().find(|p| p.id == "sample").unwrap();
        let binding = record.access.as_ref().unwrap().accounts.first().unwrap();
        assert!(binding.account.grants.allows(actor, "read"));
        expected.insert(key.clone(), record.revision);
    }

    // The VPS write fails after the precondition check: Mac and PC save, VPS is rejected.
    let vps_state = api_vps.paths.root().join("plugins.json");
    fs::rename(&vps_state, vps_state.with_extension("bak")).unwrap();
    fs::create_dir(&vps_state).unwrap();
    let revoked = Account { grants: Grants::default(), ..account.clone() };
    let statuses = save_account(&api_mac, "sample", revoked, &expected).await.unwrap();
    assert_eq!(statuses[&keys[0]], SaveStatus::Saved, "{statuses:?}");
    assert_eq!(statuses[&keys[2]], SaveStatus::Saved, "{statuses:?}");
    assert_eq!(statuses[&keys[1]], SaveStatus::Rejected, "{statuses:?}");
    let vps_record = api_vps.plugin_manager.list_plugins().into_iter().find(|p| p.id == "sample").unwrap();
    assert!(vps_record.access.as_ref().unwrap().accounts[0].account.grants.allows(actor, "read"));
    let mac_record = api_mac.plugin_manager.list_plugins().into_iter().find(|p| p.id == "sample").unwrap();
    assert!(!mac_record.access.as_ref().unwrap().accounts[0].account.grants.allows(actor, "read"));
    let rows = vec![
        Candidate { device: keys[0].clone(), label: "mac".into(), account: Some("acct".into()),
            alias: Some("acct".into()), local: true, ready: true, allowed: false, capable: true,
            operations: Default::default() },
        Candidate { device: keys[1].clone(), label: "vps".into(), account: Some("acct".into()),
            alias: Some("acct".into()), local: false, ready: true, allowed: true, capable: true,
            operations: Default::default() },
    ];
    let disputed_send_allowed = choose_route(
        &animus_node::runtime::plugin_loader::access::CallScope {
            actor, account: Some("acct".into()), operation: "read".into(),
        },
        Some(&keys[0]),
        &rows,
    ).is_ok();
    assert!(!disputed_send_allowed);
    let _ = (node_mac, node_vps, node_pc);
}

#[tokio::test]
async fn plugin_route_summary_is_same_owner_only_and_filters_candidates() {
    let dir_mac = TempDir::new("route-mac");
    let dir_vps = TempDir::new("route-vps");
    let dir_phone = TempDir::new("route-phone");
    let dir_friend = TempDir::new("route-friend");
    let paths_mac = DataPaths::from_root(&dir_mac.path);
    let paths_vps = DataPaths::from_root(&dir_vps.path);
    let paths_phone = DataPaths::from_root(&dir_phone.path);
    let paths_friend = DataPaths::from_root(&dir_friend.path);
    let (vault_mac, store_mac) = open_test_vault_and_store(&paths_mac, 0x71);
    paths_vps.ensure_dirs().unwrap();
    paths_phone.ensure_dirs().unwrap();
    paths_friend.ensure_dirs().unwrap();
    let owner_user = vault_mac.read().unwrap().user_signing_key().unwrap().clone();
    let friend_user = HybridSigningKey::generate().unwrap();
    let id_mac = make_identity(&paths_mac.device_key, &owner_user, DeviceTrustTier::FullTerritory);
    let id_vps = make_identity(&paths_vps.device_key, &owner_user, DeviceTrustTier::FullTerritory);
    let id_phone = make_identity(&paths_phone.device_key, &owner_user, DeviceTrustTier::StandardDevice);
    let id_friend = make_identity(&paths_friend.device_key, &friend_user, DeviceTrustTier::FullTerritory);
    let ts = now_ms();
    let users_mac = TrustedUserStore::load_or_empty(paths_mac.root().join("users.json")).unwrap();
    users_mac.upsert_verified("owner", owner_user.verify_key().clone(), ts).unwrap();
    users_mac.upsert_verified("friend", friend_user.verify_key().clone(), ts).unwrap();
    let users_vps = TrustedUserStore::load_or_empty(paths_vps.root().join("users.json")).unwrap();
    users_vps.upsert_verified("owner", owner_user.verify_key().clone(), ts).unwrap();
    let users_phone = TrustedUserStore::load_or_empty(paths_phone.root().join("users.json")).unwrap();
    users_phone.upsert_verified("owner", owner_user.verify_key().clone(), ts).unwrap();
    let users_friend = TrustedUserStore::load_or_empty(paths_friend.root().join("users.json")).unwrap();
    users_friend.upsert_verified("owner", owner_user.verify_key().clone(), ts).unwrap();

    let terr_mac = TerritoryPolicyStore::load_or_empty(paths_mac.root().join("territory_policy.json")).unwrap();
    terr_mac.set_inbound_rule(
        owner_user.user_id(), None, CharacterTarget::AnyOfOwner, [PeerScope::ClientAdmin],
    ).unwrap();
    terr_mac.set_inbound_rule(
        friend_user.user_id(), None, CharacterTarget::AnyCharacter, [PeerScope::ClientAdmin],
    ).unwrap();
    let terr_vps = TerritoryPolicyStore::load_or_empty(paths_vps.root().join("territory_policy.json")).unwrap();
    let terr_phone = TerritoryPolicyStore::load_or_empty(paths_phone.root().join("territory_policy.json")).unwrap();
    let terr_friend = TerritoryPolicyStore::load_or_empty(paths_friend.root().join("territory_policy.json")).unwrap();

    let plugins_mac = PluginRegistry::new();
    let node_mac = P2pNode::start("mac", &paths_mac.device_key, id_mac, users_mac,
        terr_mac.clone(), None, None, plugins_mac.clone(), None, false).await.unwrap();
    let node_vps = P2pNode::start("vps", &paths_vps.device_key, id_vps, users_vps,
        terr_vps, None, None, PluginRegistry::new(), None, false).await.unwrap();
    let node_phone = P2pNode::start("phone", &paths_phone.device_key, id_phone, users_phone,
        terr_phone, None, None, PluginRegistry::new(), None, false).await.unwrap();
    let node_friend = P2pNode::start("friend", &paths_friend.device_key, id_friend, users_friend,
        terr_friend, None, None, PluginRegistry::new(), None, false).await.unwrap();

    let api_mac = ApiState::new(
        paths_mac.clone(), store_mac, plugins_mac,
        NodeConfig::default_for_root(dir_mac.path.clone()),
    ).with_p2p(node_mac.clone());
    let source = api_mac.plugin_manager.plugins_dir().join("sample");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("manifest.json"), json!({
        "id": "sample", "name": "Sample", "kind": "command",
        "command": ["python3", "echo.py"],
        "capabilities": [{"name": "sample.send"}],
        "tool_permissions": {"send": "send"}
    }).to_string()).unwrap();
    fs::write(source.join("echo.py"), "import json, sys\nprint(json.dumps(json.load(sys.stdin)['args']))\n").unwrap();
    api_mac.plugin_manager.reload_all().await;
    let actor = Uuid::now_v7();
    api_mac.plugin_manager.patch_plugin("sample", serde_json::from_value(json!({
        "expected_revision": 0,
        "permissions": {"send": true},
        "access": {"accounts": [], "device_grants": {actor.to_string(): ["send"]}}
    })).unwrap()).await.unwrap();

    let route_request = |character: Uuid| RpcRequest::ClientCall {
        action: "plugin_route".into(),
        payload_json: json!({"character_uuid": character, "tool_name": "sample.send"}).to_string(),
    };
    let response = node_vps.call_peer(node_mac.endpoint_addr(), route_request(actor)).await.unwrap();
    let RpcResponse::ClientJson { body_json } = response else { panic!("route denied: {response:?}") };
    let rows: Vec<Value> = serde_json::from_str(&body_json).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["device"], node_mac.endpoint_id());
    assert_eq!(rows[0]["allowed"], true);
    assert_eq!(rows[0]["capable"], true);

    // An ungranted character learns no granted candidate.
    let stranger = Uuid::now_v7();
    let response = node_vps.call_peer(node_mac.endpoint_addr(), route_request(stranger)).await.unwrap();
    let RpcResponse::ClientJson { body_json } = response else { panic!("summary should still answer") };
    let rows: Vec<Value> = serde_json::from_str(&body_json).unwrap();
    assert!(rows.iter().all(|row| row["allowed"] == false), "{rows:?}");

    // Other owners and non-full-tier devices cannot query the summary.
    let denied = node_friend.call_peer(node_mac.endpoint_addr(), route_request(actor)).await.unwrap();
    assert!(matches!(denied, RpcResponse::Error { ref code, .. } if code == "forbidden"), "{denied:?}");
    let denied = node_phone.call_peer(node_mac.endpoint_addr(), route_request(actor)).await.unwrap();
    assert!(matches!(denied, RpcResponse::Error { ref code, .. } if code == "forbidden"), "{denied:?}");
    let _ = (node_mac, node_vps, node_phone, node_friend);
}

#[cfg(unix)]
#[tokio::test]
async fn android_upload_stream_resumes_and_replays_receipt() {
    use animus_iroh::{BridgeIdentityStore, upload::upload_file};
    use animus_node::runtime::{P2pRelayMode, P2pSettings};
    let dir = TempDir::new("upload-host");
    let phone_dir = TempDir::new("upload-android");
    let paths = DataPaths::from_root(&dir.path);
    let (vault, store) = open_test_vault_and_store(&paths, 0x63);
    let owner = vault.read().unwrap().user_signing_key().unwrap().clone();
    let id = make_identity(&paths.device_key, &owner, DeviceTrustTier::FullTerritory);
    let users = TrustedUserStore::load_or_empty(paths.root().join("users.json")).unwrap();
    users
        .upsert_verified("owner", owner.verify_key().clone(), now_ms())
        .unwrap();
    let territory =
        TerritoryPolicyStore::load_or_empty(paths.root().join("territory.json")).unwrap();
    territory
        .set_inbound_rule(
            owner.user_id(),
            None,
            CharacterTarget::AnyOfOwner,
            [PeerScope::ClientChat],
        )
        .unwrap();
    let port = std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let host = P2pNode::start_with_settings(
        "host",
        &paths.device_key,
        id,
        users,
        territory.clone(),
        Some(store.clone()),
        Some(vault.clone()),
        PluginRegistry::new(),
        None,
        &P2pSettings {
            udp_port: Some(port),
            relay_mode: P2pRelayMode::Disabled,
            relay_url: None,
        },
    )
    .await
    .unwrap();
    let api = ApiState::new(
        paths,
        store.clone(),
        PluginRegistry::new(),
        NodeConfig::default_for_root(dir.path.clone()),
    )
    .with_llm_override(Arc::new(EchoLlm))
    .with_p2p(host.clone());
    let (character, _) = setup_echo_character(
        &api, &host, &store, &vault, &owner, now_ms(),
    ).await;
    let addr = iroh::EndpointAddr::new(host.endpoint_addr().id)
        .with_ip_addr(([127, 0, 0, 1], port).into());
    let mut phone = BridgeIdentityStore::load_or_create(&phone_dir.path).unwrap();
    let device = phone.device_identity();
    let delegation = DeviceDelegation::sign(
        &owner,
        device.device_id,
        device.device_sig_pk,
        device.device_kem_pk,
        DeviceTrustTier::StandardDevice,
        now_ms() - 1000,
        Some(now_ms() + 86400000),
    )
    .unwrap();
    phone
        .upsert_trusted_user("owner", owner.verify_key().clone(), true, now_ms())
        .unwrap();
    phone
        .import_device_delegation(delegation, now_ms())
        .unwrap();
    #[derive(Debug)]
    struct CountConnections(Arc<AtomicUsize>);
    impl iroh::endpoint::EndpointHooks for CountConnections {
        async fn after_handshake<'a>(&'a self, _: &'a iroh::endpoint::Connection)
            -> iroh::endpoint::AfterHandshakeOutcome {
            self.0.fetch_add(1, Ordering::SeqCst);
            iroh::endpoint::AfterHandshakeOutcome::Accept
        }
    }
    let count = Arc::new(AtomicUsize::new(0));
    let ep = Endpoint::builder(presets::Minimal)
        .hooks(CountConnections(count.clone()))
        .secret_key(phone.iroh_secret_key().clone())
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap();
    let file = phone_dir.path.join("photo");
    let data = (0..8 * 1024 * 1024 + 7)
        .map(|i| (i % 251) as u8)
        .collect::<Vec<_>>();
    fs::write(&file, &data).unwrap();
    let open = || fs::File::open(&file).unwrap();
    let meta = json!({"name":"photo.jpg","chat":true,"transfer_id":Uuid::new_v4(),"mime_type":"image/jpeg"});
    let err = upload_file(&ep, &phone, addr.clone(), open(), meta.clone(), |_, _| true)
        .await
        .unwrap_err();
    assert!(err.contains("file_receive"), "{err}");
    territory
        .set_inbound_rule(
            owner.user_id(),
            None,
            CharacterTarget::AnyOfOwner,
            [PeerScope::ClientChat, PeerScope::FileReceive],
        )
        .unwrap();
    // Cancel one upload while a second file and a chat use sibling streams.
    let mut events = Vec::new();
    let second = json!({"name":"second.jpg","chat":false,"transfer_id":Uuid::new_v4()});
    let (cancelled, chat, sibling) = tokio::join!(
        upload_file(&ep, &phone, addr.clone(), open(), meta.clone(), |sent, _| sent == 0),
        animus_iroh::stream_chat_v2_over_endpoint(
            &ep, &phone, addr.clone(), character, None, "hello", Some(Uuid::now_v7()),
            |event| events.push(event),
        ),
        upload_file(&ep, &phone, addr.clone(), open(), second, |_, _| true),
    );
    assert_eq!(cancelled.unwrap_err(), "Cancelled");
    chat.unwrap();
    assert!(events.iter().any(|v| v["final_message"] == "reply from host"), "{events:?}");
    assert_eq!(sibling.unwrap()["next"], data.len());
    let inbox = store.files().await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].name, "second.jpg");
    store.delete_file(inbox[0].id).await.unwrap();
    let mut offsets = vec![];
    let result = upload_file(
        &ep,
        &phone,
        addr.clone(),
        open(),
        meta.clone(),
        |sent, _| {
            offsets.push(sent);
            true
        },
    )
    .await
    .unwrap();
    assert!(offsets[0] >= 512 * 1024, "expected a durable resume cursor: {offsets:?}");
    assert_eq!(
        fs::read(result["attachment"]["path"].as_str().unwrap()).unwrap(),
        data
    );
    let replay = upload_file(&ep, &phone, addr.clone(), open(), meta, |sent, total| {
        assert!(sent == 0 || sent == total);
        true
    })
    .await
    .unwrap();
    assert_eq!(replay, result);
    assert!(store.files().await.unwrap().is_empty());
    fs::write(&file, []).unwrap();
    let empty = json!({"name":"empty.bin","chat":false,"transfer_id":Uuid::new_v4()});
    upload_file(&ep, &phone, addr, open(), empty, |_, _| true)
        .await
        .unwrap();
    assert_eq!(store.files().await.unwrap()[0].size, 0);
    assert_eq!(count.load(Ordering::SeqCst), 1, "expected one QUIC connection");
    ep.close().await;
    host.shutdown().await;
}
