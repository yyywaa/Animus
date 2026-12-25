use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use animus_crypto::{CharacterAuthClaim, CryptoError, EventHeader, decrypt_payload, encrypt_payload};
use animus_node::core::{
    ChannelAction, ChannelKind, CharacterPolicy, EventEnvelope, EventPayload, InputOrigin,
    MemorySlot, MemoryUpdateSource, PeerScope, PhoneAction, SyncChannel,
    participant_character,
};
use animus_node::storage::{
    EncryptedEventRecord, KekProvider, LocalVault, SqliteStore, StorageError, StoreHandle,
    SyncBatch, VaultUnlockMode, count_unread, event_header_for_envelope,
};
use rusqlite::Connection;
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

struct AccountMapKekProvider {
    entries: Mutex<HashMap<String, [u8; 32]>>,
}

impl AccountMapKekProvider {
    fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn entry_count(&self) -> usize {
        self.entries.lock().expect("lock").len()
    }
}

impl KekProvider for AccountMapKekProvider {
    fn load_or_create_kek(&self, _service: &str, account: &str) -> Result<[u8; 32], StorageError> {
        let mut guard = self.entries.lock().expect("lock");
        if let Some(existing) = guard.get(account) {
            return Ok(*existing);
        }
        let mut key = [0u8; 32];
        for (idx, b) in key.iter_mut().enumerate() {
            *b = ((idx as u8).wrapping_mul(17)).wrapping_add(guard.len() as u8 + 1);
        }
        guard.insert(account.to_string(), key);
        Ok(key)
    }

    fn load_existing_kek(&self, _service: &str, account: &str) -> Result<[u8; 32], StorageError> {
        let guard = self.entries.lock().expect("lock");
        guard
            .get(account)
            .copied()
            .ok_or_else(|| StorageError::Vault(format!("missing mock keychain entry `{account}`")))
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("animus-task3-{name}-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn open_raw_sqlcipher(path: &std::path::Path, db_key: &[u8; 32]) -> Connection {
    let conn = Connection::open(path).expect("open raw sqlite");
    let key_pragma = format!("PRAGMA key = \"x'{}'\";", hex::encode(db_key));
    conn.execute_batch(&key_pragma).expect("apply pragma key");
    conn
}

#[test]
fn sqlcipher_db_rejects_missing_key_and_contains_zero_plaintext() {
    let dir = temp_dir("sqlcipher");
    let vault_path = dir.join("vault.enc");
    let db_path = dir.join("ledger.db");

    let mut vault = LocalVault::unlock_or_init(
        &vault_path,
        VaultUnlockMode::Custom(Arc::new(StaticKekProvider([0x11; 32]))),
    )
    .expect("unlock vault");

    let character_uuid = Uuid::now_v7();
    let exp_id = Uuid::now_v7();
    let dek = [0x42u8; 32];
    vault
        .put_dek(character_uuid, 1, dek)
        .expect("store character dek");
    let db_key = vault.db_key();
    let shared_vault = Arc::new(RwLock::new(vault));

    let secret_message = "TOP_SECRET_DRAGON_MESSAGE_9f8a7b_NEVER_IN_PLAINTEXT";
    let input_event = EventEnvelope::new(
        Uuid::now_v7(),
        character_uuid,
        1_733_600_000_000,
        "dev-mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            content: secret_message.to_string(),
            speaker_user_id: Some("u1:owner".to_string()),
        },
    )
    .expect("valid input event");

    {
        let mut store = SqliteStore::open_encrypted(&db_path, db_key, Arc::clone(&shared_vault))
            .expect("open encrypted store");
        store.append_local(&input_event).expect("append event");
    }

    // 1. Opening without SQLCipher key must fail on query.
    let unkeyed = Connection::open(&db_path).expect("raw file open");
    let unkeyed_query = unkeyed.query_row(
        "SELECT count(*) FROM sqlite_master",
        [],
        |row| row.get::<_, i64>(0),
    );
    assert!(
        unkeyed_query.is_err(),
        "opening SQLCipher DB without PRAGMA key must fail"
    );
    drop(unkeyed);

    // 2. Opening via SqliteStore with wrong key must fail immediately.
    let wrong_key = [0x99u8; 32];
    assert!(
        SqliteStore::open_encrypted(&db_path, wrong_key, Arc::clone(&shared_vault)).is_err(),
        "opening SQLCipher DB with wrong key must fail"
    );

    // 3. Raw DB bytes (and any WAL/SHM files) must contain zero plaintext message strings.
    let needle = secret_message.as_bytes();
    for candidate in [
        db_path.clone(),
        dir.join("ledger.db-wal"),
        dir.join("ledger.db-shm"),
    ] {
        if candidate.exists() {
            let raw = fs::read(&candidate).expect("read raw db bytes");
            assert!(
                !raw.windows(needle.len()).any(|w| w == needle),
                "plaintext secret leaked into {}",
                candidate.display()
            );
        }
    }

    // 4. Re-opening with the correct key decrypts and returns the original event.
    let reopened = SqliteStore::open_encrypted(&db_path, db_key, shared_vault)
        .expect("reopen encrypted store");
    let loaded = reopened
        .load_events(character_uuid)
        .expect("load events with valid key");
    assert_eq!(loaded, vec![input_event]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tampering_header_columns_causes_aad_mismatch_on_load_events() {
    let dir = temp_dir("aad-tamper");
    let vault_path = dir.join("vault.enc");
    let db_path = dir.join("ledger.db");

    let mut vault = LocalVault::unlock_or_init(
        &vault_path,
        VaultUnlockMode::Custom(Arc::new(StaticKekProvider([0x22; 32]))),
    )
    .expect("unlock vault");

    let character_uuid = Uuid::now_v7();
    let exp_id = Uuid::now_v7();
    vault
        .put_dek(character_uuid, 1, [0x55u8; 32])
        .expect("put dek");
    let db_key = vault.db_key();
    let shared_vault = Arc::new(RwLock::new(vault));

    let mut store = SqliteStore::open_encrypted(&db_path, db_key, Arc::clone(&shared_vault))
        .expect("open encrypted store");

    let input_event = EventEnvelope::new(
        Uuid::now_v7(),
        character_uuid,
        1_733_600_001_000,
        "dev-mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            content: "hello AAD".to_string(),
            speaker_user_id: Some("u1:owner".to_string()),
        },
    )
    .expect("valid input event");

    let mem_event = EventEnvelope::new(
        Uuid::now_v7(),
        character_uuid,
        1_733_600_002_000,
        "dev-mac",
        EventPayload::MemoryUpdated {
            slot: MemorySlot::Soul,
            source: MemoryUpdateSource::Manual,
            content: "I am a green dragon.".to_string(),
            base_revision: 0,
            digested_event_ids: vec![],
            locked: None,
            resolves_conflict_id: None,
        },
    )
    .expect("valid memory event");

    store.append_local(&input_event).expect("append input");
    store.append_local(&mem_event).expect("append memory");
    assert_eq!(store.load_events(character_uuid).expect("initial load").len(), 2);

    // Tamper `experience_id` directly in SQLite.
    let raw = open_raw_sqlcipher(&db_path, &db_key);
    let tampered_exp = Uuid::now_v7();
    raw.execute(
        "UPDATE events SET experience_id = ?1 WHERE event_id = ?2",
        rusqlite::params![tampered_exp.to_string(), input_event.event_id.to_string()],
    )
    .expect("tamper experience_id");

    let err = store
        .load_events(character_uuid)
        .expect_err("tampered experience_id must fail AAD verification");
    assert!(
        matches!(err, StorageError::Crypto(CryptoError::AeadDecryptionFailed)),
        "expected AeadDecryptionFailed, got: {err:?}"
    );

    // Restore `experience_id`, then tamper `slot_key` directly in SQLite.
    raw.execute(
        "UPDATE events SET experience_id = ?1 WHERE event_id = ?2",
        rusqlite::params![exp_id.to_string(), input_event.event_id.to_string()],
    )
    .expect("restore experience_id");
    assert_eq!(store.load_events(character_uuid).expect("restored load").len(), 2);

    raw.execute(
        "UPDATE events SET slot_key = ?1 WHERE event_id = ?2",
        rusqlite::params!["rel:u1:attacker", mem_event.event_id.to_string()],
    )
    .expect("tamper slot_key");

    let err = store
        .load_events(character_uuid)
        .expect_err("tampered slot_key must fail AAD verification");
    assert!(
        matches!(err, StorageError::Crypto(CryptoError::AeadDecryptionFailed)),
        "expected AeadDecryptionFailed, got: {err:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reencrypt_pending_after_dek_rotation_reencrypts_normal_and_skips_policy_update() {
    let dir = temp_dir("reencrypt");
    let vault_path = dir.join("vault.enc");
    let db_path = dir.join("ledger.db");

    let mut vault = LocalVault::unlock_or_init(
        &vault_path,
        VaultUnlockMode::Custom(Arc::new(StaticKekProvider([0x33; 32]))),
    )
    .expect("unlock vault");

    let owner_sk = vault
        .user_signing_key()
        .expect("owner signing key")
        .clone();
    let owner_uid = owner_sk.user_id();
    let character_uuid = Uuid::now_v7();
    let exp_id = Uuid::now_v7();

    vault
        .put_dek(character_uuid, 1, [0xA1u8; 32])
        .expect("put dek v1");
    let db_key = vault.db_key();
    let shared_vault = Arc::new(RwLock::new(vault));

    let mut store = SqliteStore::open_encrypted(&db_path, db_key, Arc::clone(&shared_vault))
        .expect("open encrypted store");

    let input_event = EventEnvelope::new(
        Uuid::now_v7(),
        character_uuid,
        1_733_600_010_000,
        "dev-mac",
        EventPayload::InputRecorded {
            experience_id: exp_id,
            origin: InputOrigin::UserClient,
            content: "pending message written while offline".to_string(),
            speaker_user_id: Some(owner_uid.clone()),
        },
    )
    .expect("valid input event");

    let mut sync_devices = BTreeSet::new();
    sync_devices.insert("dev-mac".to_string());
    let mut territory_grants = BTreeMap::new();
    let mut scopes = BTreeSet::new();
    scopes.insert(PeerScope::RpcTool);
    territory_grants.insert("dev-mac".to_string(), scopes);

    let mut policy = CharacterPolicy::new(owner_uid.clone());
    policy.sync_device_ids = sync_devices.clone();
    policy.territory_grants = territory_grants.clone();
    policy.active_dek_version = 1;

    let auth_claim = CharacterAuthClaim::sign_with_default_expiry(
        &owner_sk,
        character_uuid,
        1,
        1,
        sync_devices,
        territory_grants,
        1_733_600_011_000,
    )
    .expect("sign auth claim");

    let policy_event = EventEnvelope::new(
        Uuid::now_v7(),
        character_uuid,
        1_733_600_011_000,
        "dev-mac",
        EventPayload::CharacterPolicyUpdated {
            policy,
            base_revision: 0,
            auth_claim: Some(auth_claim),
        },
    )
    .expect("valid policy event");

    store.append_local(&input_event).expect("append input");
    store.append_local(&policy_event).expect("append policy");

    let raw = open_raw_sqlcipher(&db_path, &db_key);
    let (orig_input_ver, orig_input_ct): (u32, Vec<u8>) = raw
        .query_row(
            "SELECT dek_version, payload_enc FROM events WHERE event_id = ?1",
            [input_event.event_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("query original input row");
    let (orig_policy_ver, orig_policy_ct): (u32, Vec<u8>) = raw
        .query_row(
            "SELECT dek_version, payload_enc FROM events WHERE event_id = ?1",
            [policy_event.event_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("query original policy row");
    assert_eq!(orig_input_ver, 1);
    assert_eq!(orig_policy_ver, 1);

    // Rotate DEK to version 2 in vault.
    shared_vault
        .write()
        .expect("vault write lock")
        .put_dek(character_uuid, 2, [0xB2u8; 32])
        .expect("put dek v2");

    let report = store
        .reencrypt_pending_after_dek_rotation(character_uuid, 2)
        .expect("reencrypt pending events");

    assert_eq!(report.reencrypted_event_ids, vec![input_event.event_id]);
    assert_eq!(report.skipped_policy_event_ids, vec![policy_event.event_id]);

    let (new_input_ver, new_input_ct): (u32, Vec<u8>) = raw
        .query_row(
            "SELECT dek_version, payload_enc FROM events WHERE event_id = ?1",
            [input_event.event_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("query reencrypted input row");
    let (new_policy_ver, new_policy_ct): (u32, Vec<u8>) = raw
        .query_row(
            "SELECT dek_version, payload_enc FROM events WHERE event_id = ?1",
            [policy_event.event_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("query untouched policy row");

    assert_eq!(new_input_ver, 2);
    assert_ne!(new_input_ct, orig_input_ct);
    assert_eq!(new_policy_ver, 1);
    assert_eq!(
        new_policy_ct, orig_policy_ct,
        "CharacterPolicyUpdated ciphertext must never be mutated by DEK re-encryption"
    );

    // Calling reencrypt with an older target version must be a monotonic no-op (no downgrade).
    let downgrade_report = store
        .reencrypt_pending_after_dek_rotation(character_uuid, 1)
        .expect("monotonic check");
    assert!(downgrade_report.reencrypted_event_ids.is_empty());
    assert!(downgrade_report.skipped_policy_event_ids.is_empty());
    let still_v2: u32 = raw
        .query_row(
            "SELECT dek_version FROM events WHERE event_id = ?1",
            [input_event.event_id.to_string()],
            |r| r.get(0),
        )
        .expect("query still v2");
    assert_eq!(still_v2, 2);

    let loaded = store
        .load_events(character_uuid)
        .expect("load both events after rotation");
    assert_eq!(loaded, vec![input_event, policy_event]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn owned_device_bundle_export_import_transfers_identity_and_dek_to_vps_keyfile_node() {
    let dir = temp_dir("bundle-sync");
    let desktop_vault_path = dir.join("desktop/vault.enc");
    let vps_vault_path = dir.join("vps/vault.enc");
    let vps_key_file = dir.join("vps/vault.key");

    let mut desktop_vault = LocalVault::unlock_or_init(
        &desktop_vault_path,
        VaultUnlockMode::Custom(Arc::new(StaticKekProvider([0x44; 32]))),
    )
    .expect("unlock desktop vault");

    let character_uuid = Uuid::now_v7();
    let dek_v1 = [0xC1u8; 32];
    let dek_v2 = [0xC2u8; 32];
    desktop_vault
        .put_dek(character_uuid, 1, dek_v1)
        .expect("put dek v1");
    desktop_vault
        .put_dek(character_uuid, 2, dek_v2)
        .expect("put dek v2");

    let primary_user_id = desktop_vault
        .user_id()
        .expect("desktop vault has user_id");

    // Secondary owned VPS node unlocked via 0600 local key file.
    let mut vps_vault = LocalVault::unlock_or_init(
        &vps_vault_path,
        VaultUnlockMode::KeyFile(vps_key_file.clone()),
    )
    .expect("unlock vps vault via key file");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&vps_key_file)
            .expect("vps key file metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "headless VPS key file must be mode 0600");
    }

    let vps_device_id = "vps-node-01";
    let vps_kem_pk = vps_vault.device_kem_key().public_key();

    let bundle = desktop_vault
        .export_owned_device_bundle(vps_device_id, &vps_kem_pk, &[character_uuid])
        .expect("export owned-device bundle");

    let summary = vps_vault
        .import_owned_device_bundle(vps_device_id, &bundle)
        .expect("import owned-device bundle on VPS");

    assert_eq!(summary.user_id, primary_user_id);
    assert_eq!(vps_vault.user_id().as_deref(), Some(primary_user_id.as_str()));
    assert_eq!(
        vps_vault.get_dek(character_uuid, 1).expect("vps dek v1"),
        dek_v1
    );
    assert_eq!(
        vps_vault.get_dek(character_uuid, 2).expect("vps dek v2"),
        dek_v2
    );

    // Restart VPS vault from disk using the same 0600 key file and verify decryption interoperability.
    drop(vps_vault);
    let reopened_vps = LocalVault::unlock_or_init(
        &vps_vault_path,
        VaultUnlockMode::KeyFile(vps_key_file),
    )
    .expect("reopen vps vault");
    assert_eq!(
        reopened_vps.user_id().as_deref(),
        Some(primary_user_id.as_str())
    );
    let transferred_dek = reopened_vps
        .get_dek(character_uuid, 2)
        .expect("persisted dek v2");
    assert_eq!(transferred_dek, dek_v2);

    // Verify VPS can decrypt an event encrypted by Desktop under DEK v2.
    let header = EventHeader {
        event_id: Uuid::now_v7(),
        character_uuid,
        channel: SyncChannel::Stream,
        event_type: "input_recorded".to_string(),
        experience_id: Some(Uuid::now_v7()),
        slot_key: None,
        base_revision: None,
        resolves_conflict_id: None,
        occurred_at: 1_733_600_020_000,
        source_device_id: "desktop-mac".to_string(),
        dek_version: 2,
    };
    let ct = encrypt_payload(&dek_v2, &header, b"{\"hello\":\"vps\"}")
        .expect("encrypt on desktop");
    let pt = decrypt_payload(&transferred_dek, &header, &ct).expect("decrypt on vps");
    assert_eq!(pt, b"{\"hello\":\"vps\"}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn keychain_account_is_stable_across_create_and_reopen_for_symlinked_paths() {
    let dir = temp_dir("keychain-symlink");
    let real_dir = dir.join("real");
    fs::create_dir_all(&real_dir).expect("create real dir");

    #[cfg(unix)]
    let vault_path = {
        let link_dir = dir.join("link");
        std::os::unix::fs::symlink(&real_dir, &link_dir).expect("create symlink");
        link_dir.join("vault.enc")
    };
    #[cfg(not(unix))]
    let vault_path = real_dir.join("vault.enc");

    let provider = Arc::new(AccountMapKekProvider::new());
    let created = LocalVault::unlock_or_init(
        &vault_path,
        VaultUnlockMode::Custom(provider.clone()),
    )
    .expect("create vault via symlinked path");
    let created_uid = created.user_id().expect("user_id");
    assert_eq!(provider.entry_count(), 1);
    drop(created);

    // Reopening must resolve to the exact same canonical account string and succeed.
    let reopened = LocalVault::unlock_or_init(
        &vault_path,
        VaultUnlockMode::Custom(provider.clone()),
    )
    .expect("reopen vault via symlinked path");
    assert_eq!(reopened.user_id().as_deref(), Some(created_uid.as_str()));
    assert_eq!(provider.entry_count(), 1);

    // Opening existing vault with an empty mock keychain must fail without creating a bogus entry.
    let empty_provider = Arc::new(AccountMapKekProvider::new());
    let err = LocalVault::unlock_or_init(
        &vault_path,
        VaultUnlockMode::Custom(empty_provider.clone()),
    );
    assert!(err.is_err(), "missing keychain entry must fail on existing vault");
    assert_eq!(
        empty_provider.entry_count(),
        0,
        "must not write a bogus random KEK when opening an existing vault"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn existing_vault_with_missing_keyfile_errors_without_creating_bogus_keyfile() {
    let dir = temp_dir("missing-keyfile");
    let vault_path = dir.join("vault.enc");
    let key_file = dir.join("vault.key");

    let vault = LocalVault::unlock_or_init(&vault_path, VaultUnlockMode::KeyFile(key_file.clone()))
        .expect("init vault with key file");
    drop(vault);
    assert!(key_file.exists());

    fs::remove_file(&key_file).expect("delete key file");
    let err = LocalVault::unlock_or_init(&vault_path, VaultUnlockMode::KeyFile(key_file.clone()));
    assert!(
        matches!(err, Err(StorageError::Vault(_))),
        "opening existing vault without key file must return Vault error"
    );
    assert!(
        !key_file.exists(),
        "must not create a bogus random key file when vault.enc already exists"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn apply_sync_batch_rejects_header_payload_mismatch() {
    let dir = temp_dir("header-mismatch");
    let vault_path = dir.join("vault.enc");
    let db_path = dir.join("ledger.db");

    let mut vault = LocalVault::unlock_or_init(
        &vault_path,
        VaultUnlockMode::Custom(Arc::new(StaticKekProvider([0x66; 32]))),
    )
    .expect("unlock vault");

    let character_uuid = Uuid::now_v7();
    let dek = [0x77u8; 32];
    vault.put_dek(character_uuid, 1, dek).expect("put dek");
    let db_key = vault.db_key();
    let shared_vault = Arc::new(RwLock::new(vault));

    let mut store = SqliteStore::open_encrypted(&db_path, db_key, shared_vault)
        .expect("open encrypted store");

    let real_exp = Uuid::now_v7();
    let forged_exp = Uuid::now_v7();
    let payload = EventPayload::InputRecorded {
        experience_id: real_exp,
        origin: InputOrigin::UserClient,
        content: "payload for real_exp".to_string(),
        speaker_user_id: Some("u1:owner".to_string()),
    };
    let mismatched_header = EventHeader {
        event_id: Uuid::now_v7(),
        character_uuid,
        channel: SyncChannel::Stream,
        event_type: "input_recorded".to_string(),
        experience_id: Some(forged_exp),
        slot_key: None,
        base_revision: None,
        resolves_conflict_id: None,
        occurred_at: 1_733_600_030_000,
        source_device_id: "peer-dev".to_string(),
        dek_version: 1,
    };
    let pt = serde_json::to_vec(&payload).expect("serialize payload");
    let ct = encrypt_payload(&dek, &mismatched_header, &pt).expect("encrypt with mismatched header");

    let batch = SyncBatch {
        channel: SyncChannel::Stream,
        acked: vec![],
        conflicts: Default::default(),
        rejected_event_ids: vec![],
        remote_events: vec![(
            1,
            EncryptedEventRecord {
                header: mismatched_header,
                payload_enc: ct,
            },
        )],
        new_cursor: Some((character_uuid, 1)),
    };

    let err = store
        .apply_sync_batch(&batch)
        .expect_err("header/payload mismatch must be rejected");
    assert!(
        matches!(err, StorageError::CorruptData(_)),
        "expected CorruptData, got: {err:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn channel_tracked_auto_imports_dek_for_paired_device_sync() {
    let dir = temp_dir("channel-dek-import");
    let vault_path = dir.join("vault.enc");
    let db_path = dir.join("ledger.db");

    let mut vault = LocalVault::unlock_or_init(
        &vault_path,
        VaultUnlockMode::Custom(Arc::new(StaticKekProvider([0x88; 32]))),
    )
    .expect("unlock vault");

    let alice = Uuid::now_v7();
    let channel_id = Uuid::now_v7();
    let other_channel_id = Uuid::now_v7();
    let alice_dek = [0xA1u8; 32];
    let channel_dek = [0xC3u8; 32];
    let other_channel_dek = [0xD4u8; 32];
    vault.put_dek(alice, 1, alice_dek).expect("put alice dek");
    // Device B deliberately does not have either channel DEK yet.
    let db_key = vault.db_key();
    let shared_vault = Arc::new(RwLock::new(vault));
    let mut store = SqliteStore::open_encrypted(&db_path, db_key, Arc::clone(&shared_vault))
        .expect("open encrypted store");

    let tracked_event = EventEnvelope::new(
        Uuid::now_v7(),
        alice,
        1_733_600_040_000,
        "device-a",
        EventPayload::Phone {
            action: PhoneAction::ChannelTracked {
                channel_id,
                channel_kind: ChannelKind::Group,
                dek_version: 1,
                channel_dek,
            },
        },
    )
    .expect("valid channel tracked event");
    let tracked_header = event_header_for_envelope(&tracked_event, 1);
    let tracked_ciphertext = encrypt_payload(
        &alice_dek,
        &tracked_header,
        &serde_json::to_vec(&tracked_event.payload).expect("serialize tracked payload"),
    )
    .expect("encrypt tracked event");
    store
        .apply_sync_batch(&SyncBatch {
            channel: SyncChannel::Priority,
            acked: vec![],
            conflicts: Default::default(),
            rejected_event_ids: vec![],
            remote_events: vec![(
                1,
                EncryptedEventRecord {
                    header: tracked_header,
                    payload_enc: tracked_ciphertext,
                },
            )],
            new_cursor: Some((alice, 1)),
        })
        .expect("apply synced channel tracking event");

    {
        let vault = shared_vault.read().expect("vault read lock");
        assert_eq!(
            vault.get_dek(channel_id, 1).expect("channel dek auto-imported"),
            channel_dek
        );
        assert!(
            vault.get_dek(other_channel_id, 1).is_err(),
            "another channel's key must remain unavailable"
        );
    }
    assert!(
        !shared_vault
            .write()
            .expect("vault write lock")
            .put_dek_if_missing(channel_id, 1, channel_dek)
            .expect("idempotent import"),
        "existing channel dek must not be rewritten"
    );

    let created_event = EventEnvelope::new(
        Uuid::now_v7(),
        channel_id,
        1_733_600_040_001,
        "device-a",
        EventPayload::Channel {
            action: ChannelAction::Created {
                channel_kind: ChannelKind::Group,
                name: Some("Test Group".to_string()),
                creator: participant_character("alice"),
                members: vec![
                    participant_character("alice"),
                    participant_character("bob"),
                ],
            },
        },
    )
    .expect("valid channel creation");
    let created_header = event_header_for_envelope(&created_event, 1);
    let created_ciphertext = encrypt_payload(
        &channel_dek,
        &created_header,
        &serde_json::to_vec(&created_event.payload).expect("serialize created payload"),
    )
    .expect("encrypt channel creation");
    let message_event = EventEnvelope::new(
        Uuid::now_v7(),
        channel_id,
        1_733_600_040_002,
        "device-a",
        EventPayload::Channel {
            action: ChannelAction::MessagePosted {
                sender: participant_character("alice"),
                text: "hello from the group".to_string(),
                mentions: vec![],
                mention_all: false,
                attachments: vec![],
            },
        },
    )
    .expect("valid channel message");
    let message_header = event_header_for_envelope(&message_event, 1);
    let message_ciphertext = encrypt_payload(
        &channel_dek,
        &message_header,
        &serde_json::to_vec(&message_event.payload).expect("serialize message payload"),
    )
    .expect("encrypt channel message");
    store
        .apply_sync_batch(&SyncBatch {
            channel: SyncChannel::Priority,
            acked: vec![],
            conflicts: Default::default(),
            rejected_event_ids: vec![],
            remote_events: vec![
                (
                    2,
                    EncryptedEventRecord {
                        header: created_header,
                        payload_enc: created_ciphertext,
                    },
                ),
                (
                    3,
                    EncryptedEventRecord {
                        header: message_header,
                        payload_enc: message_ciphertext,
                    },
                ),
            ],
            new_cursor: Some((channel_id, 3)),
        })
        .expect("channel message decrypts after auto-imported key");

    let other_event = EventEnvelope::new(
        Uuid::now_v7(),
        other_channel_id,
        1_733_600_040_003,
        "device-a",
        EventPayload::Channel {
            action: ChannelAction::MessagePosted {
                sender: participant_character("alice"),
                text: "different channel".to_string(),
                mentions: vec![],
                mention_all: false,
                attachments: vec![],
            },
        },
    )
    .expect("valid other channel message");
    let other_header = event_header_for_envelope(&other_event, 1);
    let other_ciphertext = encrypt_payload(
        &other_channel_dek,
        &other_header,
        &serde_json::to_vec(&other_event.payload).expect("serialize other payload"),
    )
    .expect("encrypt other channel message");
    let err = store
        .apply_sync_batch(&SyncBatch {
            channel: SyncChannel::Priority,
            acked: vec![],
            conflicts: Default::default(),
            rejected_event_ids: vec![],
            remote_events: vec![(
                4,
                EncryptedEventRecord {
                    header: other_header,
                    payload_enc: other_ciphertext,
                },
            )],
            new_cursor: Some((other_channel_id, 4)),
        })
        .expect_err("another channel must not decrypt with the imported key");
    assert!(
        matches!(err, StorageError::MissingDek { character_uuid, .. } if character_uuid == other_channel_id),
        "expected MissingDek for the other channel, got: {err:?}"
    );

    let handle = StoreHandle::spawn(store);
    let phone = handle
        .load_phone_state(alice)
        .await
        .expect("load phone state");
    let tracked = phone
        .tracked
        .get(&channel_id)
        .expect("channel is tracked");
    assert_eq!(tracked.channel_kind, ChannelKind::Group);
    assert_eq!(
        handle
            .active_phone_channel_uuids(&[alice, other_channel_id])
            .await
            .expect("active channel uuids"),
        vec![channel_id]
    );
    let channel = handle
        .load_channel_state(channel_id)
        .await
        .expect("load channel state")
        .expect("channel exists");
    assert_eq!(channel.messages.len(), 1);
    assert_eq!(channel.messages[0].text, "hello from the group");
    assert_eq!(
        count_unread(&channel, tracked, &participant_character("bob")),
        1
    );
    assert_eq!(
        count_unread(&channel, tracked, &participant_character("alice")),
        0
    );

    let _ = fs::remove_dir_all(&dir);
}
