use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::runtime::oauth::{OAuthOwner, OAuthResolvedCredentials, OAuthSpec};

use super::state::ApiState;

pub fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/oauth/start", post(start_oauth))
        .route("/api/v1/oauth/complete", post(complete_oauth_manual))
        .route("/api/v1/oauth/flows/{flow_id}", get(get_oauth_flow_status))
        .route("/api/v1/oauth/disconnect", post(disconnect_oauth))
}

/// Public browser callback route mounted outside `guard_local_api`.
/// Authenticated strictly by atomic consumption of the one-time 256-bit `state`.
pub fn public_router() -> Router<ApiState> {
    Router::new().route("/api/v1/oauth/callback", get(oauth_callback))
}

#[derive(Debug, Deserialize)]
struct StartOAuthRequest {
    owner: OAuthOwner,
    /// Optional explicit spec (used for model providers or custom flows).
    /// When omitted for `OAuthOwner::Plugin(id)`, loaded from the plugin's `manifest.json`.
    #[serde(default)]
    spec: Option<OAuthSpec>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    client_secret: Option<String>,
}

async fn start_oauth(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<StartOAuthRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (spec, creds, scopes) = match &req.owner {
        OAuthOwner::Plugin(plugin_id) => {
            let manifest = state
                .plugin_manager
                .read_manifest(plugin_id)
                .ok_or_else(|| bad_request(format!("Plugin `{plugin_id}` manifest not found")))?;
            let spec = req
                .spec
                .or(manifest.auth)
                .ok_or_else(|| bad_request(format!("Plugin `{plugin_id}` does not declare OAuth")))?;
            let client_id = req
                .client_id
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    spec.client_id_field
                        .as_deref()
                        .and_then(|k| state.plugin_manager.plugin_setting_str(plugin_id, k))
                })
                .or_else(|| spec.client_id.clone().filter(|s| !s.trim().is_empty()))
                .ok_or_else(|| {
                    bad_request("Missing OAuth Client ID. Configure it in plugin settings first.".into())
                })?;
            let client_secret = req
                .client_secret
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    spec.client_secret_field
                        .as_deref()
                        .and_then(|k| state.plugin_manager.plugin_setting_str(plugin_id, k))
                });
            let perms = state.plugin_manager.effective_permissions_for(plugin_id);
            let scopes = spec.effective_scopes(&perms);
            (
                spec,
                OAuthResolvedCredentials {
                    client_id,
                    client_secret,
                },
                scopes,
            )
        }
        OAuthOwner::Provider(_) => {
            let spec = req
                .spec
                .ok_or_else(|| bad_request("Provider OAuth start requires `spec`".into()))?;
            let client_id = req
                .client_id
                .filter(|s| !s.trim().is_empty())
                .or_else(|| spec.client_id.clone().filter(|s| !s.trim().is_empty()))
                .ok_or_else(|| bad_request("Missing OAuth Client ID".into()))?;
            let scopes = spec.scopes.clone();
            (
                spec,
                OAuthResolvedCredentials {
                    client_id,
                    client_secret: req.client_secret.filter(|s| !s.trim().is_empty()),
                },
                scopes,
            )
        }
    };

    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("127.0.0.1:8787");
    let default_redirect_uri = format!("http://{host}/api/v1/oauth/callback");

    let started = state
        .oauth
        .start_flow(req.owner, spec, creds, scopes, default_redirect_uri)
        .await
        .map_err(bad_request)?;

    Ok(Json(serde_json::to_value(started).unwrap_or_else(|_| json!({}))))
}

#[derive(Debug, Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

async fn oauth_callback(
    State(state): State<ApiState>,
    Query(q): Query<CallbackQuery>,
) -> impl IntoResponse {
    if let Some(err) = q.error {
        let desc = q.error_description.unwrap_or_else(|| err.clone());
        return (
            StatusCode::BAD_REQUEST,
            Html(render_callback_html(false, &desc)),
        );
    }
    let (Some(st), Some(code)) = (q.state.as_deref(), q.code.as_deref()) else {
        return (
            StatusCode::BAD_REQUEST,
            Html(render_callback_html(false, "Missing `state` or `code` parameter.")),
        );
    };

    match state.oauth.complete_callback(st, code).await {
        Ok(owner) => {
            if let OAuthOwner::Plugin(_) = owner {
                let _ = state.plugin_manager.reload_all().await;
            }
            (
                StatusCode::OK,
                Html(render_callback_html(
                    true,
                    "Authorization completed. You can close this browser tab and return to Animus.",
                )),
            )
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Html(render_callback_html(false, &err)),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct ManualCompleteRequest {
    flow_id: String,
    callback_input: String,
}

async fn complete_oauth_manual(
    State(state): State<ApiState>,
    Json(req): Json<ManualCompleteRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let owner = state
        .oauth
        .complete_manual(&req.flow_id, &req.callback_input)
        .await
        .map_err(bad_request)?;
    if let OAuthOwner::Plugin(_) = &owner {
        let _ = state.plugin_manager.reload_all().await;
    }
    Ok(Json(json!({ "ok": true, "owner": owner })))
}

async fn get_oauth_flow_status(
    State(state): State<ApiState>,
    Path(flow_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let view = state
        .oauth
        .flow_status(&flow_id)
        .ok_or_else(|| (StatusCode::NOT_FOUND, Json(json!({ "error": "OAuth flow not found" }))))?;
    Ok(Json(serde_json::to_value(view).unwrap_or_else(|_| json!({}))))
}

#[derive(Debug, Deserialize)]
struct DisconnectOAuthRequest {
    owner: OAuthOwner,
}

async fn disconnect_oauth(
    State(state): State<ApiState>,
    Json(req): Json<DisconnectOAuthRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    state.oauth.disconnect(&req.owner).map_err(bad_request)?;
    if let OAuthOwner::Plugin(_) = &req.owner {
        let _ = state.plugin_manager.reload_all().await;
    }
    Ok(Json(json!({ "ok": true })))
}

fn bad_request(msg: String) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": msg })))
}

fn render_callback_html(ok: bool, message: &str) -> String {
    let title = if ok { "Animus Authorization Complete" } else { "Animus Authorization Failed" };
    let escaped = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let color = if ok { "#10b981" } else { "#ef4444" };
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title>\
         <style>body{{font-family:system-ui,-apple-system,sans-serif;background:#111;color:#eee;\
         display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;}}\
         .card{{max-width:460px;padding:24px 28px;border:1px solid #333;border-radius:12px;background:#18181b;}}\
         h1{{font-size:16px;margin:0 0 10px;color:{color};}}p{{font-size:13px;line-height:1.5;margin:0;color:#d4d4d8;}}</style>\
         </head><body><div class=\"card\"><h1>{title}</h1><p>{escaped}</p></div></body></html>"
    )
}
