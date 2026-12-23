use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::hybrid_sig::{HybridSignature, HybridSigningKey, HybridVerifyKey, compute_user_id};
use crate::xwing_wrap::XWingPublicKey;
use crate::{CryptoError, canonical};

/// Current schema version for [`DeviceDelegation`].
pub const DEVICE_DELEGATION_VERSION: u8 = 2;
/// Current schema version for [`CharacterAuthClaim`].
pub const CHARACTER_AUTH_CLAIM_VERSION: u8 = 2;
/// Default validity window (7 days in milliseconds) for [`CharacterAuthClaim`].
pub const DEFAULT_AUTH_CLAIM_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;

const DEVICE_DELEGATION_DOMAIN: &[u8] = b"animus-device-delegation-v2:";
const CHARACTER_AUTH_CLAIM_DOMAIN: &[u8] = b"animus-character-auth-claim-v2:";

/// Authorization tier granted by a user's root key to a specific device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceTrustTier {
    /// Routine chat & sync only (e.g. phone without root `user.key`); cannot issue high-risk policy updates.
    StandardDevice,
    /// Full territory authority on owned desktop/VPS nodes.
    FullTerritory,
}

impl DeviceTrustTier {
    fn canonical_tag(self) -> u8 {
        match self {
            DeviceTrustTier::StandardDevice => 0,
            DeviceTrustTier::FullTerritory => 1,
        }
    }
}

/// Explicit authorization scopes for territory/device RPC capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerScope {
    Capabilities,
    ClientInbox,
    ClientChat,
    ClientAdmin,
    ExperiencePull,
    Notify,
    FileReceive,
    FileCollect,
    RpcTool,
    /// Explicit elevated scope required for remote shell/write/edit mutations.
    RpcShell,
}

impl PeerScope {
    /// Canonical lowercase snake_case name used in deterministic signature transcripts.
    pub fn canonical_str(self) -> &'static str {
        match self {
            PeerScope::Capabilities => "capabilities",
            PeerScope::ClientInbox => "client_inbox",
            PeerScope::ClientChat => "client_chat",
            PeerScope::ClientAdmin => "client_admin",
            PeerScope::ExperiencePull => "experience_pull",
            PeerScope::Notify => "notify",
            PeerScope::FileReceive => "file_receive",
            PeerScope::FileCollect => "file_collect",
            PeerScope::RpcTool => "rpc_tool",
            PeerScope::RpcShell => "rpc_shell",
        }
    }
}

/// User-signed delegation binding a physical device's Iroh `EndpointId` and PQC keys to `user_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceDelegation {
    pub version: u8,
    pub user_id: String,
    pub device_id: String,
    pub device_sig_pk: HybridVerifyKey,
    pub device_kem_pk: XWingPublicKey,
    pub tier: DeviceTrustTier,
    pub issued_at: i64,
    pub expires_at: Option<i64>,
    pub signature: HybridSignature,
}

impl DeviceDelegation {
    /// Signs a new `v2` [`DeviceDelegation`] using the user's root hybrid signing key.
    pub fn sign(
        user_signing_key: &HybridSigningKey,
        device_id: impl Into<String>,
        device_sig_pk: HybridVerifyKey,
        device_kem_pk: XWingPublicKey,
        tier: DeviceTrustTier,
        issued_at: i64,
        expires_at: Option<i64>,
    ) -> Result<Self, CryptoError> {
        let device_id = device_id.into();
        if device_id.trim().is_empty() {
            return Err(CryptoError::ClaimValidationFailed(
                "device_id must not be empty".to_owned(),
            ));
        }
        let user_id = user_signing_key.user_id();
        let bytes = encode_device_delegation_body(
            DEVICE_DELEGATION_VERSION,
            &user_id,
            &device_id,
            &device_sig_pk,
            &device_kem_pk,
            tier,
            issued_at,
            expires_at,
        )?;
        let signature = user_signing_key.sign(&bytes);
        Ok(Self {
            version: DEVICE_DELEGATION_VERSION,
            user_id,
            device_id,
            device_sig_pk,
            device_kem_pk,
            tier,
            issued_at,
            expires_at,
            signature,
        })
    }

    /// Produces the domain-separated canonical bytes covered by `self.signature`.
    pub fn signing_bytes(&self) -> Result<Vec<u8>, CryptoError> {
        encode_device_delegation_body(
            self.version,
            &self.user_id,
            &self.device_id,
            &self.device_sig_pk,
            &self.device_kem_pk,
            self.tier,
            self.issued_at,
            self.expires_at,
        )
    }

    /// Verifies version, `user_id` fingerprint match, expiration at `now_ms`, and root hybrid signature.
    pub fn verify(&self, user_pk: &HybridVerifyKey, now_ms: i64) -> Result<(), CryptoError> {
        if self.version != DEVICE_DELEGATION_VERSION {
            return Err(CryptoError::ClaimValidationFailed(format!(
                "unsupported DeviceDelegation version {}",
                self.version
            )));
        }
        if self.device_id.trim().is_empty() {
            return Err(CryptoError::ClaimValidationFailed(
                "device_id must not be empty".to_owned(),
            ));
        }
        let expected_uid = compute_user_id(user_pk);
        if self.user_id != expected_uid {
            return Err(CryptoError::ClaimValidationFailed(format!(
                "delegation user_id `{}` does not match verify key `{expected_uid}`",
                self.user_id
            )));
        }
        check_not_expired(self.expires_at, now_ms)?;
        let bytes = self.signing_bytes()?;
        user_pk.verify(&bytes, &self.signature)
    }

    /// Verifies [`Self::verify`] and checks that `self.device_id == expected_device_id`.
    pub fn verify_for_device(
        &self,
        user_pk: &HybridVerifyKey,
        expected_device_id: &str,
        now_ms: i64,
    ) -> Result<(), CryptoError> {
        if self.device_id != expected_device_id {
            return Err(CryptoError::ClaimValidationFailed(format!(
                "delegation device_id `{}` does not match `{expected_device_id}`",
                self.device_id
            )));
        }
        self.verify(user_pk, now_ms)
    }
}

/// Owner-signed plaintext authorization envelope verifiable by Cloudflare Workers and friend tool nodes
/// without holding `CharacterDek` or decrypting ledger payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterAuthClaim {
    pub version: u8,
    pub character_uuid: Uuid,
    pub owner_user_id: String,
    pub policy_revision: u64,
    pub active_dek_version: u32,
    pub sync_device_ids: BTreeSet<String>,
    pub territory_grants: BTreeMap<String, BTreeSet<PeerScope>>,
    pub issued_at: i64,
    pub expires_at: Option<i64>,
    pub owner_signature: HybridSignature,
}

impl CharacterAuthClaim {
    /// Returns the default 7-day expiration timestamp (`issued_at + 7 * 24 * 60 * 60 * 1000` ms).
    pub fn default_expires_at(issued_at: i64) -> i64 {
        issued_at.saturating_add(DEFAULT_AUTH_CLAIM_TTL_MS)
    }

    /// Signs a new `v2` [`CharacterAuthClaim`] using the character owner's root hybrid signing key.
    #[allow(clippy::too_many_arguments)]
    pub fn sign(
        owner_signing_key: &HybridSigningKey,
        character_uuid: Uuid,
        policy_revision: u64,
        active_dek_version: u32,
        sync_device_ids: BTreeSet<String>,
        territory_grants: BTreeMap<String, BTreeSet<PeerScope>>,
        issued_at: i64,
        expires_at: Option<i64>,
    ) -> Result<Self, CryptoError> {
        let owner_user_id = owner_signing_key.user_id();
        validate_claim_device_sets(&sync_device_ids, &territory_grants)?;
        let bytes = encode_character_auth_claim_body(
            CHARACTER_AUTH_CLAIM_VERSION,
            character_uuid,
            &owner_user_id,
            policy_revision,
            active_dek_version,
            &sync_device_ids,
            &territory_grants,
            issued_at,
            expires_at,
        )?;
        let owner_signature = owner_signing_key.sign(&bytes);
        Ok(Self {
            version: CHARACTER_AUTH_CLAIM_VERSION,
            character_uuid,
            owner_user_id,
            policy_revision,
            active_dek_version,
            sync_device_ids,
            territory_grants,
            issued_at,
            expires_at,
            owner_signature,
        })
    }

    /// Signs a new `v2` [`CharacterAuthClaim`] with the standard 7-day expiry (`issued_at + 7 days`).
    #[allow(clippy::too_many_arguments)]
    pub fn sign_with_default_expiry(
        owner_signing_key: &HybridSigningKey,
        character_uuid: Uuid,
        policy_revision: u64,
        active_dek_version: u32,
        sync_device_ids: BTreeSet<String>,
        territory_grants: BTreeMap<String, BTreeSet<PeerScope>>,
        issued_at: i64,
    ) -> Result<Self, CryptoError> {
        Self::sign(
            owner_signing_key,
            character_uuid,
            policy_revision,
            active_dek_version,
            sync_device_ids,
            territory_grants,
            issued_at,
            Some(Self::default_expires_at(issued_at)),
        )
    }

    /// Produces the domain-separated canonical bytes covered by `self.owner_signature`.
    pub fn signing_bytes(&self) -> Result<Vec<u8>, CryptoError> {
        encode_character_auth_claim_body(
            self.version,
            self.character_uuid,
            &self.owner_user_id,
            self.policy_revision,
            self.active_dek_version,
            &self.sync_device_ids,
            &self.territory_grants,
            self.issued_at,
            self.expires_at,
        )
    }

    /// Verifies version, `owner_user_id` fingerprint match, expiration at `now_ms`, and owner hybrid signature.
    pub fn verify(&self, owner_pk: &HybridVerifyKey, now_ms: i64) -> Result<(), CryptoError> {
        if self.version != CHARACTER_AUTH_CLAIM_VERSION {
            return Err(CryptoError::ClaimValidationFailed(format!(
                "unsupported CharacterAuthClaim version {}",
                self.version
            )));
        }
        validate_claim_device_sets(&self.sync_device_ids, &self.territory_grants)?;
        let expected_owner = compute_user_id(owner_pk);
        if self.owner_user_id != expected_owner {
            return Err(CryptoError::ClaimValidationFailed(format!(
                "claim owner_user_id `{}` does not match verify key `{expected_owner}`",
                self.owner_user_id
            )));
        }
        check_not_expired(self.expires_at, now_ms)?;
        let bytes = self.signing_bytes()?;
        owner_pk.verify(&bytes, &self.owner_signature)
    }

    /// Returns `true` if `device_id` is authorized to sync ledgers / acquire leases for this character.
    pub fn is_sync_device(&self, device_id: &str) -> bool {
        self.sync_device_ids.contains(device_id)
    }

    /// Returns `true` if the character owner granted `scope` on target `device_id`.
    pub fn allows_territory_scope(&self, device_id: &str, scope: PeerScope) -> bool {
        self.territory_grants
            .get(device_id)
            .is_some_and(|scopes| scopes.contains(&scope))
    }
}

fn check_not_expired(expires_at: Option<i64>, now_ms: i64) -> Result<(), CryptoError> {
    if let Some(exp) = expires_at
        && now_ms >= exp
    {
        return Err(CryptoError::ExpiredClaim {
            expires_at: exp,
            now_ms,
        });
    }
    Ok(())
}

fn validate_claim_device_sets(
    sync_device_ids: &BTreeSet<String>,
    territory_grants: &BTreeMap<String, BTreeSet<PeerScope>>,
) -> Result<(), CryptoError> {
    if sync_device_ids.iter().any(|d| d.trim().is_empty()) {
        return Err(CryptoError::ClaimValidationFailed(
            "sync_device_ids must not contain empty device IDs".to_owned(),
        ));
    }
    if territory_grants.keys().any(|d| d.trim().is_empty()) {
        return Err(CryptoError::ClaimValidationFailed(
            "territory_grants must not contain empty device IDs".to_owned(),
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn encode_device_delegation_body(
    version: u8,
    user_id: &str,
    device_id: &str,
    device_sig_pk: &HybridVerifyKey,
    device_kem_pk: &XWingPublicKey,
    tier: DeviceTrustTier,
    issued_at: i64,
    expires_at: Option<i64>,
) -> Result<Vec<u8>, CryptoError> {
    let mut buf = Vec::with_capacity(DEVICE_DELEGATION_DOMAIN.len() + 3400);
    canonical::push_raw(&mut buf, DEVICE_DELEGATION_DOMAIN);
    canonical::push_u8(&mut buf, version);
    canonical::push_str(&mut buf, user_id)?;
    canonical::push_str(&mut buf, device_id)?;
    device_sig_pk.write_canonical(&mut buf)?;
    canonical::push_bytes(&mut buf, &device_kem_pk.to_bytes())?;
    canonical::push_u8(&mut buf, tier.canonical_tag());
    canonical::push_i64(&mut buf, issued_at);
    canonical::push_opt_i64(&mut buf, expires_at);
    Ok(buf)
}

#[allow(clippy::too_many_arguments)]
fn encode_character_auth_claim_body(
    version: u8,
    character_uuid: Uuid,
    owner_user_id: &str,
    policy_revision: u64,
    active_dek_version: u32,
    sync_device_ids: &BTreeSet<String>,
    territory_grants: &BTreeMap<String, BTreeSet<PeerScope>>,
    issued_at: i64,
    expires_at: Option<i64>,
) -> Result<Vec<u8>, CryptoError> {
    let mut buf = Vec::with_capacity(CHARACTER_AUTH_CLAIM_DOMAIN.len() + 256);
    canonical::push_raw(&mut buf, CHARACTER_AUTH_CLAIM_DOMAIN);
    canonical::push_u8(&mut buf, version);
    canonical::push_uuid(&mut buf, character_uuid);
    canonical::push_str(&mut buf, owner_user_id)?;
    canonical::push_u64(&mut buf, policy_revision);
    canonical::push_u32(&mut buf, active_dek_version);

    let sync_count = u32::try_from(sync_device_ids.len()).map_err(|_| {
        CryptoError::EncodingFailed("sync_device_ids count exceeds u32".to_owned())
    })?;
    canonical::push_u32(&mut buf, sync_count);
    for dev in sync_device_ids {
        canonical::push_str(&mut buf, dev)?;
    }

    let grant_count = u32::try_from(territory_grants.len()).map_err(|_| {
        CryptoError::EncodingFailed("territory_grants count exceeds u32".to_owned())
    })?;
    canonical::push_u32(&mut buf, grant_count);
    for (dev, scopes) in territory_grants {
        canonical::push_str(&mut buf, dev)?;
        let scope_count = u32::try_from(scopes.len())
            .map_err(|_| CryptoError::EncodingFailed("scope count exceeds u32".to_owned()))?;
        canonical::push_u32(&mut buf, scope_count);
        for scope in scopes {
            canonical::push_str(&mut buf, scope.canonical_str())?;
        }
    }

    canonical::push_i64(&mut buf, issued_at);
    canonical::push_opt_i64(&mut buf, expires_at);
    Ok(buf)
}

/// Owner attestation over the exact prefix and both immutable object digests.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompactionManifest {
    pub character_uuid: Uuid,
    pub cutoff_cloud_seq: u64,
    pub prefix_event_count: u64,
    pub prefix_digest: [u8; 32],
    pub snapshot_sha256: [u8; 32],
    pub archive_sha256: [u8; 32],
    pub issued_at: i64,
    pub dek_version: u32,
}

impl CompactionManifest {
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut bytes = b"animus-ledger-compaction-v1:".to_vec();
        bytes.extend(self.character_uuid.as_bytes());
        bytes.extend(self.cutoff_cloud_seq.to_be_bytes());
        bytes.extend(self.prefix_event_count.to_be_bytes());
        bytes.extend(self.prefix_digest);
        bytes.extend(self.snapshot_sha256);
        bytes.extend(self.archive_sha256);
        bytes.extend(self.issued_at.to_be_bytes());
        bytes.extend(self.dek_version.to_be_bytes());
        bytes
    }

    pub fn sign(&self, owner: &HybridSigningKey) -> HybridSignature {
        owner.sign(&self.signing_bytes())
    }

    pub fn verify(&self, owner: &HybridVerifyKey, sig: &HybridSignature) -> Result<(), CryptoError> {
        owner.verify(&self.signing_bytes(), sig)
    }
}
