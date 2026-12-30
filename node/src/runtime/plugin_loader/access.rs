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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallScope {
    pub actor: Uuid,
    pub account: Option<String>,
    pub operation: String,
}

/// One device/account pair as reported by an online device for one operation.
/// `allowed` is the character grant, `capable` the device support, `ready` the
/// device/account enablement and login state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub device: String,
    pub label: String,
    pub account: Option<String>,
    pub alias: Option<String>,
    pub local: bool,
    pub ready: bool,
    pub allowed: bool,
    pub capable: bool,
    #[serde(default)]
    pub operations: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    pub device: String,
    pub label: String,
    pub account: Option<String>,
    pub alias: Option<String>,
    pub reason: Option<String>,
}

/// Choose the device that executes one plugin operation.
///
/// Accounts are resolved before devices; an explicit device is never replaced
/// by another one. Disputed grants pause both automatic and explicit calls.
pub fn choose_route(
    scope: &CallScope,
    requested: Option<&str>,
    candidates: &[Candidate],
) -> Result<Route, String> {
    let accounts_managed = candidates.iter().any(|c| c.account.is_some());
    let wanted_account = scope
        .account
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let selected_account = if let Some(wanted) = wanted_account {
        let mut ids = BTreeSet::new();
        let mut any_allowed = false;
        for candidate in candidates {
            if candidate.account.as_deref() == Some(wanted)
                || candidate.alias.as_deref() == Some(wanted)
            {
                if let Some(id) = candidate.account.as_deref() {
                    ids.insert(id.to_string());
                }
                any_allowed |= candidate.allowed;
            }
        }
        // An account the actor is not granted anywhere must look unavailable,
        // never reveal that it exists on some other device.
        if ids.is_empty() || !any_allowed {
            return Err(format!("No authorized account `{wanted}` is available"));
        }
        if ids.len() > 1 {
            return Err(format!(
                "Choose an account explicitly: {}",
                ids.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
        ids.into_iter()
            .next()
            .ok_or_else(|| format!("No authorized account `{wanted}` is available"))?
            .into()
    } else if accounts_managed {
        let usable: BTreeSet<String> = candidates
            .iter()
            .filter(|c| c.account.is_some() && c.ready && c.allowed && c.capable)
            .filter_map(|c| c.account.clone())
            .collect();
        if usable.len() > 1 {
            return Err(format!(
                "Choose an account explicitly: {}",
                usable.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
        match usable.into_iter().next() {
            Some(id) => Some(id),
            None => return Err("No authorized, ready device supports this operation".into()),
        }
    } else {
        None
    };

    let scoped: Vec<&Candidate> = match &selected_account {
        Some(id) => candidates
            .iter()
            .filter(|c| c.account.as_deref() == Some(id.as_str()))
            .collect(),
        None => candidates.iter().filter(|c| c.account.is_none()).collect(),
    };
    if selected_account.is_some() && scoped.iter().filter(|c| c.capable).any(|c| !c.allowed) {
        return Err(
            "Permissions for this account disagree across devices. Reconcile them in Plugin Center."
                .into(),
        );
    }

    if let Some(wanted) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        let Some(chosen) = scoped
            .iter()
            .copied()
            .find(|c| c.device == wanted || c.label.eq_ignore_ascii_case(wanted))
        else {
            return Err(format!(
                "Device `{wanted}` is unavailable or does not support this operation"
            ));
        };
        if !chosen.ready {
            return Err(format!(
                "Device `{}` is offline, disabled, or not signed in",
                chosen.label
            ));
        }
        if !chosen.capable {
            return Err(format!(
                "Device `{}` does not support `{}`",
                chosen.label, scope.operation
            ));
        }
        if !chosen.allowed {
            return Err(format!(
                "This character is not authorized on `{}`",
                chosen.label
            ));
        }
        return Ok(route_for(chosen, Some("explicitly selected device".into())));
    }

    if selected_account.is_none() {
        return Err("Choose a device explicitly for this operation".into());
    }

    let mut eligible: Vec<&Candidate> = scoped
        .iter()
        .copied()
        .filter(|c| c.ready && c.allowed && c.capable)
        .collect();
    eligible.sort_by(|a, b| b.local.cmp(&a.local).then_with(|| a.device.cmp(&b.device)));
    let Some(chosen) = eligible.first().copied() else {
        let reason = scoped
            .iter()
            .find(|c| !c.ready)
            .map(|c| format!("`{}` is offline, disabled, or not signed in", c.label))
            .or_else(|| {
                scoped
                    .iter()
                    .find(|c| !c.capable)
                    .map(|c| format!("`{}` does not support `{}`", c.label, scope.operation))
            })
            .or_else(|| {
                scoped
                    .iter()
                    .find(|c| !c.allowed)
                    .map(|c| format!("This character is not authorized on `{}`", c.label))
            })
            .unwrap_or_else(|| "No eligible device for this operation".into());
        return Err(reason);
    };
    let reason = if chosen.local {
        None
    } else {
        Some(
            scoped
                .iter()
                .find(|c| c.local)
                .map(|c| {
                    if !c.ready {
                        "current device is offline, disabled, or not signed in".to_string()
                    } else if !c.capable {
                        format!("current device does not support `{}`", scope.operation)
                    } else {
                        "current device is not authorized for this account".to_string()
                    }
                })
                .unwrap_or_else(|| "account is not enabled on the current device".into()),
        )
    };
    Ok(route_for(chosen, reason))
}

fn route_for(candidate: &Candidate, reason: Option<String>) -> Route {
    Route {
        device: candidate.device.clone(),
        label: candidate.label.clone(),
        account: candidate.account.clone(),
        alias: candidate.alias.clone(),
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(device: &str, account: Option<&str>, local: bool) -> Candidate {
        Candidate {
            device: device.into(),
            label: device.into(),
            account: account.map(str::to_string),
            alias: account.map(str::to_string),
            local,
            ready: true,
            allowed: true,
            capable: true,
            operations: BTreeSet::new(),
        }
    }

    fn scope(account: Option<&str>) -> CallScope {
        CallScope {
            actor: Uuid::now_v7(),
            account: account.map(str::to_string),
            operation: "read".into(),
        }
    }

    #[test]
    fn account_route_prefers_local_then_device_order_and_detects_dispute() {
        let mut mac = candidate("mac", Some("42"), false);
        let mut vps = candidate("vps", Some("42"), true);
        assert_eq!(choose_route(&scope(None), None, &[mac.clone(), vps.clone()]).unwrap().device, "vps");
        vps.capable = false;
        assert_eq!(choose_route(&scope(None), None, &[mac.clone(), vps.clone()]).unwrap().device, "mac");
        assert!(choose_route(&scope(Some("42")), Some("pc"), &[mac.clone(), vps.clone()]).is_err());
        // Same account, one device revoked: pause automatic and explicit calls.
        mac.allowed = false;
        assert!(choose_route(&scope(None), None, &[mac.clone(), vps.clone()]).is_err());
        assert!(choose_route(&scope(Some("42")), Some("mac"), &[mac.clone(), vps.clone()]).is_err());
        mac.allowed = true;
        vps.allowed = false;
        assert!(choose_route(&scope(Some("42")), Some("vps"), &[mac.clone(), vps.clone()]).is_err());
        // Offline explicit device is not replaced.
        mac.ready = false;
        assert!(choose_route(&scope(Some("42")), Some("mac"), &[mac.clone()]).is_err());
        let mut offline = candidate("pc", Some("42"), false);
        offline.ready = false;
        assert!(choose_route(&scope(Some("42")), Some("pc"), &[offline]).is_err());
    }

    #[test]
    fn multiple_accounts_require_selection_and_accountless_requires_device() {
        let a = candidate("mac", Some("41"), true);
        let b = candidate("vps", Some("42"), false);
        let err = choose_route(&scope(None), None, &[a.clone(), b.clone()]).unwrap_err();
        assert!(err.contains("Choose an account"), "{err}");
        assert_eq!(choose_route(&scope(Some("42")), None, &[a.clone(), b.clone()]).unwrap().device, "vps");
        let no_account = candidate("mac", None, true);
        let err = choose_route(&scope(None), None, &[no_account.clone()]).unwrap_err();
        assert!(err.contains("device explicitly"), "{err}");
        assert_eq!(choose_route(&scope(None), Some("mac"), &[no_account]).unwrap().device, "mac");
    }
}
