//! Subordinate node onboarding (`animus-node join` & `animus-node adopt-delegation`).
//!
//! Allows any secondary Mac/PC/VPS node to join an existing owner's root identity
//! (`owner_user_id`) without minting a second independent `user.key`, so all of
//! the owner's devices (including mobile clients) trust it automatically.

use std::collections::BTreeSet;
use std::fs;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use animus_crypto::{DeviceDelegation, HybridVerifyKey, PeerScope};
use iroh::{Endpoint, EndpointAddr};
use serde::Deserialize;
use uuid::Uuid;

use crate::storage::{DataPaths, LocalVault, VaultUnlockMode};

use super::identity::{load_or_create_secret_key, save_device_delegation_atomic};
use super::protocol::{
    ANIMUS_PAIR_ALPN, MAX_RPC_BYTES, PairRequest, PairResponse, read_frame, write_frame,
};
use super::territory::{CharacterTarget, TerritoryPolicyStore};
use super::users::TrustedUserStore;

#[derive(Debug, Deserialize)]
struct InvitePayload {
    token: Uuid,
    endpoint_addr: EndpointAddr,
    #[serde(default)]
    owner_user_id: Option<String>,
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn all_owner_scopes() -> BTreeSet<PeerScope> {
    [
        PeerScope::Capabilities,
        PeerScope::ClientInbox,
        PeerScope::ClientChat,
        PeerScope::ClientAdmin,
        PeerScope::ExperiencePull,
        PeerScope::Notify,
        PeerScope::FileReceive,
        PeerScope::FileCollect,
        PeerScope::RpcTool,
        PeerScope::RpcShell,
    ]
    .into_iter()
    .collect()
}

fn read_json_arg(arg: &str) -> Result<String, String> {
    if let Some(path) = arg.strip_prefix('@') {
        fs::read_to_string(path).map_err(|e| format!("failed to read `{path}`: {e}"))
    } else if std::path::Path::new(arg).is_file() {
        fs::read_to_string(arg).map_err(|e| format!("failed to read `{arg}`: {e}"))
    } else {
        Ok(arg.to_string())
    }
}

fn finalize_subordinate_adoption(
    paths: &DataPaths,
    vault: &mut LocalVault,
    delegation: &DeviceDelegation,
    owner_public_key: &HybridVerifyKey,
    owner_peer_addr: Option<EndpointAddr>,
    owner_peer_label: Option<&str>,
) -> Result<String, String> {
    let now_ms = now_unix_ms();
    delegation
        .verify(owner_public_key, now_ms)
        .map_err(|e| format!("invalid DeviceDelegation signature: {e}"))?;

    let expected_uid = animus_crypto::compute_user_id(owner_public_key);
    if delegation.user_id != expected_uid {
        return Err(format!(
            "delegation user_id `{}` does not match owner_public_key `{expected_uid}`",
            delegation.user_id
        ));
    }

    vault
        .clear_user_signing_key()
        .map_err(|e| format!("failed to switch vault to subordinate mode: {e}"))?;

    save_device_delegation_atomic(&paths.root().join("device_delegation.json"), delegation)?;

    let users = TrustedUserStore::load_or_empty(paths.root().join("users.json"))
        .map_err(|e| format!("load users.json: {e}"))?;
    users
        .upsert_verified("Owner".to_string(), owner_public_key.clone(), now_ms)
        .map_err(|e| format!("save owner in users.json: {e}"))?;

    let territory = TerritoryPolicyStore::load_or_empty(paths.root().join("territory_policy.json"))
        .map_err(|e| format!("load territory_policy.json: {e}"))?;
    territory
        .set_inbound_rule(
            expected_uid.clone(),
            None,
            CharacterTarget::AnyOfOwner,
            all_owner_scopes(),
        )
        .map_err(|e| format!("save owner territory rule: {e}"))?;

    if let Some(addr) = owner_peer_addr {
        let peer_id = addr.id.to_string();
        let label = owner_peer_label.unwrap_or("primary").to_string();
        let _ = territory.upsert_device(peer_id, label, Some(expected_uid.clone()), Some(addr));
    }

    Ok(expected_uid)
}

async fn send_pair_msg(
    endpoint: &Endpoint,
    target: EndpointAddr,
    req: &PairRequest,
) -> Result<PairResponse, String> {
    let conn = tokio::time::timeout(
        Duration::from_secs(15),
        endpoint.connect(target, ANIMUS_PAIR_ALPN),
    )
    .await
    .map_err(|_| "timed out connecting to primary node".to_string())?
    .map_err(|e| format!("failed to connect to primary node: {e}"))?;

    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .map_err(|e| format!("open pairing stream: {e}"))?;
    let bytes = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    write_frame(&mut send, &bytes).await?;
    let _ = send.finish();

    let resp_bytes = tokio::time::timeout(
        Duration::from_secs(15),
        read_frame(&mut recv, MAX_RPC_BYTES),
    )
    .await
    .map_err(|_| "timed out waiting for pairing response".to_string())??;
    serde_json::from_slice(&resp_bytes).map_err(|e| format!("invalid PairResponse JSON: {e}"))
}

/// Interactive/CLI subordinate onboarding: `animus-node join <invite-json-or-file> [--label <name>]`
pub async fn run_join_cli(args: Vec<String>) -> Result<(), String> {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        return Err(
            "Usage: animus-node join <invite-json-or-@file> [--label <device-label>]".to_string(),
        );
    }
    let invite_raw = read_json_arg(&args[0])?;
    let invite: InvitePayload = serde_json::from_str(&invite_raw)
        .map_err(|e| format!("invalid invite JSON: {e}"))?;

    let mut label = std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "node".to_string());
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--label" && i + 1 < args.len() {
            label = args[i + 1].clone();
            i += 2;
        } else {
            i += 1;
        }
    }

    let paths = DataPaths::resolve_default().map_err(|e| format!("resolve data dir: {e}"))?;
    paths
        .ensure_dirs()
        .map_err(|e| format!("create data dirs: {e}"))?;

    let mut vault = LocalVault::unlock_or_init_with_root(
        &paths.root().join("vault.enc"),
        VaultUnlockMode::Auto,
        false,
    )
    .map_err(|e| format!("open subordinate vault: {e}"))?;

    let secret_key = load_or_create_secret_key(&paths.device_key)?;
    let endpoint_id = secret_key.public().to_string();
    let endpoint = Endpoint::builder(iroh::endpoint::presets::N0)
        .secret_key(secret_key)
        .bind()
        .await
        .map_err(|e| format!("bind temporary Iroh endpoint: {e}"))?;

    println!("Requesting device delegation for `{endpoint_id}` (label: `{label}`)...");
    let claim_req = PairRequest::Claim {
        token: invite.token,
        label,
        device_sig_pk: vault.device_sig_key().verify_key().clone(),
        device_kem_pk: vault.device_kem_key().public_key(),
    };
    let first = send_pair_msg(&endpoint, invite.endpoint_addr.clone(), &claim_req).await?;
    let confirmed = match first {
        PairResponse::Confirmed {
            delegation,
            owner_public_key,
            owner_user_id,
        } => Some((delegation, owner_public_key, owner_user_id)),
        PairResponse::Rejected { reason } => return Err(format!("pairing rejected: {reason}")),
        PairResponse::Pending => {
            println!("Waiting for confirmation on the primary node (up to 120s)...");
            let mut result = None;
            for _ in 0..120 {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let poll = send_pair_msg(
                    &endpoint,
                    invite.endpoint_addr.clone(),
                    &PairRequest::Poll {
                        token: invite.token,
                    },
                )
                .await?;
                match poll {
                    PairResponse::Pending => continue,
                    PairResponse::Rejected { reason } => {
                        return Err(format!("pairing rejected: {reason}"));
                    }
                    PairResponse::Confirmed {
                        delegation,
                        owner_public_key,
                        owner_user_id,
                    } => {
                        result = Some((delegation, owner_public_key, owner_user_id));
                        break;
                    }
                }
            }
            result
        }
    };

    endpoint.close().await;

    let Some((delegation, owner_public_key, owner_user_id)) = confirmed else {
        return Err("pairing timed out waiting for confirmation on primary node".to_string());
    };
    if let Some(expected) = invite.owner_user_id.as_deref()
        && expected != owner_user_id
    {
        return Err(format!(
            "owner_user_id mismatch: invite expected `{expected}`, got `{owner_user_id}`"
        ));
    }
    if delegation.device_id != endpoint_id {
        return Err("delegation device_id does not match local endpoint_id".to_string());
    }

    let uid = finalize_subordinate_adoption(
        &paths,
        &mut vault,
        &delegation,
        &owner_public_key,
        Some(invite.endpoint_addr),
        Some("primary"),
    )?;
    println!("Joined owner `{uid}` successfully. You can now start `animus-node`.");
    Ok(())
}

/// Offline/automated subordinate onboarding:
/// `animus-node adopt-delegation <delegation-json-or-@file> <owner-pubkey-json-or-@file>`
pub fn run_adopt_delegation_cli(args: Vec<String>) -> Result<(), String> {
    if args.len() < 2 || args.iter().any(|a| a == "-h" || a == "--help") {
        return Err(
            "Usage: animus-node adopt-delegation <delegation-json-or-@file> <owner-pubkey-json-or-@file>"
                .to_string(),
        );
    }
    let deleg_raw = read_json_arg(&args[0])?;
    let pubkey_raw = read_json_arg(&args[1])?;
    let delegation: DeviceDelegation =
        serde_json::from_str(&deleg_raw).map_err(|e| format!("invalid delegation JSON: {e}"))?;
    let owner_public_key: HybridVerifyKey = serde_json::from_str(&pubkey_raw)
        .map_err(|e| format!("invalid owner public key JSON: {e}"))?;

    let paths = DataPaths::resolve_default().map_err(|e| format!("resolve data dir: {e}"))?;
    paths
        .ensure_dirs()
        .map_err(|e| format!("create data dirs: {e}"))?;

    let mut vault = LocalVault::unlock_or_init_with_root(
        &paths.root().join("vault.enc"),
        VaultUnlockMode::Auto,
        false,
    )
    .map_err(|e| format!("open subordinate vault: {e}"))?;

    let secret_key = load_or_create_secret_key(&paths.device_key)?;
    let endpoint_id = secret_key.public().to_string();
    if delegation.device_id != endpoint_id {
        return Err(format!(
            "delegation device_id `{}` does not match local endpoint_id `{endpoint_id}`",
            delegation.device_id
        ));
    }

    let uid = finalize_subordinate_adoption(
        &paths,
        &mut vault,
        &delegation,
        &owner_public_key,
        None,
        None,
    )?;
    println!("Adopted owner `{uid}` delegation for endpoint `{endpoint_id}`.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::p2p::load_or_create_node_identity;
    use animus_crypto::{DeviceTrustTier, HybridSigningKey};

    #[test]
    fn subordinate_adoption_preserves_owner_delegation_across_restarts() {
        let root = std::env::temp_dir().join(format!("animus-subordinate-{}", Uuid::new_v4()));
        let paths = DataPaths::from_root(&root);
        paths.ensure_dirs().unwrap();
        let key_file = root.join("vault.key");
        fs::write(&key_file, "22".repeat(32)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&key_file, fs::Permissions::from_mode(0o600)).unwrap();
        }

        // Simulate a node that initially had its own independent root key, then adopts owner's delegation.
        let mut vault = LocalVault::unlock_or_init(
            &root.join("vault.enc"),
            VaultUnlockMode::KeyFile(key_file.clone()),
        )
        .unwrap();
        assert!(vault.user_signing_key().is_some());

        let secret_key = load_or_create_secret_key(&paths.device_key).unwrap();
        let endpoint_id = secret_key.public().to_string();

        let owner_sk = HybridSigningKey::generate().unwrap();
        let owner_pk = owner_sk.verify_key().clone();
        let owner_uid = owner_sk.user_id();
        let now_ms = now_unix_ms();
        let delegation = DeviceDelegation::sign(
            &owner_sk,
            endpoint_id.clone(),
            vault.device_sig_key().verify_key().clone(),
            vault.device_kem_key().public_key(),
            DeviceTrustTier::FullTerritory,
            now_ms,
            Some(now_ms + 365 * 24 * 3600 * 1000),
        )
        .unwrap();

        let adopted = finalize_subordinate_adoption(
            &paths,
            &mut vault,
            &delegation,
            &owner_pk,
            None,
            None,
        )
        .unwrap();
        assert_eq!(adopted, owner_uid);
        assert!(vault.user_signing_key().is_none());

        // Re-open vault & reload P2P identity as if animus-node restarted.
        let reloaded_vault = LocalVault::unlock_or_init(
            &root.join("vault.enc"),
            VaultUnlockMode::KeyFile(key_file),
        )
        .unwrap();
        assert!(reloaded_vault.user_signing_key().is_none());
        let (_, identity) = load_or_create_node_identity(
            &paths.device_key,
            &root.join("device_delegation.json"),
            &reloaded_vault,
        )
        .unwrap();
        assert_eq!(identity.delegation.user_id, owner_uid);
        assert_eq!(identity.delegation.device_id, endpoint_id);

        let _ = fs::remove_dir_all(&root);
    }
}
