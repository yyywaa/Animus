use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use animus_crypto::{HybridVerifyKey, compute_user_id};
use serde::{Deserialize, Serialize};

use super::identity::{current_unix_ms, save_json_atomic};

/// Contact record in `users.json`. Only entries with `verified_at.is_some()`
/// are accepted during `animus/rpc/2` PQ-AKE authentication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedUserRecord {
    pub user_id: String,
    pub label: String,
    pub public_key: HybridVerifyKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<i64>,
    pub added_at: i64,
}

/// Persistent trusted-user address & verification book (`users.json`).
#[derive(Clone)]
pub struct TrustedUserStore {
    path: PathBuf,
    users: Arc<RwLock<BTreeMap<String, TrustedUserRecord>>>,
}

impl TrustedUserStore {
    pub fn load_or_empty(path: PathBuf) -> Result<Self, String> {
        let initial = if path.is_file() {
            let raw = fs::read_to_string(&path)
                .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
            let list: Vec<TrustedUserRecord> = serde_json::from_str(&raw)
                .map_err(|e| format!("failed to parse `{}`: {e}", path.display()))?;
            let mut map = BTreeMap::new();
            for rec in list {
                let expected = compute_user_id(&rec.public_key);
                if rec.user_id != expected {
                    return Err(format!(
                        "corrupt users.json: user_id `{}` does not match public_key fingerprint `{expected}`",
                        rec.user_id
                    ));
                }
                map.insert(rec.user_id.clone(), rec);
            }
            map
        } else {
            BTreeMap::new()
        };

        Ok(Self {
            path,
            users: Arc::new(RwLock::new(initial)),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn upsert_verified(
        &self,
        label: impl Into<String>,
        public_key: HybridVerifyKey,
        verified_at: i64,
    ) -> Result<TrustedUserRecord, String> {
        self.upsert_inner(label, public_key, Some(verified_at))
    }

    pub fn upsert_unverified(
        &self,
        label: impl Into<String>,
        public_key: HybridVerifyKey,
    ) -> Result<TrustedUserRecord, String> {
        self.upsert_inner(label, public_key, None)
    }

    pub fn mark_verified(
        &self,
        user_id: &str,
        verified_at: i64,
    ) -> Result<TrustedUserRecord, String> {
        let (updated, snapshot) = {
            let mut guard = self.users.write().unwrap();
            let rec = guard
                .get_mut(user_id)
                .ok_or_else(|| format!("unknown user_id `{user_id}`"))?;
            rec.verified_at = Some(verified_at);
            (rec.clone(), guard.values().cloned().collect::<Vec<_>>())
        };
        save_json_atomic(&self.path, &snapshot, "users.json")?;
        Ok(updated)
    }

    pub fn remove_user(&self, user_id: &str) -> Result<bool, String> {
        let (removed, snapshot) = {
            let mut guard = self.users.write().unwrap();
            let existed = guard.remove(user_id).is_some();
            (existed, guard.values().cloned().collect::<Vec<_>>())
        };
        if removed {
            save_json_atomic(&self.path, &snapshot, "users.json")?;
        }
        Ok(removed)
    }

    pub fn list_users(&self) -> Vec<TrustedUserRecord> {
        self.users.read().unwrap().values().cloned().collect()
    }

    pub fn get_user(&self, user_id: &str) -> Option<TrustedUserRecord> {
        self.users.read().unwrap().get(user_id).cloned()
    }

    /// Returns the user's hybrid verifying key ONLY when fingerprint verification has
    /// been explicitly recorded (`verified_at.is_some()`) and matches `user_id`.
    pub fn lookup_verified_key(&self, user_id: &str) -> Option<HybridVerifyKey> {
        let guard = self.users.read().unwrap();
        let rec = guard.get(user_id)?;
        rec.verified_at?;
        if compute_user_id(&rec.public_key) != rec.user_id {
            return None;
        }
        Some(rec.public_key.clone())
    }

    fn upsert_inner(
        &self,
        label: impl Into<String>,
        public_key: HybridVerifyKey,
        verified_at: Option<i64>,
    ) -> Result<TrustedUserRecord, String> {
        let user_id = compute_user_id(&public_key);
        let now_ms = current_unix_ms();
        let record = TrustedUserRecord {
            user_id: user_id.clone(),
            label: label.into(),
            public_key,
            verified_at,
            added_at: now_ms,
        };

        let snapshot = {
            let mut guard = self.users.write().unwrap();
            guard.insert(user_id, record.clone());
            guard.values().cloned().collect::<Vec<_>>()
        };

        save_json_atomic(&self.path, &snapshot, "users.json")?;
        Ok(record)
    }
}
