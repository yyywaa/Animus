use std::path::PathBuf;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use iroh::{EndpointAddr, EndpointId};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::runtime::{PluginPatch, PluginRecord, PluginScope, PluginVisibility};

use super::p2p::{RpcRequest, RpcResponse};
use super::state::ApiState;

pub fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/plugins", get(list_plugins))
        .route("/api/v1/plugins/qq/probe", post(probe_qq))
        .route("/api/v1/plugins/reload", post(reload_plugins))
        .route("/api/v1/plugins/import", post(import_plugin))
        .route(
            "/api/v1/plugins/{plugin_id}",
            patch(patch_plugin).delete(delete_or_unregister_plugin),
        )
        .merge(super::plugin_webhooks::guarded_router())
}

async fn list_plugins(State(state): State<ApiState>) -> Json<Value> {
    let local_device_id = state.config_snapshot().device_id;
    let local_plugins = state.plugin_manager.list_plugins();

    let global: Vec<&PluginRecord> = local_plugins
        .iter()
        .filter(|p| p.scope == PluginScope::Global)
        .collect();

    let mut nodes: Vec<Value> = vec![json!({
        "device_id": local_device_id,
        "label": local_device_id,
        "is_self": true,
        "online": true,
        "plugins": local_plugins,
    })];

    if let Some(p2p) = &state.p2p {
        for peer in p2p.territory().list_devices() {
            let target = peer.endpoint_addr.clone().or_else(|| {
                peer.device_id
                    .parse::<EndpointId>()
                    .ok()
                    .map(EndpointAddr::from)
            });
            let Some(addr) = target else {
                nodes.push(json!({
                    "device_id": peer.label,
                    "label": peer.label,
                    "peer_id": peer.device_id,
                    "is_self": false,
                    "online": false,
                    "plugins": [],
                }));
                continue;
            };

            let resp = tokio::time::timeout(
                Duration::from_secs(3),
                p2p.call_peer(addr, RpcRequest::GetCapabilities),
            )
            .await;

            match resp {
                Ok(Ok(RpcResponse::Capabilities {
                    device_id,
                    plugins,
                    ..
                })) => {
                    let mapped: Vec<Value> = plugins
                        .into_iter()
                        .map(|p| {
                            let scope = match p.visibility {
                                PluginVisibility::Global => "global",
                                PluginVisibility::Node => "node",
                            };
                            json!({
                                "id": p.plugin_id,
                                "name": p.plugin_id,
                                "version": "",
                                "description": "",
                                "scope": scope,
                                "kind": if p.plugin_id.starts_with("core.") { "builtin" } else { "js" },
                                "builtin": p.plugin_id.starts_with("core."),
                                "enabled": true,
                                "status": "loaded",
                                "character_scope": p.character_scope,
                                "capabilities": p.capabilities,
                            })
                        })
                        .collect();
                    nodes.push(json!({
                        "device_id": device_id,
                        "label": peer.label,
                        "peer_id": peer.device_id,
                        "is_self": false,
                        "online": true,
                        "plugins": mapped,
                    }));
                }
                _ => {
                    nodes.push(json!({
                        "device_id": peer.label,
                        "label": peer.label,
                        "peer_id": peer.device_id,
                        "is_self": false,
                        "online": false,
                        "plugins": [],
                    }));
                }
            }
        }
    }

    Json(json!({
        "plugins_dir": state.plugin_manager.plugins_dir().display().to_string(),
        "catalog": state.plugin_manager.catalog_ids(),
        "global": global,
        "nodes": nodes,
    }))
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
    let (path, key) = match input["protocol"].as_str() {
        Some("onebot11") => ("get_login_info", "user_id"),
        Some("milky") => ("api/get_login_info", "uin"),
        _ => return Err(bad_request("请选择 OneBot 11 或 Milky".into())),
    };
    let token = input["token"].as_str().unwrap_or("").trim();
    let base = input["endpoint"].as_str().unwrap_or("").trim_end_matches('/');
    let url = reqwest::Url::parse(base).map_err(|_| bad_request("请检查服务地址".into()))?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if token.is_empty() || !url.username().is_empty() || url.password().is_some()
        || url.query().is_some() || url.fragment().is_some()
        || !(url.scheme() == "https" || local && url.scheme() == "http")
    {
        return Err(bad_request("请填写访问密钥和 HTTPS 地址，本机可用回环 HTTP".into()));
    }
    let client = reqwest::Client::builder().no_proxy()
        .redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(6))
        .build().map_err(|_| internal_err("无法初始化连接".into()))?;
    let mut response = client.post(format!("{base}/{path}"))
        .bearer_auth(token).json(&json!({})).send().await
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
    let result: Value = serde_json::from_slice(&body).map_err(|_| bad_request("请检查协议类型".into()))?;
    let data = &result["data"];
    let uin = data[key].as_str().map(str::to_owned).unwrap_or_else(|| data[key].to_string());
    if result["status"] != "ok" || result["retcode"] != 0 || uin.parse::<u64>().unwrap_or(0) == 0 {
        return Err(bad_request("未确认账号，请在协议端登录 QQ 并检查协议类型".into()));
    }
    Ok(Json(json!({"uin":uin, "nickname":data["nickname"].as_str().unwrap_or("")})))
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
        let removed = state
            .plugin_manager
            .delete_at_revision(&plugin_id, query.expected_revision)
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
