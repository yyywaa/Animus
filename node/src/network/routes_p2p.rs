use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

use animus_crypto::{
    DEFAULT_AUTH_CLAIM_TTL_MS, DeviceDelegation, DeviceTrustTier, HybridVerifyKey, XWingPublicKey,
};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use iroh::EndpointAddr;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::p2p::{CharacterTarget, PeerScope, RpcRequest};
use super::state::ApiState;

pub fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/identity", get(get_root_identity))
        .route(
            "/api/v1/identity/delegate-device",
            post(delegate_device_offline),
        )
        .route("/api/v1/users", get(list_users).post(upsert_user))
        .route("/api/v1/users/{user_id}/verify", post(verify_user))
        .route("/api/v1/users/{user_id}", delete(remove_user))
        .route("/api/v1/network/identity", get(get_identity))
        .route("/api/v1/network/peers", get(list_peers).post(upsert_peer))
        .route("/api/v1/network/peers/{peer_id}", delete(remove_peer))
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
    let ttl = body.ttl_ms.unwrap_or(DEFAULT_AUTH_CLAIM_TTL_MS);
    if ttl <= 0 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "ttl_ms must be positive" })),
        ));
    }
    let expires_at = Some(now_ms.saturating_add(ttl));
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

async fn list_peers(State(state): State<ApiState>) -> Json<Value> {
    Json(json!({ "peers": state.territory.list_devices() }))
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
    Ok(Json(json!(rec)))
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
