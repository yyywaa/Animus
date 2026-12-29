//! Local HTTP/SSE server for desktop/CLI clients and embedded Iroh P2P transport.

mod hosting;
pub mod jobs;
pub mod p2p;
pub mod plugin_center;
pub mod plugin_runtime;
pub mod plugin_webhooks;

pub mod routes_characters;
pub mod routes_config;
mod routes_files;
mod routes_inbox;
pub mod routes_oauth;
pub mod routes_p2p;
mod routes_phone;
pub mod routes_plugins;
mod routes_skills;
pub mod routes_sync;
pub mod routes_tasks;
mod routes_vault;
pub mod routes_webhooks;
pub mod state;
#[cfg(unix)]
pub mod shared;

use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use serde::Serialize;
use serde_json::json;

pub use p2p::{
    ANIMUS_RPC_ALPN, AuthResult, CORE_P2P_PLUGIN_ID, CallerIdentity, CharacterTarget,
    IncomingNotification, IrohRemoteRouter, KnownDeviceRecord, P2pNode, P2pNodeIdentity,
    PeerScope, RpcRequest, RpcResponse, TerritoryInboundRule, TerritoryPolicyStore,
    TrustedUserRecord, TrustedUserStore, attach_p2p_routing, bootstrap_owner_trust,
    load_or_create_node_identity, register_plugin_discover_tool,
};
pub use state::{ApiState, ServerPushEvent};

#[derive(Debug, Serialize)]
struct HealthResponse {
    status: &'static str,
    service: &'static str,
}

/// Minimal stateless health router (kept lightweight for smoke tests).
pub fn build_router() -> Router {
    Router::new().route("/health", get(health))
}

/// Full local HTTP + SSE API router for Electron / CLI clients, plus
/// per-rule authenticated peer webhook routes.
pub fn build_api_router(state: ApiState) -> Router {
    let guarded = Router::new()
        .route("/health", get(health))
        .merge(routes_config::router())
        .merge(routes_oauth::router())
        .merge(routes_plugins::router())
        .merge(routes_phone::router())
        .merge(routes_characters::router())
        .merge(routes_skills::router())
        .merge(routes_p2p::router())
        .merge(routes_sync::router())
        .merge(routes_vault::router())
        .merge(routes_files::router())
        .merge(routes_inbox::router())
        .merge(routes_tasks::router())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            guard_local_api,
        ));

    guarded
        .merge(routes_oauth::public_router())
        .merge(plugin_runtime::public_router())
        .merge(plugin_webhooks::public_router())
        .merge(routes_webhooks::router())
        .with_state(state)
}

fn is_allowed_host(host_header: &str) -> bool {
    let raw = host_header.trim();
    if raw.is_empty() {
        return false;
    }
    let host_only = if let Some(rest) = raw.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        raw.split(':').next().unwrap_or("")
    };
    if matches!(host_only, "localhost" | "127.0.0.1" | "::1") {
        return true;
    }
    if let Ok(extra) = std::env::var("ANIMUS_ALLOWED_HOSTS") {
        return extra
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .any(|allowed| allowed.eq_ignore_ascii_case(host_only));
    }
    false
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn guard_local_api(
    State(state): State<ApiState>,
    req: Request,
    next: Next,
) -> Response {
    // 1. Block DNS rebinding via Host header allowlist.
    if let Some(host_val) = req.headers().get(header::HOST) {
        let host_str = host_val.to_str().unwrap_or("");
        if !is_allowed_host(host_str) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "forbidden Host header" })),
            )
                .into_response();
        }
    }

    // 2. Enforce Bearer token authentication when configured (except `/health`).
    if req.uri().path() != "/health"
        && let Some(expected) = state.api_token()
    {
        let provided = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .unwrap_or("");
        if !constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "unauthorized" })),
            )
                .into_response();
        }
    }

    next.run(req).await
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        service: "animus-node",
    })
}
