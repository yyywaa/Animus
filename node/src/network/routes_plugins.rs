use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use iroh::{EndpointAddr, EndpointId};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::runtime::{PluginPatch, PluginRecord, PluginScope};
use animus_crypto::DeviceTrustTier;

use super::p2p::{RpcRequest, RpcResponse};
use super::state::ApiState;

pub fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/plugins", get(list_plugins))
        .route("/api/v1/plugins/qq/probe", post(probe_qq))
        .route("/api/v1/plugins/center/account/save", post(save_account))
        .route("/api/v1/plugins/center/{device}", post(manage_peer))
        .route("/api/v1/plugins/reload", post(reload_plugins))
        .route("/api/v1/plugins/import", post(import_plugin))
        .route(
            "/api/v1/plugins/{plugin_id}",
            patch(patch_plugin).delete(delete_or_unregister_plugin),
        )
        .merge(super::plugin_webhooks::guarded_router())
}

async fn list_plugins(State(state): State<ApiState>) -> Json<Value> {
    let local_plugins = state.plugin_manager.list_plugins();
    let global: Vec<&PluginRecord> = local_plugins
        .iter()
        .filter(|p| p.scope == PluginScope::Global)
        .collect();
    let nodes: Vec<Value> = super::plugin_center::list_devices(&state)
        .await
        .into_iter()
        .map(|node| json!({
            "device_id": node.device_id,
            "management_id": node.management_id,
            "label": node.label,
            "peer_id": node.peer_id,
            "is_self": node.is_self,
            "online": node.online,
            "last_known": node.last_known,
            "plugins": node.plugins,
        }))
        .collect();

    Json(json!({
        "plugins_dir": state.plugin_manager.plugins_dir().display().to_string(),
        "catalog": state.plugin_manager.catalog_ids(),
        "global": global,
        "nodes": nodes,
    }))
}

#[derive(Debug, Deserialize)]
struct SaveAccountBody {
    plugin_id: String,
    account: crate::runtime::plugin_loader::access::Account,
    #[serde(default)]
    expected: BTreeMap<String, u64>,
}

/// Fixed path wins over the `{device}` management route: account-level changes
/// are reconciled across every device that holds the account.
async fn save_account(
    State(state): State<ApiState>,
    Json(body): Json<SaveAccountBody>,
) -> Result<Json<BTreeMap<String, super::plugin_center::SaveStatus>>, ManagementError> {
    super::plugin_center::save_account(
        &state,
        &body.plugin_id,
        body.account,
        &body.expected,
    )
    .await
    .map(Json)
    .map_err(bad_request)
}

type ManagementError = (StatusCode, Json<Value>);

async fn manage_peer(
    State(state): State<ApiState>, Path(device): Path<String>, Json(request): Json<Value>,
) -> Result<Json<Value>, ManagementError> {
    peer_request(&state, &device, request).await.map(Json)
}

pub(super) async fn peer_request(state: &ApiState, device: &str, request: Value) -> Result<Value, ManagementError> {
    let denied = || (StatusCode::FORBIDDEN, Json(json!({"error":"Device management denied"})));
    let p2p = state.p2p.as_ref().ok_or_else(denied)?;
    let peer = p2p.territory().resolve_device(device).filter(|p| p.device_id == device).ok_or_else(denied)?;
    let target = peer.endpoint_addr.or_else(|| device.parse::<EndpointId>().ok().map(EndpointAddr::from))
        .filter(|addr| addr.id.to_string() == device).ok_or_else(denied)?;
    let local = &p2p.identity().delegation;
    let response = p2p.call_verified(target, |remote| {
        if local.user_id != remote.user_id || remote.tier != DeviceTrustTier::FullTerritory
            || local.tier != DeviceTrustTier::FullTerritory
        {
            return Err("forbidden".into());
        }
        Ok(RpcRequest::ClientCall { action: "plugin_center".into(), payload_json: request.to_string() })
    }).await;
    match response {
        Ok(RpcResponse::ClientJson {body_json}) => serde_json::from_str(&body_json)
            .map_err(|_| internal_err("Invalid plugin response".into())),
        Ok(RpcResponse::Error {code, ..}) if code == "forbidden" => Err(denied()),
        Ok(RpcResponse::Error {message, ..}) => Err(mutation_error(message)),
        Err(message) if message == "forbidden" => Err(denied()),
        _ => Err((StatusCode::BAD_GATEWAY, Json(json!({"error":"Device unavailable. Refresh to verify changes."})))),
    }
}

// The peer can only address these plugin operations. Never dispatch through the full API router.
pub(super) async fn manage_local(state: &ApiState, device: &str, request: Value) -> Result<Value, String> {
    let method = request["method"].as_str().unwrap_or("");
    let path = request["path"].as_str().unwrap_or("");
    let body = &request["body"];
    if let Some(operation) = path.strip_prefix("/api/v1/oauth/") {
        return super::routes_oauth::remote_plugin_auth(state, device, method, operation, body.clone()).await;
    }
    let plugin_id = path
        .strip_prefix("/api/v1/plugins/")
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("");
    let result = match (method, path) {
        ("GET", "/api/v1/plugins") => return Ok(json!({
            "device_id":state.config_snapshot().device_id, "plugins":state.plugin_manager.list_plugins()
        })),
        ("PATCH", _) if !plugin_id.is_empty() && body["expected_revision"].is_u64() => {
            let patch = serde_json::from_value(body.clone()).map_err(|_| "invalid plugin edit")?;
            patch_plugin(State(state.clone()), Path(plugin_id.to_owned()), Json(patch)).await
        }
        ("DELETE", _) if !plugin_id.is_empty() => {
            let query = DeleteScopeQuery {
                expected_revision: body["expected_revision"].as_u64(),
                character_id: body["character_id"].as_str().map(str::to_string),
            };
            delete_or_unregister_plugin(State(state.clone()), Path(plugin_id.to_owned()), Query(query)).await
        }
        ("POST", "/api/v1/plugins/import") => {
            let import: ImportPluginBody = serde_json::from_value(body.clone())
                .map_err(|_| "invalid plugin import")?;
            import_plugin(State(state.clone()), Json(import)).await
        }
        ("POST", "/api/v1/plugins/qq/probe") => probe_qq(Json(body.clone())).await,
        ("POST", "/api/v1/plugins/reload") => Ok(reload_plugins(State(state.clone())).await),
        _ => return Err("forbidden: unsupported plugin operation".into()),
    };
    result.map(|value| value.0)
        .map_err(|(_, error)| error.0["error"].as_str().unwrap_or("plugin error").to_owned())
}

async fn reload_plugins(State(state): State<ApiState>) -> Json<Value> {
    let summary = state.plugin_manager.reload_all().await;
    let notice = format!(
        "Plugins reloaded (loaded: [{}]). Use `get-tool-docs` or `plugins.discover` if you need updated tool details.",
        summary.loaded.join(", ")
    );
    state
        .notify_cached_runtimes_plugin_change(&notice, None)
        .await;
    let has_global = state
        .plugin_manager
        .list_plugins()
        .iter()
        .any(|p| !p.builtin && p.scope == PluginScope::Global);
    let cloud_sync_triggered = trigger_global_sync_if_needed(&state, has_global).await;
    Json(json!({
        "summary": summary,
        "cloud_sync_triggered": cloud_sync_triggered,
    }))
}

#[derive(Debug, Deserialize)]
struct ImportPluginBody {
    source_dir: PathBuf,
}

async fn import_plugin(
    State(state): State<ApiState>,
    Json(body): Json<ImportPluginBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let record = state
        .plugin_manager
        .import_plugin_dir(&body.source_dir)
        .await
        .map_err(bad_request)?;
    let tool_list: Vec<String> = record
        .capabilities
        .iter()
        .map(|t| format!("{} ({})", t.name, t.description))
        .collect();
    let scope_label = match record.scope {
        PluginScope::Global => "global",
        PluginScope::Node => "node",
    };
    let notice = format!(
        "Plugin `{}` ({scope_label}) imported and is now live. Tools: [{}]. Call via `await callTool(name, args)` or inspect via `get-tool-docs`.",
        record.id,
        tool_list.join("; ")
    );
    state
        .notify_cached_runtimes_plugin_change(&notice, record.character_scope.as_deref())
        .await;
    let cloud_sync_triggered =
        trigger_global_sync_if_needed(&state, record.scope == PluginScope::Global).await;
    Ok(Json(json!({
        "plugin": record,
        "cloud_sync_triggered": cloud_sync_triggered,
    })))
}

async fn probe_qq(Json(input): Json<Value>) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (path, key, info_path, implementation_key, version_key, operations) =
        match input["protocol"].as_str() {
            Some("onebot11") => (
                "get_login_info",
                "user_id",
                "get_version_info",
                "app_name",
                "app_version",
                vec!["contacts", "members", "send_text"],
            ),
            Some("milky") => (
                "api/get_login_info",
                "uin",
                "api/get_impl_info",
                "impl_name",
                "impl_version",
                vec![
                    "contacts",
                    "members",
                    "history",
                    "message",
                    "announcements",
                    "send_text",
                    "reply",
                    "react",
                    "mark_read",
                    "recall",
                ],
            ),
            _ => return Err(bad_request("请选择 OneBot 11 或 Milky".into())),
        };
    let token = input["token"].as_str().unwrap_or("").trim();
    let base = input["endpoint"].as_str().unwrap_or("").trim_end_matches('/');
    let url = reqwest::Url::parse(base).map_err(|_| bad_request("请检查服务地址".into()))?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if token.is_empty()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https" || local && url.scheme() == "http")
    {
        return Err(bad_request("请填写访问密钥和 HTTPS 地址，本机可用回环 HTTP".into()));
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(6))
        .build()
        .map_err(|_| internal_err("无法初始化连接".into()))?;
    let mut response = client
        .post(format!("{base}/{path}"))
        .bearer_auth(token)
        .json(&json!({}))
        .send()
        .await
        .map_err(|_| bad_request("连接失败，请确认服务已启动并检查地址和端口".into()))?;
    if matches!(response.status().as_u16(), 401 | 403) {
        return Err(bad_request("鉴权失败，请重新复制 HTTP 服务访问密钥".into()));
    }
    if !response.status().is_success() {
        return Err(bad_request("请检查接口类型及 HTTP 地址".into()));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| bad_request("连接中断".into()))? {
        if body.len() + chunk.len() > 65536 {
            return Err(bad_request("登录信息响应过大".into()));
        }
        body.extend_from_slice(&chunk);
    }
    let result: Value =
        serde_json::from_slice(&body).map_err(|_| bad_request("请检查协议类型".into()))?;
    let data = &result["data"];
    let uin = data[key]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| data[key].to_string());
    if result["status"] != "ok" || result["retcode"] != 0 || uin.parse::<u64>().unwrap_or(0) == 0 {
        return Err(bad_request(
            "未确认账号，请在协议端登录 QQ 并检查协议类型".into(),
        ));
    }
    // Version/implementation details are optional: missing info leaves only
    // the verified basic operations.
    let mut implementation = String::new();
    let mut version = String::new();
    if let Ok(info_response) = client
        .post(format!("{base}/{info_path}"))
        .bearer_auth(token)
        .json(&json!({}))
        .send()
        .await
        && info_response.status().is_success()
        && let Ok(info_body) = info_response.bytes().await
        && info_body.len() <= 65536
        && let Ok(info) = serde_json::from_slice::<Value>(&info_body)
    {
        implementation = info["data"][implementation_key]
            .as_str()
            .unwrap_or("")
            .to_string();
        version = info["data"][version_key].as_str().unwrap_or("").to_string();
    }
    let operations = if implementation.is_empty() || version.is_empty() {
        vec!["contacts", "members", "send_text"]
    } else {
        operations
    };
    Ok(Json(json!({
        "uin": uin,
        "nickname": data["nickname"].as_str().unwrap_or(""),
        "implementation": implementation,
        "version": version,
        "operations": operations,
    })))
}

fn mutation_error(message: String) -> (StatusCode, Json<Value>) {
    if message.starts_with("plugin revision conflict") {
        (StatusCode::CONFLICT, Json(json!({"error": message})))
    } else {
        bad_request(message)
    }
}

async fn patch_plugin(
    State(state): State<ApiState>,
    Path(plugin_id): Path<String>,
    Json(patch): Json<PluginPatch>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if patch.expected_revision.is_none() {
        return Err(bad_request("expected_revision is required".into()));
    }
    let prev_scope = state
        .plugin_manager
        .list_plugins()
        .into_iter()
        .find(|p| p.id == plugin_id)
        .and_then(|p| p.character_scope);
    let record = state
        .plugin_manager
        .patch_plugin(&plugin_id, patch)
        .await
        .map_err(mutation_error)?;
    let tool_names: Vec<&str> = record.capabilities.iter().map(|t| t.name.as_str()).collect();
    let notice = format!(
        "Plugin `{}` updated (enabled={}, tools=[{}]).",
        record.id,
        record.enabled,
        tool_names.join(", ")
    );
    if prev_scope != record.character_scope
        && let Some(old_cid) = prev_scope.as_deref()
    {
        let revoke_notice = format!("Plugin `{}` is no longer scoped to you.", record.id);
        state
            .notify_cached_runtimes_plugin_change(&revoke_notice, Some(old_cid))
            .await;
    }
    state
        .notify_cached_runtimes_plugin_change(&notice, record.character_scope.as_deref())
        .await;
    let cloud_sync_triggered =
        trigger_global_sync_if_needed(&state, record.scope == PluginScope::Global).await;
    Ok(Json(json!({
        "plugin": record,
        "cloud_sync_triggered": cloud_sync_triggered,
    })))
}

#[derive(Debug, Default, Deserialize)]
struct DeleteScopeQuery {
    expected_revision: Option<u64>,
    character_id: Option<String>,
}

async fn delete_or_unregister_plugin(
    State(state): State<ApiState>,
    Path(plugin_id): Path<String>,
    Query(query): Query<DeleteScopeQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    // Check if this is a managed disk plugin first.
    let existing = state
        .plugin_manager
        .list_plugins()
        .into_iter()
        .find(|p| p.id == plugin_id);

    if let Some(rec) = existing {
        if rec.builtin {
            return Err(bad_request(format!(
                "cannot delete built-in core plugin `{plugin_id}`"
            )));
        }
        let is_global = rec.scope == PluginScope::Global;
        let Some(expected_revision) = query.expected_revision else {
            return Err(bad_request("expected_revision is required".into()));
        };
        let removed = state
            .plugin_manager
            .delete_at_revision(&plugin_id, Some(expected_revision))
            .await
            .map_err(mutation_error)?;
        let notice = format!(
            "Plugin `{plugin_id}` removed (removed tools: [{}]).",
            removed.join(", ")
        );
        state
            .notify_cached_runtimes_plugin_change(&notice, rec.character_scope.as_deref())
            .await;
        let cloud_sync_triggered = trigger_global_sync_if_needed(&state, is_global).await;
        return Ok(Json(json!({
            "plugin_id": plugin_id,
            "removed_tools": removed,
            "cloud_sync_triggered": cloud_sync_triggered,
        })));
    }

    // Fallback for in-memory hot-registered plugins (backwards compatible).
    let removed = state
        .plugins
        .unregister_plugin(&plugin_id, query.character_id)
        .map_err(internal_err)?;
    Ok(Json(json!({
        "plugin_id": plugin_id,
        "removed_tools": removed,
        "cloud_sync_triggered": false,
    })))
}

/// Global (`scope == "global"`) plugin mutations immediately notify the priority
/// sync channel and attempt an immediate Cloudflare sync when configured so
/// cluster-wide global plugin consistency is never stale.
async fn trigger_global_sync_if_needed(state: &ApiState, is_global: bool) -> bool {
    if !is_global {
        return false;
    }
    state.coordinator.notify_priority_change();
    let has_cloud = state
        .config_snapshot()
        .cloud
        .sync_url
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty());
    if has_cloud {
        let _ = state.sync_priority_and_fix_once().await;
        true
    } else {
        false
    }
}

fn bad_request(msg: String) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": msg })))
}

fn internal_err(msg: String) -> (StatusCode, Json<Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": msg })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn qq_probe_checks_protocol_and_hides_token() {
        let app = Router::new()
            .route("/get_login_info", post(|| async {
                Json(json!({"status":"ok","retcode":0,"data":{"user_id":71,"nickname":"Alice","secret":"test-secret"}}))
            }))
            .route("/api/get_login_info", post(|| async {
                Json(json!({"status":"ok","retcode":0,"data":{"uin":72}}))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for (protocol, uin) in [("onebot11", "71"), ("milky", "72")] {
            let result = probe_qq(Json(json!({"protocol":protocol, "endpoint":endpoint, "token":"test-secret"}))).await.unwrap();
            assert_eq!(result.0["uin"], uin);
            assert!(!result.0.to_string().contains("test-secret"));
        }
        server.abort();
    }
}
