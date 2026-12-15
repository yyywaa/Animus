//! Generic plugin webhook trigger engine, deduplication store, delivery audit log,
//! and unified `WakeTriggerKind::PluginEvent` rule management API.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::core::{
    CoreState, DEFAULT_WAKE_COOLDOWN_SECS, EventEnvelope, EventPayload,
    MAX_WAKE_RULES_PER_CHARACTER, WakeRule, WakeTriggerKind,
};
use crate::runtime::MAX_WAKE_STDOUT_BYTES;

use super::constant_time_eq;
use super::state::ApiState;

pub const MAX_PLUGIN_WEBHOOK_BODY_BYTES: usize = 2 * 1024 * 1024;
const DEDUP_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_DEDUP_ENTRIES: usize = 5_000;
const MAX_DELIVERY_LOG_ENTRIES: usize = 200;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginWebhookEvent {
    pub event_type: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub dedup_key: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub occurred_at_ms: Option<i64>,
    #[serde(default)]
    pub data: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginWebhookResult {
    #[serde(default = "default_true")]
    pub accepted: bool,
    #[serde(default)]
    pub reject_reason: Option<String>,
    #[serde(default)]
    pub http_status: Option<u16>,
    #[serde(default)]
    pub http_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub http_body: Option<Value>,
    #[serde(default)]
    pub events: Vec<PluginWebhookEvent>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookDeliveryMatch {
    pub character_id: String,
    pub rule_id: Uuid,
    pub rule_name: String,
    pub event_type: String,
    pub outcome: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookDeliveryRecord {
    pub delivery_id: Uuid,
    pub received_at_ms: i64,
    pub plugin_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    pub method: String,
    pub is_test: bool,
    pub dry_run: bool,
    pub status: String,
    pub events_count: usize,
    pub matched_rules: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub summaries: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<WebhookDeliveryMatch>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedDedupState {
    entries: HashMap<String, i64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedDeliveries {
    deliveries: VecDeque<WebhookDeliveryRecord>,
}

pub struct PluginWebhookStore {
    dedup_path: PathBuf,
    deliveries_path: PathBuf,
    dedup: Mutex<HashMap<String, i64>>,
    deliveries: Mutex<VecDeque<WebhookDeliveryRecord>>,
}

impl PluginWebhookStore {
    pub fn new(data_root: &Path) -> Self {
        let dedup_path = data_root.join("plugin_webhook_state.json");
        let deliveries_path = data_root.join("plugin_webhook_deliveries.json");
        let dedup = fs::read_to_string(&dedup_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PersistedDedupState>(&raw).ok())
            .map(|s| s.entries)
            .unwrap_or_default();
        let deliveries = fs::read_to_string(&deliveries_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PersistedDeliveries>(&raw).ok())
            .map(|s| s.deliveries)
            .unwrap_or_default();
        Self {
            dedup_path,
            deliveries_path,
            dedup: Mutex::new(dedup),
            deliveries: Mutex::new(deliveries),
        }
    }

    /// Returns `true` if the `(character_id, rule_id, dedup_key)` has NOT been seen within TTL,
    /// recording it atomically; returns `false` if duplicate.
    pub fn check_and_record_dedup(
        &self,
        character_id: &str,
        rule_id: Uuid,
        dedup_key: &str,
        now_ms: i64,
    ) -> bool {
        let trimmed = dedup_key.trim();
        if trimmed.is_empty() {
            return true;
        }
        let key = format!("{character_id}:{rule_id}:{trimmed}");
        let mut guard = self.dedup.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, ts| now_ms.saturating_sub(*ts) < DEDUP_TTL_MS);
        if guard.contains_key(&key) {
            return false;
        }
        if guard.len() >= MAX_DEDUP_ENTRIES {
            let mut by_age: Vec<(String, i64)> =
                guard.iter().map(|(k, v)| (k.clone(), *v)).collect();
            by_age.sort_by_key(|(_, ts)| *ts);
            let remove_count = guard.len() - MAX_DEDUP_ENTRIES + 1;
            for (old_k, _) in by_age.into_iter().take(remove_count) {
                guard.remove(&old_k);
            }
        }
        guard.insert(key, now_ms);
        let snapshot = PersistedDedupState {
            entries: guard.clone(),
        };
        drop(guard);
        let _ = write_json_0600(&self.dedup_path, &snapshot);
        true
    }

    pub fn record_delivery(&self, rec: WebhookDeliveryRecord) {
        let mut guard = self.deliveries.lock().unwrap_or_else(|e| e.into_inner());
        guard.push_front(rec);
        while guard.len() > MAX_DELIVERY_LOG_ENTRIES {
            guard.pop_back();
        }
        let snapshot = PersistedDeliveries {
            deliveries: guard.clone(),
        };
        drop(guard);
        let _ = write_json_0600(&self.deliveries_path, &snapshot);
    }

    pub fn list_deliveries(&self, plugin_id: &str, limit: usize) -> Vec<WebhookDeliveryRecord> {
        let guard = self.deliveries.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .filter(|d| d.plugin_id == plugin_id)
            .take(limit.clamp(1, MAX_DELIVERY_LOG_ENTRIES))
            .cloned()
            .collect()
    }
}

fn write_json_0600<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir failed: {e}"))?;
    }
    let tmp = path.with_extension(format!("tmp.{}", Uuid::new_v4().simple()));
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| format!("serialize failed: {e}"))?;
    fs::write(&tmp, &bytes).map_err(|e| format!("write temp file failed: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path).map_err(|e| format!("rename temp file failed: {e}"))?;
    Ok(())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn is_valid_channel(channel: &str) -> bool {
    !channel.is_empty()
        && channel.len() <= 64
        && channel
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !channel.contains("..")
}

fn sanitize_headers_for_log(headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in headers {
        let lk = k.to_ascii_lowercase();
        if lk.contains("secret")
            || lk.contains("token")
            || lk.contains("auth")
            || lk.contains("signature")
            || lk == "cookie"
            || lk == "set-cookie"
            || lk == "x-api-key"
        {
            out.insert(lk, "[redacted]".to_string());
        } else {
            let truncated: String = v.chars().take(256).collect();
            out.insert(lk, truncated);
        }
    }
    out
}

fn collect_headers(headers: &HeaderMap) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (name, value) in headers {
        let key = name.as_str().to_ascii_lowercase();
        if matches!(
            key.as_str(),
            "connection" | "keep-alive" | "transfer-encoding" | "upgrade" | "proxy-connection"
        ) {
            continue;
        }
        if let Ok(s) = value.to_str() {
            out.insert(key, s.to_string());
        }
    }
    out
}

/// Simple case-insensitive glob matcher supporting `*` and `?`.
pub fn glob_match_ci(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn value_matches_pattern(val: &Value, pattern: &str) -> bool {
    let is_glob = pattern.contains('*') || pattern.contains('?');
    let matches_str = |s: &str| {
        if is_glob {
            glob_match_ci(pattern, s)
        } else {
            s.to_ascii_lowercase()
                .contains(&pattern.to_ascii_lowercase())
        }
    };
    match val {
        Value::String(s) => matches_str(s),
        Value::Number(n) => matches_str(&n.to_string()),
        Value::Bool(b) => matches_str(if *b { "true" } else { "false" }),
        Value::Array(arr) => arr.iter().any(|item| value_matches_pattern(item, pattern)),
        Value::Null | Value::Object(_) => false,
    }
}

fn lookup_dot_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = root;
    for seg in path.split('.') {
        cur = cur.get(seg)?;
    }
    Some(cur)
}

/// Pure event matcher for `WakeTriggerKind::PluginEvent`.
pub fn match_plugin_event(
    rule: &WakeRule,
    plugin_id: &str,
    channel: Option<&str>,
    event: &PluginWebhookEvent,
) -> bool {
    if !rule.enabled {
        return false;
    }
    let WakeTriggerKind::PluginEvent {
        plugin_id: rule_plugin,
        event_type,
        source,
        channel: rule_channel,
        filters,
    } = &rule.kind
    else {
        return false;
    };
    if rule_plugin != plugin_id {
        return false;
    }
    if let Some(et) = event_type
        && !et.is_empty()
        && !glob_match_ci(et, &event.event_type)
    {
        return false;
    }
    if let Some(src) = source
        && !src.is_empty()
        && !glob_match_ci(src, &event.source)
    {
        return false;
    }
    if let Some(ch) = rule_channel
        && !ch.is_empty()
    {
        let Some(actual) = channel else {
            return false;
        };
        if !glob_match_ci(ch, actual) {
            return false;
        }
    }
    for (path, pattern) in filters {
        let Some(val) = lookup_dot_path(&event.data, path) else {
            return false;
        };
        if !value_matches_pattern(val, pattern) {
            return false;
        }
    }
    true
}

/// Public inbound plugin webhook routes mounted outside `guard_local_api`.
pub fn public_router() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/plugins/{plugin_id}/webhook",
            post(handle_public_webhook_root).get(handle_public_webhook_root),
        )
        .route(
            "/api/v1/plugins/{plugin_id}/webhook/{channel}",
            post(handle_public_webhook_channel).get(handle_public_webhook_channel),
        )
}

/// Local-API-guarded management, delivery audit, and test routes for plugin webhooks.
pub fn guarded_router() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/plugins/{plugin_id}/webhooks/rules",
            get(list_plugin_webhook_rules).post(create_plugin_webhook_rule),
        )
        .route(
            "/api/v1/plugins/{plugin_id}/webhooks/rules/{character_id}/{rule_id}",
            patch(patch_plugin_webhook_rule).delete(delete_plugin_webhook_rule),
        )
        .route(
            "/api/v1/plugins/{plugin_id}/webhooks/deliveries",
            get(list_plugin_webhook_deliveries),
        )
        .route(
            "/api/v1/plugins/{plugin_id}/webhooks/test",
            post(test_plugin_webhook),
        )
}

async fn handle_public_webhook_root(
    State(state): State<ApiState>,
    method: Method,
    AxumPath(plugin_id): AxumPath<String>,
    Query(query): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    handle_public_webhook(state, method, plugin_id, None, query, headers, body).await
}

async fn handle_public_webhook_channel(
    State(state): State<ApiState>,
    method: Method,
    AxumPath((plugin_id, channel)): AxumPath<(String, String)>,
    Query(query): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    handle_public_webhook(state, method, plugin_id, Some(channel), query, headers, body).await
}

async fn handle_public_webhook(
    state: ApiState,
    method: Method,
    plugin_id: String,
    channel: Option<String>,
    query: BTreeMap<String, String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !state
        .plugin_manager
        .is_permission_enabled(&plugin_id, "webhook")
    {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Plugin webhook is not enabled" })),
        )
            .into_response();
    }

    if let Some(ch) = channel.as_deref()
        && !is_valid_channel(ch)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid webhook channel segment" })),
        )
            .into_response();
    }

    if body.len() > MAX_PLUGIN_WEBHOOK_BODY_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "Webhook payload exceeds 2 MiB limit" })),
        )
            .into_response();
    }

    let hdr_map = collect_headers(&headers);
    let auth_mode = state.plugin_manager.webhook_auth_mode_for(&plugin_id);
    if auth_mode != "plugin" {
        let Some(expected_secret) = state
            .plugin_manager
            .plugin_setting_str(&plugin_id, "webhook_secret")
        else {
            state.plugin_webhooks.record_delivery(WebhookDeliveryRecord {
                delivery_id: Uuid::now_v7(),
                received_at_ms: now_ms(),
                plugin_id: plugin_id.clone(),
                channel: channel.clone(),
                method: method.as_str().to_string(),
                is_test: false,
                dry_run: false,
                status: "rejected".to_string(),
                events_count: 0,
                matched_rules: 0,
                summaries: vec![],
                matches: vec![],
                headers: sanitize_headers_for_log(&hdr_map),
                error: Some("webhook_secret is not configured (fail-closed)".to_string()),
            });
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "Webhook secret is not configured" })),
            )
                .into_response();
        };
        let provided = hdr_map
            .get("x-animus-webhook-secret")
            .map(String::as_str)
            .unwrap_or("");
        if !constant_time_eq(expected_secret.as_bytes(), provided.as_bytes()) {
            state.plugin_webhooks.record_delivery(WebhookDeliveryRecord {
                delivery_id: Uuid::now_v7(),
                received_at_ms: now_ms(),
                plugin_id: plugin_id.clone(),
                channel: channel.clone(),
                method: method.as_str().to_string(),
                is_test: false,
                dry_run: false,
                status: "rejected".to_string(),
                events_count: 0,
                matched_rules: 0,
                summaries: vec![],
                matches: vec![],
                headers: sanitize_headers_for_log(&hdr_map),
                error: Some("Invalid webhook secret".to_string()),
            });
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "Invalid webhook secret" })),
            )
                .into_response();
        }
    }

    let raw_utf8 = std::str::from_utf8(&body).ok().map(ToString::to_string);
    let json_body = raw_utf8
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let raw_base64 = BASE64_STD.encode(&body);

    match execute_plugin_webhook(
        &state,
        &plugin_id,
        channel.as_deref(),
        method.as_str(),
        hdr_map,
        query,
        raw_utf8,
        raw_base64,
        json_body,
        false,
        false,
    )
    .await
    {
        Ok((parsed, _delivery)) => build_http_response(parsed),
        Err((status, msg)) => (status, Json(json!({ "error": msg }))).into_response(),
    }
}

fn build_http_response(parsed: PluginWebhookResult) -> Response {
    let default_status = if !parsed.accepted {
        StatusCode::UNAUTHORIZED
    } else if parsed.events.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    let status = parsed
        .http_status
        .and_then(|code| StatusCode::from_u16(code).ok())
        .unwrap_or(default_status);

    let body_val = parsed.http_body.unwrap_or_else(|| {
        if parsed.accepted {
            json!({ "ok": true, "events": parsed.events.len() })
        } else {
            json!({
                "ok": false,
                "error": parsed.reject_reason.unwrap_or_else(|| "Webhook rejected".to_string()),
            })
        }
    });

    let mut resp = if let Value::String(s) = body_val {
        (status, s).into_response()
    } else {
        (status, Json(body_val)).into_response()
    };

    for (k, v) in parsed.http_headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            resp.headers_mut().insert(name, val);
        }
    }
    resp
}

fn unwrap_mcp_tool_json(raw: Value) -> Value {
    if let Some(content) = raw.get("content").and_then(Value::as_array) {
        for item in content {
            if item.get("type").and_then(Value::as_str) == Some("text")
                && let Some(txt) = item.get("text").and_then(Value::as_str)
                && let Ok(parsed) = serde_json::from_str::<Value>(txt)
            {
                return parsed;
            }
        }
    }
    raw
}

fn parse_webhook_result(raw: Value) -> PluginWebhookResult {
    let unwrapped = unwrap_mcp_tool_json(raw);
    if unwrapped.get("events").is_some() || unwrapped.get("accepted").is_some() {
        if let Ok(parsed) = serde_json::from_value::<PluginWebhookResult>(unwrapped.clone()) {
            return parsed;
        }
    }
    PluginWebhookResult {
        accepted: true,
        reject_reason: None,
        http_status: Some(200),
        http_headers: BTreeMap::new(),
        http_body: Some(json!({ "ok": true, "result": unwrapped })),
        events: vec![],
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_plugin_webhook(
    state: &ApiState,
    plugin_id: &str,
    channel: Option<&str>,
    method: &str,
    headers: BTreeMap<String, String>,
    query: BTreeMap<String, String>,
    raw_body_utf8: Option<String>,
    raw_body_base64: String,
    json_body: Option<Value>,
    is_test: bool,
    dry_run: bool,
) -> Result<(PluginWebhookResult, WebhookDeliveryRecord), (StatusCode, String)> {
    let plugin_scope = state.plugin_manager.character_scope_for(plugin_id);
    let auth_mode = state.plugin_manager.webhook_auth_mode_for(plugin_id);
    let tool_name = format!("{plugin_id}.handle_webhook");
    let mut args = json!({
        "method": method,
        "channel": channel,
        "is_test": is_test,
        "headers": headers,
        "query": query,
        "raw_body_utf8": raw_body_utf8,
        "raw_body_base64": raw_body_base64,
        "json_body": json_body,
    });
    if auth_mode != "plugin"
        && let Some(Value::Object(src_obj)) = json_body.as_ref()
        && let Some(dst_obj) = args.as_object_mut()
    {
        for (k, v) in src_obj {
            dst_obj.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }

    let invoked = state
        .plugins
        .invoke(&tool_name, args, plugin_scope.clone())
        .await;

    let raw_result = match invoked {
        Ok(v) => v,
        Err(err) => {
            let rec = WebhookDeliveryRecord {
                delivery_id: Uuid::now_v7(),
                received_at_ms: now_ms(),
                plugin_id: plugin_id.to_string(),
                channel: channel.map(ToString::to_string),
                method: method.to_string(),
                is_test,
                dry_run,
                status: "error".to_string(),
                events_count: 0,
                matched_rules: 0,
                summaries: vec![],
                matches: vec![],
                headers: sanitize_headers_for_log(&headers),
                error: Some(err.clone()),
            };
            state.plugin_webhooks.record_delivery(rec);
            return Err((StatusCode::BAD_REQUEST, err));
        }
    };

    let parsed = parse_webhook_result(raw_result);
    let ts_ms = now_ms();

    if !parsed.accepted {
        let rec = WebhookDeliveryRecord {
            delivery_id: Uuid::now_v7(),
            received_at_ms: ts_ms,
            plugin_id: plugin_id.to_string(),
            channel: channel.map(ToString::to_string),
            method: method.to_string(),
            is_test,
            dry_run,
            status: "rejected".to_string(),
            events_count: 0,
            matched_rules: 0,
            summaries: vec![],
            matches: vec![],
            headers: sanitize_headers_for_log(&headers),
            error: parsed.reject_reason.clone(),
        };
        state.plugin_webhooks.record_delivery(rec.clone());
        return Ok((parsed, rec));
    }

    if parsed.events.is_empty() {
        let rec = WebhookDeliveryRecord {
            delivery_id: Uuid::now_v7(),
            received_at_ms: ts_ms,
            plugin_id: plugin_id.to_string(),
            channel: channel.map(ToString::to_string),
            method: method.to_string(),
            is_test,
            dry_run,
            status: "ignored".to_string(),
            events_count: 0,
            matched_rules: 0,
            summaries: vec![],
            matches: vec![],
            headers: sanitize_headers_for_log(&headers),
            error: None,
        };
        state.plugin_webhooks.record_delivery(rec.clone());
        return Ok((parsed, rec));
    }

    let this_device = state.config_snapshot().device_id;
    let chars = state.list_characters().unwrap_or_default();
    let mut matches_out = Vec::new();
    let mut dispatched_count = 0usize;
    let mut deduped_count = 0usize;
    let mut cooled_count = 0usize;

    for ch in chars {
        if let Some(scoped) = plugin_scope.as_deref()
            && ch.character_id != scoped
            && ch.scope_key() != scoped
        {
            continue;
        }
        let Ok(events_stream) = state.store.load_events(ch.resolved_uuid()).await else {
            continue;
        };
        let core = CoreState::fold(ch.resolved_uuid(), &events_stream);
        for rule in core.wake_rules.values() {
            if let Some(target) = &rule.target_device
                && target != &this_device
            {
                continue;
            }
            for ev in &parsed.events {
                if !match_plugin_event(rule, plugin_id, channel, ev) {
                    continue;
                }
                if dry_run {
                    matches_out.push(WebhookDeliveryMatch {
                        character_id: ch.character_id.clone(),
                        rule_id: rule.rule_id,
                        rule_name: rule.name.clone(),
                        event_type: ev.event_type.clone(),
                        outcome: "would_dispatch".to_string(),
                    });
                    continue;
                }
                if !state.plugin_webhooks.check_and_record_dedup(
                    &ch.character_id,
                    rule.rule_id,
                    &ev.dedup_key,
                    ts_ms,
                ) {
                    deduped_count += 1;
                    matches_out.push(WebhookDeliveryMatch {
                        character_id: ch.character_id.clone(),
                        rule_id: rule.rule_id,
                        rule_name: rule.name.clone(),
                        event_type: ev.event_type.clone(),
                        outcome: "deduped".to_string(),
                    });
                    continue;
                }
                if !state.try_acquire_wake_cooldown(rule.rule_id, rule.cooldown_secs, ts_ms) {
                    cooled_count += 1;
                    matches_out.push(WebhookDeliveryMatch {
                        character_id: ch.character_id.clone(),
                        rule_id: rule.rule_id,
                        rule_name: rule.name.clone(),
                        event_type: ev.event_type.clone(),
                        outcome: "cooled_down".to_string(),
                    });
                    continue;
                }

                let mut data_str =
                    serde_json::to_string_pretty(&ev.data).unwrap_or_else(|_| "{}".to_string());
                if data_str.len() > MAX_WAKE_STDOUT_BYTES {
                    data_str.truncate(MAX_WAKE_STDOUT_BYTES);
                }
                let trigger_text = format!(
                    "[wake:plugin_event] plugin=\"{}\" event=\"{}\" source=\"{}\" rule=\"{}\" id={} device={}\nprompt: {}\nsummary: {}\ndata:\n{}",
                    plugin_id,
                    ev.event_type,
                    ev.source,
                    rule.name,
                    rule.rule_id,
                    this_device,
                    rule.prompt,
                    ev.summary,
                    data_str
                );
                state.spawn_external_wake(ch.character_id.clone(), trigger_text);
                dispatched_count += 1;
                matches_out.push(WebhookDeliveryMatch {
                    character_id: ch.character_id.clone(),
                    rule_id: rule.rule_id,
                    rule_name: rule.name.clone(),
                    event_type: ev.event_type.clone(),
                    outcome: "dispatched".to_string(),
                });
            }
        }
    }

    let status = if dry_run {
        "dry_run"
    } else if dispatched_count > 0 {
        "dispatched"
    } else if deduped_count > 0 {
        "deduped"
    } else if cooled_count > 0 {
        "cooled_down"
    } else {
        "ignored"
    };

    let summaries: Vec<String> = parsed
        .events
        .iter()
        .map(|e| {
            if e.summary.is_empty() {
                format!("{} ({})", e.event_type, e.source)
            } else {
                e.summary.clone()
            }
        })
        .collect();

    let rec = WebhookDeliveryRecord {
        delivery_id: Uuid::now_v7(),
        received_at_ms: ts_ms,
        plugin_id: plugin_id.to_string(),
        channel: channel.map(ToString::to_string),
        method: method.to_string(),
        is_test,
        dry_run,
        status: status.to_string(),
        events_count: parsed.events.len(),
        matched_rules: matches_out.len(),
        summaries,
        matches: matches_out,
        headers: sanitize_headers_for_log(&headers),
        error: None,
    };
    if !dry_run {
        state.plugin_webhooks.record_delivery(rec.clone());
    }
    Ok((parsed, rec))
}

async fn list_plugin_webhook_rules(
    State(state): State<ApiState>,
    AxumPath(plugin_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let plugin_scope = state.plugin_manager.character_scope_for(&plugin_id);
    let chars = state.list_characters().map_err(internal_err)?;
    let mut rules_out = Vec::new();
    for ch in chars {
        if let Some(scoped) = plugin_scope.as_deref()
            && ch.character_id != scoped
            && ch.scope_key() != scoped
        {
            continue;
        }
        let events = state
            .store
            .load_events(ch.resolved_uuid())
            .await
            .map_err(|e| internal_err(e.to_string()))?;
        let core = CoreState::fold(ch.resolved_uuid(), &events);
        for rule in core.wake_rules.values() {
            if let WakeTriggerKind::PluginEvent {
                plugin_id: ref pid, ..
            } = rule.kind
                && pid == &plugin_id
            {
                rules_out.push(json!({
                    "character_id": ch.character_id,
                    "character_name": ch.display_name,
                    "rule": rule,
                }));
            }
        }
    }
    Ok(Json(json!({
        "plugin_id": plugin_id,
        "character_scope": plugin_scope,
        "rules": rules_out,
    })))
}

#[derive(Debug, Deserialize)]
struct CreatePluginWebhookRuleReq {
    character_id: String,
    name: String,
    prompt: String,
    #[serde(default)]
    event_type: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    filters: BTreeMap<String, String>,
    #[serde(default)]
    target_device: Option<String>,
    #[serde(default)]
    cooldown_secs: Option<u64>,
    #[serde(default = "default_true")]
    enabled: bool,
}

async fn create_plugin_webhook_rule(
    State(state): State<ApiState>,
    AxumPath(plugin_id): AxumPath<String>,
    Json(req): Json<CreatePluginWebhookRuleReq>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    let ch = state
        .load_character(&req.character_id)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "error": e }))))?;
    if let Some(scoped) = state.plugin_manager.character_scope_for(&plugin_id)
        && ch.character_id != scoped
        && ch.scope_key() != scoped
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": format!("Plugin `{plugin_id}` is scoped to character `{scoped}`")
            })),
        ));
    }

    let char_uuid = ch.resolved_uuid();
    let events = state
        .store
        .load_events(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let core = CoreState::fold(char_uuid, &events);
    if core.wake_rules.len() >= MAX_WAKE_RULES_PER_CHARACTER {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!("wake rule limit reached ({MAX_WAKE_RULES_PER_CHARACTER})")
            })),
        ));
    }

    let clean_opt = |v: Option<String>| -> Option<String> {
        v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    };
    let rule = WakeRule {
        rule_id: Uuid::now_v7(),
        name: req.name.trim().to_string(),
        prompt: req.prompt.trim().to_string(),
        kind: WakeTriggerKind::PluginEvent {
            plugin_id: plugin_id.clone(),
            event_type: clean_opt(req.event_type),
            source: clean_opt(req.source),
            channel: clean_opt(req.channel),
            filters: req
                .filters
                .into_iter()
                .filter(|(k, v)| !k.trim().is_empty() && !v.trim().is_empty())
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                .collect(),
        },
        target_device: clean_opt(req.target_device),
        cooldown_secs: req.cooldown_secs.unwrap_or(DEFAULT_WAKE_COOLDOWN_SECS),
        enabled: req.enabled,
    };

    let device_id = state.config_snapshot().device_id;
    let envelope = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        now_ms(),
        device_id,
        EventPayload::WakeRuleUpserted { rule: rule.clone() },
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() }))))?;

    state
        .store
        .append_local(envelope)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    state.coordinator.notify_priority_change();

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "character_id": ch.character_id,
            "character_name": ch.display_name,
            "rule": rule,
        })),
    ))
}

#[derive(Debug, Deserialize)]
struct PatchPluginWebhookRuleReq {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    event_type: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    filters: Option<BTreeMap<String, String>>,
    #[serde(default)]
    cooldown_secs: Option<u64>,
}

async fn patch_plugin_webhook_rule(
    State(state): State<ApiState>,
    AxumPath((plugin_id, character_id, rule_id_str)): AxumPath<(String, String, String)>,
    Json(req): Json<PatchPluginWebhookRuleReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let rule_id = Uuid::parse_str(&rule_id_str)
        .map_err(|_| (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid rule_id" }))))?;
    let ch = state
        .load_character(&character_id)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "error": e }))))?;
    let char_uuid = ch.resolved_uuid();
    let events = state
        .store
        .load_events(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let core = CoreState::fold(char_uuid, &events);
    let mut rule = core
        .wake_rules
        .get(&rule_id)
        .cloned()
        .ok_or_else(|| (StatusCode::NOT_FOUND, Json(json!({ "error": "rule not found" }))))?;

    let WakeTriggerKind::PluginEvent {
        plugin_id: ref pid,
        ref mut event_type,
        ref mut source,
        ref mut channel,
        ref mut filters,
    } = rule.kind
    else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "rule is not a plugin_event" })),
        ));
    };
    if pid != &plugin_id {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "rule does not belong to this plugin" })),
        ));
    }

    if let Some(en) = req.enabled {
        rule.enabled = en;
    }
    if let Some(n) = req.name {
        rule.name = n.trim().to_string();
    }
    if let Some(p) = req.prompt {
        rule.prompt = p.trim().to_string();
    }
    if let Some(et) = req.event_type {
        *event_type = (!et.trim().is_empty()).then(|| et.trim().to_string());
    }
    if let Some(src) = req.source {
        *source = (!src.trim().is_empty()).then(|| src.trim().to_string());
    }
    if let Some(ch_val) = req.channel {
        *channel = (!ch_val.trim().is_empty()).then(|| ch_val.trim().to_string());
    }
    if let Some(f) = req.filters {
        *filters = f;
    }
    if let Some(cd) = req.cooldown_secs {
        rule.cooldown_secs = cd;
    }

    let device_id = state.config_snapshot().device_id;
    let envelope = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        now_ms(),
        device_id,
        EventPayload::WakeRuleUpserted { rule: rule.clone() },
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() }))))?;
    state
        .store
        .append_local(envelope)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    state.coordinator.notify_priority_change();

    Ok(Json(json!({
        "character_id": ch.character_id,
        "rule": rule,
    })))
}

async fn delete_plugin_webhook_rule(
    State(state): State<ApiState>,
    AxumPath((plugin_id, character_id, rule_id_str)): AxumPath<(String, String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let rule_id = Uuid::parse_str(&rule_id_str)
        .map_err(|_| (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid rule_id" }))))?;
    let ch = state
        .load_character(&character_id)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "error": e }))))?;
    let char_uuid = ch.resolved_uuid();
    let events = state
        .store
        .load_events(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let core = CoreState::fold(char_uuid, &events);
    let Some(rule) = core.wake_rules.get(&rule_id) else {
        return Err((StatusCode::NOT_FOUND, Json(json!({ "error": "rule not found" }))));
    };
    if !matches!(
        &rule.kind,
        WakeTriggerKind::PluginEvent { plugin_id: pid, .. } if pid == &plugin_id
    ) {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "rule does not belong to this plugin" })),
        ));
    }

    let device_id = state.config_snapshot().device_id;
    let envelope = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        now_ms(),
        device_id,
        EventPayload::WakeRuleDeleted { rule_id },
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() }))))?;
    state
        .store
        .append_local(envelope)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    state.coordinator.notify_priority_change();

    Ok(Json(json!({ "deleted": true, "rule_id": rule_id })))
}

#[derive(Debug, Deserialize)]
struct ListDeliveriesQuery {
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_plugin_webhook_deliveries(
    State(state): State<ApiState>,
    AxumPath(plugin_id): AxumPath<String>,
    Query(query): Query<ListDeliveriesQuery>,
) -> Json<Value> {
    let limit = query.limit.unwrap_or(50);
    let deliveries = state.plugin_webhooks.list_deliveries(&plugin_id, limit);
    Json(json!({
        "plugin_id": plugin_id,
        "deliveries": deliveries,
    }))
}

#[derive(Debug, Deserialize)]
struct TestPluginWebhookReq {
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    payload: Value,
    #[serde(default)]
    raw_body: Option<String>,
    #[serde(default = "default_true")]
    dry_run: bool,
}

async fn test_plugin_webhook(
    State(state): State<ApiState>,
    AxumPath(plugin_id): AxumPath<String>,
    Json(req): Json<TestPluginWebhookReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !state
        .plugin_manager
        .is_permission_enabled(&plugin_id, "webhook")
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Enable the `webhook` permission on this plugin before testing" })),
        ));
    }
    if let Some(ch) = req.channel.as_deref()
        && !ch.trim().is_empty()
        && !is_valid_channel(ch.trim())
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid channel segment" })),
        ));
    }

    let mut hdrs = BTreeMap::new();
    for (k, v) in req.headers {
        hdrs.insert(k.to_ascii_lowercase(), v);
    }
    let (raw_utf8, json_body) = if let Some(raw) = req.raw_body {
        let parsed = serde_json::from_str::<Value>(&raw).ok();
        (raw, parsed)
    } else {
        let raw = serde_json::to_string(&req.payload).unwrap_or_else(|_| "{}".to_string());
        (raw, Some(req.payload))
    };
    let raw_b64 = BASE64_STD.encode(raw_utf8.as_bytes());
    let channel = req
        .channel
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let (parsed, delivery) = execute_plugin_webhook(
        &state,
        &plugin_id,
        channel.as_deref(),
        "POST",
        hdrs,
        BTreeMap::new(),
        Some(raw_utf8),
        raw_b64,
        json_body,
        true,
        req.dry_run,
    )
    .await
    .map_err(|(code, msg)| (code, Json(json!({ "error": msg }))))?;

    Ok(Json(json!({
        "ok": parsed.accepted,
        "dry_run": req.dry_run,
        "parsed": parsed,
        "delivery": delivery,
    })))
}

fn internal_err(msg: String) -> (StatusCode, Json<Value>) {
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": msg })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_plugin_event_checks_glob_and_dot_path_filters() {
        let mut filters = BTreeMap::new();
        filters.insert("subject".into(), "*DFT*".into());
        filters.insert("from".into(), "lab.edu".into());
        filters.insert("meta.priority".into(), "high".into());
        let rule = WakeRule {
            rule_id: Uuid::now_v7(),
            name: "DFT alert".into(),
            prompt: "Summarize".into(),
            kind: WakeTriggerKind::PluginEvent {
                plugin_id: "mail".into(),
                event_type: Some("mail.*".into()),
                source: Some("work".into()),
                channel: Some("lab".into()),
                filters,
            },
            target_device: None,
            cooldown_secs: 60,
            enabled: true,
        };
        let ev = PluginWebhookEvent {
            event_type: "mail.received".into(),
            source: "work".into(),
            dedup_key: "<id-1@lab.edu>".into(),
            summary: "DFT result".into(),
            occurred_at_ms: None,
            data: json!({
                "subject": "Re: dft barrier check",
                "from": "Prof <alice@lab.edu>",
                "meta": { "priority": "HIGH" }
            }),
        };
        assert!(match_plugin_event(&rule, "mail", Some("lab"), &ev));
        assert!(!match_plugin_event(&rule, "mail", Some("other"), &ev));
        assert!(!match_plugin_event(&rule, "github", Some("lab"), &ev));
    }

    #[test]
    fn dedup_store_blocks_duplicates_and_redacts_sensitive_headers() {
        let dir = std::env::temp_dir().join(format!("animus-wh-store-{}", Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        let store = PluginWebhookStore::new(&dir);
        let rule_id = Uuid::now_v7();
        let now = 1_700_000_000_000i64;
        assert!(store.check_and_record_dedup("c1", rule_id, "msg-1", now));
        assert!(!store.check_and_record_dedup("c1", rule_id, "msg-1", now + 1000));
        assert!(store.check_and_record_dedup("c1", rule_id, "msg-2", now + 1000));

        // Reload from disk verifies persistence.
        let reloaded = PluginWebhookStore::new(&dir);
        assert!(!reloaded.check_and_record_dedup("c1", rule_id, "msg-1", now + 2000));

        let mut hdrs = BTreeMap::new();
        hdrs.insert("authorization".into(), "Bearer super-secret".into());
        hdrs.insert("x-animus-webhook-secret".into(), "s3cr3t".into());
        hdrs.insert("svix-signature".into(), "v1,abc".into());
        hdrs.insert("content-type".into(), "application/json".into());
        let safe = sanitize_headers_for_log(&hdrs);
        assert_eq!(safe.get("authorization").map(String::as_str), Some("[redacted]"));
        assert_eq!(
            safe.get("x-animus-webhook-secret").map(String::as_str),
            Some("[redacted]")
        );
        assert_eq!(
            safe.get("svix-signature").map(String::as_str),
            Some("[redacted]")
        );
        assert_eq!(
            safe.get("content-type").map(String::as_str),
            Some("application/json")
        );
    }

    #[test]
    fn channel_validation_blocks_traversal() {
        assert!(is_valid_channel("work"));
        assert!(is_valid_channel("gmail-main_1.0"));
        assert!(!is_valid_channel(""));
        assert!(!is_valid_channel("../etc"));
        assert!(!is_valid_channel("a/b"));
    }
}
