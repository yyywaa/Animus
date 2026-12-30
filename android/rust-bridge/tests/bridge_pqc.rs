use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use animus_crypto::{
    DeviceDelegation, DeviceTrustTier, HybridSigningKey, PqAkeServer, compute_user_id,
};
use animus_iroh::{
    ANIMUS_RPC_ALPN, AndroidBridgeIdentity, BridgeIdentityStore, ServerHandshakeMessage,
    read_frame, write_frame,
};
use iroh::{Endpoint, RelayMode, endpoint::presets};
use serde_json::{Value, json};
use uuid::Uuid;

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Self {
        let p = std::env::temp_dir().join(format!("animus-bridge-{prefix}-{}", Uuid::now_v7()));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn device_identity_generates_and_persists_all_three_keys() {
    let dir = TempDir::new("id-persist");
    let store1 = BridgeIdentityStore::load_or_create(&dir.0).unwrap();
    let id1: AndroidBridgeIdentity = store1.device_identity();
    assert!(!id1.device_id.is_empty());
    assert!(dir.0.join("device.key").is_file());
    assert!(dir.0.join("device_sig.key").is_file());
    assert!(dir.0.join("device_kem.key").is_file());

    let store2 = BridgeIdentityStore::load_or_create(&dir.0).unwrap();
    let id2 = store2.device_identity();
    assert_eq!(id1.device_id, id2.device_id);
    assert_eq!(id1.device_sig_pk, id2.device_sig_pk);
    assert_eq!(id1.device_kem_pk, id2.device_kem_pk);
}

#[test]
fn import_standard_device_delegation_verifies_signature_and_rejects_mismatched_device() {
    let dir = TempDir::new("delegation");
    let mut store = BridgeIdentityStore::load_or_create(&dir.0).unwrap();
    let dev = store.device_identity();

    let owner_sk = HybridSigningKey::generate().unwrap();
    let owner_pk = owner_sk.verify_key().clone();
    let owner_uid = compute_user_id(&owner_pk);
    store
        .upsert_trusted_user("Owner", owner_pk.clone(), true, now_ms())
        .unwrap();

    // Mismatched device_id must be rejected.
    let wrong_del = DeviceDelegation::sign(
        &owner_sk,
        "other-phone-id",
        dev.device_sig_pk.clone(),
        dev.device_kem_pk.clone(),
        DeviceTrustTier::StandardDevice,
        now_ms(),
        Some(now_ms() + 86_400_000),
    )
    .unwrap();
    assert!(
        store
            .import_device_delegation(wrong_del, now_ms())
            .is_err(),
        "delegation bound to another device_id must fail"
    );

    // Matching StandardDevice delegation must succeed and persist.
    let valid_del = DeviceDelegation::sign(
        &owner_sk,
        &dev.device_id,
        dev.device_sig_pk.clone(),
        dev.device_kem_pk.clone(),
        DeviceTrustTier::StandardDevice,
        now_ms(),
        Some(now_ms() + 86_400_000),
    )
    .unwrap();
    store
        .import_device_delegation(valid_del.clone(), now_ms())
        .unwrap();
    assert_eq!(
        store.delegation().unwrap().user_id,
        owner_uid
    );
    assert_eq!(
        store.delegation().unwrap().tier,
        DeviceTrustTier::StandardDevice
    );

    // Reopening from disk preserves the imported delegation and trusted user.
    let reopened = BridgeIdentityStore::load_or_create(&dir.0).unwrap();
    assert_eq!(reopened.delegation().unwrap().user_id, owner_uid);
    assert!(reopened.lookup_verified_user(&owner_uid).is_some());
}

#[tokio::test]
async fn bridge_connects_over_animus_rpc_2_with_3_msg_pq_ake_and_streams_chat() {
    let phone_dir = TempDir::new("phone");
    let mut phone_store = BridgeIdentityStore::load_or_create(&phone_dir.0).unwrap();
    let phone_dev = phone_store.device_identity();

    let host_dir = TempDir::new("host");
    let host_store = BridgeIdentityStore::load_or_create(&host_dir.0).unwrap();
    let host_dev = host_store.device_identity();

    let owner_sk = HybridSigningKey::generate().unwrap();
    let owner_pk = owner_sk.verify_key().clone();
    let owner_uid = owner_sk.user_id();

    let phone_del = DeviceDelegation::sign(
        &owner_sk,
        &phone_dev.device_id,
        phone_dev.device_sig_pk.clone(),
        phone_dev.device_kem_pk.clone(),
        DeviceTrustTier::StandardDevice,
        now_ms(),
        Some(now_ms() + 86_400_000),
    )
    .unwrap();
    let host_del = DeviceDelegation::sign(
        &owner_sk,
        &host_dev.device_id,
        host_dev.device_sig_pk.clone(),
        host_dev.device_kem_pk.clone(),
        DeviceTrustTier::FullTerritory,
        now_ms(),
        Some(now_ms() + 86_400_000),
    )
    .unwrap();

    phone_store
        .upsert_trusted_user("Owner", owner_pk.clone(), true, now_ms())
        .unwrap();
    phone_store
        .import_device_delegation(phone_del, now_ms())
        .unwrap();

    // Start a real local Iroh endpoint speaking animus/rpc/2 + 3-msg PQ-AKE.
    let host_ep = Endpoint::builder(presets::N0)
        .relay_mode(RelayMode::Disabled)
        .secret_key(host_store.iroh_secret_key().clone())
        .alpns(vec![ANIMUS_RPC_ALPN.to_vec()])
        .bind()
        .await
        .unwrap();
    let port = host_ep.bound_sockets().into_iter().find(|a| a.is_ipv4()).unwrap().port();
    let host_addr = iroh::EndpointAddr::new(host_ep.id()).with_ip_addr(([127, 0, 0, 1], port).into());
    let char_uuid = Uuid::now_v7();
    let exp_id = Uuid::now_v7();
    let owner_pk_srv = owner_pk.clone();
    let owner_uid_srv = owner_uid.clone();
    let host_sig_sk = host_store.device_sig_key().clone();

    let server_task = tokio::spawn(async move {
        let incoming = host_ep.accept().await.unwrap();
        let conn = incoming.await.unwrap();
        let remote_id = conn.remote_id().to_string();
        // Only one accept: a second connection cannot satisfy this test.
        for step in 0..3 {
            let (mut send, mut recv) = conn.accept_bi().await.unwrap();

            let ch_bytes = read_frame(&mut recv, 1024 * 1024).await.unwrap();
            let ch: animus_crypto::ClientHello = serde_json::from_slice(&ch_bytes).unwrap();
            let (srv, sh) = PqAkeServer::respond(
                host_del.clone(),
                &host_sig_sk,
                &remote_id,
                &ch,
                now_ms(),
                |uid| (uid == owner_uid_srv).then(|| owner_pk_srv.clone()),
            )
            .unwrap();
            let mut hello = serde_json::to_value(ServerHandshakeMessage::ServerHello(sh)).unwrap();
            hello["multiplex"] = json!(true);
            let sh_bytes = serde_json::to_vec(&hello).unwrap();
            write_frame(&mut send, &sh_bytes).await.unwrap();

            let cf_bytes = read_frame(&mut recv, 1024 * 1024).await.unwrap();
            let cf: animus_crypto::ClientFinish = serde_json::from_slice(&cf_bytes).unwrap();
            let (cipher, _peer) = srv.complete(&cf).unwrap();
            let (mut send_c, mut recv_c) = cipher.split();

            let req_ct = read_frame(&mut recv, 1024 * 1024).await.unwrap();
            let req_pt = recv_c.decrypt_frame(&req_ct).unwrap();
            let req_val: Value = serde_json::from_slice(&req_pt).unwrap();
            if step == 0 {
                assert_eq!(req_val["action"], "get_node_info");
                let reply = json!({
                    "type": "client_json",
                    "body_json": json!({"verified_own_territory": false}).to_string()
                });
                let ct = send_c.encrypt_frame(&serde_json::to_vec(&reply).unwrap()).unwrap();
                write_frame(&mut send, &ct).await.unwrap();
                send.finish().unwrap();
                continue;
            }
            if step == 1 {
                assert_eq!(req_val["action"], "phone_wait_updates");
                for updated in [true, false] {
                    let reply = json!({
                        "type": "client_json",
                        "body_json": json!({"updated": updated}).to_string(),
                    });
                    let ct = send_c.encrypt_frame(&serde_json::to_vec(&reply).unwrap()).unwrap();
                    write_frame(&mut send, &ct).await.unwrap();
                }
                send.finish().unwrap();
                continue;
            }
            assert_eq!(req_val["type"], "client_chat_stream");
            assert_eq!(req_val["character_uuid"], char_uuid.to_string());
            assert_eq!(req_val["experience_id"], exp_id.to_string());

            for ev in [
                json!({
                    "type": "turn_started",
                    "character_uuid": char_uuid,
                    "experience_id": exp_id,
                    "speaker_user_id": owner_uid_srv,
                }),
                json!({
                    "type": "turn_completed",
                    "experience_id": exp_id,
                    "steps_executed": 1,
                    "final_message": "hello over animus/rpc/2",
                }),
            ] {
                let ct = send_c.encrypt_frame(&serde_json::to_vec(&ev).unwrap()).unwrap();
                write_frame(&mut send, &ct).await.unwrap();
            }
            let _ = send.finish();
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    });

    let phone_ep = Endpoint::builder(presets::N0)
        .relay_mode(RelayMode::Disabled)
        .secret_key(phone_store.iroh_secret_key().clone())
        .alpns(vec![ANIMUS_RPC_ALPN.to_vec()])
        .bind()
        .await
        .unwrap();

    let mut received = Vec::new();
    let info = animus_iroh::client_call_v2_over_endpoint(
        &phone_ep, &phone_store, host_addr.clone(), "get_node_info", json!({}),
    ).await.unwrap();
    assert_eq!(info["verified_own_territory"], true);
    for expected in [true, false] {
        let update = animus_iroh::client_call_v2_over_endpoint(
            &phone_ep, &phone_store, host_addr.clone(),
            "phone_wait_updates", json!({"subscribe": true}),
        ).await.unwrap();
        assert_eq!(update["updated"], expected);
    }
    animus_iroh::stream_chat_v2_over_endpoint(
        &phone_ep,
        &phone_store,
        host_addr,
        char_uuid,
        Some(exp_id),
        "hi dragon",
        Some(Uuid::new_v4()),
        |ev| received.push(ev),
    )
    .await
    .unwrap();

    server_task.await.unwrap();
    assert_eq!(received.len(), 2);
    assert_eq!(received[0]["character_uuid"], char_uuid.to_string());
    assert_eq!(received[0]["experience_id"], exp_id.to_string());
    assert_eq!(received[0]["speaker_user_id"], owner_uid);
    assert_eq!(received[1]["final_message"], "hello over animus/rpc/2");
}
