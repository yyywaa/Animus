//! Explicit first install on an already authorized, same-owner territory.
use animus_crypto::{CharacterAuthClaim, DeviceTrustTier, WrappedDek, unwrap_dek, wrap_dek};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::p2p::identity::current_unix_ms;
use super::{ApiState, CallerIdentity, RpcRequest, RpcResponse, ServerPushEvent};
use crate::runtime::CharacterConfig;

#[derive(Serialize, Deserialize)]
struct Install {
    #[serde(flatten)]
    config: CharacterConfig,
    claim: CharacterAuthClaim,
    keys: Vec<(u32, WrappedDek)>,
}

#[derive(Deserialize)]
pub(super) struct HostingOptions {
    #[serde(default)]
    authorize: bool,
}

pub(super) async fn host(
    State(state): State<ApiState>,
    Path((id, device)): Path<(String, String)>,
    Query(options): Query<HostingOptions>,
) -> Result<Json<Value>, (StatusCode, String)> {
    send(&state, &id, &device, options.authorize)
        .await
        .map(Json)
        .map_err(|e| (StatusCode::BAD_GATEWAY, e))
}

async fn send(state: &ApiState, id: &str, device: &str, authorize: bool) -> Result<Value, String> {
    let node = state.p2p.as_ref().ok_or("P2P unavailable")?;
    let peer = state
        .territory
        .resolve_device(device)
        .filter(|d| d.device_id == device)
        .ok_or("unknown device")?;
    let endpoint = device
        .parse::<iroh::EndpointId>()
        .map_err(|e| e.to_string())?;
    let addr = peer.endpoint_addr.unwrap_or_else(|| endpoint.into());
    if addr.id != endpoint || device == node.endpoint_id() {
        return Err("invalid target endpoint".into());
    }
    let config = state.load_character(id)?;
    let cid = config.resolved_uuid();
    if authorize {
        // Authenticate the exact destination before signing any policy change.
        let local = &node.identity().delegation;
        let response = node
            .call_verified(addr.clone(), |target| {
                if local.tier != DeviceTrustTier::FullTerritory
                    || target.tier != DeviceTrustTier::FullTerritory
                    || target.user_id != local.user_id
                    || target.device_id != device
                {
                    return Err("both endpoints must be same-owner FullTerritory devices".into());
                }
                Ok(RpcRequest::GetCapabilities)
            })
            .await?;
        let RpcResponse::Capabilities {
            device_id,
            endpoint_id,
            ..
        } = response
        else {
            return Err("target refused capability check".into());
        };
        // Logical source IDs accompany events. Never let a label add a second endpoint.
        if endpoint_id != device
            || device_id.trim().is_empty()
            || (device_id != device && device_id.parse::<iroh::EndpointId>().is_ok())
        {
            return Err("invalid target identity".into());
        }
        super::routes_characters::grant_host(state, &config, device, device_id).await?;
    }
    let events = state
        .store
        .load_events(cid)
        .await
        .map_err(|e| e.to_string())?;
    let core = crate::core::CoreState::fold(cid, &events);
    if core.policy.revoked_device_ids.contains(device)
        || !core.policy.sync_device_ids.contains(device)
    {
        return Err("target is not authorized for this character".into());
    }
    let claim = node.resolve_or_renew_auth_claim(cid).await?;
    if claim.policy_revision < core.policy_revision || !claim.is_sync_device(&node.endpoint_id()) {
        return Err("missing current owner grant".into());
    }
    let vault = state.store.vault().await.map_err(|e| e.to_string())?;
    let reply = node
        .call_verified(addr, |target| {
            let guard = vault.read().unwrap();
            let owner = guard.user_signing_key().ok_or("owner key required")?;
            claim
                .verify(owner.verify_key(), current_unix_ms())
                .map_err(|e| e.to_string())?;
            if target.device_id != device
                || target.tier != DeviceTrustTier::FullTerritory
                || target.user_id != owner.user_id()
                || !claim.is_sync_device(device)
                || claim.character_uuid != cid
            {
                return Err("target must be a same-owner FullTerritory in sync_device_ids".into());
            }
            let mut keys = Vec::new();
            for version in 1..=claim.active_dek_version {
                let dek = Zeroizing::new(guard.get_dek(cid, version).map_err(|e| e.to_string())?);
                let wrapped = wrap_dek(&target.device_kem_pk, &dek, cid, device, version)
                    .map_err(|e| e.to_string())?;
                keys.push((version, wrapped));
            }
            Ok(RpcRequest::ClientCall {
                action: "install_character".into(),
                payload_json: serde_json::to_string(&Install {
                    config,
                    claim,
                    keys,
                })
                .map_err(|e| e.to_string())?,
            })
        })
        .await?;
    match reply {
        RpcResponse::ClientJson { body_json } => {
            serde_json::from_str(&body_json).map_err(|e| e.to_string())
        }
        RpcResponse::Error { message, .. } => Err(message),
        _ => Err("unexpected install response".into()),
    }
}

pub(super) async fn install(
    state: &ApiState,
    caller: &CallerIdentity,
    payload: Value,
) -> Result<Value, String> {
    let Install {
        mut config,
        claim,
        keys,
    } = serde_json::from_value(payload).map_err(|e| e.to_string())?;
    let cid = config.resolved_uuid();
    CharacterConfig::validate_id(&config.character_id)?;
    let node = state.p2p.as_ref().ok_or("P2P unavailable")?;
    let local = &node.identity().delegation;
    let owner = state
        .users
        .lookup_verified_key(&caller.user_id)
        .ok_or("unverified owner")?;
    claim
        .verify(&owner, current_unix_ms())
        .map_err(|e| e.to_string())?;
    if caller.tier != DeviceTrustTier::FullTerritory
        || local.tier != DeviceTrustTier::FullTerritory
        || caller.user_id != local.user_id
        || claim.owner_user_id != local.user_id
        || claim.character_uuid != cid
        || !claim.is_sync_device(&local.device_id)
        || !claim.is_sync_device(&caller.device_id)
    {
        return Err("forbidden: invalid hosting grant".into());
    }
    let _creation = state.character_creation.lock().await;
    state.recover_pending_locked().await?;
    let dest = CharacterConfig::default_config_path(state.paths.root(), &config.character_id);
    let installed = if dest.try_exists().map_err(|e| e.to_string())? {
        let local = state.load_character(&config.character_id)?;
        if local.resolved_uuid() != cid {
            return Err(format!(
                "character `{}` already exists with a different UUID (target {}, source {cid})",
                config.character_id, local.resolved_uuid()
            ));
        }
        true
    } else {
        // A different local name for the same ledger is valid.
        state.list_characters()?.iter().any(|c| c.resolved_uuid() == cid)
    };
    if keys.is_empty() || keys.len() != claim.active_dek_version as usize {
        return Err("incomplete character keys".into());
    }
    let vault = state.store.vault().await.map_err(|e| e.to_string())?;
    {
        let mut guard = vault.write().unwrap();
        let mut decoded = Vec::new();
        for (i, (version, wrapped)) in keys.iter().enumerate() {
            if *version as usize != i + 1 {
                return Err("invalid key order".into());
            }
            let key = Zeroizing::new(
                unwrap_dek(
                    guard.device_kem_key(),
                    wrapped,
                    cid,
                    &local.device_id,
                    *version,
                )
                .map_err(|e| e.to_string())?,
            );
            match guard.get_dek(cid, *version) {
                Ok(existing) if existing != *key => return Err("conflicting local key".into()),
                Ok(_) => {}
                Err(crate::storage::StorageError::MissingDek { .. }) => decoded.push((*version, key)),
                Err(e) => return Err(e.to_string()),
            }
        }
        for (version, key) in decoded {
            guard
                .put_dek(cid, version, *key)
                .map_err(|e| e.to_string())?;
        }
    }
    if !installed {
        // Model connections belong to the destination node.
        config.connection_id = Some("global".into());
        state.config_snapshot().llm.resolve(&mut config);
        state.save_character(&config)?;
    }
    drop(_creation);
    state.coordinator.notify_priority_change();
    state.publish_event(ServerPushEvent::StateChanged { character_id: None });
    let events = state.store.load_events(cid).await.map_err(|e| e.to_string())?;
    let core = crate::core::CoreState::fold(cid, &events);
    let cloud = state.config_snapshot().cloud;
    Ok(json!({
        "installed": cid,
        "cloud_configured": cloud.sync_url.is_some_and(|url| !url.trim().is_empty()),
        "policy_ready": core.policy.is_owner(&claim.owner_user_id)
            && core.policy_revision >= claim.policy_revision,
    }))
}
