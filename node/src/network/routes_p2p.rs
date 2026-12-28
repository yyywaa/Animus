use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

use animus_crypto::{
    DeviceDelegation, DeviceTrustTier, HybridVerifyKey, XWingPublicKey,
};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use iroh::EndpointAddr;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::storage::OwnedDeviceBundle;
use crate::runtime::scheduler::sync_uuids_with_phone;

use super::p2p::{CharacterTarget, PeerScope, RpcRequest};
use super::state::ApiState;

pub fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/identity", get(get_root_identity))
        .route(
            "/api/v1/identity/delegate-device",
            post(delegate_device_offline),
        )
        .route(
            "/api/v1/identity/export-bundle",
            post(export_device_bundle),
        )
        .route(
            "/api/v1/identity/import-bundle",
            post(import_device_bundle),
        )
        .route("/api/v1/users", get(list_users).post(upsert_user))
        .route("/api/v1/users/{user_id}/verify", post(verify_user))
        .route("/api/v1/users/{user_id}", delete(remove_user))
        .route("/api/v1/network/identity", get(get_identity))
        .route("/api/v1/network/peers", get(list_peers).post(upsert_peer))
        .route("/api/v1/network/peers/{peer_id}", delete(remove_peer))
        .route("/api/v1/network/peers/{peer_id}/expiry", patch(set_peer_expiry))
        .route("/api/v1/network/peers/{peer_id}/probe", post(probe_peer))
        .route("/api/v1/network/peers/{peer_id}/grants", post(peer_grants))
        .route("/api/v1/network/invite", post(create_invite))
        .route("/api/v1/network/candidate", post(invite_candidate))
        .route("/api/v1/network/confirm", post(confirm_invite))
        .route(
            "/api/v1/network/territory/rules",
            get(list_territory_rules).post(upsert_territory_rule),
        )
        .route(
            "/api/v1/network/territory/rules/{rule_id}",
            delete(remove_territory_rule),
        )
        .route("/api/v1/network/rpc", post(send_rpc))
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

async fn get_root_identity(
    State(state): State<ApiState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let device_id = state.config_snapshot().device_id;
    let vault = state.store.vault().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    let (has_root_key, user_id, public_key, device_sig_pk, device_kem_pk) = {
        let guard = vault.read().unwrap();
        let (has_root, uid, pk) = match guard.user_signing_key() {
            Some(sk) => (true, Some(sk.user_id()), Some(sk.verify_key().clone())),
            None => (false, None, None),
        };
        (
            has_root,
            uid,
            pk,
            guard.device_sig_key().verify_key().clone(),
            guard.device_kem_key().public_key(),
        )
    };
    let (enabled, endpoint_id, endpoint_addr) = match &state.p2p {
        Some(p2p) => (
            true,
            Some(p2p.endpoint_id()),
            Some(json!(p2p.endpoint_addr())),
        ),
        None => (false, None, None),
    };
    Ok(Json(json!({
        "has_root_key": has_root_key,
        "user_id": user_id,
        "public_key": public_key,
        "device_id": device_id,
        "device_sig_pk": device_sig_pk,
        "device_kem_pk": device_kem_pk,
        "p2p_enabled": enabled,
        "endpoint_id": endpoint_id,
        "endpoint_addr": endpoint_addr,
    })))
}

#[derive(Debug, Deserialize)]
struct DelegateDeviceBody {
    device_id: String,
    device_sig_pk: HybridVerifyKey,
    device_kem_pk: XWingPublicKey,
    #[serde(default = "default_standard_tier")]
    tier: DeviceTrustTier,
    #[serde(default)]
    ttl_ms: Option<i64>,
}

fn default_standard_tier() -> DeviceTrustTier {
    DeviceTrustTier::StandardDevice
}

async fn delegate_device_offline(
    State(state): State<ApiState>,
    Json(body): Json<DelegateDeviceBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let vault = state.store.vault().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    let now_ms = now_unix_ms();
    let expires_at = match body.ttl_ms {
        Some(ttl) if ttl <= 0 => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "ttl_ms must be positive" })),
            ));
        }
        Some(ttl) => Some(now_ms.saturating_add(ttl)),
        None => None,
    };
    let delegation = {
        let guard = vault.read().unwrap();
        let sk = guard.user_signing_key().ok_or_else(|| {
            (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "root user.key is not unlocked on this node" })),
            )
        })?;
        DeviceDelegation::sign(
            sk,
            body.device_id,
            body.device_sig_pk,
            body.device_kem_pk,
            body.tier,
            now_ms,
            expires_at,
        )
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() }))))?
    };
    Ok(Json(json!({ "delegation": delegation })))
}

#[derive(Debug, Deserialize)]
struct ExportBundleBody {
    target_device_id: String,
    target_device_kem_pk: XWingPublicKey,
    #[serde(default)]
    character_uuids: Vec<Uuid>,
}

async fn export_device_bundle(
    State(state): State<ApiState>,
    Json(body): Json<ExportBundleBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let vault = state.store.vault().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    let cids: Vec<Uuid> = if body.character_uuids.is_empty() {
        let base: Vec<Uuid> = state
            .list_characters()
            .unwrap_or_default()
            .into_iter()
            .map(|c| c.resolved_uuid())
            .collect();
        let mut ids = sync_uuids_with_phone(&state.store, &base).await;
        let guard = vault.read().unwrap();
        ids.retain(|uuid| guard.active_dek(*uuid).is_ok());
        drop(guard);
        ids
    } else {
        body.character_uuids
    };
    let bundle = {
        let guard = vault.read().unwrap();
        guard
            .export_owned_device_bundle(&body.target_device_id, &body.target_device_kem_pk, &cids)
            .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() }))))?
    };
    Ok(Json(json!({ "bundle": bundle })))
}

#[derive(Debug, Deserialize)]
struct ImportBundleBody {
    bundle: OwnedDeviceBundle,
}

async fn import_device_bundle(
    State(state): State<ApiState>,
    Json(body): Json<ImportBundleBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let expected_device_id = state
        .p2p
        .as_ref()
        .map(|p| p.endpoint_id())
        .unwrap_or_else(|| state.config_snapshot().device_id);
    let vault = state.store.vault().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    let summary = {
        let mut guard = vault.write().unwrap();
        guard
            .import_owned_device_bundle(&expected_device_id, &body.bundle)
            .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() }))))?
    };
    Ok(Json(json!({ "imported": summary })))
}

async fn list_users(State(state): State<ApiState>) -> Json<Value> {
    Json(json!({ "users": state.users.list_users() }))
}

#[derive(Debug, Deserialize)]
struct UpsertUserBody {
    label: String,
    public_key: HybridVerifyKey,
    #[serde(default)]
    verified: bool,
}

async fn upsert_user(
    State(state): State<ApiState>,
    Json(body): Json<UpsertUserBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let rec = if body.verified {
        state
            .users
            .upsert_verified(body.label, body.public_key, now_unix_ms())
    } else {
        state.users.upsert_unverified(body.label, body.public_key)
    }
    .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))))?;
    Ok(Json(json!(rec)))
}

async fn verify_user(
    State(state): State<ApiState>,
    Path(user_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let rec = state
        .users
        .mark_verified(&user_id, now_unix_ms())
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "error": e }))))?;
    Ok(Json(json!(rec)))
}

async fn remove_user(
    State(state): State<ApiState>,
    Path(user_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let removed = state
        .users
        .remove_user(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))))?;
    Ok(Json(json!({ "user_id": user_id, "removed": removed })))
}

async fn get_identity(State(state): State<ApiState>) -> Json<Value> {
    let device_id = state.config_snapshot().device_id;
    match &state.p2p {
        Some(p2p) => Json(json!({
            "enabled": true,
            "device_id": device_id,
            "endpoint_id": p2p.endpoint_id(),
            "endpoint_addr": p2p.endpoint_addr(),
            "user_id": p2p.identity().delegation.user_id,
        })),
        None => Json(json!({
            "enabled": false,
            "device_id": device_id,
            "endpoint_id": null,
            "endpoint_addr": null,
        })),
    }
}

fn peer_record_json(
    dev: &crate::network::p2p::KnownDeviceRecord,
    rules: &[crate::network::p2p::TerritoryInboundRule],
) -> Value {
    let mut scopes = BTreeSet::new();
    for rule in rules {
        if !rule.enabled {
            continue;
        }
        let device_match = rule.device_id.as_deref() == Some(dev.device_id.as_str());
        let owner_wildcard = rule.device_id.is_none()
            && dev
                .owner_user_id
                .as_deref()
                .is_some_and(|uid| uid == rule.user_id);
        if device_match || owner_wildcard {
            scopes.extend(rule.scopes.iter().copied());
        }
    }
    json!({
        "peer_id": dev.device_id,
        "device_id": dev.device_id,
        "label": dev.label,
        "owner_user_id": dev.owner_user_id,
        "endpoint_addr": dev.endpoint_addr,
        "expires_at": dev.expires_at,
        "scopes": scopes,
        "added_at": dev.added_at,
    })
}

async fn list_peers(State(state): State<ApiState>) -> Json<Value> {
    let rules = state.territory.list_inbound_rules();
    let peers: Vec<Value> = state
        .territory
        .list_devices()
        .iter()
        .map(|dev| peer_record_json(dev, &rules))
        .collect();
    Json(json!({ "peers": peers }))
}

#[derive(Debug, Deserialize)]
struct UpsertPeerBody {
    peer_id: String,
    label: String,
    #[serde(default)]
    owner_user_id: Option<String>,
    #[serde(default)]
    endpoint_addr: Option<EndpointAddr>,
}

async fn upsert_peer(
    State(state): State<ApiState>,
    Json(body): Json<UpsertPeerBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let rec = state
        .territory
        .upsert_device(body.peer_id, body.label, body.owner_user_id, body.endpoint_addr)
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))))?;
    let rules = state.territory.list_inbound_rules();
    Ok(Json(peer_record_json(&rec, &rules)))
}

async fn remove_peer(
    State(state): State<ApiState>,
    Path(peer_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let removed = state
        .territory
        .remove_device(&peer_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))))?;
    Ok(Json(json!({ "peer_id": peer_id, "removed": removed })))
}

#[derive(Debug, Deserialize)]
struct SetPeerExpiryBody {
    #[serde(default)]
    ttl_ms: Option<i64>,
}

async fn set_peer_expiry(
    State(state): State<ApiState>,
    Path(peer_id): Path<String>,
    Json(body): Json<SetPeerExpiryBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let now_ms = now_unix_ms();
    let expires_at = match body.ttl_ms {
        Some(ttl) if ttl <= 0 => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "ttl_ms must be positive" })),
            ));
        }
        Some(ttl) => Some(now_ms.saturating_add(ttl)),
        None => None,
    };
    let rec = state
        .territory
        .set_device_expiry(&peer_id, expires_at)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "error": e }))))?;
    let rules = state.territory.list_inbound_rules();
    Ok(Json(peer_record_json(&rec, &rules)))
}

async fn list_territory_rules(State(state): State<ApiState>) -> Json<Value> {
    Json(json!({ "rules": state.territory.list_inbound_rules() }))
}

#[derive(Debug, Deserialize)]
struct UpsertTerritoryRuleBody {
    user_id: String,
    #[serde(default)]
    device_id: Option<String>,
    target: CharacterTarget,
    scopes: BTreeSet<PeerScope>,
}

async fn upsert_territory_rule(
    State(state): State<ApiState>,
    Json(body): Json<UpsertTerritoryRuleBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let rule = state
        .territory
        .set_inbound_rule(body.user_id, body.device_id, body.target, body.scopes)
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))))?;
    Ok(Json(json!(rule)))
}

async fn remove_territory_rule(
    State(state): State<ApiState>,
    Path(rule_id): Path<Uuid>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let removed = state
        .territory
        .remove_inbound_rule(rule_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))))?;
    Ok(Json(json!({ "rule_id": rule_id, "removed": removed })))
}

#[derive(Debug, Deserialize)]
struct SendRpcBody {
    target: EndpointAddr,
    request: RpcRequest,
}

async fn send_rpc(
    State(state): State<ApiState>,
    Json(body): Json<SendRpcBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let p2p = state.p2p.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "P2P networking is not enabled on this node" })),
        )
    })?;
    let resp = p2p
        .call_peer(body.target, body.request)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, Json(json!({ "error": e }))))?;
    Ok(Json(json!(resp)))
}

async fn create_invite(
    State(state): State<ApiState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let Some(p2p) = state.p2p.as_ref() else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "P2P node is offline" })),
        ));
    };
    let vault = state.store.vault().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    let owner_user_id = {
        let guard = vault.read().unwrap();
        let sk = guard.user_signing_key().ok_or_else(|| {
            (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "root user.key is not unlocked on this node" })),
            )
        })?;
        animus_crypto::compute_user_id(&sk.verify_key())
    };
    let token = state.territory.create_invite();
    Ok(Json(json!({
        "animus": 2,
        "token": token,
        "endpoint_id": p2p.endpoint_id(),
        "endpoint_addr": p2p.endpoint_addr(),
        "owner_user_id": owner_user_id,
    })))
}

#[derive(Deserialize)]
struct InvitationRequest {
    token: uuid::Uuid,
    #[serde(default)]
    accept: Option<String>,
    /// Optional TTL in milliseconds for the issued `DeviceDelegation`.
    /// Omitted (`None`) issues a non-expiring pairing delegation.
    #[serde(default)]
    ttl_ms: Option<i64>,
}

async fn invite_candidate(
    State(state): State<ApiState>,
    Json(body): Json<InvitationRequest>,
) -> Result<Json<Value>, StatusCode> {
    let candidate = state
        .territory
        .invite_candidate(body.token)
        .ok_or(StatusCode::GONE)?;
    Ok(Json(json!({
        "candidate": candidate.as_ref().map(|c| c.device_id.clone()),
        "label": candidate.as_ref().map(|c| c.label.clone()),
    })))
}

async fn confirm_invite(
    State(state): State<ApiState>,
    Json(body): Json<InvitationRequest>,
) -> Result<Json<bool>, (StatusCode, Json<Value>)> {
    let vault = state.store.vault().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    let now_ms = now_unix_ms();
    let expires_at = match body.ttl_ms {
        Some(ttl) if ttl <= 0 => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "ttl_ms must be positive" })),
            ));
        }
        Some(ttl) => Some(now_ms.saturating_add(ttl)),
        None => None,
    };
    let accepted = state
        .territory
        .finish_invite(body.token, body.accept.as_deref(), |candidate| {
            let guard = vault.read().unwrap();
            let sk = guard
                .user_signing_key()
                .ok_or_else(|| "root user.key is not unlocked on this node".to_string())?;
            let owner_pk = sk.verify_key().clone();
            let owner_uid = animus_crypto::compute_user_id(&owner_pk);
            let delegation = DeviceDelegation::sign(
                sk,
                candidate.device_id.clone(),
                candidate.device_sig_pk.clone(),
                candidate.device_kem_pk.clone(),
                DeviceTrustTier::StandardDevice,
                now_ms,
                expires_at,
            )
            .map_err(|e| e.to_string())?;
            Ok(super::p2p::ConfirmedPairingBundle {
                delegation,
                owner_public_key: owner_pk,
                owner_user_id: owner_uid,
            })
        })
        .map_err(|e| (StatusCode::CONFLICT, Json(json!({ "error": e }))))?;
    Ok(Json(accepted))
}

fn peer_target(
    territory: &super::p2p::TerritoryPolicyStore,
    id: &str,
) -> Result<EndpointAddr, StatusCode> {
    let peer = territory
        .resolve_device(id)
        .filter(|peer| peer.device_id == id)
        .ok_or(StatusCode::NOT_FOUND)?;
    let endpoint: iroh::EndpointId = id.parse().map_err(|_| StatusCode::BAD_REQUEST)?;
    let target = peer
        .endpoint_addr
        .unwrap_or_else(|| EndpointAddr::from(endpoint));
    if target.id != endpoint {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(target)
}

async fn peer_grants(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    let node = state.p2p.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let target = peer_target(&state.territory, &id)?;
    let mut owner = None;
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        node.call_verified(target, |remote| {
            owner = Some(remote.user_id.clone());
            Ok(RpcRequest::GetMyGrants)
        }),
    ).await;
    let outbound = match response {
        Ok(Ok(super::p2p::RpcResponse::MyGrants { scopes })) => Some(scopes),
        _ => None,
    };
    let inbound = owner.as_ref().map(|uid| state.territory.device_grants(uid, &id));
    Ok(Json(json!({ "owner": owner, "inbound": inbound, "outbound": outbound })))
}

async fn probe_peer(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    let node = state.p2p.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let target = peer_target(&state.territory, &id)?;
    let mut same_owner_territory = false;
    let start = std::time::Instant::now();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        node.call_verified(target, |remote| {
            let local = &node.identity().delegation;
            same_owner_territory = remote.user_id == local.user_id
                && remote.tier == DeviceTrustTier::FullTerritory
                && local.tier == DeviceTrustTier::FullTerritory;
            Ok(RpcRequest::GetCapabilities)
        }),
    )
    .await;
    let ms = start.elapsed().as_millis() as u64;
    Ok(Json(match response {
        Ok(Ok(super::p2p::RpcResponse::Capabilities {
            device_id,
            endpoint_id,
            tools,
            ..
        })) if endpoint_id == id => json!({
            "status": "online",
            "same_owner_territory": same_owner_territory,
            "device": device_id,
            "tools": tools,
            "latency_ms": ms,
        }),
        Ok(Ok(super::p2p::RpcResponse::Error { code, .. })) => json!({
            "status": "restricted",
            "reason": code,
            "latency_ms": ms,
        }),
        Err(_) => json!({ "status": "timeout" }),
        _ => json!({ "status": "unreachable" }),
    }))
}
