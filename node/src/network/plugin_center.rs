//! Same-owner plugin center: aggregate sanitized device views, keep the last
//! confirmed view for offline display, and reconcile account-level changes
//! across every device that holds the account.
//!
//! There is deliberately no write queue, no lock and no cross-device atomic
//! commit. Every write still happens on the target device under its own lock;
//! an offline device is reported as unknown and is only re-read on reconnect.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::runtime::plugin_loader::access::{Account, Access, Binding};
use crate::runtime::PluginRecord;

use super::routes_plugins::{manage_local, peer_request};
use super::state::ApiState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveStatus {
    Saved,
    Rejected,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct DeviceNode {
    pub key: String,
    pub device_id: String,
    pub label: String,
    pub peer_id: Option<String>,
    pub management_id: Option<String>,
    pub is_self: bool,
    pub online: bool,
    pub last_known: bool,
    pub plugins: Vec<PluginRecord>,
}

pub fn local_key(state: &ApiState) -> String {
    state
        .p2p
        .as_ref()
        .map(|p| p.endpoint_id())
        .unwrap_or_else(|| state.config_snapshot().device_id)
}

fn snapshot_key(owner: &str, device: &str) -> String {
    format!("{owner}\u{1f}{device}")
}

fn cache_snapshot(state: &ApiState, owner: &str, device: &str, plugins: &[PluginRecord]) {
    if let Ok(mut guard) = state.plugin_snapshots.lock() {
        guard.insert(snapshot_key(owner, device), plugins.to_vec());
    }
}

fn cached_snapshot(state: &ApiState, owner: &str, device: &str) -> Option<Vec<PluginRecord>> {
    state
        .plugin_snapshots
        .lock()
        .ok()?
        .get(&snapshot_key(owner, device))
        .cloned()
}

/// Read-only view of the plugins on every device this node's owner may manage.
/// Only successful reads refresh the offline snapshot cache; failures never
/// alter the cached view.
pub async fn list_devices(state: &ApiState) -> Vec<DeviceNode> {
    list_devices_detail(state).await.0
}

/// Devices plus peers the target explicitly refused to expose for management
/// (for example a StandardDevice phone). Denied peers cannot hold plugin config.
pub(super) async fn list_devices_detail(state: &ApiState) -> (Vec<DeviceNode>, BTreeSet<String>) {
    let local_device_id = state.config_snapshot().device_id;
    let local_plugins = state.plugin_manager.list_plugins();
    let local_key = local_key(state);
    let mut devices = vec![DeviceNode {
        key: local_key.clone(),
        device_id: local_device_id.clone(),
        label: local_device_id,
        peer_id: None,
        management_id: Some(local_key),
        is_self: true,
        online: true,
        last_known: false,
        plugins: local_plugins,
    }];
    let Some(p2p) = &state.p2p else {
        return (devices, BTreeSet::new());
    };
    let mut denied = BTreeSet::new();
    let owner = p2p.identity().delegation.user_id.clone();
    for peer in p2p.territory().list_devices() {
        if peer
            .owner_user_id
            .as_deref()
            .is_some_and(|other| other != owner)
        {
            continue;
        }
        let same_owner = peer.owner_user_id.as_deref() == Some(owner.as_str());
        let read = json!({"method":"GET", "path":"/api/v1/plugins"});
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            peer_request(state, &peer.device_id, read),
        )
        .await;
        match result {
            Ok(Ok(view)) => match serde_json::from_value::<Vec<PluginRecord>>(
                view["plugins"].clone(),
            ) {
                Ok(plugins) => {
                    cache_snapshot(state, &owner, &peer.device_id, &plugins);
                    devices.push(DeviceNode {
                        key: peer.device_id.clone(),
                        device_id: view["device_id"]
                            .as_str()
                            .unwrap_or(&peer.device_id)
                            .to_string(),
                        label: peer.label.clone(),
                        peer_id: Some(peer.device_id.clone()),
                        management_id: Some(peer.device_id.clone()),
                        is_self: false,
                        online: true,
                        last_known: false,
                        plugins,
                    });
                }
                Err(_) if same_owner => {
                    let cached = cached_snapshot(state, &owner, &peer.device_id);
                    let last_known = cached.is_some();
                    devices.push(DeviceNode {
                        key: peer.device_id.clone(),
                        device_id: peer.device_id.clone(),
                        label: peer.label.clone(),
                        peer_id: Some(peer.device_id.clone()),
                        management_id: Some(peer.device_id.clone()),
                        is_self: false,
                        online: false,
                        last_known,
                        plugins: cached.unwrap_or_default(),
                    });
                }
                Err(_) => continue,
            },
            // The peer cannot be managed by this owner; it must not appear.
            Ok(Err((StatusCode::FORBIDDEN, _))) => {
                denied.insert(peer.device_id.clone());
                continue;
            }
            _ if same_owner => {
                let cached = cached_snapshot(state, &owner, &peer.device_id);
                let last_known = cached.is_some();
                devices.push(DeviceNode {
                    key: peer.device_id.clone(),
                    device_id: peer.device_id.clone(),
                    label: peer.label.clone(),
                    peer_id: Some(peer.device_id.clone()),
                    management_id: Some(peer.device_id.clone()),
                    is_self: false,
                    online: false,
                    last_known,
                    plugins: cached.unwrap_or_default(),
                });
            }
            _ => continue,
        }
    }
    (devices, denied)
}

struct OnlineHolder {
    key: String,
    online: bool,
    revision: u64,
    access: Access,
    binding: Binding,
}

/// Save an account-level change on every device that holds the account.
///
/// Preconditions (every member online, readable and at the expected revision)
/// are checked before any write, so a missing member means zero writes. The
/// resulting statuses are reported per device; a partial write leaves the
/// other devices writable but shows exactly which device was not updated.
pub async fn save_account(
    state: &ApiState,
    plugin_id: &str,
    account: Account,
    expected: &BTreeMap<String, u64>,
) -> Result<BTreeMap<String, SaveStatus>, String> {
    if plugin_id.trim().is_empty() || account.id.trim().is_empty() {
        return Err("Plugin and account ids are required".into());
    }
    let (devices, denied) = list_devices_detail(state).await;
    let local_key = local_key(state);

    // Any device still registered in this owner's territory is trusted enough
    // that dropping it requires an explicit trust revocation first.
    let owner = state
        .p2p
        .as_ref()
        .map(|p2p| p2p.identity().delegation.user_id.clone());
    let mut known: BTreeSet<String> = BTreeSet::from([local_key.clone()]);
    if let Some(p2p) = &state.p2p {
        known.extend(
            p2p.territory()
                .list_devices()
                .into_iter()
                .filter(|device| {
                    device
                        .owner_user_id
                        .as_deref()
                        .is_none_or(|other| owner.as_deref() == Some(other))
                })
                .map(|device| device.device_id),
        );
    }
    // A same-owner device we cannot read or have never seen may still hold
    // this account: never treat it as absent from the member set.
    let mut unknown_devices: BTreeSet<String> = BTreeSet::new();
    for device in &devices {
        if !device.online && !device.last_known {
            unknown_devices.insert(device.key.clone());
        }
    }
    for key in &known {
        if denied.contains(key) {
            continue;
        }
        if !devices.iter().any(|device| &device.key == key) {
            unknown_devices.insert(key.clone());
        }
    }

    let mut holders: Vec<OnlineHolder> = Vec::new();
    for device in devices.iter() {
        let Some(record) = device.plugins.iter().find(|p| p.id == plugin_id) else {
            continue;
        };
        let Some(access) = record.access.clone() else {
            continue;
        };
        let Some(binding) = access
            .accounts
            .iter()
            .find(|binding| binding.account.id == account.id)
            .cloned()
        else {
            continue;
        };
        holders.push(OnlineHolder {
            key: device.key.clone(),
            online: device.online,
            revision: record.revision,
            access,
            binding,
        });
    }
    if !holders.iter().any(|holder| holder.online) {
        return Err("No online device holds this account".into());
    }

    let mut old_members: BTreeSet<String> = BTreeSet::new();
    for holder in &holders {
        old_members.insert(holder.key.clone());
        old_members.extend(holder.binding.account.devices.iter().cloned());
        // A disabled binding still counts as a member, and so does a cached
        // offline holder that still carries this account in its last view.
    }

    // Never add a device this owner does not trust; that is not a grant edit.
    if account.devices.iter().any(|device| !known.contains(device)) {
        let mut statuses = BTreeMap::new();
        for member in &old_members {
            statuses.insert(member.clone(), SaveStatus::Rejected);
        }
        for device in &account.devices {
            statuses
                .entry(device.clone())
                .or_insert(SaveStatus::Rejected);
        }
        return Ok(statuses);
    }

    // Devices whose trust was revoked may be dropped by omission; a request
    // that still lists them was rejected above as an untrusted device.
    let active_old: BTreeSet<String> = old_members
        .iter()
        .filter(|member| known.contains(*member))
        .cloned()
        .collect();
    let mut members = active_old;
    members.extend(account.devices.iter().cloned());

    let holder_by_key: BTreeMap<&str, &OnlineHolder> = holders
        .iter()
        .filter(|holder| holder.online)
        .map(|holder| (holder.key.as_str(), holder))
        .collect();
    let mut statuses: BTreeMap<String, SaveStatus> = BTreeMap::new();
    let mut blocked = !unknown_devices.is_empty();
    for key in &unknown_devices {
        statuses.insert(key.clone(), SaveStatus::Unknown);
    }
    for member in &members {
        let Some(device) = devices.iter().find(|device| &device.key == member) else {
            statuses.insert(member.clone(), SaveStatus::Unknown);
            blocked = true;
            continue;
        };
        if !device.online {
            statuses.insert(member.clone(), SaveStatus::Unknown);
            blocked = true;
            continue;
        }
        let Some(holder) = holder_by_key.get(member.as_str()) else {
            statuses.insert(member.clone(), SaveStatus::Rejected);
            blocked = true;
            continue;
        };
        if expected.get(member) != Some(&holder.revision) {
            statuses.insert(member.clone(), SaveStatus::Rejected);
            blocked = true;
        }
    }
    if blocked {
        for member in &members {
            statuses
                .entry(member.clone())
                .or_insert(SaveStatus::Rejected);
        }
        return Ok(statuses);
    }

    // When devices already disagree, an explicit unified grant is allowed but
    // no device may be added until the disagreement is resolved.
    let holds_same = holders
        .iter()
        .map(|holder| &holder.binding.account)
        .collect::<Vec<_>>();
    let disagreement = holds_same.windows(2).any(|pair| pair[0] != pair[1]);
    let adds_device = account
        .devices
        .iter()
        .any(|device| !old_members.contains(device));
    if disagreement && adds_device {
        for member in &members {
            statuses.insert(member.clone(), SaveStatus::Rejected);
        }
        return Ok(statuses);
    }

    let next = Account {
        id: account.id.clone(),
        label: account.label.clone(),
        devices: members.iter().cloned().collect(),
        grants: account.grants.clone(),
    };
    for member in &members {
        let holder = holder_by_key.get(member.as_str()).expect("validated holder");
        let mut access = holder.access.clone();
        for binding in &mut access.accounts {
            if binding.account.id == account.id {
                binding.account = next.clone();
            }
        }
        let revision = *expected.get(member).expect("validated revision");
        let request = json!({
            "method": "PATCH",
            "path": format!("/api/v1/plugins/{plugin_id}"),
            "body": {"expected_revision": revision, "access": access},
        });
        let outcome = if member == &local_key {
            manage_local(state, member, request)
                .await
                .map(|_| ())
                .map_err(|_| SaveStatus::Rejected)
        } else {
            match peer_request(state, member, request).await {
                Ok(_) => Ok(()),
                Err((StatusCode::BAD_GATEWAY, _)) => Err(SaveStatus::Unknown),
                Err(_) => Err(SaveStatus::Rejected),
            }
        };
        statuses.insert(
            member.clone(),
            match outcome {
                Ok(()) => SaveStatus::Saved,
                Err(status) => status,
            },
        );
    }
    Ok(statuses)
}
