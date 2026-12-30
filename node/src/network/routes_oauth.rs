use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::runtime::oauth::{
    FlowBinding, OAuthFlowKind, OAuthOwner, OAuthResolvedCredentials, OAuthSpec, OAuthTokenRecord,
    validate_account_id, verified_identity_for, verify_credentials_command,
};
use crate::runtime::plugin_loader::validate_plugin_id;

use super::state::ApiState;

pub fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/oauth/chatgpt", get(chatgpt_status).post(chatgpt_start))
        .route("/api/v1/oauth/chatgpt/models", get(chatgpt_models))
        .route("/api/v1/oauth/start", post(start_oauth))
        .route("/api/v1/oauth/complete", post(complete_oauth_manual))
        .route("/api/v1/oauth/flows/{flow_id}", get(get_oauth_flow_status))
        .route(
            "/api/v1/oauth/flows/{flow_id}/cancel",
            post(cancel_oauth_flow),
        )
        .route("/api/v1/oauth/disconnect", post(disconnect_oauth))
        .route("/api/v1/oauth/credentials", post(submit_credentials))
        .route(
            "/api/v1/oauth/accounts/{plugin_id}",
            get(list_plugin_accounts),
        )
        .route(
            "/api/v1/oauth/accounts/{plugin_id}/{account_id}/default",
            patch(set_default_plugin_account),
        )
}

pub(super) async fn remote_plugin_auth(
    state: &ApiState, device: &str, method: &str, path: &str, body: Value,
) -> Result<Value, String> {
    let (clean_path, expected_revision) = match path.split_once('?') {
        Some((clean, query)) => (
            clean,
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix("expected_revision=")?.parse().ok()),
        ),
        None => (path, None),
    };
    let parts = clean_path.split('/').collect::<Vec<_>>();
    let invalid = "forbidden: invalid plugin login request";
    let check_flow = |id: &str| state.oauth.plugin_flow_on_device(id, device)
        .then_some(()).ok_or(invalid);
    let target = State(state.clone());
    let result = match (method, parts.as_slice()) {
        ("POST", ["start" | "credentials" | "disconnect"]) => {
            let owner: OAuthOwner = serde_json::from_value(body["owner"].clone()).map_err(|_| invalid)?;
            validate_plugin_id(owner.plugin_id().ok_or(invalid)?)?;
            if body.get("spec").is_some() {
                return Err(invalid.into());
            }
            match clean_path {
                "start" => {
                    let mut req: StartOAuthRequest =
                        serde_json::from_value(body).map_err(|_| invalid)?;
                    req.initiating_device = Some(device.to_string());
                    start_oauth(target, HeaderMap::new(), Json(req)).await
                }
                "credentials" => submit_credentials(target, Json(serde_json::from_value(body).map_err(|_| invalid)?)).await,
                _ => disconnect_oauth(target, Json(DisconnectOAuthRequest { owner })).await,
            }
        }
        ("GET", ["flows", id]) => {
            check_flow(id)?;
            get_oauth_flow_status(target, Path(id.to_string())).await
        }
        ("POST", ["flows", id, "cancel"]) => {
            check_flow(id)?;
            cancel_oauth_flow(target, Path(id.to_string())).await
        }
        ("POST", ["complete"]) => {
            let req: ManualCompleteRequest = serde_json::from_value(body).map_err(|_| invalid)?;
            check_flow(&req.flow_id)?;
            complete_oauth_manual(target, Json(req)).await
        }
        ("GET", ["accounts", id]) => list_plugin_accounts(target, Path(id.to_string())).await,
        ("PATCH", ["accounts", id, account, "default"]) => {
            apply_default_account(state, id, account, expected_revision).await
        }
        _ => return Err(invalid.into()),
    };
    let Json(output) = result.map_err(|(_, error)| error.0["error"].as_str()
        .unwrap_or("plugin login failed").to_owned())?;
    Ok(output)
}

async fn chatgpt_status(State(state): State<ApiState>) -> Json<Value> {
    Json(state.oauth.chatgpt_status())
}

async fn chatgpt_start(State(state): State<ApiState>) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let url = state.oauth.start_chatgpt().await.map_err(bad_request)?;
    Ok(Json(json!({ "url": url })))
}

async fn chatgpt_models(State(state): State<ApiState>) -> Result<Json<Vec<Value>>, (StatusCode, Json<Value>)> {
    state.oauth.chatgpt_models().await.map(Json).map_err(bad_request)
}

/// Public browser callback route mounted outside `guard_local_api`.
/// Authenticated strictly by atomic consumption of the one-time 256-bit `state`.
pub fn public_router() -> Router<ApiState> {
    Router::new().route("/api/v1/oauth/callback", get(oauth_callback))
}

#[derive(Debug, Deserialize)]
struct StartOAuthRequest {
    owner: OAuthOwner,
    /// Optional auth profile ID for multi-account plugins (e.g. `gmail_oauth`, `outlook_oauth`).
    #[serde(default)]
    profile_id: Option<String>,
    /// Optional explicit spec (used for model providers or custom flows).
    /// When omitted for `OAuthOwner::Plugin(id)`, loaded from the plugin's `manifest.json`.
    #[serde(default)]
    spec: Option<OAuthSpec>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    fields: BTreeMap<String, String>,
    /// External identity the initiator expects this login to prove.
    #[serde(default)]
    expected_account: Option<String>,
    /// Plugin revision the initiator read before starting.
    #[serde(default)]
    expected_revision: Option<u64>,
    /// Set by the remote management handler; never accepted from a request body.
    #[serde(skip)]
    initiating_device: Option<String>,
}

async fn start_oauth(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<StartOAuthRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let current_revision = req.owner.plugin_id().and_then(|plugin_id| {
        state
            .plugin_manager
            .list_plugins()
            .into_iter()
            .find(|plugin| plugin.id == plugin_id)
            .map(|plugin| plugin.revision)
    });
    if let Some(expected) = req.expected_revision
        && req.owner.plugin_id().is_some()
        && current_revision != Some(expected)
    {
        return Err(bad_request(
            "Plugin configuration changed; refresh and retry".into(),
        ));
    }
    let binding = FlowBinding {
        initiating_device: req.initiating_device.clone(),
        expected_account: req
            .expected_account
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        // Snapshot the revision even when an older client omits it, so a
        // concurrent removal or edit always invalidates this flow.
        expected_revision: req.expected_revision.or(current_revision),
    };
    let (spec, creds, scopes) = match &req.owner {
        OAuthOwner::Plugin(plugin_id) | OAuthOwner::PluginAccount { plugin_id, .. } => {
            if let OAuthOwner::PluginAccount { account_id, .. } = &req.owner {
                validate_account_id(account_id).map_err(bad_request)?;
            }
            let manifest = state
                .plugin_manager
                .read_manifest(plugin_id)
                .ok_or_else(|| bad_request(format!("Plugin `{plugin_id}` manifest not found")))?;
            let base_spec = req
                .spec
                .or(manifest.auth)
                .ok_or_else(|| bad_request(format!("Plugin `{plugin_id}` does not declare OAuth")))?;
            let spec = base_spec
                .resolve_profile(req.profile_id.as_deref())
                .map_err(bad_request)?;
            if spec.flow == OAuthFlowKind::Qr {
                let OAuthOwner::Plugin(plugin_id) = &req.owner else {
                    return Err(bad_request(
                        "QR auth is only supported for single-account plugins".into(),
                    ));
                };
                let plugin_dir = state.plugin_manager.plugin_dir(plugin_id);
                let data_dir = state
                    .plugin_manager
                    .ensure_plugin_data_dir(plugin_id)
                    .map_err(bad_request)?;
                let settings = state
                    .plugin_manager
                    .list_plugins()
                    .into_iter()
                    .find(|p| p.id == *plugin_id)
                    .map(|p| p.settings)
                    .unwrap_or_else(|| json!({}));
                let started = state
                    .oauth
                    .start_qr_flow_with_binding(
                        req.owner.clone(),
                        spec,
                        req.fields,
                        plugin_dir,
                        data_dir,
                        settings,
                        binding.clone(),
                    )
                    .await
                    .map_err(bad_request)?;
                return Ok(Json(
                    serde_json::to_value(started).unwrap_or_else(|_| json!({})),
                ));
            }
            let client_id = req
                .client_id
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    spec.client_id_field
                        .as_deref()
                        .and_then(|k| state.plugin_manager.plugin_setting_str(plugin_id, k))
                })
                .or_else(|| spec.client_id.clone().filter(|s| !s.trim().is_empty()))
                .or_else(|| spec.registration_url.is_some().then(String::new))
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
        OAuthOwner::Provider(id) if id == "chatgpt" => {
            return Err(bad_request("Use the dedicated ChatGPT sign-in endpoint".into()));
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
        .start_flow_with_binding(req.owner, spec, creds, scopes, default_redirect_uri, binding)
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
        if let Some(st) = q.state.as_deref() {
            state.oauth.reject_callback(st);
        }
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
            if let Some(plugin_id) = owner.plugin_id() {
                if state
                    .plugin_manager
                    .patch_plugin(plugin_id, crate::runtime::PluginPatch::default())
                    .await
                    .is_err()
                {
                    let _ = state.plugin_manager.reload_all().await;
                }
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
    if let Some(plugin_id) = owner.plugin_id() {
        if state
            .plugin_manager
            .patch_plugin(plugin_id, crate::runtime::PluginPatch::default())
            .await
            .is_err()
        {
            let _ = state.plugin_manager.reload_all().await;
        }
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
    if view.status == crate::runtime::oauth::OAuthFlowStatusKind::Completed
        && let Some(plugin_id) = view.owner.plugin_id()
    {
        let expected = state.oauth.flow_expected_revision(&flow_id);
        let current = state
            .plugin_manager
            .list_plugins()
            .into_iter()
            .find(|plugin| plugin.id == plugin_id)
            .map(|plugin| plugin.revision);
        if expected.is_some() && current == expected {
            if state
                .plugin_manager
                .patch_plugin(
                    plugin_id,
                    crate::runtime::PluginPatch {
                        expected_revision: expected,
                        ..Default::default()
                    },
                )
                .await
                .is_err()
            {
                let _ = state.plugin_manager.reload_all().await;
            }
        } else {
            let _ = state.plugin_manager.reload_all().await;
        }
    }
    Ok(Json(serde_json::to_value(view).unwrap_or_else(|_| json!({}))))
}

async fn cancel_oauth_flow(
    State(state): State<ApiState>,
    Path(flow_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match state.oauth.cancel_flow(&flow_id) {
        Ok(()) => Ok(Json(json!({ "ok": true }))),
        Err(err) if err == "OAuth flow not found" => {
            Err((StatusCode::NOT_FOUND, Json(json!({ "error": err }))))
        }
        Err(err) => Err(bad_request(err)),
    }
}

#[derive(Debug, Deserialize)]
struct SubmitCredentialsRequest {
    owner: OAuthOwner,
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default)]
    fields: BTreeMap<String, String>,
    #[serde(default)]
    expected_account: Option<String>,
    #[serde(default)]
    expected_revision: Option<u64>,
}

async fn submit_credentials(
    State(state): State<ApiState>,
    Json(req): Json<SubmitCredentialsRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let plugin_id_raw = match &req.owner {
        OAuthOwner::Plugin(pid) => pid.as_str(),
        OAuthOwner::PluginAccount {
            plugin_id,
            account_id,
        } => {
            validate_account_id(account_id).map_err(bad_request)?;
            plugin_id.as_str()
        }
        OAuthOwner::Provider(_) => {
            return Err(bad_request(
                "Credentials login is only supported for plugins".into(),
            ));
        }
    };
    let plugin_id = validate_plugin_id(plugin_id_raw).map_err(bad_request)?;
    let current_revision = || {
        state
            .plugin_manager
            .list_plugins()
            .into_iter()
            .find(|plugin| plugin.id == plugin_id)
            .map(|plugin| plugin.revision)
    };
    let entry_revision = current_revision();
    if let Some(expected) = req.expected_revision
        && entry_revision != Some(expected)
    {
        return Err(bad_request(
            "Plugin configuration changed; refresh and retry".into(),
        ));
    }
    let manifest = state
        .plugin_manager
        .read_manifest(&plugin_id)
        .ok_or_else(|| bad_request(format!("Plugin `{plugin_id}` manifest not found")))?;
    let base_spec = manifest
        .auth
        .ok_or_else(|| bad_request(format!("Plugin `{plugin_id}` does not declare auth")))?;
    let spec = base_spec
        .resolve_profile(req.profile_id.as_deref())
        .map_err(bad_request)?;
    if !spec.is_credentials() {
        return Err(bad_request(format!(
            "Plugin `{plugin_id}` profile does not use credentials auth"
        )));
    }

    let mut fields = BTreeMap::new();
    for decl in &spec.fields {
        let raw = req.fields.get(&decl.key).cloned().unwrap_or_default();
        if decl.required && raw.trim().is_empty() {
            return Err(bad_request(format!(
                "Missing required credential field `{}`",
                decl.key
            )));
        }
        if !raw.is_empty() {
            fields.insert(decl.key.clone(), raw);
        }
    }
    if let Some(pid) = req.profile_id.as_deref().filter(|s| !s.trim().is_empty()) {
        fields
            .entry("_profile_id".to_string())
            .or_insert_with(|| pid.trim().to_string());
    }

    let mut record = if !spec.verify_command.is_empty() {
        let plugin_dir = state.plugin_manager.plugin_dir(&plugin_id);
        verify_credentials_command(&plugin_dir, &spec.verify_command, &fields)
            .await
            .map_err(bad_request)?
    } else {
        let mut metadata = BTreeMap::new();
        if let Some(hint) = spec
            .fields
            .iter()
            .find(|f| !f.field_type.eq_ignore_ascii_case("secret"))
            .and_then(|f| fields.get(&f.key))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            metadata.insert("account_hint".to_string(), hint);
        }
        OAuthTokenRecord {
            access_token: String::new(),
            refresh_token: None,
            id_token: None,
            token_type: "Bearer".to_string(),
            expires_at: None,
            granted_scopes: Vec::new(),
            metadata,
            secrets: fields.clone(),
            profile_id: None,
            is_default: false,
        }
    };
    if record.profile_id.is_none() {
        record.profile_id = req
            .profile_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| base_spec.profiles.first().map(|p| p.id.clone()));
    }

    if let Some(expected) = req
        .expected_account
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let Some(actual) = verified_identity_for(&plugin_id, &record) else {
            return Err(bad_request(
                "The plugin did not verify the account; nothing was changed".into(),
            ));
        };
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(bad_request(format!(
                "Signed in as {actual}, expected {expected}; nothing was changed"
            )));
        }
    }
    if current_revision() != entry_revision {
        return Err(bad_request(
            "Plugin configuration changed; refresh and retry".into(),
        ));
    }
    state.oauth.store_token(&req.owner, record).map_err(bad_request)?;
    // Adding or replacing a credential changes plugin access; bump the
    // revision so a concurrent login flow cannot commit against stale state.
    if state
        .plugin_manager
        .patch_plugin(&plugin_id, crate::runtime::PluginPatch::default())
        .await
        .is_err()
    {
        let _ = state.plugin_manager.reload_all().await;
    }
    Ok(Json(json!({
        "ok": true,
        "status": state.oauth.status(&OAuthOwner::Plugin(plugin_id.clone()), &base_spec),
        "accounts": state.oauth.list_plugin_accounts(&plugin_id),
    })))
}

#[derive(Debug, Deserialize)]
struct DisconnectOAuthRequest {
    owner: OAuthOwner,
}

async fn disconnect_oauth(
    State(state): State<ApiState>,
    Json(req): Json<DisconnectOAuthRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut cleanup_error = None;
    if let Some(plugin_id) = req.owner.plugin_id() {
        if let Some(manifest) = state.plugin_manager.read_manifest(plugin_id) {
            if let Some(spec) = manifest.auth.as_ref() {
                if !spec.logout_command.is_empty() {
                    let plugin_dir = state.plugin_manager.plugin_dir(plugin_id);
                    let data_dir = state
                        .plugin_manager
                        .ensure_plugin_data_dir(plugin_id)
                        .map_err(bad_request)?;
                    let settings = state
                        .plugin_manager
                        .list_plugins()
                        .into_iter()
                        .find(|p| p.id == plugin_id)
                        .map(|p| p.settings)
                        .unwrap_or_else(|| json!({}));
                    if let Err(err) = state
                        .oauth
                        .run_logout_command(&plugin_dir, &data_dir, &spec.logout_command, &settings)
                        .await
                    {
                        cleanup_error = Some(err);
                    }
                }
            }
        }
    }
    if let Some(plugin_id) = req.owner.plugin_id() {
        let account_id = match &req.owner {
            OAuthOwner::PluginAccount { account_id, .. } => Some(account_id.as_str()),
            _ => None,
        };
        state
            .oauth
            .cancel_pending_plugin_flows(plugin_id, account_id);
    }
    if req.owner == crate::runtime::oauth::chatgpt::owner() {
        state.oauth.disconnect_chatgpt().await.map_err(bad_request)?;
    } else {
        state.oauth.disconnect(&req.owner).map_err(bad_request)?;
    }
    if let Some(plugin_id) = req.owner.plugin_id() {
        // Removing a credential changes access; bump the revision so pending
        // flows started before the removal can no longer commit.
        if state
            .plugin_manager
            .patch_plugin(plugin_id, crate::runtime::PluginPatch::default())
            .await
            .is_err()
        {
            let _ = state.plugin_manager.reload_all().await;
        }
    }
    if let Some(err) = cleanup_error {
        return Err(bad_request(err));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn list_plugin_accounts(
    State(state): State<ApiState>,
    Path(plugin_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let pid = validate_plugin_id(&plugin_id).map_err(bad_request)?;
    let manifest = state.plugin_manager.read_manifest(&pid);
    let profiles = manifest
        .as_ref()
        .and_then(|m| m.auth.as_ref())
        .map(OAuthSpec::profile_views)
        .unwrap_or_default();
    let multi_account = manifest
        .as_ref()
        .and_then(|m| m.auth.as_ref())
        .map(|a| a.multi_account)
        .unwrap_or(false);
    let accounts = state.oauth.list_plugin_accounts(&pid);
    Ok(Json(json!({
        "plugin_id": pid,
        "multi_account": multi_account,
        "profiles": profiles,
        "accounts": accounts,
    })))
}

#[derive(Debug, Default, Deserialize)]
struct DefaultAccountQuery {
    expected_revision: Option<u64>,
}

async fn set_default_plugin_account(
    State(state): State<ApiState>,
    Path((plugin_id, account_id)): Path<(String, String)>,
    Query(query): Query<DefaultAccountQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    apply_default_account(&state, &plugin_id, &account_id, query.expected_revision).await
}

async fn apply_default_account(
    state: &ApiState,
    plugin_id: &str,
    account_id: &str,
    expected_revision: Option<u64>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let Some(expected_revision) = expected_revision else {
        return Err(bad_request("expected_revision is required".into()));
    };
    let pid = validate_plugin_id(plugin_id).map_err(bad_request)?;
    let aid = validate_account_id(account_id).map_err(bad_request)?;
    if !state
        .oauth
        .list_plugin_accounts(&pid)
        .iter()
        .any(|account| account.account_id == aid)
    {
        return Err(bad_request(format!("Unknown account `{aid}`")));
    }
    // Serialize the default change with plugin writes and bump the revision so
    // stale pages cannot overwrite concurrent changes.
    state
        .plugin_manager
        .patch_plugin(
            &pid,
            crate::runtime::PluginPatch {
                expected_revision: Some(expected_revision),
                ..Default::default()
            },
        )
        .await
        .map_err(|err| {
            if err.contains("revision conflict") {
                (StatusCode::CONFLICT, Json(json!({"error": err})))
            } else {
                bad_request(err)
            }
        })?;
    state
        .oauth
        .set_default_plugin_account(&pid, &aid)
        .map_err(bad_request)?;
    let _ = state.plugin_manager.reload_all().await;
    Ok(Json(json!({
        "ok": true,
        "accounts": state.oauth.list_plugin_accounts(&pid),
    })))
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;

    use std::sync::{Arc, RwLock};

    use crate::network::build_api_router;
    use crate::runtime::{NodeConfig, PluginRegistry};
    use crate::storage::{
        DataPaths, LocalVault, SqliteStore, StoreHandle, VaultUnlockMode,
    };

    fn temp_root(prefix: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("animus-{prefix}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn test_state(root: &std::path::Path) -> ApiState {
        let paths = DataPaths::from_root(root);
        paths.ensure_dirs().unwrap();
        let mut cfg =
            NodeConfig::load_or_create(&root.join("config.json"), root.to_path_buf()).unwrap();
        // The test environment may not allow nesting an OS sandbox inside an
        // already-sandboxed test runner; plugin loading itself is what we cover.
        cfg.bash.sandbox_enabled = false;
        let vault = LocalVault::unlock_or_init(
            &paths.root().join("vault.enc"),
            VaultUnlockMode::HexKey([7u8; 32]),
        )
        .unwrap();
        let db_key = vault.db_key();
        let store = StoreHandle::spawn(
            SqliteStore::open_encrypted(
                &paths.ledger_db,
                db_key,
                Arc::new(RwLock::new(vault)),
            )
            .unwrap(),
        );
        ApiState::new(paths, store, PluginRegistry::new(), cfg)
    }

    fn write_credentials_mcp_plugin(state: &ApiState, plugin_id: &str) {
        let dir = state.plugin_manager.plugins_dir().join(plugin_id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            serde_json::to_string_pretty(&json!({
                "schema_version": 1,
                "id": plugin_id,
                "name": "Demo Credentials Plugin",
                "version": "0.1.0",
                "scope": "node",
                "kind": "mcp",
                "auth": {
                    "kind": "credentials",
                    "provider_label": "DemoXXT",
                    "fields": [
                        { "key": "phone", "label": "Phone", "type": "string", "required": true },
                        { "key": "password", "label": "Password", "type": "secret", "required": true }
                    ],
                    "verify_command": ["python3", "auth_helper.py"]
                },
                "permissions": [
                    { "key": "read", "label": "Read", "default": true },
                    { "key": "download", "label": "Download", "default": false }
                ],
                "tool_permissions": { "ping": "read" },
                "mcp": { "transport": "stdio", "command": ["python3", "-u", "server.py"] }
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.join("auth_helper.py"),
            r#"import json, sys
payload = json.load(sys.stdin)
fields = payload["fields"]
print(json.dumps({
    "ok": True,
    "account_hint": "张三 · 长沙理工大学",
    "secrets": {
        "phone": fields["phone"],
        "password": fields["password"],
        "cookies_json": "COOKIE-SECRET-42"
    },
    "metadata": {"name": "张三", "school": "长沙理工大学"}
}, ensure_ascii=False))
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("server.py"),
            r#"import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    if "id" not in req:
        continue
    method = req.get("method")
    if method == "initialize":
        result = {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": "demo", "version": "0.1"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "ping", "description": "Ping", "inputSchema": {"type": "object"}}]}
    else:
        result = {"content": [{"type": "text", "text": "pong"}]}
    print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": result}), flush=True)
"#,
        )
        .unwrap();
    }

    async fn post_json(app: &Router, uri: &str, body: Value) -> (StatusCode, Vec<u8>) {
        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        (status, bytes.to_vec())
    }

    #[tokio::test]
    async fn mail_oauth_denial_closes_the_selected_flow() {
        let root = temp_root("mail-oauth-denial");
        let state = test_state(&root);
        state.plugin_manager.reload_all().await;
        let app = build_api_router(state.clone());
        for profile in ["qq_oauth", "gmail_oauth", "outlook_oauth", "fastmail_oauth"] {
            let (status, data) = post_json(&app, "/api/v1/oauth/start", json!({
                "owner": {"kind": "plugin_account", "plugin_id": "mail", "account_id": "work"},
                "profile_id": profile, "client_id": "test-client"
            })).await;
            assert_eq!(status, StatusCode::OK);
            let start: Value = serde_json::from_slice(&data).unwrap();
            let url = reqwest::Url::parse(start["authorize_url"].as_str().unwrap()).unwrap();
            let params: BTreeMap<_, _> = url.query_pairs().collect();
            assert_eq!(params["code_challenge_method"], "S256");
            if profile == "qq_oauth" {
                assert_eq!(params["resource"], "https://api.mail.qq.com/mcp");
                assert_eq!(params["scope"], "alias:read mail:read");
            }
            let req = Request::builder()
                .uri(format!("/api/v1/oauth/callback?error=access_denied&state={}", params["state"]))
                .body(Body::empty()).unwrap();
            assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::BAD_REQUEST);
            let result = state.oauth.flow_status(start["flow_id"].as_str().unwrap()).unwrap();
            assert_eq!(json!(result)["status"], "failed");
        }
        assert!(state.oauth.list_plugin_accounts("mail").is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn plugin_remote_login_uses_target_manifest_only() {
        let root = temp_root("remote-mail");
        let state = test_state(&root);
        state.plugin_manager.reload_all().await;
        let mut payload = json!({
            "owner": {"kind":"plugin_account", "plugin_id":"mail", "account_id":"remote"},
            "profile_id":"webhook_only",
            "fields":{"email":"remote@example.org","signing_secret":"test-webhook-secret"}
        });
        let response = remote_plugin_auth(&state, "mac", "POST", "credentials", payload.clone()).await.unwrap();
        assert!(!response.to_string().contains("test-webhook-secret"));
        assert_eq!(state.oauth.list_plugin_accounts("mail").len(), 1);
        let actor = uuid::Uuid::now_v7();
        let mut access = state.plugin_manager.list_plugins().into_iter().find(|p| p.id == "mail")
            .unwrap().access.expect("new email should have no grants");
        assert_eq!(access.accounts[0].local_account_id, "remote");
        assert!(access.accounts[0].account.grants.0.is_empty());
        access.accounts[0].account.grants.0.insert(actor, ["read".to_string()].into());
        state.plugin_manager.patch_plugin("mail", crate::runtime::PluginPatch {
            access: Some(access), enabled: Some(true), ..Default::default()
        }).await.unwrap();
        let visible = state.plugins.invoke("mail.list_accounts", json!({}), Some(actor.to_string())).await.unwrap();
        assert_eq!(visible["accounts"][0]["account_id"], "remote");
        let other = state.plugins.invoke("mail.list_accounts", json!({}), Some(uuid::Uuid::now_v7().to_string())).await.unwrap();
        assert_eq!(other["accounts"], json!([]));
        assert!(state.plugins.invoke("mail.list_folders", json!({"account":"other"}), Some(actor.to_string())).await.is_err());
        assert!(state.plugins.invoke("mail.send_email", json!({"account":"remote"}), Some(actor.to_string())).await.is_err());
        payload["spec"] = json!({});
        assert!(remote_plugin_auth(&state, "mac", "POST", "start", payload).await.is_err());
        assert!(remote_plugin_auth(&state, "mac", "POST", "disconnect",
            json!({"owner":{"kind":"provider","id":"chatgpt"}})).await.is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn bundled_mail_can_connect_before_enabling_without_import() {
        let root = temp_root("bundled-mail");
        let state = test_state(&root);
        state.plugin_manager.reload_all().await;
        let app = build_api_router(state);
        let (status, bytes) = post_json(
            &app,
            "/api/v1/oauth/credentials",
            json!({
                "owner": {"kind": "plugin_account", "plugin_id": "mail", "account_id": "inbox"},
                "profile_id": "webhook_only",
                "fields": {"email": "inbox@example.org", "signing_secret": "test-webhook-secret"}
            }),
        ).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));

        let req = Request::builder().uri("/api/v1/plugins").body(Body::empty()).unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("test-webhook-secret"));
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(body["catalog"].as_array().unwrap().contains(&json!("mail")));
        let mail = body["nodes"][0]["plugins"].as_array().unwrap().iter()
            .find(|p| p["id"] == "mail").unwrap();
        assert_eq!(mail["bundled"], true);
        assert_eq!(mail["enabled"], false);
        assert_eq!(mail["auth_status"]["accounts"][0]["connected"], true);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn routes_oauth_credentials_login_persists_redacted_status_and_reloads_plugin() {
        let root = temp_root("oauth-creds-route");
        let state = test_state(&root);
        write_credentials_mcp_plugin(&state, "demo_creds");
        let app = build_api_router(state.clone());

        let (status, bytes) = post_json(
            &app,
            "/api/v1/oauth/credentials",
            json!({
                "owner": { "kind": "plugin", "id": "demo_creds" },
                "fields": {
                    "phone": "13800000000",
                    "password": "route-secret-pw-42"
                }
            }),
        )
        .await;
        let raw = String::from_utf8_lossy(&bytes).to_string();
        assert_eq!(status, StatusCode::OK, "body: {raw}");
        assert!(
            !raw.contains("route-secret-pw-42"),
            "password leaked: {raw}"
        );
        assert!(!raw.contains("COOKIE-SECRET-42"), "cookies leaked: {raw}");
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["status"]["connected"], true);
        assert_eq!(body["status"]["auth_kind"], "credentials");
        assert_eq!(body["status"]["flow"], "credentials");
        assert_eq!(body["status"]["account_hint"], "张三 · 长沙理工大学");
        assert_eq!(body["status"]["fields"].as_array().unwrap().len(), 2);
        assert!(body["status"].get("secrets").is_none());
        assert!(body["status"].get("access_token").is_none());

        let req = Request::builder()
            .uri("/api/v1/plugins")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
        let raw = String::from_utf8_lossy(&bytes).to_string();
        assert!(
            !raw.contains("route-secret-pw-42"),
            "password leaked: {raw}"
        );
        assert!(!raw.contains("COOKIE-SECRET-42"), "cookies leaked: {raw}");
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let plugin = body["nodes"][0]["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "demo_creds")
            .expect("demo_creds plugin listed");
        assert_eq!(plugin["status"], "loaded", "plugin record: {plugin}");
        assert_eq!(plugin["auth_status"]["connected"], true);
        assert_eq!(plugin["auth_status"]["auth_kind"], "credentials");
        assert_eq!(plugin["auth_status"]["account_hint"], "张三 · 长沙理工大学");
        assert!(plugin["auth_status"].get("secrets").is_none());
        assert!(plugin["settings"].get("password").is_none());

        let (status, bytes) = post_json(
            &app,
            "/api/v1/oauth/credentials",
            json!({
                "owner": { "kind": "plugin", "id": "demo_creds" },
                "fields": { "phone": "13800000000" }
            }),
        )
        .await;
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"].as_str().unwrap_or("").contains("password"),
            "unexpected error body: {body}"
        );

        let (status, _) = post_json(
            &app,
            "/api/v1/oauth/credentials",
            json!({
                "owner": { "kind": "provider", "id": "demo" },
                "fields": {}
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn plugin_remote_login_binds_identity_version_and_flow_device() {
        let root = temp_root("remote-login-bind");
        let state = test_state(&root);
        state.plugin_manager.reload_all().await;
        let revision = state
            .plugin_manager
            .list_plugins()
            .into_iter()
            .find(|p| p.id == "mail")
            .unwrap()
            .revision;
        let mut payload = json!({
            "owner": {"kind":"plugin_account", "plugin_id":"mail", "account_id":"remote"},
            "profile_id":"webhook_only",
            "fields":{"email":"remote@example.org","signing_secret":"webhook-secret"},
            "expected_account":"other@example.org",
            "expected_revision": revision,
        });
        // Wrong identity must fail and store nothing.
        assert!(remote_plugin_auth(&state, "mac", "POST", "credentials", payload.clone())
            .await
            .is_err());
        assert!(state.oauth.list_plugin_accounts("mail").is_empty());
        // Stale plugin revision must fail and store nothing.
        payload["expected_account"] = json!("remote@example.org");
        payload["expected_revision"] = json!(revision + 1);
        assert!(remote_plugin_auth(&state, "mac", "POST", "credentials", payload.clone())
            .await
            .is_err());
        assert!(state.oauth.list_plugin_accounts("mail").is_empty());
        // Matching identity and revision succeeds; a new account has no grants.
        payload["expected_revision"] = json!(revision);
        let response = remote_plugin_auth(&state, "mac", "POST", "credentials", payload)
            .await
            .unwrap();
        let revision = state
            .plugin_manager
            .list_plugins()
            .into_iter()
            .find(|p| p.id == "mail")
            .unwrap()
            .revision;
        assert!(!response.to_string().contains("webhook-secret"));
        assert_eq!(state.oauth.list_plugin_accounts("mail").len(), 1);
        let mail = state
            .plugin_manager
            .list_plugins()
            .into_iter()
            .find(|p| p.id == "mail")
            .unwrap();
        assert!(
            mail.access.as_ref().unwrap().accounts[0]
                .account
                .grants
                .0
                .is_empty(),
            "a new account must start without any grants"
        );

        // The flow is bound to the initiating device and plugin revision.
        let start = remote_plugin_auth(
            &state,
            "mac",
            "POST",
            "start",
            json!({
                "owner": {"kind":"plugin_account", "plugin_id":"mail", "account_id":"second"},
                "profile_id":"gmail_oauth",
                "client_id":"test-client",
                "expected_account":"someone@example.com",
                "expected_revision": revision,
            }),
        )
        .await
        .unwrap();
        let flow_id = start["flow_id"].as_str().unwrap();
        assert!(state.oauth.plugin_flow_on_device(flow_id, "mac"));
        assert!(!state.oauth.plugin_flow_on_device(flow_id, "pc"));
        assert!(
            remote_plugin_auth(&state, "pc", "GET", &format!("flows/{flow_id}"), json!({}))
                .await
                .is_err()
        );
        assert!(
            remote_plugin_auth(
                &state,
                "pc",
                "POST",
                "complete",
                json!({"flow_id": flow_id, "callback_input": "http://127.0.0.1/callback?code=x"}),
            )
            .await
            .is_err()
        );
        assert!(
            remote_plugin_auth(
                &state,
                "mac",
                "POST",
                "start",
                json!({
                    "owner": {"kind":"plugin_account", "plugin_id":"mail", "account_id":"third"},
                    "profile_id":"gmail_oauth",
                    "client_id":"test-client",
                    "expected_revision": revision + 7,
                }),
            )
            .await
            .is_err()
        );
        // Removing the account cancels the pending flow and blocks a late completion.
        remote_plugin_auth(
            &state,
            "mac",
            "POST",
            "disconnect",
            json!({"owner":{"kind":"plugin_account", "plugin_id":"mail", "account_id":"second"}}),
        )
        .await
        .unwrap();
        assert_ne!(
            state.oauth.flow_status(flow_id).unwrap().status,
            crate::runtime::oauth::OAuthFlowStatusKind::Pending
        );
        assert!(
            remote_plugin_auth(
                &state,
                "mac",
                "POST",
                "complete",
                json!({"flow_id": flow_id, "callback_input": "http://127.0.0.1/callback?code=x"}),
            )
            .await
            .is_err()
        );
        remote_plugin_auth(
            &state,
            "mac",
            "POST",
            &format!("flows/{flow_id}/cancel"),
            json!({}),
        )
        .await
        .unwrap();
        let _ = std::fs::remove_dir_all(root);
    }
    #[tokio::test]
    async fn default_account_change_checks_plugin_revision() {
        let root = temp_root("default-rev");
        let state = test_state(&root);
        state.plugin_manager.reload_all().await;
        let owner = |alias: &str| OAuthOwner::PluginAccount {
            plugin_id: "mail".into(),
            account_id: alias.into(),
        };
        let record = |email: &str| OAuthTokenRecord {
            access_token: "t".into(),
            refresh_token: None,
            id_token: None,
            token_type: "Bearer".into(),
            expires_at: None,
            granted_scopes: Vec::new(),
            metadata: [("email".to_string(), email.to_string())].into(),
            secrets: BTreeMap::new(),
            profile_id: None,
            is_default: false,
        };
        state.oauth.store_token(&owner("work"), record("work@example.org")).unwrap();
        state.oauth.store_token(&owner("home"), record("home@example.org")).unwrap();
        state.plugin_manager.reload_all().await;
        let revision = state
            .plugin_manager
            .list_plugins()
            .into_iter()
            .find(|p| p.id == "mail")
            .unwrap()
            .revision;
        let stale = apply_default_account(&state, "mail", "home", Some(revision + 5))
            .await
            .unwrap_err();
        assert_eq!(stale.0, StatusCode::CONFLICT);
        let ok = apply_default_account(&state, "mail", "home", Some(revision))
            .await
            .unwrap();
        assert_eq!(ok.0["ok"], true);
        let next = state
            .plugin_manager
            .list_plugins()
            .into_iter()
            .find(|p| p.id == "mail")
            .unwrap()
            .revision;
        assert_eq!(next, revision + 1);
        let second_stale = apply_default_account(&state, "mail", "work", Some(revision))
            .await
            .unwrap_err();
        assert_eq!(second_stale.0, StatusCode::CONFLICT);
        let _ = std::fs::remove_dir_all(root);
    }

}
