use std::convert::Infallible;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::Stream;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::core::{
    CompactReference, CompactTrigger, CoreState, EventEnvelope, EventPayload, MemorySlot,
    MemoryUpdateSource,
};
use crate::runtime::{CharacterConfig, DreamingEngine, RuntimeStreamEvent};

use super::state::ApiState;

pub fn router() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/characters",
            get(list_characters).post(upsert_character),
        )
        .route(
            "/api/v1/characters/{id}",
            get(get_character)
                .patch(patch_character)
                .delete(delete_character),
        )
        .route("/api/v1/characters/{id}/memory", get(get_memory))
        .route(
            "/api/v1/characters/{id}/memory/{layer}",
            put(put_memory_layer),
        )
        .route("/api/v1/characters/{id}/experiences", get(list_experiences))
        .route(
            "/api/v1/characters/{id}/experiences/{exp_id}/stream",
            get(get_experience_stream),
        )
        .route("/api/v1/characters/{id}/active-stream", get(get_active_stream))
        .route("/api/v1/characters/{id}/revoke", post(revoke_events))
        .route("/api/v1/characters/{id}/dream", post(trigger_dream))
        .route("/api/v1/characters/{id}/compact", post(trigger_compact))
        .route("/api/v1/characters/{id}/messages", post(send_message))
        .route(
            "/api/v1/characters/{id}/messages/stream",
            post(send_message_stream),
        )
}

async fn list_characters(
    State(state): State<ApiState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let chars = state.list_characters().map_err(internal_err)?;
    Ok(Json(json!({ "characters": chars })))
}

async fn upsert_character(
    State(state): State<ApiState>,
    Json(cfg): Json<CharacterConfig>,
) -> Result<Json<CharacterConfig>, (StatusCode, Json<Value>)> {
    if let Err(err) = CharacterConfig::validate_id(&cfg.character_id) {
        return Err(bad_request(&err));
    }
    state.save_character(&cfg).map_err(internal_err)?;
    state.evict_runtime(&cfg.character_id);
    Ok(Json(cfg))
}

async fn get_character(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<CharacterConfig>, (StatusCode, Json<Value>)> {
    if let Err(err) = CharacterConfig::validate_id(&id) {
        return Err(bad_request(&err));
    }
    state.load_character(&id).map(Json).map_err(not_found)
}

#[derive(Debug, Deserialize)]
struct CharacterPatch {
    display_name: Option<String>,
    base_instructions: Option<String>,
    model: Option<String>,
    max_steps: Option<usize>,
    max_recent_experiences: Option<usize>,
}

async fn patch_character(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(patch): Json<CharacterPatch>,
) -> Result<Json<CharacterConfig>, (StatusCode, Json<Value>)> {
    if let Err(err) = CharacterConfig::validate_id(&id) {
        return Err(bad_request(&err));
    }
    let mut cfg = state.load_character(&id).map_err(not_found)?;
    if let Some(v) = patch.display_name {
        cfg.display_name = v;
    }
    if let Some(v) = patch.base_instructions {
        cfg.base_instructions = v;
    }
    if let Some(v) = patch.model {
        cfg.model = v;
    }
    if let Some(v) = patch.max_steps {
        cfg.max_steps = v;
    }
    if let Some(v) = patch.max_recent_experiences {
        cfg.max_recent_experiences = v;
    }
    state.save_character(&cfg).map_err(internal_err)?;
    state.evict_runtime(&id);
    Ok(Json(cfg))
}

async fn delete_character(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if let Err(err) = CharacterConfig::validate_id(&id) {
        return Err(bad_request(&err));
    }
    let deleted = state.delete_character(&id).map_err(internal_err)?;
    state.evict_runtime(&id);
    Ok(Json(json!({ "character_id": id, "deleted": deleted })))
}

async fn get_memory(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let events = state
        .store
        .load_for_fold(&id)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let core = CoreState::fold(crate::legacy_character_uuid(&id), &events);
    let owner_uid = if core.policy.owner_user_id.is_empty() {
        "owner".to_string()
    } else {
        core.policy.owner_user_id.clone()
    };
    let lt_slot = MemorySlot::PrivateLongTerm {
        user_id: owner_uid.clone(),
    };
    let rc_slot = MemorySlot::PrivateRecent { user_id: owner_uid };
    Ok(Json(json!({
        "character_id": id,
        "soul": {
            "content": core.memory_content(&MemorySlot::Soul),
            "revision": core.memory_revision(&MemorySlot::Soul),
        },
        "user_long_term": {
            "content": core.memory_content(&lt_slot),
            "revision": core.memory_revision(&lt_slot),
        },
        "user_recent": {
            "content": core.memory_content(&rc_slot),
            "revision": core.memory_revision(&rc_slot),
        },
    })))
}

#[derive(Debug, Deserialize)]
struct PutMemoryBody {
    content: String,
}

async fn put_memory_layer(
    State(state): State<ApiState>,
    Path((id, layer_str)): Path<(String, String)>,
    Json(body): Json<PutMemoryBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let events = state
        .store
        .load_for_fold(&id)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let core = CoreState::fold(crate::legacy_character_uuid(&id), &events);
    let owner_uid = if core.policy.owner_user_id.is_empty() {
        "owner".to_string()
    } else {
        core.policy.owner_user_id.clone()
    };
    let slot = match layer_str.as_str() {
        "soul" => MemorySlot::Soul,
        "user_long_term" => MemorySlot::PrivateLongTerm { user_id: owner_uid },
        "user_recent" => MemorySlot::PrivateRecent { user_id: owner_uid },
        other => return Err(bad_request(format!("unknown memory layer `{other}`"))),
    };
    let base_revision = core.memory_revision(&slot);
    let device_id = state.config_snapshot().device_id;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    let envelope = EventEnvelope::new(
        Uuid::now_v7(),
        crate::legacy_character_uuid(&id),
        now_ms,
        device_id,
        EventPayload::MemoryUpdated {
            slot,
            source: MemoryUpdateSource::Manual,
            content: body.content,
            base_revision,
            digested_event_ids: vec![],
            resolves_conflict_id: None,
        },
    )
    .map_err(|e| bad_request(e.to_string()))?;

    state
        .store
        .append_local(envelope)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    state.evict_runtime(&id);
    state.coordinator.notify_priority_change();

    Ok(Json(json!({
        "character_id": id,
        "layer": layer_str,
        "revision": base_revision + 1,
    })))
}

async fn list_experiences(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let events = state
        .store
        .load_for_fold(&id)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let core = CoreState::fold(crate::legacy_character_uuid(&id), &events);
    let mut list: Vec<_> = core.experiences.values().collect();
    list.sort_by(|a, b| b.last_active_at.cmp(&a.last_active_at));

    let items: Vec<Value> = list
        .into_iter()
        .map(|e| {
            json!({
                "experience_id": e.experience_id,
                "title": e.title,
                "status": e.status,
                "source_device_id": e.source_device_id,
                "created_at": e.created_at,
                "last_active_at": e.last_active_at,
                "latest_checkpoint_id": e.latest_checkpoint_id,
            })
        })
        .collect();
    Ok(Json(json!({ "experiences": items })))
}

async fn get_experience_stream(
    State(state): State<ApiState>,
    Path((id, exp_id)): Path<(String, Uuid)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let events = state
        .store
        .load_experience_stream(&id, exp_id)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    Ok(Json(json!({
        "character_id": id,
        "experience_id": exp_id,
        "events": events,
    })))
}

async fn get_active_stream(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let device_id = state.config_snapshot().device_id;
    let all = state
        .store
        .load_for_fold(&id)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let core = CoreState::fold(crate::legacy_character_uuid(&id), &all);
    let exp_id = core.resolve_active_experience_for_device(&device_id);
    let events = match exp_id {
        Some(eid) => state
            .store
            .load_experience_stream(&id, eid)
            .await
            .map_err(|e| internal_err(e.to_string()))?,
        None => Vec::new(),
    };
    let revoked_event_ids: Vec<Uuid> = core.revoked_event_ids.into_iter().collect();
    Ok(Json(json!({
        "character_id": id,
        "experience_id": exp_id,
        "events": events,
        "revoked_event_ids": revoked_event_ids,
    })))
}

#[derive(Debug, Deserialize)]
struct RevokeEventsBody {
    experience_id: Uuid,
    target_event_ids: Vec<Uuid>,
    #[serde(default)]
    reason: Option<String>,
}

async fn revoke_events(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<RevokeEventsBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if body.target_event_ids.is_empty() {
        return Err(bad_request("target_event_ids must not be empty"));
    }
    let device_id = state.config_snapshot().device_id;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let envelope = EventEnvelope::new(
        Uuid::now_v7(),
        crate::legacy_character_uuid(&id),
        now_ms,
        device_id,
        EventPayload::EventRevoked {
            experience_id: body.experience_id,
            target_event_ids: body.target_event_ids.clone(),
            reason: body.reason,
        },
    )
    .map_err(|e| bad_request(e.to_string()))?;
    let event_id = envelope.event_id;
    state
        .store
        .append_local(envelope)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    state.evict_runtime(&id);

    Ok(Json(json!({
        "character_id": id,
        "revoke_event_id": event_id,
        "revoked_count": body.target_event_ids.len(),
    })))
}

async fn trigger_dream(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if let Err(err) = CharacterConfig::validate_id(&id) {
        return Err(bad_request(&err));
    }
    let char_cfg = state.load_character(&id).map_err(not_found)?;
    let node_cfg = state.config_snapshot();
    let llm = state.current_llm();

    // Acquire global exclusive Dreaming lease when cloud sync is configured (AGENTS.md §7).
    let _lease = if let Some(cloud) = state.coordinator.cloud_client() {
        match cloud
            .acquire_lease_with_watchdog(
                format!("dream:{id}"),
                &node_cfg.device_id,
                std::time::Duration::from_secs(60),
                std::time::Duration::from_secs(15),
            )
            .await
        {
            Ok(Some(guard)) => Some(guard),
            Ok(None) => {
                return Err((
                    StatusCode::CONFLICT,
                    Json(json!({ "error": "another device currently holds the Dreaming lease" })),
                ));
            }
            Err(err) => return Err(internal_err(format!("failed to acquire Dreaming lease: {err}"))),
        }
    } else {
        None
    };

    let outcome = DreamingEngine::run_once(
        &id,
        &node_cfg.device_id,
        &char_cfg.model,
        &state.store,
        &llm,
    )
    .await
    .map_err(internal_err)?;
    state.evict_runtime(&id);
    state.coordinator.notify_priority_change();
    Ok(Json(json!({ "outcome": format!("{outcome:?}") })))
}

#[derive(Debug, Default, Deserialize)]
struct TriggerCompactBody {
    #[serde(default)]
    extra_references: Vec<CompactReference>,
}

async fn trigger_compact(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    body: Option<Json<TriggerCompactBody>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let rt_arc = state.get_or_load_runtime(&id).await.map_err(not_found)?;
    let extra_refs = body.map(|Json(b)| b.extra_references).unwrap_or_default();
    let mut rt = rt_arc.lock().await;
    let outcome = rt
        .compact_now(CompactTrigger::Manual, extra_refs)
        .await
        .map_err(internal_err)?;
    Ok(Json(json!(outcome)))
}

#[derive(Debug, Deserialize)]
struct SendMessageBody {
    text: String,
}

async fn send_message(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<SendMessageBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let rt_arc = state.get_or_load_runtime(&id).await.map_err(not_found)?;
    let mut rt = rt_arc.lock().await;
    let outcome = rt
        .handle_user_input(body.text)
        .await
        .map_err(internal_err)?;
    Ok(Json(json!(outcome)))
}

async fn send_message_stream(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<SendMessageBody>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, (StatusCode, Json<Value>)> {
    let rt_arc = state.get_or_load_runtime(&id).await.map_err(not_found)?;

    let (tx, rx) = mpsc::channel::<RuntimeStreamEvent>(64);
    tokio::spawn(async move {
        let mut rt = rt_arc.lock().await;
        if let Err(err) = rt.handle_user_input_stream(body.text, tx.clone()).await {
            let _ = tx.send(RuntimeStreamEvent::Error { message: err }).await;
        }
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        let ev = rx.recv().await?;
        let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
        Some((Ok(Event::default().data(data)), rx))
    });

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

fn bad_request(msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": msg.into() })),
    )
}

fn not_found(msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (StatusCode::NOT_FOUND, Json(json!({ "error": msg.into() })))
}

fn internal_err(msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": msg.into() })),
    )
}
