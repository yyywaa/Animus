use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::core::{CoreState, WakeTriggerKind};
use crate::runtime::MAX_WAKE_STDOUT_BYTES;

use super::constant_time_eq;
use super::state::ApiState;

pub fn router() -> Router<ApiState> {
    Router::new().route(
        "/api/v1/webhooks/{character_id}/{rule_id}",
        post(receive_webhook),
    )
}

fn extract_webhook_token(headers: &HeaderMap) -> Option<&str> {
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        && let Some(token) = auth.strip_prefix("Bearer ")
    {
        return Some(token.trim());
    }
    headers
        .get("x-wake-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
}

async fn receive_webhook(
    State(state): State<ApiState>,
    Path((character_id, rule_id_str)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    let rule_id = Uuid::parse_str(&rule_id_str).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid rule_id UUID" })),
        )
    })?;

    let character_uuid = state
        .load_character(&character_id)
        .map_err(|_| (StatusCode::NOT_FOUND, Json(json!({ "error": "wake rule not found" }))))?
        .resolved_uuid();
    let events = state.store.load_events(character_uuid).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to load character state: {e}") })),
        )
    })?;
    let core = CoreState::fold(character_uuid, &events);
    let Some(rule) = core.wake_rules.get(&rule_id) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "wake rule not found" })),
        ));
    };

    if !rule.enabled {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "wake rule is disabled" })),
        ));
    }

    // Peer-equality routing: if the agent pinned this webhook to a specific peer
    // device, only that peer accepts it.
    let this_device = state.config_snapshot().device_id;
    if let Some(target) = &rule.target_device
        && target != &this_device
    {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "wake rule is targeted to a different device" })),
        ));
    }

    let WakeTriggerKind::Webhook { secret_token } = &rule.kind else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "wake rule is not a webhook" })),
        ));
    };

    let provided = extract_webhook_token(&headers).unwrap_or("");
    if provided.is_empty() || !constant_time_eq(provided.as_bytes(), secret_token.as_bytes()) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid webhook token" })),
        ));
    }

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    if !state.try_acquire_wake_cooldown(rule_id, rule.cooldown_secs, now_ms) {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "wake rule is in cooldown" })),
        ));
    }

    let truncated = if body.len() > MAX_WAKE_STDOUT_BYTES {
        &body[..MAX_WAKE_STDOUT_BYTES]
    } else {
        &body[..]
    };
    let payload_text = String::from_utf8_lossy(truncated);
    let trigger_text = format!(
        "[wake:webhook] rule=\"{}\" id={} device={}\nprompt: {}\npayload:\n{}",
        rule.name,
        rule.rule_id,
        this_device,
        rule.prompt,
        if payload_text.trim().is_empty() {
            "(empty)"
        } else {
            payload_text.as_ref()
        }
    );

    state.spawn_external_wake(character_id, trigger_text);

    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "accepted": true,
            "rule_id": rule.rule_id,
            "device_id": this_device,
        })),
    ))
}
