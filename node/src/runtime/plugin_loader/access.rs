//! Principals are character UUIDs. Account names and local credential keys are
//! deliberately not used to identify the subject of a grant.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    Account(String),
    Device(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Grants(pub BTreeMap<Uuid, BTreeSet<String>>);

impl Grants {
    pub fn allows(&self, actor: Uuid, operation: &str) -> bool {
        self.0.get(&actor).is_some_and(|ops| ops.contains(operation))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub label: String,
    pub devices: BTreeSet<String>,
    #[serde(default)]
    pub grants: Grants,
}

impl Account {
    pub fn subject(&self) -> Subject {
        Subject::Account(self.id.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub account: Account,
    pub local_account_id: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Access {
    pub accounts: Vec<Binding>,
    pub device_grants: Grants,
}

impl Access {
    /// Select one permitted local credential, never the provider's global default.
    pub fn select<'a>(&'a self, actor: Uuid, operation: &str, requested: Option<&str>)
        -> Result<&'a Binding, String>
    {
        let mut matches = self.accounts.iter().filter(|binding| {
            binding.enabled && binding.account.grants.allows(actor, operation)
                && requested.is_none_or(|id| binding.local_account_id == id)
        });
        let selected = matches.next().ok_or("No authorized account for this operation")?;
        if matches.next().is_some() {
            return Err("Choose an authorized account explicitly".into());
        }
        Ok(selected)
    }
}

/// Join local credentials to their saved grants using provider identities only.
/// A reused local alias must never inherit grants for the previous address.
pub(super) fn connected_access(
    plugin: &str,
    oauth: &super::OAuthManager,
    config: &super::PersistedPluginConfig,
) -> Option<Access> {
    let mut accounts = Vec::new();
    let mut bind = |id: String, alias: String, label: String| {
        let saved = config.access.as_ref().and_then(|a| a.accounts.iter()
            .find(|b| b.local_account_id == alias && b.account.id == id));
        let mut account = saved.map(|b| b.account.clone()).unwrap_or_else(|| Account {
            id, label: String::new(), devices: BTreeSet::new(), grants: Grants::default(),
        });
        account.label = label;
        accounts.push(Binding {
            account, local_account_id: alias, enabled: saved.is_none_or(|b| b.enabled),
        });
    };
    match plugin {
        "mail" => {
            for row in oauth.list_plugin_accounts(plugin) {
                if let Some(email) = row.metadata.get("email").filter(|v| !v.is_empty()) {
                    bind(email.to_lowercase(), row.account_id, row.account_hint.unwrap_or_else(|| email.clone()));
                }
            }
        }
        "qq" if config.settings["managed"] == false => {
            if let Some(id) = config.settings["bound_uin"].as_str() {
                bind(id.into(), id.into(), id.into());
            } else {
                // Older external configurations lack a verified UIN.
                return config.access.clone();
            }
        }
        "qq" | "xuexitong" => {
            let key = if plugin == "qq" { "uin" } else { "uid" };
            if let Some(token) = oauth.get_token(&super::OAuthOwner::Plugin(plugin.into()))
                && let Some(id) = token.metadata.get(key).filter(|id| !id.is_empty()) {
                bind(id.clone(), id.clone(), token.account_hint().unwrap_or_else(|| id.clone()));
            }
        }
        _ => return config.access.clone(),
    }
    Some(Access { accounts, device_grants: Grants::default() })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Candidate {
    pub device: String,
    pub label: String,
    pub account: String,
    pub alias: String,
    pub allowed: bool,
    pub capable: bool,
    pub private_memory: bool,
}

pub fn choose_route(rows: &[Candidate], local: &str, requested: Option<&str>, account: Option<&str>)
    -> Result<Candidate, String>
{
    // Resolve account *before* filtering for device capability. Never substitute an account.
    let ids: BTreeSet<_> = rows.iter()
        .filter(|r| r.allowed && account.is_none_or(|id| id == r.account || id == r.alias))
        .map(|r| r.account.as_str()).collect();
    if ids.len() > 1 {
        return Err(format!("Choose an account explicitly: {}", ids.into_iter().collect::<Vec<_>>().join(", ")));
    }
    let id = ids.first().ok_or("No authorized account online")?;
    let matching = rows.iter().filter(|r| r.account == *id);
    if matching.clone().any(|r| !r.allowed) {
        return Err("Account grants disagree. Reconcile them in Plugin Center.".into());
    }
    matching.filter(|r| r.capable && requested.is_none_or(|d| d == r.device || d.eq_ignore_ascii_case(&r.label)))
        .min_by_key(|r| (r.device != local, &r.device)).cloned()
        .ok_or_else(|| "No eligible device for this account and operation".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_route_preserves_identity_and_detects_partial_revocation() {
        let mut mac = Candidate {
            device: "mac".into(), label:"Mac".into(), account: "42".into(), alias: "home".into(),
            allowed: true, capable: true, private_memory: false,
        };
        let mut vps = mac.clone();
        vps.device = "vps".into();
        let pick = |v: &Candidate, m: &Candidate| choose_route(&[v.clone(),m.clone()], "vps", None, None);
        assert_eq!(pick(&vps,&mac).unwrap().device, "vps");
        vps.capable = false;
        assert_eq!(pick(&vps,&mac).unwrap().device, "mac");
        assert!(choose_route(&[mac.clone()], "vps", Some("pc"), None).is_err());
        mac.allowed = false;
        assert!(pick(&vps,&mac).is_err());
        mac.allowed = true;
        vps.allowed = false;
        assert!(pick(&vps,&mac).is_err());
        vps.account = "43".into();
        vps.allowed = true;
        assert!(pick(&vps,&mac).is_err());
        assert!(choose_route(&[vps,mac], "vps", None, Some("43")).is_err());
    }
}
