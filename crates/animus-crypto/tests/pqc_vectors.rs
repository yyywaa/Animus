use std::collections::{BTreeMap, BTreeSet};

use animus_crypto::{
    CharacterAuthClaim, CryptoError, DEFAULT_AUTH_CLAIM_TTL_MS, DeviceDelegation, DeviceTrustTier,
    EventHeader, HybridSigningKey, HybridVerifyKey, MLDSA65_PK_LEN, MLDSA65_SIG_LEN, PeerScope,
    PqAkeClient, PqAkeServer, SyncChannel, XWING_CT_LEN, XWING_PK_LEN, XWING_SK_LEN,
    XWingPublicKey, XWingSecretKey, cloud_request_signing_bytes, compute_user_id,
    decrypt_payload, derive_key_argon2id_with_params, encrypt_payload, policy_event_signing_bytes,
    unwrap_dek, wasm, wrap_dek,
};
use uuid::Uuid;

fn sample_header(character_uuid: Uuid, experience_id: Uuid) -> EventHeader {
    EventHeader {
        event_id: Uuid::now_v7(),
        character_uuid,
        channel: SyncChannel::Stream,
        event_type: "input_recorded".to_owned(),
        experience_id: Some(experience_id),
        slot_key: Some("priv_lt:u1:alice".to_owned()),
        base_revision: Some(4),
        resolves_conflict_id: Some(Uuid::now_v7()),
        occurred_at: 1_765_200_000_000,
        source_device_id: "device-mac-01".to_owned(),
        dek_version: 2,
    }
}

#[test]
fn test_1_compute_user_id_is_u1_plus_64_lowercase_hex_and_deterministic() {
    let sk_a = HybridSigningKey::from_seeds([0x11; 32], [0x22; 32]);
    let sk_b = HybridSigningKey::from_seeds([0x11; 32], [0x22; 32]);
    let sk_c = HybridSigningKey::from_seeds([0x11; 32], [0x23; 32]);

    let uid_a1 = compute_user_id(sk_a.verify_key());
    let uid_a2 = compute_user_id(sk_a.verify_key());
    let uid_b = compute_user_id(sk_b.verify_key());
    let uid_c = compute_user_id(sk_c.verify_key());

    assert_eq!(uid_a1, uid_a2);
    assert_eq!(uid_a1, uid_b);
    assert_ne!(uid_a1, uid_c);
    assert!(uid_a1.starts_with("u1:"));
    let hex_part = &uid_a1[3..];
    assert_eq!(hex_part.len(), 64);
    assert!(
        hex_part
            .chars()
            .all(|c| matches!(c, '0'..='9' | 'a'..='f'))
    );
}

#[test]
fn test_2_hybrid_signature_rejects_flipped_ed25519_or_mldsa65_bytes() {
    let sk = HybridSigningKey::generate().expect("generate signing key");
    let vk = sk.verify_key();
    let msg = b"animus-hybrid-sig-test-message";

    let sig = sk.sign(msg);
    vk.verify(msg, &sig).expect("valid hybrid signature");
    assert!(vk.verify(b"tampered-message", &sig).is_err());

    let mut flipped_ed = sig.clone();
    flipped_ed.ed25519[0] ^= 0x01;
    assert!(
        vk.verify(msg, &flipped_ed).is_err(),
        "flipped Ed25519 signature byte must fail"
    );

    let mut flipped_mldsa = sig.clone();
    flipped_mldsa.mldsa65[0] ^= 0x01;
    assert!(
        vk.verify(msg, &flipped_mldsa).is_err(),
        "flipped ML-DSA-65 signature byte must fail"
    );
}

#[test]
fn test_3_wrap_and_unwrap_dek_binds_character_device_and_dek_version() {
    let kem_sk = XWingSecretKey::generate().expect("generate xwing sk");
    let kem_pk = kem_sk.public_key();
    let other_sk = XWingSecretKey::generate().expect("generate other xwing sk");

    let dek = [0xA5; 32];
    let character_uuid = Uuid::new_v4();
    let device_id = "endpoint-macbook-pro";
    let dek_version = 7;

    let wrapped = wrap_dek(&kem_pk, &dek, character_uuid, device_id, dek_version)
        .expect("wrap dek");

    let unwrapped = unwrap_dek(&kem_sk, &wrapped, character_uuid, device_id, dek_version)
        .expect("unwrap dek with matching aad");
    assert_eq!(unwrapped, dek);

    assert!(
        unwrap_dek(&other_sk, &wrapped, character_uuid, device_id, dek_version).is_err(),
        "wrong X-Wing secret key must fail"
    );
    assert!(
        unwrap_dek(&kem_sk, &wrapped, Uuid::new_v4(), device_id, dek_version).is_err(),
        "mismatched character_uuid must fail"
    );
    assert!(
        unwrap_dek(&kem_sk, &wrapped, character_uuid, "endpoint-vps", dek_version).is_err(),
        "mismatched target_device_id must fail"
    );
    assert!(
        unwrap_dek(&kem_sk, &wrapped, character_uuid, device_id, dek_version + 1).is_err(),
        "mismatched dek_version must fail"
    );
}

#[test]
fn test_4_envelope_aead_rejects_any_tampered_event_header_field() {
    let dek = [0x42; 32];
    let character_uuid = Uuid::new_v4();
    let experience_id = Uuid::new_v4();
    let header = sample_header(character_uuid, experience_id);
    let plaintext = br#"{"content":"secret 1:1 private memory"}"#;

    let ciphertext = encrypt_payload(&dek, &header, plaintext).expect("encrypt payload");
    let decrypted = decrypt_payload(&dek, &header, &ciphertext).expect("decrypt payload");
    assert_eq!(decrypted, plaintext);

    let mut tampered = header.clone();
    tampered.experience_id = Some(Uuid::new_v4());
    assert!(decrypt_payload(&dek, &tampered, &ciphertext).is_err());

    let mut tampered = header.clone();
    tampered.slot_key = Some("rel:u1:bob".to_owned());
    assert!(decrypt_payload(&dek, &tampered, &ciphertext).is_err());

    let mut tampered = header.clone();
    tampered.base_revision = Some(99);
    assert!(decrypt_payload(&dek, &tampered, &ciphertext).is_err());

    let mut tampered = header.clone();
    tampered.channel = SyncChannel::Priority;
    assert!(decrypt_payload(&dek, &tampered, &ciphertext).is_err());

    let mut tampered = header.clone();
    tampered.source_device_id = "device-rogue".to_owned();
    assert!(decrypt_payload(&dek, &tampered, &ciphertext).is_err());

    let mut tampered = header.clone();
    tampered.dek_version = 3;
    assert!(decrypt_payload(&dek, &tampered, &ciphertext).is_err());

    let mut tampered = header.clone();
    tampered.event_id = Uuid::new_v4();
    assert!(decrypt_payload(&dek, &tampered, &ciphertext).is_err());

    let mut tampered = header.clone();
    tampered.character_uuid = Uuid::new_v4();
    assert!(decrypt_payload(&dek, &tampered, &ciphertext).is_err());

    let mut tampered = header.clone();
    tampered.event_type = "memory_updated".to_owned();
    assert!(decrypt_payload(&dek, &tampered, &ciphertext).is_err());

    let mut tampered = header.clone();
    tampered.resolves_conflict_id = None;
    assert!(decrypt_payload(&dek, &tampered, &ciphertext).is_err());

    let mut tampered = header.clone();
    tampered.occurred_at += 1;
    assert!(decrypt_payload(&dek, &tampered, &ciphertext).is_err());
}

#[test]
fn test_5_device_delegation_and_character_auth_claim_sign_verify_and_reject_tamper_or_expiry() {
    let user_sk = HybridSigningKey::generate().expect("user key");
    let user_pk = user_sk.verify_key();
    let other_user_sk = HybridSigningKey::generate().expect("other user key");

    let dev_sig_sk = HybridSigningKey::generate().expect("device sig key");
    let dev_kem_sk = XWingSecretKey::generate().expect("device kem key");

    let issued_at = 1_765_000_000_000i64;
    let delegation = DeviceDelegation::sign(
        &user_sk,
        "device-phone-1",
        dev_sig_sk.verify_key().clone(),
        dev_kem_sk.public_key(),
        DeviceTrustTier::StandardDevice,
        issued_at,
        Some(issued_at + 60_000),
    )
    .expect("sign delegation");

    delegation
        .verify(user_pk, issued_at + 1_000)
        .expect("valid delegation");
    assert!(
        delegation
            .verify(other_user_sk.verify_key(), issued_at + 1_000)
            .is_err(),
        "wrong user verify key must fail"
    );
    assert!(
        delegation.verify(user_pk, issued_at + 60_000).is_err(),
        "expired delegation must fail"
    );

    let mut tampered_delegation = delegation.clone();
    tampered_delegation.tier = DeviceTrustTier::FullTerritory;
    assert!(
        tampered_delegation
            .verify(user_pk, issued_at + 1_000)
            .is_err(),
        "tampered delegation tier must fail"
    );

    let char_uuid = Uuid::new_v4();
    let sync_devices = BTreeSet::from(["device-mac".to_owned(), "device-vps".to_owned()]);
    let mut grants = BTreeMap::new();
    grants.insert(
        "device-friend-gpu".to_owned(),
        BTreeSet::from([PeerScope::Capabilities, PeerScope::RpcTool]),
    );

    let claim = CharacterAuthClaim::sign_with_default_expiry(
        &user_sk,
        char_uuid,
        1,
        1,
        sync_devices,
        grants,
        issued_at,
    )
    .expect("sign character auth claim");
    assert_eq!(
        claim.expires_at,
        Some(issued_at + DEFAULT_AUTH_CLAIM_TTL_MS)
    );

    claim
        .verify(user_pk, issued_at + 10_000)
        .expect("valid auth claim");
    assert!(
        claim
            .verify(user_pk, issued_at + DEFAULT_AUTH_CLAIM_TTL_MS)
            .is_err(),
        "expired auth claim must fail"
    );

    let mut tampered_claim = claim.clone();
    tampered_claim.sync_device_ids.insert("device-evil".to_owned());
    assert!(
        tampered_claim.verify(user_pk, issued_at + 10_000).is_err(),
        "modified sync_device_ids must fail"
    );

    let mut tampered_claim = claim;
    tampered_claim
        .territory_grants
        .get_mut("device-friend-gpu")
        .unwrap()
        .insert(PeerScope::RpcShell);
    assert!(
        tampered_claim.verify(user_pk, issued_at + 10_000).is_err(),
        "modified territory_grants must fail"
    );
}

#[test]
fn test_6_three_message_pq_ake_handshake_and_bidirectional_session_cipher() {
    let now_ms = 1_765_000_000_000i64;
    let alice_user = HybridSigningKey::generate().expect("alice user");
    let bob_user = HybridSigningKey::generate().expect("bob user");

    let alice_dev_sig = HybridSigningKey::generate().expect("alice dev sig");
    let alice_dev_kem = XWingSecretKey::generate().expect("alice dev kem");
    let alice_dev_id = "iroh-alice-mac";
    let alice_delegation = DeviceDelegation::sign(
        &alice_user,
        alice_dev_id,
        alice_dev_sig.verify_key().clone(),
        alice_dev_kem.public_key(),
        DeviceTrustTier::FullTerritory,
        now_ms - 1_000,
        Some(now_ms + 86_400_000),
    )
    .expect("alice delegation");

    let bob_dev_sig = HybridSigningKey::generate().expect("bob dev sig");
    let bob_dev_kem = XWingSecretKey::generate().expect("bob dev kem");
    let bob_dev_id = "iroh-bob-vps";
    let bob_delegation = DeviceDelegation::sign(
        &bob_user,
        bob_dev_id,
        bob_dev_sig.verify_key().clone(),
        bob_dev_kem.public_key(),
        DeviceTrustTier::FullTerritory,
        now_ms - 1_000,
        Some(now_ms + 86_400_000),
    )
    .expect("bob delegation");

    let lookup_on_server = |uid: &str| {
        if uid == alice_user.user_id() {
            Some(alice_user.verify_key().clone())
        } else {
            None
        }
    };
    let lookup_on_client = |uid: &str| {
        if uid == bob_user.user_id() {
            Some(bob_user.verify_key().clone())
        } else {
            None
        }
    };

    // 1. Happy path 3-message handshake
    let (client_state, client_hello) =
        PqAkeClient::initiate(alice_delegation.clone()).expect("client initiate");
    let (server_state, server_hello) = PqAkeServer::respond(
        bob_delegation.clone(),
        &bob_dev_sig,
        alice_dev_id,
        &client_hello,
        now_ms,
        lookup_on_server,
    )
    .expect("server respond");
    let (client_finish, mut client_cipher, verified_server) = client_state
        .finish(
            &alice_dev_sig,
            bob_dev_id,
            &server_hello,
            now_ms,
            lookup_on_client,
        )
        .expect("client finish");
    let (mut server_cipher, verified_client) = server_state
        .complete(&client_finish)
        .expect("server complete");

    assert_eq!(verified_server.user_id, bob_user.user_id());
    assert_eq!(verified_server.device_id, bob_dev_id);
    assert_eq!(verified_client.user_id, alice_user.user_id());
    assert_eq!(verified_client.device_id, alice_dev_id);

    // Bidirectional encrypted frames
    let c2s_pt = b"hello bob over animus/rpc/2";
    let c2s_frame = client_cipher.encrypt_frame(c2s_pt).expect("encrypt c2s");
    assert_ne!(c2s_frame.as_slice(), c2s_pt);
    assert_eq!(
        server_cipher.decrypt_frame(&c2s_frame).expect("decrypt c2s"),
        c2s_pt
    );
    // Replay / out-of-order rejection
    assert!(server_cipher.decrypt_frame(&c2s_frame).is_err());

    let s2c_pt = b"ack alice with post-quantum forward secrecy";
    let s2c_frame = server_cipher.encrypt_frame(s2c_pt).expect("encrypt s2c");
    assert_eq!(
        client_cipher.decrypt_frame(&s2c_frame).expect("decrypt s2c"),
        s2c_pt
    );

    // 2. Reject mismatched remote_device_id on server & client
    let (_c_state2, ch2) = PqAkeClient::initiate(alice_delegation.clone()).expect("initiate 2");
    assert!(
        PqAkeServer::respond(
            bob_delegation.clone(),
            &bob_dev_sig,
            "iroh-wrong-remote-device",
            &ch2,
            now_ms,
            lookup_on_server,
        )
        .is_err()
    );

    let (c_state3, ch3) = PqAkeClient::initiate(alice_delegation.clone()).expect("initiate 3");
    let (_s_state3, sh3) = PqAkeServer::respond(
        bob_delegation.clone(),
        &bob_dev_sig,
        alice_dev_id,
        &ch3,
        now_ms,
        lookup_on_server,
    )
    .expect("respond 3");
    assert!(
        c_state3
            .finish(
                &alice_dev_sig,
                "iroh-wrong-server-device",
                &sh3,
                now_ms,
                lookup_on_client,
            )
            .is_err()
    );

    // 3. Reject tampered ServerHello transcript
    let (c_state4, ch4) = PqAkeClient::initiate(alice_delegation.clone()).expect("initiate 4");
    let (_s_state4, mut sh4) = PqAkeServer::respond(
        bob_delegation.clone(),
        &bob_dev_sig,
        alice_dev_id,
        &ch4,
        now_ms,
        lookup_on_server,
    )
    .expect("respond 4");
    sh4.nonce_s[0] ^= 0xFF;
    assert!(
        c_state4
            .finish(&alice_dev_sig, bob_dev_id, &sh4, now_ms, lookup_on_client)
            .is_err()
    );

    // 4. Reject tampered ClientFinish key-confirmation MAC
    let (c_state5, ch5) = PqAkeClient::initiate(alice_delegation.clone()).expect("initiate 5");
    let (s_state5, sh5) = PqAkeServer::respond(
        bob_delegation.clone(),
        &bob_dev_sig,
        alice_dev_id,
        &ch5,
        now_ms,
        lookup_on_server,
    )
    .expect("respond 5");
    let (mut cf5, _, _) = c_state5
        .finish(&alice_dev_sig, bob_dev_id, &sh5, now_ms, lookup_on_client)
        .expect("finish 5");
    cf5.mac_c[0] ^= 0xAA;
    assert_eq!(
        s_state5.complete(&cf5).err(),
        Some(CryptoError::KeyConfirmationFailed)
    );

    // 5. Reject tampered ClientHello (e.g. MitM alters nonce_c in flight)
    let (c_state6, mut ch6) = PqAkeClient::initiate(alice_delegation.clone()).expect("initiate 6");
    ch6.nonce_c[0] ^= 0x01;
    let (_s_state6, sh6) = PqAkeServer::respond(
        bob_delegation.clone(),
        &bob_dev_sig,
        alice_dev_id,
        &ch6,
        now_ms,
        lookup_on_server,
    )
    .expect("respond 6");
    assert!(
        c_state6
            .finish(&alice_dev_sig, bob_dev_id, &sh6, now_ms, lookup_on_client)
            .is_err(),
        "client must reject ServerHello bound to altered ClientHello"
    );

    // 6. Reject untrusted peer user_id and verify split full-duplex frame directional isolation
    let (_, ch7) = PqAkeClient::initiate(alice_delegation.clone()).expect("initiate 7");
    assert!(
        PqAkeServer::respond(
            bob_delegation.clone(),
            &bob_dev_sig,
            alice_dev_id,
            &ch7,
            now_ms,
            |_| None,
        )
        .is_err(),
        "server must reject untrusted user_id"
    );

    let (c_state8, ch8) = PqAkeClient::initiate(alice_delegation).expect("initiate 8");
    let (s_state8, sh8) = PqAkeServer::respond(
        bob_delegation,
        &bob_dev_sig,
        alice_dev_id,
        &ch8,
        now_ms,
        lookup_on_server,
    )
    .expect("respond 8");
    let (cf8, c_cipher8, _) = c_state8
        .finish(&alice_dev_sig, bob_dev_id, &sh8, now_ms, lookup_on_client)
        .expect("finish 8");
    let (s_cipher8, _) = s_state8.complete(&cf8).expect("complete 8");

    let (mut c_send, mut c_recv) = c_cipher8.split();
    let (mut s_send, mut s_recv) = s_cipher8.split();
    let f1 = c_send.encrypt_frame(b"split-c2s-1").expect("c send");
    // Reflection back to sender must fail (directional key separation)
    assert!(c_recv.decrypt_frame(&f1).is_err());
    assert_eq!(s_recv.decrypt_frame(&f1).expect("s recv"), b"split-c2s-1");
    let f2 = s_send.encrypt_frame(b"split-s2c-1").expect("s send");
    assert!(s_recv.decrypt_frame(&f2).is_err());
    assert_eq!(c_recv.decrypt_frame(&f2).expect("c recv"), b"split-s2c-1");
}

#[test]
fn test_7_serialization_wasm_verifiers_non_contributory_xwing_and_argon2id() {
    let sk = HybridSigningKey::generate().expect("sk");
    let roundtrip_sk = HybridSigningKey::from_slice(&*sk.to_bytes()).expect("sk roundtrip");
    assert_eq!(sk.user_id(), roundtrip_sk.user_id());
    assert_eq!(sk.verify_key().mldsa65_bytes().len(), MLDSA65_PK_LEN);

    let sig = sk.sign(b"wasm-check-msg");
    assert_eq!(sig.mldsa65.len(), MLDSA65_SIG_LEN);

    let pk_json = serde_json::to_string(sk.verify_key()).expect("pk json");
    let sig_json = serde_json::to_string(&sig).expect("sig json");
    assert_eq!(
        wasm::compute_user_id_from_json(&pk_json).expect("wasm uid"),
        sk.user_id()
    );
    assert!(
        wasm::compute_user_id_from_json(r#"{"ed25519":"bad","mldsa65":"bad"}"#).is_err(),
        "invalid public key JSON must return error"
    );
    wasm::verify_hybrid_signature_json(&pk_json, b"wasm-check-msg", &sig_json)
        .expect("wasm verify hybrid sig");
    assert!(wasm::verify_hybrid_signature_json(&pk_json, b"wrong", &sig_json).is_err());

    // Malformed verify key JSON must fail deserialization
    let mut bad_vk_val = serde_json::to_value(sk.verify_key()).expect("vk value");
    bad_vk_val["mldsa65"] = serde_json::Value::String("AAAA".to_owned());
    assert!(serde_json::from_value::<HybridVerifyKey>(bad_vk_val).is_err());

    // CharacterAuthClaim & DeviceDelegation JSON verification via wasm module
    let dev_sig = HybridSigningKey::generate().expect("dev sig");
    let dev_kem = XWingSecretKey::generate().expect("dev kem");
    assert_eq!(dev_kem.to_bytes().len(), XWING_SK_LEN);
    assert_eq!(dev_kem.public_key().to_bytes().len(), XWING_PK_LEN);

    let now_ms = 1_765_000_000_000i64;
    let delegation = DeviceDelegation::sign(
        &sk,
        "dev-1",
        dev_sig.verify_key().clone(),
        dev_kem.public_key(),
        DeviceTrustTier::FullTerritory,
        now_ms,
        Some(now_ms + 10_000),
    )
    .expect("delegation");
    let del_json = serde_json::to_string(&delegation).expect("del json");
    wasm::verify_device_delegation_json(&del_json, &pk_json, now_ms + 5_000)
        .expect("wasm verify delegation");
    assert!(wasm::verify_device_delegation_json(&del_json, &pk_json, now_ms + 10_000).is_err());

    let claim = CharacterAuthClaim::sign_with_default_expiry(
        &sk,
        Uuid::new_v4(),
        2,
        3,
        BTreeSet::from(["dev-1".to_owned()]),
        BTreeMap::from([(
            "friend-1".to_owned(),
            BTreeSet::from([PeerScope::Capabilities, PeerScope::RpcTool]),
        )]),
        now_ms,
    )
    .expect("claim");
    assert!(claim.is_sync_device("dev-1"));
    assert!(!claim.is_sync_device("dev-2"));
    assert!(claim.allows_territory_scope("friend-1", PeerScope::RpcTool));
    assert!(!claim.allows_territory_scope("friend-1", PeerScope::RpcShell));
    let claim_json = serde_json::to_string(&claim).expect("claim json");
    wasm::verify_character_auth_claim_json(&claim_json, &pk_json, now_ms + 100)
        .expect("wasm verify claim");

    // Non-contributory X25519 ciphertext in WrappedDek must be rejected
    let dek = [0x77; 32];
    let char_uuid = Uuid::new_v4();
    let mut wrapped = wrap_dek(&dev_kem.public_key(), &dek, char_uuid, "dev-1", 1).expect("wrap");
    assert_eq!(wrapped.xwing_ct.as_bytes().len(), XWING_CT_LEN);
    // Zero out the trailing 32-byte X25519 ephemeral key in X-Wing ciphertext (non-contributory point)
    wrapped.xwing_ct.0[1088..1120].fill(0);
    assert_eq!(
        unwrap_dek(&dev_kem, &wrapped, char_uuid, "dev-1", 1).err(),
        Some(CryptoError::DecapsulationFailed)
    );

    // Invalid XWingPublicKey JSON rejected
    assert!(serde_json::from_str::<XWingPublicKey>(r#""AAAA""#).is_err());

    // Argon2id KDF determinism & salt length guard
    let k1 = derive_key_argon2id_with_params(b"correct horse", b"saltsalt1234", 1024, 1, 1)
        .expect("argon2id 1");
    let k2 = derive_key_argon2id_with_params(b"correct horse", b"saltsalt1234", 1024, 1, 1)
        .expect("argon2id 2");
    let k3 = derive_key_argon2id_with_params(b"other pass", b"saltsalt1234", 1024, 1, 1)
        .expect("argon2id 3");
    assert_eq!(*k1, *k2);
    assert_ne!(*k1, *k3);
    assert!(derive_key_argon2id_with_params(b"pass", b"short", 1024, 1, 1).is_err());
}

#[test]
fn test_8_cloud_request_auth_and_policy_event_verification() {
    let owner_sk = HybridSigningKey::generate().expect("owner sk");
    let owner_pk_json = serde_json::to_string(owner_sk.verify_key()).expect("owner pk json");
    let dev_sig_sk = HybridSigningKey::generate().expect("dev sig sk");
    let dev_kem_sk = XWingSecretKey::generate().expect("dev kem sk");
    let now_ms = 1_765_200_000_000i64;
    let char_uuid = Uuid::new_v4();
    let device_id = "dev-mac-1";

    let delegation = DeviceDelegation::sign(
        &owner_sk,
        device_id,
        dev_sig_sk.verify_key().clone(),
        dev_kem_sk.public_key(),
        DeviceTrustTier::FullTerritory,
        now_ms - 1_000,
        Some(now_ms + 3_600_000),
    )
    .expect("sign delegation");
    let del_json = serde_json::to_string(&delegation).expect("del json");

    let body = br#"{"device_id":"dev-mac-1","channel":"priority","since_cloud_seq":0,"pending_events":[]}"#;
    let req_msg = cloud_request_signing_bytes(
        "POST",
        "/api/v1/sync",
        now_ms - 5_000,
        char_uuid,
        device_id,
        body,
    )
    .expect("req signing bytes");
    let req_sig_json = serde_json::to_string(&dev_sig_sk.sign(&req_msg)).expect("req sig json");

    let meta_ok = serde_json::json!({
        "method": "POST",
        "path_and_query": "/api/v1/sync",
        "timestamp_ms": now_ms - 5_000,
        "character_uuid": char_uuid,
        "device_id": device_id,
        "now_ms": now_ms,
        "max_skew_ms": 60_000
    })
    .to_string();
    wasm::verify_cloud_request_json(&meta_ok, body, &del_json, &owner_pk_json, &req_sig_json)
        .expect("valid cloud request auth");

    // Expired timestamp window rejected
    let meta_expired = serde_json::json!({
        "method": "POST",
        "path_and_query": "/api/v1/sync",
        "timestamp_ms": now_ms - 120_000,
        "character_uuid": char_uuid,
        "device_id": device_id,
        "now_ms": now_ms,
        "max_skew_ms": 60_000
    })
    .to_string();
    assert!(matches!(
        wasm::verify_cloud_request_json(&meta_expired, body, &del_json, &owner_pk_json, &req_sig_json),
        Err(CryptoError::ExpiredClaim { .. })
    ));

    // Body tampering rejected
    assert!(
        wasm::verify_cloud_request_json(
            &meta_ok,
            br#"{"tampered":true}"#,
            &del_json,
            &owner_pk_json,
            &req_sig_json,
        )
        .is_err()
    );

    // CharacterPolicyUpdated event verification without decrypting payload_enc
    let claim = CharacterAuthClaim::sign_with_default_expiry(
        &owner_sk,
        char_uuid,
        1,
        1,
        BTreeSet::from([device_id.to_owned()]),
        BTreeMap::new(),
        now_ms,
    )
    .expect("claim");
    let header = EventHeader {
        event_id: Uuid::now_v7(),
        character_uuid: char_uuid,
        channel: SyncChannel::Priority,
        event_type: "character_policy_updated".to_owned(),
        experience_id: None,
        slot_key: None,
        base_revision: Some(0),
        resolves_conflict_id: None,
        occurred_at: now_ms,
        source_device_id: device_id.to_owned(),
        dek_version: 1,
    };
    let dek = [0x99; 32];
    let payload_enc =
        encrypt_payload(&dek, &header, br#"{"type":"character_policy_updated"}"#).expect("enc");
    let policy_msg =
        policy_event_signing_bytes(&header, &payload_enc, &claim).expect("policy msg");
    let policy_sig_json =
        serde_json::to_string(&owner_sk.sign(&policy_msg)).expect("policy sig json");
    let header_json = serde_json::to_string(&header).expect("header json");
    let claim_json = serde_json::to_string(&claim).expect("claim json");

    wasm::verify_policy_event_json(
        &header_json,
        &payload_enc,
        &claim_json,
        &owner_pk_json,
        &policy_sig_json,
        now_ms + 100,
    )
    .expect("valid policy event");

    let mut tampered_enc = payload_enc.clone();
    let last = tampered_enc.len() - 1;
    tampered_enc[last] ^= 0x01;
    assert!(
        wasm::verify_policy_event_json(
            &header_json,
            &tampered_enc,
            &claim_json,
            &owner_pk_json,
            &policy_sig_json,
            now_ms + 100,
        )
        .is_err(),
        "tampered payload_enc must fail owner policy signature"
    );
}
