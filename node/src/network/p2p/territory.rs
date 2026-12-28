use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use animus_crypto::{CharacterAuthClaim, PeerScope};
use iroh::EndpointAddr;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::identity::{current_unix_ms, save_json_atomic};
use super::users::TrustedUserStore;

/// Addressing record for a known peer device (`territory_policy.json`).
/// Knowing a device's address grants zero inbound permissions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownDeviceRecord {
    pub device_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_addr: Option<EndpointAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    pub added_at: i64,
}

/// Character selector on a landlord's inbound authorization rule.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CharacterTarget {
    /// Any character whose owner matches `rule.user_id`.
    AnyOfOwner,
    /// Any character hosted on this territory (still gated by each character's `CharacterPolicy`).
    AnyCharacter,
    /// Only the exact character identified by `character_uuid`.
    Character { character_uuid: Uuid },
}

fn default_true() -> bool {
    true
}

/// Landlord-configured inbound authorization rule on a physical device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerritoryInboundRule {
    pub rule_id: Uuid,
    pub user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub target: CharacterTarget,
    pub scopes: BTreeSet<PeerScope>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub added_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthResult {
    Allowed,
    UnauthorizedPeer,
    ForbiddenScope,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TerritoryPolicyFile {
    #[serde(default)]
    devices: Vec<KnownDeviceRecord>,
    #[serde(default)]
    inbound_rules: Vec<TerritoryInboundRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingCandidate {
    pub device_id: String,
    pub label: String,
    pub device_sig_pk: animus_crypto::HybridVerifyKey,
    pub device_kem_pk: animus_crypto::XWingPublicKey,
}

#[derive(Debug, Clone)]
pub struct ConfirmedPairingBundle {
    pub delegation: animus_crypto::DeviceDelegation,
    pub owner_public_key: animus_crypto::HybridVerifyKey,
    pub owner_user_id: String,
}

enum InviteState {
    Open,
    Claimed(PairingCandidate),
    Confirmed {
        device_id: String,
        bundle: ConfirmedPairingBundle,
        confirmed_at: std::time::Instant,
    },
}

struct PendingInvite {
    created_at: std::time::Instant,
    state: InviteState,
}

const INVITE_TTL: std::time::Duration = std::time::Duration::from_secs(120);
const CONFIRMED_PICKUP_TTL: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Default)]
struct TerritoryState {
    devices: BTreeMap<String, KnownDeviceRecord>,
    inbound_rules: Vec<TerritoryInboundRule>,
}

/// Persistent device addressing + landlord inbound authorization store (`territory_policy.json`).
#[derive(Clone)]
pub struct TerritoryPolicyStore {
    path: PathBuf,
    state: Arc<RwLock<TerritoryState>>,
    invites: Arc<std::sync::Mutex<std::collections::HashMap<Uuid, PendingInvite>>>,
}

impl TerritoryPolicyStore {
    pub fn load_or_empty(path: PathBuf) -> Result<Self, String> {
        let initial = if path.is_file() {
            let raw = fs::read_to_string(&path)
                .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
            let parsed: TerritoryPolicyFile = serde_json::from_str(&raw)
                .map_err(|e| format!("failed to parse `{}`: {e}", path.display()))?;
            let devices = parsed
                .devices
                .into_iter()
                .map(|d| (d.device_id.clone(), d))
                .collect::<BTreeMap<_, _>>();
            TerritoryState {
                devices,
                inbound_rules: parsed.inbound_rules,
            }
        } else {
            TerritoryState::default()
        };

        Ok(Self {
            path,
            state: Arc::new(RwLock::new(initial)),
            invites: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        })
    }

    fn prune_invites(map: &mut std::collections::HashMap<Uuid, PendingInvite>) {
        let now = std::time::Instant::now();
        map.retain(|_, inv| match &inv.state {
            InviteState::Confirmed { confirmed_at, .. } => {
                now.duration_since(*confirmed_at) < CONFIRMED_PICKUP_TTL
            }
            _ => now.duration_since(inv.created_at) < INVITE_TTL,
        });
    }

    pub fn create_invite(&self) -> Uuid {
        let mut map = self.invites.lock().unwrap();
        Self::prune_invites(&mut map);
        let token = Uuid::new_v4();
        map.insert(
            token,
            PendingInvite {
                created_at: std::time::Instant::now(),
                state: InviteState::Open,
            },
        );
        token
    }

    pub fn claim_invite(&self, token: Uuid, candidate: PairingCandidate) -> bool {
        if candidate.device_id.trim().is_empty()
            || candidate.label.trim().is_empty()
            || candidate.label.len() > 96
        {
            return false;
        }
        let mut map = self.invites.lock().unwrap();
        Self::prune_invites(&mut map);
        let Some(inv) = map.get_mut(&token) else {
            return false;
        };
        match &inv.state {
            InviteState::Open => {
                inv.state = InviteState::Claimed(candidate);
                true
            }
            InviteState::Claimed(existing) if existing.device_id == candidate.device_id => true,
            _ => false,
        }
    }

    pub fn invite_candidate(&self, token: Uuid) -> Option<Option<PairingCandidate>> {
        let mut map = self.invites.lock().unwrap();
        Self::prune_invites(&mut map);
        let inv = map.get(&token)?;
        Some(match &inv.state {
            InviteState::Open => None,
            InviteState::Claimed(c) => Some(c.clone()),
            InviteState::Confirmed { .. } => None,
        })
    }

    pub fn poll_invite(
        &self,
        token: Uuid,
        caller_device_id: &str,
    ) -> super::protocol::PairResponse {
        let mut map = self.invites.lock().unwrap();
        Self::prune_invites(&mut map);
        let Some(inv) = map.get(&token) else {
            return super::protocol::PairResponse::Rejected {
                reason: "Invalid, used, or expired invitation".into(),
            };
        };
        match &inv.state {
            InviteState::Claimed(c) if c.device_id == caller_device_id => {
                super::protocol::PairResponse::Pending
            }
            InviteState::Confirmed { device_id, .. } if device_id == caller_device_id => {
                if let Some(PendingInvite {
                    state: InviteState::Confirmed { bundle, .. },
                    ..
                }) = map.remove(&token)
                {
                    super::protocol::PairResponse::Confirmed {
                        delegation: bundle.delegation,
                        owner_public_key: bundle.owner_public_key,
                        owner_user_id: bundle.owner_user_id,
                    }
                } else {
                    super::protocol::PairResponse::Rejected {
                        reason: "Invitation already consumed".into(),
                    }
                }
            }
            _ => super::protocol::PairResponse::Rejected {
                reason: "Invitation not claimed by this device".into(),
            },
        }
    }

    pub fn finish_invite(
        &self,
        token: Uuid,
        accept_label: Option<&str>,
        sign_fn: impl FnOnce(&PairingCandidate) -> Result<ConfirmedPairingBundle, String>,
    ) -> Result<bool, String> {
        let mut map = self.invites.lock().unwrap();
        Self::prune_invites(&mut map);
        let Some(accept) = accept_label else {
            map.remove(&token);
            return Ok(false);
        };
        let label = accept.trim();
        if label.is_empty() || label.len() > 96 {
            return Err("Invalid device label".into());
        }
        let candidate = match map.get(&token) {
            Some(PendingInvite {
                state: InviteState::Claimed(c),
                ..
            }) => c.clone(),
            _ => return Err("Invitation is missing, expired, or not yet claimed".into()),
        };
        let bundle = sign_fn(&candidate)?;
        let device_id = candidate.device_id.clone();
        let owner_uid = bundle.owner_user_id.clone();
        // Register device and grant minimal least-privilege scopes (Capabilities + ClientChat only).
        self.upsert_device(
            device_id.clone(),
            label.to_string(),
            Some(owner_uid.clone()),
            None,
        )?;
        self.set_device_expiry(&device_id, bundle.delegation.expires_at)?;
        let scopes = BTreeSet::from([PeerScope::Capabilities, PeerScope::ClientChat]);
        self.set_inbound_rule(
            owner_uid,
            Some(device_id.clone()),
            CharacterTarget::AnyOfOwner,
            scopes,
        )?;
        if let Some(inv) = map.get_mut(&token) {
            inv.state = InviteState::Confirmed {
                device_id,
                bundle,
                confirmed_at: std::time::Instant::now(),
            };
        }
        Ok(true)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn upsert_device(
        &self,
        device_id: impl Into<String>,
        label: impl Into<String>,
        owner_user_id: Option<String>,
        endpoint_addr: Option<EndpointAddr>,
    ) -> Result<KnownDeviceRecord, String> {
        let device_id = device_id.into();
        if device_id.trim().is_empty() {
            return Err("device_id must not be empty".to_string());
        }
        if let Some(ref addr) = endpoint_addr
            && addr.id.to_string() != device_id
        {
            return Err(format!(
                "endpoint_addr.id `{}` does not match device_id `{device_id}`",
                addr.id
            ));
        }
        let (record, snapshot) = {
            let mut guard = self.state.write().unwrap();
            let existing_expiry = guard
                .devices
                .get(&device_id)
                .and_then(|existing| existing.expires_at);
            let record = KnownDeviceRecord {
                device_id: device_id.clone(),
                label: label.into(),
                owner_user_id,
                endpoint_addr,
                expires_at: existing_expiry,
                added_at: current_unix_ms(),
            };
            guard.devices.insert(device_id, record.clone());
            (record, snapshot_from_state(&guard))
        };
        save_json_atomic(&self.path, &snapshot, "territory_policy.json")?;
        Ok(record)
    }

    /// Updates or clears the local inbound authorization expiry for a known peer device.
    /// `None` means non-expiring; `Some(ts_ms)` blocks inbound requests at or after `ts_ms`.
    pub fn set_device_expiry(
        &self,
        device_id: &str,
        expires_at: Option<i64>,
    ) -> Result<KnownDeviceRecord, String> {
        let (record, snapshot) = {
            let mut guard = self.state.write().unwrap();
            let Some(existing) = guard.devices.get_mut(device_id) else {
                return Err(format!("unknown device `{device_id}`"));
            };
            existing.expires_at = expires_at;
            let updated = existing.clone();
            (updated, snapshot_from_state(&guard))
        };
        save_json_atomic(&self.path, &snapshot, "territory_policy.json")?;
        Ok(record)
    }

    pub fn remove_device(&self, device_id: &str) -> Result<bool, String> {
        let (removed, snapshot) = {
            let mut guard = self.state.write().unwrap();
            let existed = guard.devices.remove(device_id).is_some();
            (existed, snapshot_from_state(&guard))
        };
        if removed {
            save_json_atomic(&self.path, &snapshot, "territory_policy.json")?;
        }
        Ok(removed)
    }

    pub fn list_devices(&self) -> Vec<KnownDeviceRecord> {
        self.state.read().unwrap().devices.values().cloned().collect()
    }

    /// Resolves a known device by exact `device_id` or case-insensitive `label`.
    pub fn resolve_device(&self, device_ref: &str) -> Option<KnownDeviceRecord> {
        let guard = self.state.read().unwrap();
        if let Some(rec) = guard.devices.get(device_ref) {
            return Some(rec.clone());
        }
        let needle = device_ref.trim();
        guard
            .devices
            .values()
            .find(|rec| rec.label.eq_ignore_ascii_case(needle))
            .cloned()
    }

    /// Upserts an inbound rule keyed by `(user_id, device_id, target)`, replacing any
    /// previous rule for the exact same tuple so revoking scopes takes effect cleanly.
    pub fn set_inbound_rule(
        &self,
        user_id: impl Into<String>,
        device_id: Option<String>,
        target: CharacterTarget,
        scopes: impl IntoIterator<Item = PeerScope>,
    ) -> Result<TerritoryInboundRule, String> {
        let user_id = user_id.into();
        if user_id.trim().is_empty() {
            return Err("user_id must not be empty".to_string());
        }
        if let Some(ref dev) = device_id
            && dev.trim().is_empty()
        {
            return Err("device_id filter must not be empty when Some".to_string());
        }
        if let CharacterTarget::Character { character_uuid } = target
            && character_uuid.is_nil()
        {
            return Err("character_uuid must not be nil".to_string());
        }

        let scopes: BTreeSet<PeerScope> = scopes.into_iter().collect();
        let now_ms = current_unix_ms();

        let rule = {
            let mut guard = self.state.write().unwrap();
            let existing_id = guard
                .inbound_rules
                .iter()
                .find(|r| r.user_id == user_id && r.device_id == device_id && r.target == target)
                .map(|r| r.rule_id);
            let rule_id = existing_id.unwrap_or_else(Uuid::now_v7);
            let rule = TerritoryInboundRule {
                rule_id,
                user_id: user_id.clone(),
                device_id: device_id.clone(),
                target: target.clone(),
                scopes,
                enabled: true,
                added_at: now_ms,
            };
            let mut snapshot = snapshot_from_state(&guard);
            snapshot.inbound_rules.retain(|r| r.rule_id != rule_id);
            snapshot.inbound_rules.push(rule.clone());
            save_json_atomic(&self.path, &snapshot, "territory_policy.json")?;
            guard.inbound_rules = snapshot.inbound_rules;
            rule
        };
        Ok(rule)
    }

    pub fn remove_inbound_rule(&self, rule_id: Uuid) -> Result<bool, String> {
        let (removed, snapshot) = {
            let mut guard = self.state.write().unwrap();
            let before = guard.inbound_rules.len();
            guard.inbound_rules.retain(|r| r.rule_id != rule_id);
            (
                guard.inbound_rules.len() != before,
                snapshot_from_state(&guard),
            )
        };
        if removed {
            save_json_atomic(&self.path, &snapshot, "territory_policy.json")?;
        }
        Ok(removed)
    }

    pub fn list_inbound_rules(&self) -> Vec<TerritoryInboundRule> {
        self.state.read().unwrap().inbound_rules.clone()
    }

    /// Enabled device grants across character targets. Character policies still apply.
    pub fn device_grants(&self, user_id: &str, device_id: &str) -> BTreeSet<PeerScope> {
        let guard = self.state.read().unwrap();
        if is_device_expired(&guard, device_id) {
            return BTreeSet::new();
        }
        guard.inbound_rules.iter()
            .filter(|rule| rule.enabled && rule.user_id == user_id
                && rule.device_id.as_deref().is_none_or(|id| id == device_id))
            .flat_map(|rule| rule.scopes.iter().copied())
            .collect()
    }

    /// Checks whether a verified `(user_id, device_id)` is granted `required` scope
    /// for non-character-specific RPCs (`GetCapabilities`, `list_characters`, etc.).
    pub fn check_user_device_scope(
        &self,
        user_id: &str,
        device_id: &str,
        required: PeerScope,
    ) -> AuthResult {
        if self.device_grants(user_id, device_id).contains(&required) {
            AuthResult::Allowed
        } else {
            AuthResult::ForbiddenScope
        }
    }

    /// Checks whether this territory allows `(user_id, device_id)` to access `required`
    /// scope for `character_uuid` (owned by `character_owner_user_id` when known).
    pub fn check_character_scope(
        &self,
        user_id: &str,
        device_id: &str,
        character_uuid: Uuid,
        character_owner_user_id: Option<&str>,
        required: PeerScope,
    ) -> AuthResult {
        let guard = self.state.read().unwrap();
        if is_device_expired(&guard, device_id) {
            return AuthResult::ForbiddenScope;
        }
        let allowed = guard.inbound_rules.iter().any(|rule| {
            if !rule.enabled || rule.user_id != user_id {
                return false;
            }
            if !rule.device_id.as_deref().is_none_or(|d| d == device_id) {
                return false;
            }
            let target_matches = match &rule.target {
                CharacterTarget::AnyOfOwner => {
                    character_owner_user_id.is_some_and(|owner| owner == rule.user_id)
                }
                CharacterTarget::AnyCharacter => true,
                CharacterTarget::Character {
                    character_uuid: cid,
                } => *cid == character_uuid,
            };
            target_matches && rule.scopes.contains(&required)
        });
        if allowed {
            AuthResult::Allowed
        } else {
            AuthResult::ForbiddenScope
        }
    }

    /// Verifies an incoming `CharacterAuthClaim` (trusted owner key, hybrid signature,
    /// expiration, `remote_device_id` membership in `sync_device_ids`) and intersects
    /// owner `territory_grants[this_device_id]` with local landlord `inbound_rules`.
    /// Works identically without any `CharacterDek` or local character ledger.
    pub fn check_bilateral_tool_auth(
        &self,
        this_device_id: &str,
        claim: &CharacterAuthClaim,
        remote_device_id: &str,
        scope: PeerScope,
        users: &TrustedUserStore,
        now_ms: i64,
    ) -> Result<(), String> {
        let owner_pk = users.lookup_verified_key(&claim.owner_user_id).ok_or_else(|| {
            format!(
                "unauthorized: claim owner `{}` is not a verified trusted user",
                claim.owner_user_id
            )
        })?;
        claim
            .verify(&owner_pk, now_ms)
            .map_err(|e| format!("forbidden: invalid or expired CharacterAuthClaim: {e}"))?;

        if !claim.is_sync_device(remote_device_id) {
            return Err(format!(
                "forbidden: caller device `{remote_device_id}` is not in CharacterAuthClaim.sync_device_ids"
            ));
        }

        if !claim.allows_territory_scope(this_device_id, scope) {
            return Err(format!(
                "forbidden: character `{}` owner withheld `{}` on territory `{this_device_id}`",
                claim.character_uuid,
                scope.canonical_str()
            ));
        }

        if self.check_character_scope(
            &claim.owner_user_id,
            remote_device_id,
            claim.character_uuid,
            Some(&claim.owner_user_id),
            scope,
        ) != AuthResult::Allowed
        {
            return Err(format!(
                "forbidden: territory `{this_device_id}` landlord policy withheld `{}` for owner `{}` / character `{}`",
                scope.canonical_str(),
                claim.owner_user_id,
                claim.character_uuid
            ));
        }

        Ok(())
    }
}

fn is_device_expired(state: &TerritoryState, device_id: &str) -> bool {
    state
        .devices
        .get(device_id)
        .and_then(|dev| dev.expires_at)
        .is_some_and(|exp| current_unix_ms() >= exp)
}

fn snapshot_from_state(state: &TerritoryState) -> TerritoryPolicyFile {
    TerritoryPolicyFile {
        devices: state.devices.values().cloned().collect(),
        inbound_rules: state.inbound_rules.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    use crate::network::p2p::protocol::PairResponse;
    use animus_crypto::{
        DeviceDelegation, DeviceTrustTier, HybridSigningKey, XWingSecretKey, compute_user_id,
    };

    #[test]
    fn pqc_qr_pairing_lifecycle_grants_minimal_scopes_and_burns_token_once() {
        let dir = std::env::temp_dir().join(format!("animus-pair-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = TerritoryPolicyStore::load_or_empty(dir.join("territory_policy.json")).unwrap();

        let owner_sk = HybridSigningKey::generate().unwrap();
        let owner_pk = owner_sk.verify_key().clone();
        let owner_uid = compute_user_id(&owner_pk);
        let phone_sig = HybridSigningKey::generate().unwrap();
        let phone_kem = XWingSecretKey::generate().unwrap();
        let phone_dev = "phone-ep-123".to_string();

        let token = store.create_invite();
        assert!(store.invite_candidate(token).unwrap().is_none());

        assert!(store.claim_invite(
            token,
            PairingCandidate {
                device_id: phone_dev.clone(),
                label: "Pixel 9".into(),
                device_sig_pk: phone_sig.verify_key().clone(),
                device_kem_pk: phone_kem.public_key(),
            },
        ));
        assert!(!store.claim_invite(
            token,
            PairingCandidate {
                device_id: "evil-ep".into(),
                label: "Evil".into(),
                device_sig_pk: phone_sig.verify_key().clone(),
                device_kem_pk: phone_kem.public_key(),
            },
        ));
        assert!(matches!(
            store.poll_invite(token, &phone_dev),
            PairResponse::Pending
        ));

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let accepted = store
            .finish_invite(token, Some("Pixel 9"), |c| {
                let delegation = DeviceDelegation::sign(
                    &owner_sk,
                    c.device_id.clone(),
                    c.device_sig_pk.clone(),
                    c.device_kem_pk.clone(),
                    DeviceTrustTier::StandardDevice,
                    now,
                    Some(now + 86_400_000),
                )
                .map_err(|e| e.to_string())?;
                Ok(ConfirmedPairingBundle {
                    delegation,
                    owner_public_key: owner_pk.clone(),
                    owner_user_id: owner_uid.clone(),
                })
            })
            .unwrap();
        assert!(accepted);

        match store.poll_invite(token, &phone_dev) {
            PairResponse::Confirmed {
                delegation,
                owner_public_key,
                owner_user_id,
            } => {
                assert_eq!(owner_user_id, owner_uid);
                assert_eq!(compute_user_id(&owner_public_key), owner_uid);
                assert!(delegation.verify(&owner_public_key, now).is_ok());
                assert_eq!(delegation.tier, DeviceTrustTier::StandardDevice);
            }
            other => panic!("expected Confirmed, got {other:?}"),
        }

        assert!(matches!(
            store.poll_invite(token, &phone_dev),
            PairResponse::Rejected { .. }
        ));

        assert_eq!(
            store.check_user_device_scope(&owner_uid, &phone_dev, PeerScope::Capabilities),
            AuthResult::Allowed
        );
        assert_eq!(
            store.check_user_device_scope(&owner_uid, &phone_dev, PeerScope::ClientChat),
            AuthResult::Allowed
        );
        assert_ne!(
            store.check_user_device_scope(&owner_uid, &phone_dev, PeerScope::ClientAdmin),
            AuthResult::Allowed
        );
        assert_ne!(
            store.check_user_device_scope(&owner_uid, &phone_dev, PeerScope::RpcShell),
            AuthResult::Allowed
        );

        let _ = std::fs::remove_dir_all(dir);
    }
}
