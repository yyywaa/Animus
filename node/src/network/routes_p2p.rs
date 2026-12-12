use std::collections::BTreeSet;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use iroh::EndpointAddr;
use serde::Deserialize;
use serde_json::{Value, json};

use super::p2p::{PeerScope, RpcRequest};
use super::state::ApiState;

pub fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/network/presence", post(presence))
        .route("/api/v1/network/identity", get(get_identity))
        .route("/api/v1/network/peers", get(list_peers).post(upsert_peer))
        .route("/api/v1/network/peers/{peer_id}", delete(remove_peer))
        .route("/api/v1/network/rpc", post(send_rpc))
}

async fn get_identity(State(state): State<ApiState>) -> Json<Value> {
    let device_id = state.config_snapshot().device_id;
    match &state.p2p {
        Some(p2p) => Json(json!({
            "enabled": true,
            "device_id": device_id,
            "endpoint_id": p2p.endpoint_id(),
            "endpoint_addr": p2p.endpoint_addr(),
        })),
        None => Json(json!({
            "enabled": false,
            "device_id": device_id,
            "endpoint_id": null,
            "endpoint_addr": null,
        })),
    }
}

#[derive(Deserialize)]
struct Presence { action: String }

async fn presence(State(state): State<ApiState>, Json(body): Json<Presence>) -> Result<Json<Value>, StatusCode> {
    if !matches!(body.action.as_str(), "active" | "away" | "check") {
        return Err(StatusCode::BAD_REQUEST);
    }
    let client = state.coordinator.cloud_client().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let device = state.config_snapshot().device_id;
    let response = client.presence(&device, &body.action).await.map_err(|_| StatusCode::BAD_GATEWAY)?;
    Ok(Json(json!({"here":device,"active":response["active"]})))
}

async fn list_peers(State(state): State<ApiState>) -> Json<Value> {
    Json(json!({ "peers": state.peers.list_peers() }))
}

#[derive(Debug, Deserialize)]
struct UpsertPeerBody {
    peer_id: String,
    label: String,
    scopes: BTreeSet<PeerScope>,
    #[serde(default)]
    endpoint_addr: Option<EndpointAddr>,
}

async fn upsert_peer(
    State(state): State<ApiState>,
    Json(body): Json<UpsertPeerBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let rec = state
        .peers
        .upsert_peer_with_addr(body.peer_id, body.label, body.scopes, body.endpoint_addr)
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))))?;
    Ok(Json(json!(rec)))
}

async fn remove_peer(
    State(state): State<ApiState>,
    Path(peer_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let removed = state
        .peers
        .remove_peer(&peer_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))))?;
    Ok(Json(json!({ "peer_id": peer_id, "removed": removed })))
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
