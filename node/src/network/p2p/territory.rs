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
        })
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
        let record = KnownDeviceRecord {
            device_id: device_id.clone(),
            label: label.into(),
            owner_user_id,
            endpoint_addr,
            added_at: current_unix_ms(),
        };

        let snapshot = {
            let mut guard = self.state.write().unwrap();
            guard.devices.insert(device_id, record.clone());
            snapshot_from_state(&guard)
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

        let (rule, snapshot) = {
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
            guard
                .inbound_rules
                .retain(|r| !(r.user_id == user_id && r.device_id == device_id && r.target == target));
            guard.inbound_rules.push(rule.clone());
            (rule, snapshot_from_state(&guard))
        };

        save_json_atomic(&self.path, &snapshot, "territory_policy.json")?;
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

    /// Checks whether a verified `(user_id, device_id)` is granted `required` scope
    /// for non-character-specific RPCs (`GetCapabilities`, `list_characters`, etc.).
    pub fn check_user_device_scope(
        &self,
        user_id: &str,
        device_id: &str,
        required: PeerScope,
    ) -> AuthResult {
        let guard = self.state.read().unwrap();
        let allowed = guard.inbound_rules.iter().any(|rule| {
            rule.enabled
                && rule.user_id == user_id
                && rule.device_id.as_deref().is_none_or(|d| d == device_id)
                && rule.scopes.contains(&required)
        });
        if allowed {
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

fn snapshot_from_state(state: &TerritoryState) -> TerritoryPolicyFile {
    TerritoryPolicyFile {
        devices: state.devices.values().cloned().collect(),
        inbound_rules: state.inbound_rules.clone(),
    }
}
