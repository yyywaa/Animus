use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::time::{SystemTime, UNIX_EPOCH};

use animus_crypto::{CharacterAuthClaim, PeerScope};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use futures_util::Stream;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::core::{
    CharacterPolicy, CompactReference, CompactTrigger, ContextItem, ContextRole, CoreState,
    EventEnvelope, EventPayload, ExperienceCategory, ExperienceKind, ExperienceStatus,
    GroupAccessRole, InputOrigin, MAX_EXPERIENCE_SUMMARY_CHARS, MemorySlot, MemoryUpdateSource,
    ModelOutputItem, normalize_experience_summary,
};
use crate::runtime::{
    CharacterConfig, ModelRequest, PendingInput, RuntimeStreamEvent,
};

use super::p2p::{AuthResult, CharacterTarget};
use super::state::{ApiState, DreamEntryError};

/// Character operations available to authenticated shared-workstation sessions.
#[cfg(unix)]
pub(super) fn shared_router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/characters", get(list_characters))
        .route("/api/v1/characters/{id}/memory", get(get_memory))
        .route("/api/v1/characters/{id}/memory/{layer}", put(put_memory_layer))
        .route("/api/v1/characters/{id}/active-stream", get(get_active_stream))
        .route("/api/v1/characters/{id}/messages", post(send_message))
}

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
        .route(
            "/api/v1/characters/{id}/host/{device}",
            post(super::hosting::host),
        )
        .route(
            "/api/v1/characters/{id}/policy",
            get(get_policy).put(put_policy),
        )
        .route(
            "/api/v1/characters/{id}/device-grants",
            get(get_device_grants),
        )
        .route("/api/v1/characters/{id}/memory", get(get_memory))
        .route("/api/v1/characters/{id}/wake-webhooks", get(wake_webhooks))
        .route("/api/v1/characters/{id}/memory/history", get(memory_history))
        .route("/api/v1/characters/{id}/memory/slot", put(put_memory_slot))
        .route(
            "/api/v1/characters/{id}/memory/{layer}",
            put(put_memory_layer),
        )
        .route(
            "/api/v1/characters/{id}/experiences",
            get(list_experiences).post(create_experience),
        )
        .route(
            "/api/v1/characters/{id}/experiences/search",
            post(search_experiences),
        )
        .route(
            "/api/v1/characters/{id}/experiences/{exp_id}",
            patch(update_experience),
        )
        .route(
            "/api/v1/characters/{id}/experiences/{exp_id}/summarize",
            post(summarize_experience),
        )
        .route(
            "/api/v1/characters/{id}/experiences/{exp_id}/participants",
            put(update_experience_participants),
        )
        .route(
            "/api/v1/characters/{id}/experiences/{exp_id}/tags",
            put(update_experience_tags),
        )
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
        .route("/api/v1/characters/{id}/stop", post(stop_character_turn))
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// Only on the authenticated local router, never shared sessions or public webhook ingress.
async fn wake_webhooks(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<impl axum::response::IntoResponse, StatusCode> {
    if state.api_token().is_none() {
        return Err(StatusCode::FORBIDDEN);
    }
    let character = state
        .load_character(&id)
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let core = state
        .store
        .load_core_state(character.resolved_uuid())
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if !core.policy.owner_user_id.is_empty() {
        let vault = state
            .store
            .vault()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let uid = vault.read().unwrap().user_id();
        if uid.as_deref() != Some(core.policy.owner_user_id.as_str()) {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    let mut hooks = Vec::new();
    for rule in core.wake_rules.values() {
        if let crate::core::WakeTriggerKind::Webhook { secret_token } = &rule.kind {
            hooks.push(json!({
                "name": rule.name,
                "path": format!("/api/v1/webhooks/{id}/{}", rule.rule_id),
                "token": secret_token,
            }));
        }
    }
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(hooks),
    ))
}

fn resolve_character_uuid(state: &ApiState, id: &str) -> Uuid {
    if let Ok(uuid) = Uuid::parse_str(id) {
        return uuid;
    }
    if let Ok(cfg) = state.load_character(id) {
        return cfg.resolved_uuid();
    }
    crate::legacy_character_uuid(id)
}

fn resolve_store_key(state: &ApiState, id: &str) -> String {
    resolve_character_uuid(state, id).to_string()
}

async fn resolve_owner_user_id(state: &ApiState, core: &CoreState) -> String {
    if !core.policy.owner_user_id.is_empty() {
        return core.policy.owner_user_id.clone();
    }
    if let Ok(vault) = state.store.vault().await
        && let Some(uid) = vault.read().unwrap().user_id()
    {
        return uid;
    }
    "owner".to_string()
}

async fn list_characters(
    State(state): State<ApiState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let chars = state.list_characters().map_err(internal_err)?;
    Ok(Json(json!({ "characters": chars })))
}

async fn upsert_character(
    State(state): State<ApiState>,
    Json(mut cfg): Json<CharacterConfig>,
) -> Result<Json<CharacterConfig>, (StatusCode, Json<Value>)> {
    if let Err(err) = CharacterConfig::validate_id(&cfg.character_id) {
        return Err(bad_request(&err));
    }
    let _creation = state.character_creation.lock().await;
    if let Some(id) = &cfg.connection_id && id != "global" && !state.config.read().unwrap().llm.connections.contains_key(id) {
        return Err(bad_request("Unknown connection"));
    }
    state.config.read().unwrap().llm.resolve(&mut cfg);
    state.recover_pending_locked().await.map_err(internal_err)?;
    let path = CharacterConfig::default_config_path(state.paths.root(), &cfg.character_id);
    if path.try_exists().map_err(|e| internal_err(e.to_string()))? {
        let existing = state.load_character(&cfg.character_id).map_err(internal_err)?;
        if !cfg.character_uuid.is_nil() && cfg.character_uuid != existing.resolved_uuid() {
            return Err(bad_request("character_uuid is immutable"));
        }
        cfg.character_uuid = existing.resolved_uuid();
    } else if state.list_characters().map_err(internal_err)?.iter()
        .any(|other| other.resolved_uuid() == cfg.character_uuid)
    {
        return Err(bad_request("character_uuid already exists"));
    } else if cfg.character_uuid.is_nil() {
        cfg.character_uuid = Uuid::now_v7();
    }
    state
        .save_character_with_policy(&cfg, None)
        .await
        .map_err(internal_err)?;
    state.evict_runtime(&cfg.character_id);
    state.coordinator.notify_priority_change();
    state.publish_event(super::state::ServerPushEvent::StateChanged {
        character_id: Some(cfg.scope_key()),
    });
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
    connection_id: Option<String>,
    background: Option<String>,
    fallback: Option<String>,
    max_steps: Option<usize>,
    max_recent_experiences: Option<usize>,
    auto_compact_threshold_tokens: Option<u64>,
    reasoning_effort: Option<String>,
}

async fn patch_character(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(patch): Json<CharacterPatch>,
) -> Result<Json<CharacterConfig>, (StatusCode, Json<Value>)> {
    if let Err(err) = CharacterConfig::validate_id(&id) {
        return Err(bad_request(&err));
    }
    let mut node = state.config.write().unwrap();
    let path = CharacterConfig::default_config_path(state.paths.root(), &id);
    let mut cfg = CharacterConfig::load_from_file(&path).map_err(|e| not_found(e.to_string()))?;
    node.llm.resolve(&mut cfg);
    if let Some(v) = patch.display_name {
        cfg.display_name = v;
    }
    if let Some(v) = patch.base_instructions {
        cfg.base_instructions = v;
    }
    if let Some(id) = patch.connection_id {
        if id != "global" && patch.model.is_none() { return Err(bad_request("Select a model")); }
        if node.llm.connection_for(&cfg) != node.llm.connections.get(&id) {
            cfg.background.clear();
            cfg.fallback.clear();
        }
        cfg.connection_id = Some(id);
    } else if cfg.connection_id.as_deref() == Some("global") && (patch.model.is_some() ||
        patch.auto_compact_threshold_tokens.is_some() || patch.max_steps.is_some() || patch.max_recent_experiences.is_some() || patch.reasoning_effort.is_some() ||
        patch.background.is_some() || patch.fallback.is_some()) {
        cfg.connection_id = node.llm.active_id();
    }
    if let Some(v) = patch.background { cfg.background = v; }
    if let Some(v) = patch.fallback { cfg.fallback = v; }
    if let Some(v) = patch.model {
        cfg.model = v;
    }
    if let Some(v) = patch.auto_compact_threshold_tokens {
        cfg.auto_compact_threshold_tokens = v;
    }
    if let Some(v) = patch.max_steps {
        cfg.max_steps = v;
    }
    if let Some(v) = patch.max_recent_experiences {
        cfg.max_recent_experiences = v.max(1);
    }
    if let Some(v) = patch.reasoning_effort {
        cfg.reasoning_effort =
            CharacterConfig::normalize_reasoning_effort(&v).map_err(|e| bad_request(&e))?;
    }
    node.llm.resolve(&mut cfg);
    if let Some(id) = &cfg.connection_id && id != "global" {
        let mut next = node.clone();
        next.llm.remember(id, &cfg.model).map_err(|e| bad_request(&e))?;
        if *node != next {
            next.save_atomic(&state.config_file_path()).map_err(internal_err)?;
            *node = next;
        }
    }
    state.save_character(&cfg).map_err(internal_err)?;
    drop(node);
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

async fn get_policy(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let char_uuid = resolve_character_uuid(&state, &id);
    let core = state
        .store
        .load_core_state(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    Ok(Json(json!({
        "character_uuid": char_uuid,
        "policy_revision": core.policy_revision,
        "policy": core.policy,
        "auth_claim": core.latest_auth_claim,
    })))
}

#[derive(Debug, Deserialize)]
struct PutPolicyBody {
    #[serde(default)]
    direct_chat_users: BTreeSet<String>,
    #[serde(default)]
    group_members: BTreeMap<String, GroupAccessRole>,
    #[serde(default)]
    share_owner_private_memory_externally: bool,
    #[serde(default)]
    sync_device_ids: BTreeSet<String>,
    #[serde(default)]
    territory_grants: BTreeMap<String, BTreeSet<PeerScope>>,
    #[serde(default)]
    revoked_device_ids: BTreeSet<String>,
    /// Optional TTL in milliseconds for the signed `CharacterAuthClaim`.
    /// Omitted (`None`) issues a non-expiring claim revoked via `policy_revision`.
    #[serde(default)]
    auth_claim_ttl_ms: Option<i64>,
}

async fn put_policy(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<PutPolicyBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let _creation = state.character_creation.lock().await;
    let char_uuid = resolve_character_uuid(&state, &id);
    let core = state
        .store
        .load_core_state(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    write_policy(&state, &id, char_uuid, core.policy_revision, body).await
}

pub(super) async fn grant_host(
    state: &ApiState,
    config: &CharacterConfig,
    endpoint: &str,
    device: String,
) -> Result<(), String> {
    let _creation = state.character_creation.lock().await;
    let cid = config.resolved_uuid();
    let core = state.store.load_core_state(cid).await.map_err(|e| e.to_string())?;
    let mut policy = core.policy;
    let node = state.p2p.as_ref().ok_or("P2P unavailable")?;
    let owner = state.store.vault().await.map_err(|e| e.to_string())?
        .read().unwrap().user_id().ok_or("owner key required")?;
    if node.identity().delegation.user_id != owner
        || (core.policy_revision > 0 && !policy.is_owner(&owner))
    {
        return Err("only the character owner can authorize hosting".into());
    }
    let ids = [node.endpoint_id(), state.config_snapshot().device_id, endpoint.to_owned(), device];
    if ids.iter().any(|id| policy.revoked_device_ids.contains(id)) {
        return Err("device previously revoked; refusing automatic reauthorization".into());
    }
    if ids.iter().all(|id| policy.sync_device_ids.contains(id)) {
        return Ok(());
    }
    policy.sync_device_ids.extend(ids);
    let body = PutPolicyBody {
        direct_chat_users: policy.direct_chat_users,
        group_members: policy.group_members,
        share_owner_private_memory_externally: policy.share_owner_private_memory_externally,
        sync_device_ids: policy.sync_device_ids,
        territory_grants: policy.territory_grants,
        revoked_device_ids: policy.revoked_device_ids,
        auth_claim_ttl_ms: None,
    };
    write_policy(state, &config.character_id, cid, core.policy_revision, body).await
        .map(|_| ()).map_err(|(_, Json(e))| e.to_string())
}

async fn write_policy(
    state: &ApiState,
    id: &str,
    char_uuid: Uuid,
    base_revision: u64,
    body: PutPolicyBody,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let new_revision = base_revision.saturating_add(1);
    let now_ms = now_unix_ms();
    let expires_at = match body.auth_claim_ttl_ms {
        Some(ttl) if ttl <= 0 => return Err(bad_request("auth_claim_ttl_ms must be positive")),
        Some(ttl) => Some(now_ms.saturating_add(ttl)),
        None => None,
    };
    let device_id = state.config_snapshot().device_id;

    let vault = state
        .store
        .vault()
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let (owner_user_id, active_dek_version, auth_claim) = {
        let mut guard = vault.write().unwrap();
        let (dek_ver, _) = guard
            .ensure_character_dek(char_uuid)
            .map_err(|e| internal_err(e.to_string()))?;
        let sk = guard.user_signing_key().ok_or_else(|| {
            (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "root user.key is required to sign character policy" })),
            )
        })?;
        let owner_uid = sk.user_id();
        let claim = CharacterAuthClaim::sign(
            sk,
            char_uuid,
            new_revision,
            dek_ver,
            body.sync_device_ids.clone(),
            body.territory_grants.clone(),
            now_ms,
            expires_at,
        )
        .map_err(|e| bad_request(e.to_string()))?;
        (owner_uid, dek_ver, claim)
    };

    let policy = CharacterPolicy {
        owner_user_id,
        direct_chat_users: body.direct_chat_users,
        group_members: body.group_members,
        share_owner_private_memory_externally: body.share_owner_private_memory_externally,
        sync_device_ids: body.sync_device_ids,
        territory_grants: body.territory_grants,
        revoked_device_ids: body.revoked_device_ids,
        active_dek_version,
    };

    let envelope = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        now_ms,
        device_id,
        EventPayload::CharacterPolicyUpdated {
            policy: policy.clone(),
            base_revision,
            auth_claim: Some(auth_claim.clone()),
        },
    )
    .map_err(|e| bad_request(e.to_string()))?;

    state
        .store
        .append_local(envelope)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    state.evict_runtime(id);
    state.coordinator.notify_priority_change();

    Ok(Json(json!({
        "character_uuid": char_uuid,
        "policy_revision": new_revision,
        "policy": policy,
        "auth_claim": auth_claim,
    })))
}

async fn get_device_grants(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let char_uuid = resolve_character_uuid(&state, &id);
    let core = state
        .store
        .load_core_state(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let owner_uid = resolve_owner_user_id(&state, &core).await;

    let mut device_ids: BTreeSet<String> = core.policy.territory_grants.keys().cloned().collect();
    for dev in state.territory.list_devices() {
        device_ids.insert(dev.device_id);
    }
    for rule in state.territory.list_inbound_rules() {
        if let Some(dev_id) = rule.device_id {
            device_ids.insert(dev_id);
        }
    }

    let all_scopes = [
        PeerScope::Capabilities,
        PeerScope::ClientChat,
        PeerScope::ClientAdmin,
        PeerScope::ExperiencePull,
        PeerScope::Notify,
        PeerScope::RpcTool,
        PeerScope::RpcShell,
    ];

    let mut grants = Vec::new();
    for dev_id in device_ids {
        let character_scopes: BTreeSet<PeerScope> = core
            .policy
            .territory_grants
            .get(&dev_id)
            .cloned()
            .unwrap_or_default();
        let mut landlord_scopes = BTreeSet::new();
        for scope in all_scopes {
            if state.territory.check_character_scope(
                &owner_uid,
                &dev_id,
                char_uuid,
                Some(&owner_uid),
                scope,
            ) == AuthResult::Allowed
            {
                landlord_scopes.insert(scope);
            }
        }
        let effective_scopes: Vec<PeerScope> = character_scopes
            .intersection(&landlord_scopes)
            .copied()
            .collect();
        grants.push(json!({
            "device_id": dev_id,
            "character_scopes": character_scopes,
            "landlord_scopes": landlord_scopes,
            "effective_scopes": effective_scopes,
        }));
    }

    let inbound_rules: Vec<Value> = state
        .territory
        .list_inbound_rules()
        .into_iter()
        .filter(|r| match &r.target {
            CharacterTarget::Character { character_uuid } => *character_uuid == char_uuid,
            CharacterTarget::AnyOfOwner => r.user_id == owner_uid,
            CharacterTarget::AnyCharacter => true,
        })
        .map(|r| json!(r))
        .collect();

    Ok(Json(json!({
        "character_uuid": char_uuid,
        "owner_user_id": owner_uid,
        "grants": grants,
        "inbound_rules": inbound_rules,
    })))
}

async fn get_memory(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let char_uuid = resolve_character_uuid(&state, &id);
    let core = state
        .store
        .load_core_state(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let owner_uid = resolve_owner_user_id(&state, &core).await;
    let lt_slot = MemorySlot::PrivateLongTerm {
        user_id: owner_uid.clone(),
    };
    let rc_slot = MemorySlot::PrivateRecent { user_id: owner_uid };

    let slots: Vec<Value> = core
        .memories
        .iter()
        .map(|(slot, doc)| {
            json!({
                "slot": slot,
                "slot_key": slot.slot_key(),
                "content": doc.content,
                "revision": doc.revision,
                "locked": doc.locked,
            })
        })
        .collect();

    Ok(Json(json!({
        "character_id": id,
        "character_uuid": char_uuid,
        "soul": {
            "content": core.memory_content(&MemorySlot::Soul),
            "revision": core.memory_revision(&MemorySlot::Soul),
            "locked": core.memory(&MemorySlot::Soul).is_some_and(|d| d.locked),
        },
        "user_long_term": {
            "content": core.memory_content(&lt_slot),
            "revision": core.memory_revision(&lt_slot),
            "locked": core.memory(&lt_slot).is_some_and(|d| d.locked),
        },
        "user_recent": {
            "content": core.memory_content(&rc_slot),
            "revision": core.memory_revision(&rc_slot),
            "locked": core.memory(&rc_slot).is_some_and(|d| d.locked),
        },
        "slots": slots,
    })))
}

async fn memory_history(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    use crate::core::{InputOrigin, ModelOutputItem};
    use std::collections::HashMap;

    let char_uuid = resolve_character_uuid(&state, &id);
    let events = state
        .store
        .load_events(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let mut core = CoreState::new(char_uuid);
    let mut versions = Vec::new();
    let mut inputs: HashMap<Uuid, (Uuid, i64, String)> = HashMap::new();
    for event in &events {
        if let EventPayload::MemoryUpdated {
            slot,
            base_revision,
            ..
        } = &event.payload
        {
            if core.memory_revision(slot) == *base_revision {
                core.apply_in_place(event);
                if let Some(doc) = core.memory(slot).cloned() {
                    versions.push((event, slot.clone(), doc));
                }
            }
        } else {
            core.apply_in_place(event);
            match &event.payload {
                EventPayload::InputRecorded {
                    experience_id,
                    origin: InputOrigin::UserClient,
                    content,
                    ..
                } => {
                    inputs.insert(
                        event.event_id,
                        (*experience_id, event.occurred_at, content.chars().take(240).collect()),
                    );
                }
                EventPayload::AgentStepCompleted {
                    experience_id,
                    outputs,
                    ..
                } => {
                    if let Some(text) = outputs.iter().rev().find_map(|o| match o {
                        ModelOutputItem::Message { text } if !text.trim().is_empty() => Some(text),
                        _ => None,
                    }) {
                        inputs.insert(
                            event.event_id,
                            (*experience_id, event.occurred_at, text.chars().take(240).collect()),
                        );
                    }
                }
                _ => {}
            }
        }
    }
    let owner_uid = resolve_owner_user_id(&state, &core).await;
    let out: Vec<Value> = versions
        .into_iter()
        .rev()
        .map(|(event, slot, doc)| {
            let (source, digested) = match &event.payload {
                EventPayload::MemoryUpdated {
                    source,
                    digested_event_ids,
                    ..
                } => (source, digested_event_ids),
                _ => unreachable!(),
            };
            let layer = match &slot {
                MemorySlot::Soul => "soul".to_string(),
                MemorySlot::PrivateLongTerm { user_id } if *user_id == owner_uid => {
                    "user_long_term".to_string()
                }
                MemorySlot::PrivateRecent { user_id } if *user_id == owner_uid => {
                    "user_recent".to_string()
                }
                _ => slot.slot_key(),
            };
            let evidence: Vec<Value> = digested
                .iter()
                .filter(|eid| !core.revoked_event_ids.contains(eid))
                .filter_map(|eid| {
                    inputs.get(eid).map(|(exp_id, time, text)| {
                        let title = core
                            .experiences
                            .get(exp_id)
                            .and_then(|e| e.title.clone());
                        json!({
                            "event_id": eid,
                            "experience_id": exp_id,
                            "title": title,
                            "time": time,
                            "text": text,
                        })
                    })
                })
                .take(12)
                .collect();
            json!({
                "id": event.event_id,
                "layer": layer,
                "slot_key": slot.slot_key(),
                "revision": doc.revision,
                "time": event.occurred_at,
                "device": event.source_device_id,
                "content": doc.content,
                "locked": doc.locked,
                "source": source,
                "evidence": evidence,
            })
        })
        .collect();
    Ok(Json(json!(out)))
}

#[derive(Debug, Deserialize)]
struct PutMemorySlotBody {
    slot: MemorySlot,
    content: String,
    #[serde(default)]
    locked: Option<bool>,
    #[serde(default)]
    expected_revision: Option<u64>,
}

async fn put_memory_slot(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<PutMemorySlotBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let char_uuid = resolve_character_uuid(&state, &id);
    if let Ok(vault) = state.store.vault().await {
        vault
            .write()
            .unwrap()
            .ensure_character_dek(char_uuid)
            .map_err(|e| internal_err(e.to_string()))?;
    }
    let core = state
        .store
        .load_core_state(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let base_revision = core.memory_revision(&body.slot);
    if let Some(expected) = body.expected_revision
        && expected != base_revision
    {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({ "error": "memory revision changed; refresh before saving" })),
        ));
    }
    let slot_key = body.slot.slot_key();
    let device_id = state.config_snapshot().device_id;
    let now_ms = now_unix_ms();

    let envelope = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        now_ms,
        device_id,
        EventPayload::MemoryUpdated {
            slot: body.slot.clone(),
            source: MemoryUpdateSource::Manual,
            content: body.content.clone(),
            base_revision,
            digested_event_ids: vec![],
            locked: body.locked,
            resolves_conflict_id: None,
        },
    )
    .map_err(|e| bad_request(e.to_string()))?;

    let committed = state
        .store
        .commit_memory(vec![envelope])
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    if !committed {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({ "error": "memory revision changed; refresh before saving" })),
        ));
    }
    state.evict_runtime(&id);
    state.coordinator.notify_priority_change();

    Ok(Json(json!({
        "character_uuid": char_uuid,
        "slot": body.slot,
        "slot_key": slot_key,
        "content": body.content,
        "revision": base_revision + 1,
    })))
}

#[derive(Debug, Deserialize)]
struct PutMemoryBody {
    content: String,
    #[serde(default)]
    locked: Option<bool>,
    #[serde(default)]
    expected_revision: Option<u64>,
}

async fn put_memory_layer(
    State(state): State<ApiState>,
    Path((id, layer_str)): Path<(String, String)>,
    Json(body): Json<PutMemoryBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let char_uuid = resolve_character_uuid(&state, &id);
    if let Ok(vault) = state.store.vault().await {
        vault
            .write()
            .unwrap()
            .ensure_character_dek(char_uuid)
            .map_err(|e| internal_err(e.to_string()))?;
    }
    let core = state
        .store
        .load_core_state(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let owner_uid = resolve_owner_user_id(&state, &core).await;
    let slot = match layer_str.as_str() {
        "soul" => MemorySlot::Soul,
        "user_long_term" => MemorySlot::PrivateLongTerm { user_id: owner_uid },
        "user_recent" => MemorySlot::PrivateRecent { user_id: owner_uid },
        other => return Err(bad_request(format!("unknown memory layer `{other}`"))),
    };
    let base_revision = core.memory_revision(&slot);
    if let Some(expected) = body.expected_revision
        && expected != base_revision
    {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({ "error": "memory revision changed; refresh before saving" })),
        ));
    }
    let device_id = state.config_snapshot().device_id;
    let now_ms = now_unix_ms();

    let envelope = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        now_ms,
        device_id,
        EventPayload::MemoryUpdated {
            slot,
            source: MemoryUpdateSource::Manual,
            content: body.content,
            base_revision,
            digested_event_ids: vec![],
            locked: body.locked,
            resolves_conflict_id: None,
        },
    )
    .map_err(|e| bad_request(e.to_string()))?;

    let committed = state
        .store
        .commit_memory(vec![envelope])
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    if !committed {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({ "error": "memory revision changed; refresh before saving" })),
        ));
    }
    state.evict_runtime(&id);
    state.coordinator.notify_priority_change();

    Ok(Json(json!({
        "character_id": id,
        "character_uuid": char_uuid,
        "layer": layer_str,
        "revision": base_revision + 1,
    })))
}

#[derive(Debug, Deserialize, Default)]
struct ListExperiencesQuery {
    #[serde(default)]
    category: Option<ExperienceCategory>,
}

async fn list_experiences(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<ListExperiencesQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let char_uuid = resolve_character_uuid(&state, &id);
    let core = state
        .store
        .load_core_state(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let mut list: Vec<_> = core
        .experiences
        .values()
        .filter(|e| query.category.is_none_or(|category| e.category == category))
        .collect();
    list.sort_by(|a, b| b.last_active_at.cmp(&a.last_active_at));

    let items: Vec<Value> = list
        .into_iter()
        .map(|e| {
            json!({
                "experience_id": e.experience_id,
                "title": e.title,
                "summary": e.summary,
                "kind": e.kind,
                "participants": e.participants,
                "tags": e.tags,
                "category": e.category,
                "status": e.status,
                "stream_archived": e.stream_archived,
                "source_device_id": e.source_device_id,
                "created_at": e.created_at,
                "last_active_at": e.last_active_at,
                "latest_checkpoint_id": e.latest_checkpoint_id,
            })
        })
        .collect();
    Ok(Json(json!({ "experiences": items })))
}

#[derive(Debug, Deserialize)]
struct CreateExperienceBody {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    kind: ExperienceKind,
    #[serde(default)]
    participants: BTreeSet<String>,
    #[serde(default)]
    tags: Vec<String>,
}

async fn create_experience(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<CreateExperienceBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let char_uuid = resolve_character_uuid(&state, &id);
    let experience_id = Uuid::now_v7();
    let device_id = state.config_snapshot().device_id;
    let now_ms = now_unix_ms();

    let participants = match &body.kind {
        ExperienceKind::Direct { peer_user_id } => {
            let mut set = BTreeSet::new();
            set.insert(peer_user_id.clone());
            set
        }
        ExperienceKind::Group => body.participants,
    };

    let tags = crate::core::normalize_experience_tags(body.tags)
        .map_err(bad_request)?;
    let summary = match body.summary.as_deref() {
        Some(raw) => {
            let norm = normalize_experience_summary(raw).map_err(bad_request)?;
            if norm.is_empty() { None } else { Some(norm) }
        }
        None => None,
    };
    let envelope = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        now_ms,
        device_id,
        EventPayload::ExperienceCreated {
            experience_id,
            title: body.title.clone(),
            summary: summary.clone(),
            kind: body.kind.clone(),
            participants: participants.clone(),
            tags: tags.clone(),
            category: ExperienceCategory::Conversation,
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
        "character_uuid": char_uuid,
        "experience_id": experience_id,
        "title": body.title,
        "summary": summary,
        "kind": body.kind,
        "participants": participants,
        "tags": tags,
    })))
}

#[derive(Debug, Deserialize)]
struct UpdateParticipantsBody {
    participants: BTreeSet<String>,
}

async fn update_experience_participants(
    State(state): State<ApiState>,
    Path((id, exp_id)): Path<(String, Uuid)>,
    Json(body): Json<UpdateParticipantsBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let char_uuid = resolve_character_uuid(&state, &id);
    let core = state
        .store
        .load_core_state(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let exp = core
        .experiences
        .get(&exp_id)
        .ok_or_else(|| not_found(format!("experience `{exp_id}` not found")))?;
    if !matches!(exp.kind, ExperienceKind::Group) {
        return Err(bad_request(
            "cannot modify participants on a Direct experience",
        ));
    }

    let device_id = state.config_snapshot().device_id;
    let now_ms = now_unix_ms();
    let envelope = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        now_ms,
        device_id,
        EventPayload::ExperienceUpdated {
            stream_tip: None,
            source_endpoint: None,
            experience_id: exp_id,
            title: None,
            summary: None,
            status: None,
            participants: Some(body.participants.clone()),
            tags: None,
        },
    )
    .map_err(|e| bad_request(e.to_string()))?;
    core.validate_event(&envelope)
        .map_err(|e| bad_request(e.to_string()))?;

    state
        .store
        .append_local(envelope)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    state.evict_runtime(&id);
    state.coordinator.notify_priority_change();

    Ok(Json(json!({
        "character_uuid": char_uuid,
        "experience_id": exp_id,
        "participants": body.participants,
    })))
}

#[derive(Debug, Deserialize)]
struct UpdateTagsBody {
    tags: Vec<String>,
}

async fn update_experience_tags(
    State(state): State<ApiState>,
    Path((id, exp_id)): Path<(String, Uuid)>,
    Json(body): Json<UpdateTagsBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let char_uuid = resolve_character_uuid(&state, &id);
    let core = state
        .store
        .load_core_state(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    if !core.experiences.contains_key(&exp_id) {
        return Err(not_found(format!("experience `{exp_id}` not found")));
    }

    let tags = crate::core::normalize_experience_tags(body.tags).map_err(bad_request)?;
    let device_id = state.config_snapshot().device_id;
    let now_ms = now_unix_ms();
    let envelope = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        now_ms,
        device_id,
        EventPayload::ExperienceUpdated {
            stream_tip: None,
            source_endpoint: None,
            experience_id: exp_id,
            title: None,
            summary: None,
            status: None,
            participants: None,
            tags: Some(tags.clone()),
        },
    )
    .map_err(|e| bad_request(e.to_string()))?;
    core.validate_event(&envelope)
        .map_err(|e| bad_request(e.to_string()))?;

    state
        .store
        .append_local(envelope)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    state.evict_runtime(&id);
    state.coordinator.notify_priority_change();

    Ok(Json(json!({
        "character_uuid": char_uuid,
        "experience_id": exp_id,
        "tags": tags,
    })))
}

#[derive(Debug, Deserialize)]
struct UpdateExperienceBody {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    status: Option<ExperienceStatus>,
}

async fn update_experience(
    State(state): State<ApiState>,
    Path((id, exp_id)): Path<(String, Uuid)>,
    Json(body): Json<UpdateExperienceBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let char_uuid = resolve_character_uuid(&state, &id);
    let core = state
        .store
        .load_core_state(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let Some(existing) = core.experiences.get(&exp_id) else {
        return Err(not_found(format!("experience `{exp_id}` not found")));
    };

    let title = body.title.map(|t| t.trim().to_string());
    let summary = match body.summary {
        Some(raw) => Some(normalize_experience_summary(&raw).map_err(bad_request)?),
        None => None,
    };
    let tags = match body.tags {
        Some(raw) => Some(crate::core::normalize_experience_tags(raw).map_err(bad_request)?),
        None => None,
    };

    let resulting_title = match &title {
        Some(t) if t.is_empty() => None,
        Some(t) => Some(t.clone()),
        None => existing.title.clone(),
    };
    let resulting_summary = match &summary {
        Some(s) if s.is_empty() => None,
        Some(s) => Some(s.clone()),
        None => existing.summary.clone(),
    };
    let resulting_tags = tags.clone().unwrap_or_else(|| existing.tags.clone());
    let resulting_status = body.status.unwrap_or(existing.status);

    let device_id = state.config_snapshot().device_id;
    let now_ms = now_unix_ms();
    let envelope = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        now_ms,
        device_id,
        EventPayload::ExperienceUpdated {
            stream_tip: None,
            source_endpoint: None,
            experience_id: exp_id,
            title,
            summary,
            status: body.status,
            participants: None,
            tags,
        },
    )
    .map_err(|e| bad_request(e.to_string()))?;
    core.validate_event(&envelope)
        .map_err(|e| bad_request(e.to_string()))?;

    state
        .store
        .append_local(envelope)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    state.evict_runtime(&id);
    state.coordinator.notify_priority_change();
    state.publish_event(super::ServerPushEvent::StateChanged {
        character_id: Some(id.clone()),
    });

    Ok(Json(json!({
        "character_uuid": char_uuid,
        "experience_id": exp_id,
        "title": resulting_title,
        "summary": resulting_summary,
        "tags": resulting_tags,
        "status": resulting_status,
    })))
}

async fn summarize_experience(
    State(state): State<ApiState>,
    Path((id, exp_id)): Path<(String, Uuid)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if let Err(err) = CharacterConfig::validate_id(&id) {
        return Err(bad_request(&err));
    }
    let mut char_cfg = state.load_character(&id).map_err(not_found)?;
    let char_uuid = char_cfg.resolved_uuid();
    let store_key = char_uuid.to_string();

    let core = state
        .store
        .load_core_state(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let Some(exp) = core.experiences.get(&exp_id) else {
        return Err(not_found(format!("experience `{exp_id}` not found")));
    };

    let stream = state
        .store
        .load_experience_stream(&store_key, exp_id)
        .await
        .map_err(|e| internal_err(e.to_string()))?;

    let char_name = if char_cfg.display_name.trim().is_empty() {
        id.as_str()
    } else {
        char_cfg.display_name.trim()
    };

    let mut lines: Vec<String> = Vec::new();
    if let Some(title) = exp.title.as_deref().filter(|t| !t.trim().is_empty()) {
        lines.push(format!("[Title] {}", title.trim()));
    }
    if let Some(cp) = core.latest_checkpoint(exp_id) {
        lines.push(format!("[Prior Checkpoint]\n{}", cp.summary.trim()));
    }
    for ev in &stream {
        if core.revoked_event_ids.contains(&ev.event_id) {
            continue;
        }
        match &ev.payload {
            EventPayload::InputRecorded {
                origin: InputOrigin::UserClient,
                content,
                ..
            } if !content.trim().is_empty() => {
                let snippet: String = content.trim().chars().take(1200).collect();
                lines.push(format!("User: {snippet}"));
            }
            EventPayload::AgentStepCompleted { outputs, .. } => {
                let text: String = outputs
                    .iter()
                    .filter_map(|o| match o {
                        ModelOutputItem::Message { text } if !text.trim().is_empty() => {
                            Some(text.trim())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.is_empty() {
                    let snippet: String = text.chars().take(1200).collect();
                    lines.push(format!("{char_name}: {snippet}"));
                }
            }
            _ => {}
        }
    }

    // Require at least one message or checkpoint beyond an optional title line.
    let has_content = lines.iter().any(|l| !l.starts_with("[Title] "));
    if !has_content {
        return Err(bad_request(
            "experience has no local conversation content to summarize",
        ));
    }

    // Keep transcript bounded while preserving the most recent turns.
    const MAX_TRANSCRIPT_CHARS: usize = 20_000;
    let mut transcript = String::new();
    for line in lines.iter().rev() {
        let needed = line.chars().count() + 2;
        if !transcript.is_empty() && transcript.chars().count() + needed > MAX_TRANSCRIPT_CHARS {
            break;
        }
        if !transcript.is_empty() {
            transcript = format!("{line}\n\n{transcript}");
        } else {
            transcript = line.clone();
        }
    }

    let mut persona_parts = vec![format!("You are {char_name}.")];
    if !char_cfg.base_instructions.trim().is_empty() {
        persona_parts.push(char_cfg.base_instructions.trim().to_string());
    }
    let soul = core.soul().content.trim();
    if !soul.is_empty() {
        persona_parts.push(format!("[Soul]\n{soul}"));
    }
    persona_parts.push(
        "Write a short first-person note for your own experience directory so you and the other person can recognize what happened here at a glance later. Stay naturally in your own voice and tone — do not sound like a third-party narrator or meeting minutes. Keep it to 1-3 sentences (under 280 characters), plain text only (no markdown headings, bullet lists, or meta explanations), in the same language as the conversation, capturing what you talked about, what was decided or resolved, and anything left unfinished.".to_string(),
    );

    let prompt = vec![
        ContextItem::Message {
            role: ContextRole::System,
            content: persona_parts.join("\n\n"),
        },
        ContextItem::Message {
            role: ContextRole::User,
            content: format!(
                "Look back over this experience of yours and jot down a brief directory note in your own voice:\n\n{transcript}"
            ),
        },
    ];

    let llm = state.character_llm(&mut char_cfg);
    let outputs = llm
        .complete_with_tools(
            ModelRequest {
                model: &char_cfg.model,
                input: &prompt,
                prompt_cache_key: None,
                reasoning_effort: None,
            },
            &[],
        )
        .await
        .map_err(|e| internal_err(format!("failed to generate experience summary: {e}")))?;

    let raw_summary = outputs
        .into_iter()
        .rev()
        .find_map(|item| match item {
            ModelOutputItem::Message { text } if !text.trim().is_empty() => Some(text),
            _ => None,
        })
        .ok_or_else(|| internal_err("model returned an empty experience summary"))?;

    let cleaned: String = raw_summary
        .trim()
        .chars()
        .filter(|&c| c != '\0')
        .take(MAX_EXPERIENCE_SUMMARY_CHARS)
        .collect();
    let summary = normalize_experience_summary(&cleaned).map_err(internal_err)?;
    if summary.is_empty() {
        return Err(internal_err("model returned an empty experience summary"));
    }

    let device_id = state.config_snapshot().device_id;
    let now_ms = now_unix_ms();
    let envelope = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
        now_ms,
        device_id,
        EventPayload::ExperienceUpdated {
            stream_tip: None,
            source_endpoint: None,
            experience_id: exp_id,
            title: None,
            summary: Some(summary.clone()),
            status: None,
            participants: None,
            tags: None,
        },
    )
    .map_err(|e| internal_err(e.to_string()))?;
    core.validate_event(&envelope)
        .map_err(|e| internal_err(e.to_string()))?;

    state
        .store
        .append_local(envelope)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    state.evict_runtime(&id);
    state.coordinator.notify_priority_change();
    state.publish_event(super::ServerPushEvent::StateChanged {
        character_id: Some(id.clone()),
    });

    Ok(Json(json!({
        "character_uuid": char_uuid,
        "experience_id": exp_id,
        "summary": summary,
    })))
}

async fn search_experiences(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(query): Json<crate::storage::sqlite::ExperienceQuery>,
) -> Result<Json<Vec<crate::storage::sqlite::SearchHit>>, (StatusCode, Json<Value>)> {
    query.validate().map_err(bad_request)?;
    let char_uuid = resolve_character_uuid(&state, &id);
    state
        .store
        .search_experiences(char_uuid, query)
        .await
        .map(Json)
        .map_err(|e| internal_err(e.to_string()))
}

async fn get_experience_stream(
    State(state): State<ApiState>,
    Path((id, exp_id)): Path<(String, Uuid)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let store_key = resolve_store_key(&state, &id);
    let events = state
        .store
        .load_experience_stream(&store_key, exp_id)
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
    let char_uuid = resolve_character_uuid(&state, &id);
    let store_key = char_uuid.to_string();
    let core = state
        .store
        .load_core_state(char_uuid)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let exp_id = core.resolve_active_experience_for_device(&device_id);
    let events = match exp_id {
        Some(eid) => state
            .store
            .load_experience_stream(&store_key, eid)
            .await
            .map_err(|e| internal_err(e.to_string()))?,
        None => Vec::new(),
    };
    let revoked_event_ids: Vec<Uuid> = core.revoked_event_ids.into_iter().collect();
    let active_turn = state.is_character_busy(&id);
    Ok(Json(json!({
        "character_id": id,
        "character_uuid": char_uuid,
        "experience_id": exp_id,
        "events": events,
        "revoked_event_ids": revoked_event_ids,
        "active_turn": active_turn,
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
    let char_uuid = resolve_character_uuid(&state, &id);
    let device_id = state.config_snapshot().device_id;
    let now_ms = now_unix_ms();
    let envelope = EventEnvelope::new(
        Uuid::now_v7(),
        char_uuid,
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
    if let Ok(core) = state.store.load_core_state(char_uuid).await {
        state.activity_notifier()(&core, body.experience_id, event_id, now_ms);
    }
    state.publish_event(super::ServerPushEvent::StateChanged {
        character_id: Some(id.clone()),
    });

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
    match state.execute_character_dream(char_cfg).await {
        Ok(outcome) => {
            let body = match &outcome {
                crate::runtime::DreamOutcome::SkippedNoNewEvents => json!({
                    "outcome": format!("{outcome:?}"),
                    "status": "skipped",
                    "digested_count": 0,
                    "experiences_processed": 0,
                    "updated_layers": [],
                }),
                crate::runtime::DreamOutcome::Updated {
                    digested_count,
                    experiences_processed,
                    updated_layers,
                } => json!({
                    "outcome": format!("{outcome:?}"),
                    "status": "updated",
                    "digested_count": digested_count,
                    "experiences_processed": experiences_processed,
                    "updated_layers": updated_layers,
                }),
            };
            Ok(Json(body))
        }
        Err(DreamEntryError::LeaseBusy) => Err((
            StatusCode::CONFLICT,
            Json(json!({ "error": "dreaming is already running for this character" })),
        )),
        Err(DreamEntryError::Cancelled) => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "dreaming was cancelled" })),
        )),
        Err(DreamEntryError::Conflict(msg)) => Err((
            StatusCode::CONFLICT,
            Json(json!({ "error": msg })),
        )),
        Err(DreamEntryError::Internal(msg)) => Err(internal_err(msg)),
    }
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
    #[serde(default)]
    experience_id: Option<Uuid>,
}

async fn send_message(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<SendMessageBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let rt_arc = state.get_or_load_runtime(&id).await.map_err(not_found)?;
    let mut rt = rt_arc.lock().await;
    let outcome = if let Some(exp_id) = body.experience_id {
        let owner_uid = state
            .store
            .vault()
            .await
            .ok()
            .and_then(|v| v.read().unwrap().user_id())
            .unwrap_or_else(|| "owner".to_string());
        rt.handle_experience_input(exp_id, owner_uid, body.text)
            .await
            .map_err(internal_err)?
    } else {
        rt.handle_user_input(body.text)
            .await
            .map_err(internal_err)?
    };
    Ok(Json(json!(outcome)))
}

async fn stop_character_turn(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if let Err(err) = CharacterConfig::validate_id(&id) {
        return Err(bad_request(&err));
    }
    let stopped = state.stop_character_turn(&id);
    Ok(Json(json!({
        "character_id": id,
        "stopped": stopped,
    })))
}

async fn send_message_stream(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<SendMessageBody>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, (StatusCode, Json<Value>)> {
    let owner_uid = state
        .store
        .vault()
        .await
        .ok()
        .and_then(|v| v.read().unwrap().user_id())
        .unwrap_or_else(|| "owner".to_string());

    let (sse_tx, sse_rx) = mpsc::channel::<RuntimeStreamEvent>(64);

    // Fast path: if this character already has an active turn for the same
    // experience, enqueue the message lock-free so the running step loop
    // commits and injects it before the next LLM step instead of blocking
    // behind the runtime mutex until the whole turn finishes.
    if state.try_enqueue_mid_turn_input(
        &id,
        PendingInput {
            experience_id: body.experience_id,
            speaker_user_id: owner_uid.clone(),
            text: body.text.clone(),
            request_id: None,
        },
    ) {
        let queued_ev = RuntimeStreamEvent::InputQueued { text: body.text };
        state.publish_event(super::state::ServerPushEvent::CharacterStream {
            character_id: id,
            event: queued_ev.clone(),
        });
        let _ = sse_tx.send(queued_ev).await;
        drop(sse_tx);
    } else {
        let rt_arc = state.get_or_load_runtime(&id).await.map_err(not_found)?;
        let (raw_tx, mut raw_rx) = mpsc::channel::<RuntimeStreamEvent>(64);
        let broadcast_state = state.clone();
        let broadcast_cid = id.clone();

        tokio::spawn(async move {
            while let Some(ev) = raw_rx.recv().await {
                broadcast_state.publish_event(super::state::ServerPushEvent::CharacterStream {
                    character_id: broadcast_cid.clone(),
                    event: ev.clone(),
                });
                let _ = sse_tx.send(ev).await;
            }
        });

        tokio::spawn(async move {
            let mut rt = rt_arc.lock().await;
            let res = if let Some(exp_id) = body.experience_id {
                rt.handle_experience_input_stream(exp_id, owner_uid, body.text, raw_tx.clone(), None)
                    .await
            } else {
                rt.handle_user_input_stream(body.text, raw_tx.clone()).await
            };
            if let Err(err) = res {
                let _ = raw_tx
                    .send(RuntimeStreamEvent::Error { message: err })
                    .await;
            }
        });
    }

    let stream = futures_util::stream::unfold(sse_rx, |mut rx| async move {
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
