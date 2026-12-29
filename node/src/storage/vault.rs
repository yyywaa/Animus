use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use animus_crypto::{
    CryptoError, DeviceDelegation, DeviceTrustTier, HybridVerifyKey, HybridSignature, HybridSigningKey, WrappedDek, XWingCiphertext, XWingPublicKey,
    XWingSecretKey, derive_key_argon2id, unwrap_dek, wrap_dek,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use chacha20poly1305::{
    XChaCha20Poly1305,
    aead::{Aead, KeyInit, Payload},
};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::types::StorageError;

const VAULT_VERSION: u8 = 2;
const VAULT_AAD: &[u8] = b"animus-local-vault-v2:";
const BUNDLE_VERSION: u8 = 2;
const BUNDLE_USER_KEY_HKDF_INFO: &[u8] = b"animus-owned-bundle-user-key-v2";
const BUNDLE_USER_KEY_AAD_PREFIX: &[u8] = b"animus-owned-bundle-user-key-v2:";
const BUNDLE_SIGNING_DOMAIN: &[u8] = b"animus-owned-device-bundle-v2:";

pub const KEYCHAIN_SERVICE: &str = "dev.animus.node.vault";
pub const ENV_VAULT_KEY_HEX: &str = "ANIMUS_VAULT_KEY_HEX";
pub const ENV_VAULT_KEY_FILE: &str = "ANIMUS_VAULT_KEY_FILE";

/// Abstraction for retrieving or initializing the 256-bit Key Encryption Key (KEK)
/// that protects `vault.enc`. Allows deterministic testing without OS Keychain prompts.
pub trait KekProvider: Send + Sync {
    fn load_or_create_kek(&self, service: &str, account: &str) -> Result<[u8; 32], StorageError>;

    /// Read-only KEK lookup used when opening an already-initialized `vault.enc`.
    /// Must return an error rather than generating new key material if the KEK is missing.
    fn load_existing_kek(&self, service: &str, account: &str) -> Result<[u8; 32], StorageError>;
}

/// Desktop OS Keychain KEK provider (macOS Keychain, Windows Credential Manager, Linux Secret Service).
pub struct OsKeychainBackend;

impl KekProvider for OsKeychainBackend {
    fn load_or_create_kek(&self, service: &str, account: &str) -> Result<[u8; 32], StorageError> {
        let entry = keyring::Entry::new(service, account)
            .map_err(|e| StorageError::Vault(format!("failed to open OS keychain entry: {e}")))?;

        match entry.get_password() {
            Ok(hex_str) => parse_hex_key_32(&hex_str),
            Err(keyring::Error::NoEntry) => {
                let mut key = Zeroizing::new([0u8; 32]);
                fill_random_bytes(key.as_mut())?;
                let encoded = Zeroizing::new(hex::encode(*key));
                entry.set_password(&encoded).map_err(|e| {
                    StorageError::Vault(format!("failed to store vault KEK in OS keychain: {e}"))
                })?;
                Ok(*key)
            }
            Err(e) => Err(StorageError::Vault(format!(
                "failed to read vault KEK from OS keychain: {e}"
            ))),
        }
    }

    fn load_existing_kek(&self, service: &str, account: &str) -> Result<[u8; 32], StorageError> {
        let entry = keyring::Entry::new(service, account)
            .map_err(|e| StorageError::Vault(format!("failed to open OS keychain entry: {e}")))?;

        match entry.get_password() {
            Ok(hex_str) => parse_hex_key_32(&hex_str),
            Err(keyring::Error::NoEntry) => Err(StorageError::Vault(format!(
                "missing vault KEK in OS keychain for account `{account}`"
            ))),
            Err(e) => Err(StorageError::Vault(format!(
                "failed to read vault KEK from OS keychain: {e}"
            ))),
        }
    }
}

/// Headless VPS `0600` local key-file KEK provider.
pub struct KeyFileBackend {
    pub path: PathBuf,
}

impl KekProvider for KeyFileBackend {
    fn load_or_create_kek(&self, _service: &str, _account: &str) -> Result<[u8; 32], StorageError> {
        load_or_create_key_file(&self.path)
    }

    fn load_existing_kek(&self, _service: &str, _account: &str) -> Result<[u8; 32], StorageError> {
        load_existing_key_file(&self.path)
    }
}

/// How [`LocalVault::unlock_or_init`] obtains the 256-bit vault KEK.
#[derive(Clone)]
pub enum VaultUnlockMode {
    /// Resolution order: `ANIMUS_VAULT_KEY_HEX` -> `ANIMUS_VAULT_KEY_FILE` -> OS Keychain.
    Auto,
    /// Headless VPS `0600` local key file (created with mode `0600` if missing).
    KeyFile(PathBuf),
    /// Direct 256-bit KEK (e.g. parsed from `ANIMUS_VAULT_KEY_HEX` or caller memory).
    HexKey([u8; 32]),
    /// Argon2id-derived KEK from a passphrase (salt stored in `vault.enc` envelope).
    Passphrase(Zeroizing<String>),
    /// Custom KEK provider (e.g. deterministic in-memory test backend).
    Custom(Arc<dyn KekProvider>),
}

/// X-Wing + XChaCha20-Poly1305 wrapped root `HybridSigningKey` seed for an owned device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrappedUserKey {
    pub xwing_ct: XWingCiphertext,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
}

/// Single wrapped `(character_uuid, dek_version)` entry inside an [`OwnedDeviceBundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundledCharacterDek {
    pub character_uuid: Uuid,
    pub dek_version: u32,
    pub wrapped_dek: WrappedDek,
}

/// Signed, X-Wing-encrypted transfer bundle for provisioning a secondary owned device (e.g. VPS)
/// with the owner's root identity and `CharacterDek`s without split-brain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedDeviceBundle {
    pub version: u8,
    pub user_id: String,
    pub target_device_id: String,
    pub wrapped_user_key: WrappedUserKey,
    pub character_deks: Vec<BundledCharacterDek>,
    pub bundle_signature: HybridSignature,
}

/// Summary returned after importing an [`OwnedDeviceBundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportedBundleSummary {
    pub user_id: String,
    pub imported_characters: Vec<(Uuid, u32)>,
}

#[derive(Serialize, Deserialize)]
struct VaultFileEnvelope {
    version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    salt_b64: Option<String>,
    nonce_b64: String,
    ciphertext_b64: String,
}

#[derive(Serialize, Deserialize)]
struct VaultPlaintext {
    db_key_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_signing_key_b64: Option<String>,
    device_sig_key_b64: String,
    device_kem_key_b64: String,
    #[serde(default)]
    character_deks: Vec<VaultDekEntry>,
}

#[derive(Serialize, Deserialize)]
struct VaultDekEntry {
    character_uuid: Uuid,
    dek_version: u32,
    dek_b64: String,
}

/// Encrypted local key vault persisting the SQLCipher DB key, user root signing key,
/// device PQC keys, and per-character `CharacterDek` versions.
pub struct LocalVault {
    vault_path: PathBuf,
    kek: Zeroizing<[u8; 32]>,
    kdf_salt: Option<[u8; 16]>,
    db_key: Zeroizing<[u8; 32]>,
    user_signing_key: Option<HybridSigningKey>,
    // In-memory only. Revalidated from the device delegation on every startup.
    delegated_owner: Option<(HybridVerifyKey, Option<i64>)>,
    device_sig_key: HybridSigningKey,
    device_kem_key: XWingSecretKey,
    character_deks: BTreeMap<(Uuid, u32), Zeroizing<[u8; 32]>>,
}

impl LocalVault {
    /// Unlocks an existing `vault.enc` or initializes a fresh encrypted vault on first run.
    pub fn unlock_or_init(
        vault_path: &Path,
        mode: VaultUnlockMode,
    ) -> Result<Self, StorageError> {
        Self::unlock_or_init_with_root(vault_path, mode, true)
    }

    /// Unlocks an existing `vault.enc` or initializes a fresh encrypted vault.
    /// Subordinate nodes pass `create_root_key = false` so they never mint an
    /// independent `user.key` and instead authenticate under their owner's
    /// signed `DeviceDelegation`.
    pub fn unlock_or_init_with_root(
        vault_path: &Path,
        mode: VaultUnlockMode,
        create_root_key: bool,
    ) -> Result<Self, StorageError> {
        if let Some(parent) = vault_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let account = keychain_account_for_path(vault_path);

        if vault_path.exists() {
            let raw = fs::read(vault_path)?;
            let envelope: VaultFileEnvelope = serde_json::from_slice(&raw)?;
            if envelope.version != VAULT_VERSION {
                return Err(StorageError::Vault(format!(
                    "unsupported vault version {}",
                    envelope.version
                )));
            }
            let (kek, kdf_salt) = resolve_kek_for_existing(&mode, &account, &envelope)?;
            let nonce_bytes = B64
                .decode(&envelope.nonce_b64)
                .map_err(|e| StorageError::Vault(format!("invalid vault nonce base64: {e}")))?;
            let nonce: [u8; 24] = nonce_bytes
                .try_into()
                .map_err(|_| StorageError::Vault("invalid vault nonce length".to_string()))?;
            let ct = B64
                .decode(&envelope.ciphertext_b64)
                .map_err(|e| StorageError::Vault(format!("invalid vault ciphertext base64: {e}")))?;

            let cipher = XChaCha20Poly1305::new((&*kek).into());
            let pt_bytes = Zeroizing::new(
                cipher
                    .decrypt(
                        (&nonce).into(),
                        Payload {
                            msg: &ct,
                            aad: VAULT_AAD,
                        },
                    )
                    .map_err(|_| StorageError::Crypto(CryptoError::AeadDecryptionFailed))?,
            );

            let pt: VaultPlaintext = serde_json::from_slice(&pt_bytes)?;
            let db_key = Zeroizing::new(decode_b64_fixed::<32>(&pt.db_key_b64, "db_key")?);
            let user_signing_key = match pt.user_signing_key_b64 {
                Some(ref b64) => {
                    let raw_sk = Zeroizing::new(decode_b64_fixed::<64>(b64, "user_signing_key")?);
                    Some(HybridSigningKey::from_bytes(&raw_sk))
                }
                None => None,
            };
            let dev_sig_raw =
                Zeroizing::new(decode_b64_fixed::<64>(&pt.device_sig_key_b64, "device_sig_key")?);
            let device_sig_key = HybridSigningKey::from_bytes(&dev_sig_raw);
            let dev_kem_raw =
                Zeroizing::new(decode_b64_fixed::<32>(&pt.device_kem_key_b64, "device_kem_key")?);
            let device_kem_key = XWingSecretKey::from_bytes(&dev_kem_raw);

            let mut character_deks = BTreeMap::new();
            for entry in pt.character_deks {
                let dek = Zeroizing::new(decode_b64_fixed::<32>(&entry.dek_b64, "character_dek")?);
                character_deks.insert((entry.character_uuid, entry.dek_version), dek);
            }

            Ok(Self {
                vault_path: vault_path.to_path_buf(),
                kek,
                kdf_salt,
                db_key,
                user_signing_key,
                delegated_owner: None,
                device_sig_key,
                device_kem_key,
                character_deks,
            })
        } else {
            let (kek, kdf_salt) = resolve_kek_for_new(&mode, &account)?;
            let mut db_key = Zeroizing::new([0u8; 32]);
            fill_random_bytes(db_key.as_mut())?;
            let user_signing_key = if create_root_key {
                Some(HybridSigningKey::generate()?)
            } else {
                None
            };
            let device_sig_key = HybridSigningKey::generate()?;
            let device_kem_key = XWingSecretKey::generate()?;

            let vault = Self {
                vault_path: vault_path.to_path_buf(),
                kek,
                kdf_salt,
                db_key,
                user_signing_key,
                delegated_owner: None,
                device_sig_key,
                device_kem_key,
                character_deks: BTreeMap::new(),
            };
            vault.save()?;
            Ok(vault)
        }
    }

    pub fn user_signing_key(&self) -> Option<&HybridSigningKey> {
        self.user_signing_key.as_ref()
    }

    /// Removes any locally generated root `user_signing_key` so this node acts
    /// purely as a subordinate device under an externally signed `DeviceDelegation`.
    pub fn clear_user_signing_key(&mut self) -> Result<(), StorageError> {
        self.user_signing_key = None;
        self.save()
    }

    pub fn user_id(&self) -> Option<String> {
        self.user_signing_key.as_ref().map(|k| k.user_id())
    }

    pub fn bind_delegated_owner(
        &mut self,
        delegation: &DeviceDelegation,
        owner: HybridVerifyKey,
        now_ms: i64,
    ) -> Result<(), String> {
        if &delegation.device_sig_pk != self.device_sig_key.verify_key()
            || delegation.device_kem_pk != self.device_kem_key.public_key()
        {
            return Err("delegation does not match this device".into());
        }
        delegation.verify(&owner, now_ms).map_err(|e| e.to_string())?;
        self.delegated_owner = (delegation.tier == DeviceTrustTier::FullTerritory)
            .then_some((owner, delegation.expires_at));
        Ok(())
    }

    pub fn node_owner_key(&self) -> Option<&HybridVerifyKey> {
        if let Some(sk) = self.user_signing_key() {
            return Some(sk.verify_key());
        }
        let (key, expiry) = self.delegated_owner.as_ref()?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?;
        expiry.is_none_or(|end| (now.as_millis() as i64) < end).then_some(key)
    }

    pub fn node_owner_id(&self) -> Option<String> {
        self.node_owner_key().map(animus_crypto::compute_user_id)
    }

    pub fn device_sig_key(&self) -> &HybridSigningKey {
        &self.device_sig_key
    }

    pub fn device_kem_key(&self) -> &XWingSecretKey {
        &self.device_kem_key
    }

    pub fn db_key(&self) -> [u8; 32] {
        *self.db_key
    }

    pub fn get_dek(&self, character_uuid: Uuid, dek_version: u32) -> Result<[u8; 32], StorageError> {
        self.character_deks
            .get(&(character_uuid, dek_version))
            .map(|k| **k)
            .ok_or(StorageError::MissingDek {
                character_uuid,
                dek_version: Some(dek_version),
            })
    }

    pub fn active_dek_version(&self, character_uuid: Uuid) -> Option<u32> {
        self.character_deks
            .range((character_uuid, 0)..=(character_uuid, u32::MAX))
            .next_back()
            .map(|((_, ver), _)| *ver)
    }

    pub fn active_dek(&self, character_uuid: Uuid) -> Result<(u32, [u8; 32]), StorageError> {
        self.character_deks
            .range((character_uuid, 0)..=(character_uuid, u32::MAX))
            .next_back()
            .map(|((_, ver), dek)| (*ver, **dek))
            .ok_or(StorageError::MissingDek {
                character_uuid,
                dek_version: None,
            })
    }

    pub fn put_dek(
        &mut self,
        character_uuid: Uuid,
        dek_version: u32,
        dek: [u8; 32],
    ) -> Result<(), StorageError> {
        if dek_version == 0 {
            return Err(StorageError::Vault(
                "dek_version must be >= 1".to_string(),
            ));
        }
        self.character_deks
            .insert((character_uuid, dek_version), Zeroizing::new(dek));
        self.save()
    }

    /// Stores a DEK only when that `(character_uuid, dek_version)` is not
    /// already present, avoiding a redundant vault rewrite on every sync.
    pub fn put_dek_if_missing(
        &mut self,
        character_uuid: Uuid,
        dek_version: u32,
        dek: [u8; 32],
    ) -> Result<bool, StorageError> {
        if self
            .character_deks
            .contains_key(&(character_uuid, dek_version))
        {
            return Ok(false);
        }
        self.put_dek(character_uuid, dek_version, dek)?;
        Ok(true)
    }

    /// Returns the active DEK for `character_uuid`, or generates and persists DEK v1 if none exists.
    pub fn ensure_character_dek(
        &mut self,
        character_uuid: Uuid,
    ) -> Result<(u32, [u8; 32]), StorageError> {
        if let Ok(existing) = self.active_dek(character_uuid) {
            return Ok(existing);
        }
        let mut dek = Zeroizing::new([0u8; 32]);
        fill_random_bytes(dek.as_mut())?;
        self.put_dek(character_uuid, 1, *dek)?;
        Ok((1, *dek))
    }

    /// Generates and persists a fresh 256-bit DEK at `active_version + 1`.
    pub fn rotate_dek(&mut self, character_uuid: Uuid) -> Result<(u32, [u8; 32]), StorageError> {
        let next_ver = self
            .active_dek_version(character_uuid)
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| StorageError::Vault("dek_version overflow".to_string()))?;
        let mut dek = Zeroizing::new([0u8; 32]);
        fill_random_bytes(dek.as_mut())?;
        self.put_dek(character_uuid, next_ver, *dek)?;
        Ok((next_ver, *dek))
    }

    /// Exports an X-Wing-wrapped, owner-signed bundle carrying `user_signing_key` and all
    /// stored `CharacterDek` versions for `character_uuids` to a secondary owned device.
    pub fn export_owned_device_bundle(
        &self,
        target_device_id: &str,
        target_device_kem_pk: &XWingPublicKey,
        character_uuids: &[Uuid],
    ) -> Result<OwnedDeviceBundle, StorageError> {
        if target_device_id.trim().is_empty() {
            return Err(StorageError::Vault(
                "target_device_id must not be empty".to_string(),
            ));
        }
        let user_sk = self.user_signing_key.as_ref().ok_or_else(|| {
            StorageError::Vault(
                "cannot export owned-device bundle without root user_signing_key".to_string(),
            )
        })?;
        let user_id = user_sk.user_id();

        let wrapped_user_key = wrap_user_key(
            target_device_kem_pk,
            &user_sk.to_bytes(),
            &user_id,
            target_device_id,
        )?;

        let mut character_deks = Vec::new();
        for &cid in character_uuids {
            let mut found_any = false;
            for ((_, ver), dek) in self.character_deks.range((cid, 0)..=(cid, u32::MAX)) {
                found_any = true;
                let wrapped_dek =
                    wrap_dek(target_device_kem_pk, dek, cid, target_device_id, *ver)?;
                character_deks.push(BundledCharacterDek {
                    character_uuid: cid,
                    dek_version: *ver,
                    wrapped_dek,
                });
            }
            if !found_any {
                return Err(StorageError::MissingDek {
                    character_uuid: cid,
                    dek_version: None,
                });
            }
        }

        let signing_bytes = bundle_signing_bytes(
            BUNDLE_VERSION,
            &user_id,
            target_device_id,
            &wrapped_user_key,
            &character_deks,
        );
        let bundle_signature = user_sk.sign(&signing_bytes);

        Ok(OwnedDeviceBundle {
            version: BUNDLE_VERSION,
            user_id,
            target_device_id: target_device_id.to_string(),
            wrapped_user_key,
            character_deks,
            bundle_signature,
        })
    }

    /// Verifies and imports an [`OwnedDeviceBundle`] onto this owned device, persisting
    /// the transferred root `user_signing_key` and all unwrapped `CharacterDek`s.
    pub fn import_owned_device_bundle(
        &mut self,
        expected_device_id: &str,
        bundle: &OwnedDeviceBundle,
    ) -> Result<ImportedBundleSummary, StorageError> {
        if bundle.version != BUNDLE_VERSION {
            return Err(StorageError::Vault(format!(
                "unsupported owned-device bundle version {}",
                bundle.version
            )));
        }
        if bundle.target_device_id != expected_device_id {
            return Err(StorageError::Vault(format!(
                "bundle target_device_id `{}` does not match `{expected_device_id}`",
                bundle.target_device_id
            )));
        }

        let user_sk_bytes = unwrap_user_key(
            &self.device_kem_key,
            &bundle.wrapped_user_key,
            &bundle.user_id,
            expected_device_id,
        )?;
        let user_sk = HybridSigningKey::from_bytes(&user_sk_bytes);
        if user_sk.user_id() != bundle.user_id {
            return Err(StorageError::Vault(
                "unwrapped user_signing_key does not match bundle user_id".to_string(),
            ));
        }

        let signing_bytes = bundle_signing_bytes(
            bundle.version,
            &bundle.user_id,
            &bundle.target_device_id,
            &bundle.wrapped_user_key,
            &bundle.character_deks,
        );
        user_sk
            .verify_key()
            .verify(&signing_bytes, &bundle.bundle_signature)?;

        let mut unwrapped_deks = Vec::with_capacity(bundle.character_deks.len());
        for entry in &bundle.character_deks {
            let dek = unwrap_dek(
                &self.device_kem_key,
                &entry.wrapped_dek,
                entry.character_uuid,
                expected_device_id,
                entry.dek_version,
            )?;
            unwrapped_deks.push((entry.character_uuid, entry.dek_version, Zeroizing::new(dek)));
        }

        let mut imported_characters = Vec::with_capacity(unwrapped_deks.len());
        self.user_signing_key = Some(user_sk);
        for (cid, ver, dek) in unwrapped_deks {
            self.character_deks.insert((cid, ver), dek);
            imported_characters.push((cid, ver));
        }
        self.save()?;

        Ok(ImportedBundleSummary {
            user_id: bundle.user_id.clone(),
            imported_characters,
        })
    }

    fn save(&self) -> Result<(), StorageError> {
        let character_deks = self
            .character_deks
            .iter()
            .map(|((cid, ver), dek)| VaultDekEntry {
                character_uuid: *cid,
                dek_version: *ver,
                dek_b64: B64.encode(dek.as_slice()),
            })
            .collect();

        let plaintext = VaultPlaintext {
            db_key_b64: B64.encode(self.db_key.as_slice()),
            user_signing_key_b64: self
                .user_signing_key
                .as_ref()
                .map(|sk| B64.encode(sk.to_bytes().as_slice())),
            device_sig_key_b64: B64.encode(self.device_sig_key.to_bytes().as_slice()),
            device_kem_key_b64: B64.encode(self.device_kem_key.to_bytes().as_slice()),
            character_deks,
        };

        let pt_bytes = Zeroizing::new(serde_json::to_vec(&plaintext)?);
        let mut nonce = [0u8; 24];
        fill_random_bytes(&mut nonce)?;

        let cipher = XChaCha20Poly1305::new((&*self.kek).into());
        let ciphertext = cipher
            .encrypt(
                (&nonce).into(),
                Payload {
                    msg: &pt_bytes,
                    aad: VAULT_AAD,
                },
            )
            .map_err(|_| StorageError::Crypto(CryptoError::AeadEncryptionFailed))?;

        let envelope = VaultFileEnvelope {
            version: VAULT_VERSION,
            salt_b64: self.kdf_salt.map(|s| B64.encode(s)),
            nonce_b64: B64.encode(nonce),
            ciphertext_b64: B64.encode(ciphertext),
        };
        let encoded = serde_json::to_vec_pretty(&envelope)?;
        atomic_write_secret_file(&self.vault_path, &encoded)
    }
}

fn resolve_kek_for_existing(
    mode: &VaultUnlockMode,
    account: &str,
    envelope: &VaultFileEnvelope,
) -> Result<(Zeroizing<[u8; 32]>, Option<[u8; 16]>), StorageError> {
    match mode {
        VaultUnlockMode::Passphrase(pass) => {
            let salt_b64 = envelope.salt_b64.as_deref().ok_or_else(|| {
                StorageError::Vault("vault was not initialized with a passphrase salt".to_string())
            })?;
            let salt = decode_b64_fixed::<16>(salt_b64, "kdf_salt")?;
            let kek = derive_key_argon2id(pass.as_bytes(), &salt)?;
            Ok((kek, Some(salt)))
        }
        other => Ok((resolve_non_passphrase_kek(other, account, false)?, None)),
    }
}

fn resolve_kek_for_new(
    mode: &VaultUnlockMode,
    account: &str,
) -> Result<(Zeroizing<[u8; 32]>, Option<[u8; 16]>), StorageError> {
    match mode {
        VaultUnlockMode::Passphrase(pass) => {
            let mut salt = [0u8; 16];
            fill_random_bytes(&mut salt)?;
            let kek = derive_key_argon2id(pass.as_bytes(), &salt)?;
            Ok((kek, Some(salt)))
        }
        other => Ok((resolve_non_passphrase_kek(other, account, true)?, None)),
    }
}

fn resolve_non_passphrase_kek(
    mode: &VaultUnlockMode,
    account: &str,
    create_if_missing: bool,
) -> Result<Zeroizing<[u8; 32]>, StorageError> {
    match mode {
        VaultUnlockMode::Auto => {
            if let Ok(hex_val) = std::env::var(ENV_VAULT_KEY_HEX)
                && !hex_val.trim().is_empty()
            {
                return Ok(Zeroizing::new(parse_hex_key_32(&hex_val)?));
            }
            if let Ok(file_val) = std::env::var(ENV_VAULT_KEY_FILE)
                && !file_val.trim().is_empty()
            {
                let path = Path::new(file_val.trim());
                let key = if create_if_missing {
                    load_or_create_key_file(path)?
                } else {
                    load_existing_key_file(path)?
                };
                return Ok(Zeroizing::new(key));
            }
            let key = if create_if_missing {
                OsKeychainBackend.load_or_create_kek(KEYCHAIN_SERVICE, account)?
            } else {
                OsKeychainBackend.load_existing_kek(KEYCHAIN_SERVICE, account)?
            };
            Ok(Zeroizing::new(key))
        }
        VaultUnlockMode::KeyFile(path) => {
            let key = if create_if_missing {
                load_or_create_key_file(path)?
            } else {
                load_existing_key_file(path)?
            };
            Ok(Zeroizing::new(key))
        }
        VaultUnlockMode::HexKey(key) => Ok(Zeroizing::new(*key)),
        VaultUnlockMode::Custom(provider) => {
            let key = if create_if_missing {
                provider.load_or_create_kek(KEYCHAIN_SERVICE, account)?
            } else {
                provider.load_existing_kek(KEYCHAIN_SERVICE, account)?
            };
            Ok(Zeroizing::new(key))
        }
        VaultUnlockMode::Passphrase(_) => unreachable!("handled by caller"),
    }
}

fn load_existing_key_file(path: &Path) -> Result<[u8; 32], StorageError> {
    if !path.exists() {
        return Err(StorageError::Vault(format!(
            "vault key file {} does not exist",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path)?.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(StorageError::Vault(format!(
                "vault key file {} has insecure permissions {:04o}; expected 0600",
                path.display(),
                mode
            )));
        }
    }
    let raw = Zeroizing::new(fs::read_to_string(path)?);
    parse_hex_key_32(&raw)
}

fn load_or_create_key_file(path: &Path) -> Result<[u8; 32], StorageError> {
    if path.exists() {
        return load_existing_key_file(path);
    }

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let mut key = Zeroizing::new([0u8; 32]);
    fill_random_bytes(key.as_mut())?;
    let content = Zeroizing::new(format!("{}\n", hex::encode(*key)));
    atomic_write_secret_file(path, content.as_bytes())?;
    Ok(*key)
}

fn atomic_write_secret_file(path: &Path, data: &[u8]) -> Result<(), StorageError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("secret");
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp-{}", Uuid::now_v7()));

    let write_res = (|| -> Result<(), StorageError> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn parse_hex_key_32(raw: &str) -> Result<[u8; 32], StorageError> {
    let trimmed = raw.trim();
    let bytes = Zeroizing::new(
        hex::decode(trimmed)
            .map_err(|e| StorageError::Vault(format!("invalid hex vault key: {e}")))?,
    );
    bytes.as_slice().try_into().map_err(|_| {
        StorageError::Vault(format!(
            "invalid vault key length: expected 32 bytes (64 hex chars), got {} bytes",
            bytes.len()
        ))
    })
}

fn decode_b64_fixed<const N: usize>(raw: &str, label: &str) -> Result<[u8; N], StorageError> {
    let bytes = Zeroizing::new(
        B64.decode(raw)
            .map_err(|e| StorageError::Vault(format!("invalid base64 for {label}: {e}")))?,
    );
    bytes.as_slice().try_into().map_err(|_| {
        StorageError::Vault(format!(
            "invalid length for {label}: expected {N}, got {}",
            bytes.len()
        ))
    })
}

fn fill_random_bytes(dest: &mut [u8]) -> Result<(), StorageError> {
    getrandom::fill(dest).map_err(|e| StorageError::Crypto(CryptoError::RngFailed(e.to_string())))
}

fn keychain_account_for_path(vault_path: &Path) -> String {
    let parent = match vault_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let canonical_parent = parent
        .canonicalize()
        .unwrap_or_else(|_| parent.to_path_buf());
    let resolved = match vault_path.file_name() {
        Some(name) => canonical_parent.join(name),
        None => canonical_parent,
    };
    format!("vault:{}", resolved.to_string_lossy())
}

fn user_key_wrap_aad(user_id: &str, target_device_id: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(
        BUNDLE_USER_KEY_AAD_PREFIX.len() + 8 + user_id.len() + target_device_id.len(),
    );
    aad.extend_from_slice(BUNDLE_USER_KEY_AAD_PREFIX);
    aad.extend_from_slice(&(user_id.len() as u32).to_be_bytes());
    aad.extend_from_slice(user_id.as_bytes());
    aad.extend_from_slice(&(target_device_id.len() as u32).to_be_bytes());
    aad.extend_from_slice(target_device_id.as_bytes());
    aad
}

fn derive_bundle_user_wrap_key(shared_secret: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>, StorageError> {
    let hk = Hkdf::<Sha256>::new(None, shared_secret);
    let mut wrap_key = Zeroizing::new([0u8; 32]);
    hk.expand(BUNDLE_USER_KEY_HKDF_INFO, wrap_key.as_mut())
        .map_err(|e| StorageError::Crypto(CryptoError::KdfFailed(e.to_string())))?;
    Ok(wrap_key)
}

fn wrap_user_key(
    recipient_pk: &XWingPublicKey,
    user_sk_bytes: &[u8; 64],
    user_id: &str,
    target_device_id: &str,
) -> Result<WrappedUserKey, StorageError> {
    let (xwing_ct, ss) = recipient_pk.encapsulate()?;
    let wrap_key = derive_bundle_user_wrap_key(&ss)?;
    let aad = user_key_wrap_aad(user_id, target_device_id);
    let mut nonce = [0u8; 24];
    fill_random_bytes(&mut nonce)?;

    let cipher = XChaCha20Poly1305::new((&*wrap_key).into());
    let ciphertext = cipher
        .encrypt(
            (&nonce).into(),
            Payload {
                msg: user_sk_bytes.as_slice(),
                aad: &aad,
            },
        )
        .map_err(|_| StorageError::Crypto(CryptoError::AeadEncryptionFailed))?;

    Ok(WrappedUserKey {
        xwing_ct,
        nonce_b64: B64.encode(nonce),
        ciphertext_b64: B64.encode(ciphertext),
    })
}

fn unwrap_user_key(
    recipient_sk: &XWingSecretKey,
    wrapped: &WrappedUserKey,
    user_id: &str,
    target_device_id: &str,
) -> Result<Zeroizing<[u8; 64]>, StorageError> {
    let ss = recipient_sk.decapsulate(&wrapped.xwing_ct)?;
    let wrap_key = derive_bundle_user_wrap_key(&ss)?;
    let aad = user_key_wrap_aad(user_id, target_device_id);
    let nonce = decode_b64_fixed::<24>(&wrapped.nonce_b64, "wrapped_user_key.nonce")?;
    let ciphertext = B64
        .decode(&wrapped.ciphertext_b64)
        .map_err(|e| StorageError::Vault(format!("invalid wrapped_user_key ciphertext: {e}")))?;

    let cipher = XChaCha20Poly1305::new((&*wrap_key).into());
    let pt = Zeroizing::new(
        cipher
            .decrypt(
                (&nonce).into(),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| StorageError::Crypto(CryptoError::AeadDecryptionFailed))?,
    );
    let arr: [u8; 64] = pt.as_slice().try_into().map_err(|_| {
        StorageError::Crypto(CryptoError::InvalidCiphertext(format!(
            "unwrapped user_signing_key length mismatch: expected 64, got {}",
            pt.len()
        )))
    })?;
    Ok(Zeroizing::new(arr))
}

fn bundle_signing_bytes(
    version: u8,
    user_id: &str,
    target_device_id: &str,
    wrapped_user_key: &WrappedUserKey,
    character_deks: &[BundledCharacterDek],
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(2048);
    buf.extend_from_slice(BUNDLE_SIGNING_DOMAIN);
    buf.push(version);
    buf.extend_from_slice(&(user_id.len() as u32).to_be_bytes());
    buf.extend_from_slice(user_id.as_bytes());
    buf.extend_from_slice(&(target_device_id.len() as u32).to_be_bytes());
    buf.extend_from_slice(target_device_id.as_bytes());
    buf.extend_from_slice(wrapped_user_key.xwing_ct.as_bytes());
    buf.extend_from_slice(&(wrapped_user_key.nonce_b64.len() as u32).to_be_bytes());
    buf.extend_from_slice(wrapped_user_key.nonce_b64.as_bytes());
    buf.extend_from_slice(&(wrapped_user_key.ciphertext_b64.len() as u32).to_be_bytes());
    buf.extend_from_slice(wrapped_user_key.ciphertext_b64.as_bytes());
    buf.extend_from_slice(&(character_deks.len() as u32).to_be_bytes());
    for entry in character_deks {
        buf.extend_from_slice(entry.character_uuid.as_bytes());
        buf.extend_from_slice(&entry.dek_version.to_be_bytes());
        buf.extend_from_slice(entry.wrapped_dek.xwing_ct.as_bytes());
        buf.extend_from_slice(&entry.wrapped_dek.nonce);
        buf.extend_from_slice(&(entry.wrapped_dek.encrypted_dek_tag.len() as u32).to_be_bytes());
        buf.extend_from_slice(&entry.wrapped_dek.encrypted_dek_tag);
    }
    buf
}
