use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use animus_crypto::{
    DeviceDelegation, DeviceTrustTier, HybridSigningKey, HybridVerifyKey, XWingPublicKey,
};
use iroh::SecretKey;
use serde::Serialize;
use uuid::Uuid;

use crate::storage::LocalVault;

use super::territory::{CharacterTarget, TerritoryPolicyStore};
use super::users::TrustedUserStore;

const DEFAULT_DELEGATION_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Device-local hybrid post-quantum keys and root-signed delegation carried by [`P2pNode`].
#[derive(Clone)]
pub struct P2pNodeIdentity {
    pub device_sig_key: HybridSigningKey,
    pub device_kem_pk: XWingPublicKey,
    pub delegation: DeviceDelegation,
}

impl P2pNodeIdentity {
    pub fn new(
        device_sig_key: HybridSigningKey,
        device_kem_pk: XWingPublicKey,
        delegation: DeviceDelegation,
    ) -> Result<Self, String> {
        if &delegation.device_sig_pk != device_sig_key.verify_key() {
            return Err(
                "DeviceDelegation.device_sig_pk does not match local device_sig_key".to_string(),
            );
        }
        if delegation.device_kem_pk != device_kem_pk {
            return Err(
                "DeviceDelegation.device_kem_pk does not match local device_kem_pk".to_string(),
            );
        }
        Ok(Self {
            device_sig_key,
            device_kem_pk,
            delegation,
        })
    }
}

/// Loads the persistent 32-byte Ed25519 Iroh secret key from `key_path`, or
/// generates and atomically writes one with `0600` permissions on Unix.
pub fn load_or_create_secret_key(key_path: &Path) -> Result<SecretKey, String> {
    if key_path.is_file() {
        let bytes = fs::read(key_path)
            .map_err(|e| format!("failed to read `{}`: {e}", key_path.display()))?;
        let raw: [u8; 32] = bytes.try_into().map_err(|_| {
            format!(
                "invalid device key length in `{}` (expected 32 bytes)",
                key_path.display()
            )
        })?;
        return Ok(SecretKey::from_bytes(&raw));
    }

    let mut rng = rand_bytes_32();
    let key = SecretKey::from_bytes(&rng);
    rng.fill(0);

    save_bytes_atomic(key_path, &key.to_bytes(), "device.key")?;
    Ok(key)
}

/// Loads the Iroh `SecretKey` and resolves this node's [`P2pNodeIdentity`] from
/// `vault` and `delegation_path`, signing or renewing a `FullTerritory` delegation
/// when the vault holds the owner's root signing key.
pub fn load_or_create_node_identity(
    key_path: &Path,
    delegation_path: &Path,
    vault: &LocalVault,
) -> Result<(SecretKey, P2pNodeIdentity), String> {
    let secret_key = load_or_create_secret_key(key_path)?;
    let endpoint_id = secret_key.public().to_string();
    let device_sig_key = vault.device_sig_key().clone();
    let device_kem_pk = vault.device_kem_key().public_key();
    let now_ms = current_unix_ms();

    if delegation_path.is_file()
        && let Ok(existing) = load_device_delegation(delegation_path)
    {
        let keys_match = existing.device_id == endpoint_id
            && &existing.device_sig_pk == device_sig_key.verify_key()
            && existing.device_kem_pk == device_kem_pk;
        let not_near_expiry = existing
            .expires_at
            .is_none_or(|exp| now_ms < exp.saturating_sub(24 * 60 * 60 * 1000));
        let user_matches = vault
            .user_signing_key()
            .is_none_or(|usk| existing.verify(usk.verify_key(), now_ms).is_ok());

        if keys_match && not_near_expiry && user_matches {
            let identity = P2pNodeIdentity::new(device_sig_key, device_kem_pk, existing)?;
            return Ok((secret_key, identity));
        }
    }

    let user_sk = vault.user_signing_key().ok_or_else(|| {
        format!(
            "missing valid DeviceDelegation at `{}` and vault has no root user_signing_key",
            delegation_path.display()
        )
    })?;
    let delegation = DeviceDelegation::sign(
        user_sk,
        endpoint_id,
        device_sig_key.verify_key().clone(),
        device_kem_pk.clone(),
        DeviceTrustTier::FullTerritory,
        now_ms,
        Some(now_ms.saturating_add(DEFAULT_DELEGATION_TTL_MS)),
    )
    .map_err(|e| format!("failed to sign local DeviceDelegation: {e}"))?;

    save_device_delegation_atomic(delegation_path, &delegation)?;
    let identity = P2pNodeIdentity::new(device_sig_key, device_kem_pk, delegation)?;
    Ok((secret_key, identity))
}

pub fn load_device_delegation(path: &Path) -> Result<DeviceDelegation, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("failed to parse `{}`: {e}", path.display()))
}

pub fn save_device_delegation_atomic(
    path: &Path,
    delegation: &DeviceDelegation,
) -> Result<(), String> {
    save_json_atomic(path, delegation, "device_delegation.json")
}

/// Provisions explicit owner trust in `users.json` and initial single-user territory
/// rules in `territory_policy.json` on first node initialization, avoiding implicit
/// `is_local_device` bypasses in authorization paths.
pub fn bootstrap_owner_trust(
    users: &TrustedUserStore,
    territory: &TerritoryPolicyStore,
    owner_pk: HybridVerifyKey,
    now_ms: i64,
) -> Result<(), String> {
    let owner_uid = animus_crypto::compute_user_id(&owner_pk);
    if users.lookup_verified_key(&owner_uid).is_none() {
        users.upsert_verified("owner", owner_pk, now_ms)?;
    }
    if !territory.path().exists() && territory.list_inbound_rules().is_empty() {
        territory.set_inbound_rule(
            owner_uid,
            None,
            CharacterTarget::AnyOfOwner,
            [
                animus_crypto::PeerScope::Capabilities,
                animus_crypto::PeerScope::ClientChat,
                animus_crypto::PeerScope::ClientAdmin,
                animus_crypto::PeerScope::ExperiencePull,
                animus_crypto::PeerScope::Notify,
                animus_crypto::PeerScope::RpcTool,
                animus_crypto::PeerScope::RpcShell,
            ],
        )?;
    }
    Ok(())
}

pub(crate) fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn save_json_atomic<T: Serialize>(
    path: &Path,
    value: &T,
    label: &str,
) -> Result<(), String> {
    let body =
        serde_json::to_string_pretty(value).map_err(|e| format!("serialize {label}: {e}"))?;
    save_bytes_atomic(path, body.as_bytes(), label)
}

fn save_bytes_atomic(path: &Path, bytes: &[u8], label: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("create dir for {label}: {e}"))?;
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("animus");
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp-{}", Uuid::now_v7()));
    let res = (|| -> Result<(), String> {
        let mut file = File::create(&tmp_path)
            .map_err(|e| format!("failed to create temp {label}: {e}"))?;
        restrict_permissions(&tmp_path)?;
        file.write_all(bytes)
            .map_err(|e| format!("failed to write temp {label}: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("failed to fsync temp {label}: {e}"))?;
        drop(file);
        fs::rename(&tmp_path, path)
            .map_err(|e| format!("failed to rename temp {label}: {e}"))?;
        Ok(())
    })();

    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("failed to chmod 0600 on `{}`: {e}", path.display()))
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Derives 32 cryptographically strong random bytes using OS-backed CSPRNG.
fn rand_bytes_32() -> [u8; 32] {
    let mut out = [0u8; 32];
    let _ = getrandom::fill(&mut out);
    out
}
