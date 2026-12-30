//! Human-facing `/api/v1/phone*` HTTP/SSE API. The human is the node owner and
//! acts through their deterministic `owner_phone_uuid` phone stream, never
//! through a character's private stream.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use animus_crypto::DeviceTrustTier;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use base64::Engine as _;
use futures_util::Stream;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use crate::core::{
    ApprovalStatus, AttachmentKind, ChannelAction, ChannelAttachment, ChannelKind, ChannelState,
    ChannelTimelineEntry, EventEnvelope, EventPayload, FoldedApproval, MemberApprovalKind,
    NotifyPolicy, PhoneAction, TrackedChannel, owner_phone_uuid, parse_mentions,
    participant_character, participant_user, valid_group_name, valid_message_text,
};
use crate::network::p2p::CallerIdentity;
use crate::runtime::PhoneUiEvent;
use crate::storage::{AppendOutcome, count_unread};

use super::state::ApiState;

pub(super) fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/phone/profile", get(get_profile).patch(update_profile))
        .route("/api/v1/phone/chats", get(list_chats))
        .route("/api/v1/phone/groups", post(create_group))
        .route("/api/v1/phone/chats/{channel_id}", get(get_chat))
        .route(
            "/api/v1/phone/chats/{channel_id}/messages",
            post(send_message),
        )
        .route(
            "/api/v1/phone/chats/{channel_id}/attachments",
            post(upload_attachment),
        )
        .route(
            "/api/v1/phone/chats/{channel_id}/attachments/{attachment_id}",
            get(download_attachment),
        )
        .route("/api/v1/phone/chats/{channel_id}/read", post(mark_read))
        .route(
            "/api/v1/phone/chats/{channel_id}/policy",
            patch(set_policy),
        )
        .route(
            "/api/v1/phone/groups/{channel_id}",
            patch(rename_group).delete(dissolve_group),
        )
        .route(
            "/api/v1/phone/groups/{channel_id}/members",
            post(add_member),
        )
        .route(
            "/api/v1/phone/groups/{channel_id}/members/{participant_id}",
            delete(remove_member),
        )
        .route(
            "/api/v1/phone/groups/{channel_id}/admin",
            post(transfer_admin),
        )
        .route("/api/v1/phone/approvals", get(list_approvals))
        .route(
            "/api/v1/phone/approvals/{request_id}",
            post(resolve_approval),
        )
        .route("/api/v1/phone/stream", get(stream))
}

#[derive(Debug)]
pub(crate) struct PhoneApiError {
    pub(crate) status: StatusCode,
    pub(crate) message: String,
}

impl PhoneApiError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }
    fn forbidden(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: message.into(),
        }
    }
    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }
    fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: message.into(),
        }
    }
    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
        }
    }
}

impl IntoResponse for PhoneApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

type PhoneResult<T> = Result<T, PhoneApiError>;

#[derive(Debug, Default, Deserialize)]
struct ChatQuery {
    before: Option<String>,
    limit: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RemoveQuery {
    next_admin: Option<String>,
}

async fn owner_user_id(state: &ApiState) -> PhoneResult<String> {
    if let Ok(vault) = state.store.vault().await
        && let Ok(guard) = vault.read()
        && let Some(user_id) = guard.node_owner_id()
    {
        return Ok(user_id);
    }
    Err(PhoneApiError::internal("owner identity unavailable"))
}

async fn get_profile(State(state): State<ApiState>) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    let phone = state
        .store
        .load_phone_state(owner_phone_uuid(&owner))
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    Ok(Json(json!({
        "user_id": owner,
        "display_name": phone.display_name,
    })))
}

async fn update_profile(
    State(state): State<ApiState>,
    Json(body): Json<Value>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    let display_name = string_field(&body, "display_name")?.trim().to_string();
    if display_name.is_empty() || display_name.len() > 64 {
        return Err(PhoneApiError::bad_request(
            "display_name must be non-blank and at most 64 bytes",
        ));
    }
    let phone_id = owner_phone_uuid(&owner);
    ensure_dek(&state, phone_id).await?;
    let event = event_for(
        &state,
        phone_id,
        EventPayload::Phone {
            action: PhoneAction::ProfileUpdated {
                display_name: display_name.clone(),
            },
        },
    )?;
    state
        .store
        .append_local(event)
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    state
        .phone_router
        .publish_ui(PhoneUiEvent::PhoneChanged {
            character_uuid: phone_id,
        });
    Ok(Json(json!({
        "user_id": owner,
        "display_name": display_name,
    })))
}

async fn upload_attachment(
    State(state): State<ApiState>,
    Path(channel_id): Path<Uuid>,
    Json(body): Json<Value>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    let _ = human_channel_context(&state, &owner, channel_id).await?;
    let data_b64 = string_field(&body, "data_base64")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_b64)
        .map_err(|_| PhoneApiError::bad_request("invalid `data_base64`"))?;
    store_attachment(&state, channel_id, &body, bytes, Uuid::now_v7())
}

pub(super) async fn upload_mobile_attachment(
    state: &ApiState,
    user: &str,
    device: &str,
    body: Value,
) -> Result<Value, String> {
    let size = body["size"].as_i64().ok_or("Missing size")?;
    if !(1..=15 * 1024 * 1024).contains(&size) {
        return Err("Attachment must be between 1 byte and 15 MiB".into());
    }
    let channel = attachment_channel(state, user, &body).await?;
    let sender = format!("attachment:{device}");
    let progress = super::routes_files::remote(
        &state.store, &sender, "file_upload", &body.to_string(),
    ).await?;
    if progress["next"] != size {
        return Ok(progress);
    }
    let name = body["name"].as_str().ok_or("Missing filename")?;
    let digest = body["digest"].as_str().ok_or("Missing digest")?;
    let bytes = super::routes_files::read_upload(&state.store, &sender, name, digest).await?;
    publish_mobile(state, channel, &body, bytes, Uuid::now_v7())
}

pub(super) async fn attachment_channel(
    state: &ApiState, user: &str, body: &Value,
) -> Result<Option<Uuid>, String> {
    let channel = if let Some(id) = body.get("channel_id") {
        let id = serde_json::from_value(id.clone()).map_err(|_| "Invalid channel")?;
        human_channel_context(state, user, id).await.map_err(|e| e.message)?;
        Some(id)
    } else {
        let vault = state.store.vault().await.map_err(|e| e.to_string())?;
        if vault.read().map_err(|_| "Vault unavailable")?.node_owner_id().as_deref() != Some(user) {
            return Err("forbidden: only the node owner can mount workspace files".into());
        }
        None
    };
    Ok(channel)
}

// Publish a fully written file. A retry after a crash can reuse the same
// server-assigned path, but must never overwrite an edited file.
fn publish_bytes(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let tmp = path.with_file_name(format!(".upload-{}", Uuid::new_v4()));
    let mut file = std::fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
    let result = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        match std::fs::hard_link(&tmp, path) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists
                && path.symlink_metadata()?.is_file() && std::fs::read(path)? == bytes => Ok(()),
            other => other,
        }
    })();
    let _ = std::fs::remove_file(tmp);
    result.map_err(|e| e.to_string())
}

pub(super) fn publish_mobile(
    state: &ApiState, channel: Option<Uuid>, body: &Value, bytes: Vec<u8>, upload_id: Uuid,
) -> Result<Value, String> {
    let name = body["name"].as_str().ok_or("Missing filename")?;
    super::routes_files::decode_file(name, "").ok_or("Invalid filename")?;
    let size = bytes.len();
    let attachment = if let Some(id) = channel {
        let metadata = json!({"filename": name, "mime_type": body["mime_type"]});
        store_attachment(state, id, &metadata, bytes, upload_id).map_err(|e| e.message)?.0
    } else {
        let root = state.config_snapshot().workspace_root;
        std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        let dir = root.canonicalize().map_err(|e| e.to_string())?
            .join(format!("attachment-{}", upload_id));
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists
                && dir.symlink_metadata().is_ok_and(|m| m.is_dir()) => {}
            Err(e) => return Err(e.to_string()),
        }
        let path = dir.join(name);
        publish_bytes(&path, &bytes)?;
        json!({"path": path})
    };
    Ok(json!({"next": size, "attachment": attachment}))
}

fn store_attachment(
    state: &ApiState,
    channel_id: Uuid,
    body: &Value,
    bytes: Vec<u8>,
    attachment_id: Uuid,
) -> PhoneResult<Json<Value>> {
    let filename = string_field(body, "filename")?.trim().to_string();
    if filename.is_empty() || filename.len() > 256 {
        return Err(PhoneApiError::bad_request("invalid `filename`"));
    }
    let mime_type = body
        .get("mime_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("application/octet-stream")
        .to_string();
    if bytes.is_empty() || bytes.len() > 15 * 1024 * 1024 {
        return Err(PhoneApiError::bad_request(
            "attachment must be between 1 byte and 15 MiB",
        ));
    }
    let kind = match body.get("kind").and_then(Value::as_str) {
        Some("sticker") => AttachmentKind::Sticker,
        Some("image") => AttachmentKind::Image,
        Some("file") => AttachmentKind::File,
        _ => {
            if mime_type.starts_with("image/") {
                AttachmentKind::Image
            } else {
                AttachmentKind::File
            }
        }
    };
    let safe_name: String = filename
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let storage_key = format!("{attachment_id}_{safe_name}");
    let dir = state
        .paths
        .root()
        .join("phone_attachments")
        .join(channel_id.to_string());
    std::fs::create_dir_all(&dir)
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    publish_bytes(&dir.join(&storage_key), &bytes)
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    let attachment = ChannelAttachment {
        attachment_id,
        kind,
        filename,
        mime_type,
        size_bytes: bytes.len() as u64,
        storage_key: Some(storage_key),
    };
    Ok(Json(
        serde_json::to_value(attachment)
            .map_err(|error| PhoneApiError::internal(error.to_string()))?,
    ))
}

async fn download_attachment(
    State(state): State<ApiState>,
    Path((channel_id, attachment_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, PhoneApiError> {
    let owner = owner_user_id(&state).await?;
    let (channel, _) = human_channel_context(&state, &owner, channel_id).await?;
    let found = channel
        .messages
        .iter()
        .flat_map(|m| m.attachments.iter())
        .find(|a| a.attachment_id == attachment_id);
    let (mime_type, storage_key) = if let Some(att) = found {
        (att.mime_type.clone(), att.storage_key.clone())
    } else {
        let dir = state
            .paths
            .root()
            .join("phone_attachments")
            .join(channel_id.to_string());
        let prefix = format!("{attachment_id}_");
        let matched = std::fs::read_dir(&dir)
            .ok()
            .and_then(|rd| {
                rd.flatten()
                    .find(|e| e.file_name().to_string_lossy().starts_with(&prefix))
            })
            .map(|e| e.file_name().to_string_lossy().to_string());
        ("application/octet-stream".to_string(), matched)
    };
    let Some(storage_key) = storage_key else {
        return Err(PhoneApiError::not_found("attachment not found"));
    };
    let path = state
        .paths
        .root()
        .join("phone_attachments")
        .join(channel_id.to_string())
        .join(storage_key);
    let bytes =
        std::fs::read(&path).map_err(|_| PhoneApiError::not_found("attachment file missing"))?;
    Ok(([(header::CONTENT_TYPE, mime_type)], bytes).into_response())
}

async fn list_chats(
    State(state): State<ApiState>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    Ok(Json(phone_list_chats(&state, &owner).await?))
}

async fn create_group(
    State(state): State<ApiState>,
    Json(body): Json<Value>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    Ok(Json(phone_create_group(&state, &owner, &body).await?))
}

async fn get_chat(
    State(state): State<ApiState>,
    Path(channel_id): Path<Uuid>,
    Query(query): Query<ChatQuery>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    Ok(Json(
        phone_get_chat(
            &state,
            &owner,
            channel_id,
            query.before.as_deref(),
            query.limit.as_deref(),
        )
        .await?,
    ))
}

async fn send_message(
    State(state): State<ApiState>,
    Path(channel_id): Path<Uuid>,
    Json(body): Json<Value>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    Ok(Json(
        phone_send_message(&state, &owner, channel_id, &body).await?,
    ))
}

async fn mark_read(
    State(state): State<ApiState>,
    Path(channel_id): Path<Uuid>,
    Json(body): Json<Value>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    Ok(Json(
        phone_mark_read(&state, &owner, channel_id, &body).await?,
    ))
}

async fn set_policy(
    State(state): State<ApiState>,
    Path(channel_id): Path<Uuid>,
    Json(body): Json<Value>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    Ok(Json(
        phone_set_policy(&state, &owner, channel_id, &body).await?,
    ))
}

async fn rename_group(
    State(state): State<ApiState>,
    Path(channel_id): Path<Uuid>,
    Json(body): Json<Value>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    Ok(Json(
        phone_rename_group(&state, &owner, channel_id, &body).await?,
    ))
}

async fn add_member(
    State(state): State<ApiState>,
    Path(channel_id): Path<Uuid>,
    Json(body): Json<Value>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    Ok(Json(
        phone_add_member(&state, &owner, channel_id, &body).await?,
    ))
}

async fn remove_member(
    State(state): State<ApiState>,
    Path((channel_id, participant_id)): Path<(Uuid, String)>,
    Query(query): Query<RemoveQuery>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    Ok(Json(
        phone_remove_member(
            &state,
            &owner,
            channel_id,
            &participant_id,
            query.next_admin.as_deref(),
        )
        .await?,
    ))
}

async fn transfer_admin(
    State(state): State<ApiState>,
    Path(channel_id): Path<Uuid>,
    Json(body): Json<Value>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    Ok(Json(
        phone_transfer_admin(&state, &owner, channel_id, &body).await?,
    ))
}

async fn dissolve_group(
    State(state): State<ApiState>,
    Path(channel_id): Path<Uuid>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    Ok(Json(
        phone_dissolve_group(&state, &owner, channel_id).await?,
    ))
}

async fn list_approvals(
    State(state): State<ApiState>,
    Query(query): Query<BTreeMap<String, String>>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    Ok(Json(
        phone_list_approvals(&state, &owner, query.get("character_id").map(String::as_str)).await?,
    ))
}

async fn resolve_approval(
    State(state): State<ApiState>,
    Path(request_id): Path<Uuid>,
    Json(body): Json<Value>,
) -> PhoneResult<Json<Value>> {
    let owner = owner_user_id(&state).await?;
    Ok(Json(
        phone_resolve_approval(&state, &owner, request_id, &body).await?,
    ))
}

async fn stream(
    State(state): State<ApiState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.phone_router.subscribe_ui();
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    let data = serde_json::to_string(&event).unwrap_or_else(|_| "{}".to_string());
                    return Some((
                        Ok(Event::default().event("phone_update").data(data)),
                        rx,
                    ));
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn normalize_participant(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("character:") || trimmed.starts_with("user:") {
        trimmed.to_string()
    } else {
        participant_character(trimmed)
    }
}

fn string_field<'a>(body: &'a Value, key: &str) -> PhoneResult<&'a str> {
    body.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| PhoneApiError::bad_request(format!("missing string `{key}`")))
}

fn string_array_field(body: &Value, key: &str) -> PhoneResult<Vec<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| PhoneApiError::bad_request(format!("`{key}` must contain strings")))
            })
            .collect(),
        Some(_) => Err(PhoneApiError::bad_request(format!(
            "`{key}` must be an array of strings"
        ))),
    }
}

fn bool_field(body: &Value, key: &str, default: bool) -> PhoneResult<bool> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(PhoneApiError::bad_request(format!(
            "`{key}` must be a boolean"
        ))),
    }
}

fn parse_policy(raw: &str) -> PhoneResult<NotifyPolicy> {
    match raw {
        "special_care" => Ok(NotifyPolicy::SpecialCare),
        "normal" => Ok(NotifyPolicy::Normal),
        "dnd" | "do_not_disturb" => Ok(NotifyPolicy::DoNotDisturb),
        "muted" => Ok(NotifyPolicy::Muted),
        other => Err(PhoneApiError::bad_request(format!(
            "invalid policy `{other}`"
        ))),
    }
}

fn timeline_event_id(entry: &ChannelTimelineEntry) -> Uuid {
    match entry {
        ChannelTimelineEntry::Message(message) => message.event_id,
        ChannelTimelineEntry::System { event_id, .. } => *event_id,
    }
}

fn event_for(state: &ApiState, stream: Uuid, payload: EventPayload) -> PhoneResult<EventEnvelope> {
    EventEnvelope::new(
        Uuid::now_v7(),
        stream,
        now_ms(),
        state.config_snapshot().device_id,
        payload,
    )
    .map_err(|error| PhoneApiError::internal(error.to_string()))
}

async fn ensure_dek(state: &ApiState, stream: Uuid) -> PhoneResult<(u32, [u8; 32])> {
    let vault = state
        .store
        .vault()
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    let mut guard = vault
        .write()
        .map_err(|_| PhoneApiError::internal("vault lock poisoned"))?;
    guard
        .ensure_character_dek(stream)
        .map_err(|error| PhoneApiError::internal(error.to_string()))
}

async fn active_dek(state: &ApiState, stream: Uuid) -> PhoneResult<(u32, [u8; 32])> {
    let vault = state
        .store
        .vault()
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    let guard = vault
        .read()
        .map_err(|_| PhoneApiError::internal("vault lock poisoned"))?;
    guard
        .active_dek(stream)
        .map_err(|error| PhoneApiError::internal(format!("channel key unavailable: {error}")))
}

async fn character_owned_by(state: &ApiState, character_uuid: Uuid, owner: &str) -> bool {
    match state.store.load_core_state(character_uuid).await {
        Ok(core) => core.policy.owner_user_id.is_empty() || core.policy.is_owner(owner),
        Err(_) => false,
    }
}

async fn build_track_events(
    state: &ApiState,
    owner: &str,
    channel_id: Uuid,
    channel_kind: ChannelKind,
    dek_version: u32,
    channel_dek: [u8; 32],
    members: &[String],
) -> PhoneResult<Vec<EventEnvelope>> {
    let human = participant_user(owner);
    let mut events = Vec::new();
    for member in members {
        let stream = if member == &human {
            owner_phone_uuid(owner)
        } else if let Some(character_id) = member.strip_prefix("character:") {
            match (state.phone_character_resolver)(character_id) {
                Some(character_uuid) => {
                    if !character_owned_by(state, character_uuid, owner).await {
                        return Err(PhoneApiError::forbidden(
                            "cannot add a character owned by another user",
                        ));
                    }
                    character_uuid
                }
                None => continue,
            }
        } else {
            continue;
        };
        let phone = state
            .store
            .load_phone_state(stream)
            .await
            .map_err(|error| PhoneApiError::internal(error.to_string()))?;
        if phone.tracked.contains_key(&channel_id) {
            continue;
        }
        if stream == owner_phone_uuid(owner) {
            ensure_dek(state, stream).await?;
        }
        events.push(event_for(
            state,
            stream,
            EventPayload::Phone {
                action: PhoneAction::ChannelTracked {
                    channel_id,
                    channel_kind,
                    dek_version,
                    channel_dek,
                },
            },
        )?);
    }
    Ok(events)
}

async fn build_untrack_events(
    state: &ApiState,
    owner: &str,
    channel_id: Uuid,
    members: &[String],
) -> PhoneResult<Vec<EventEnvelope>> {
    let human = participant_user(owner);
    let mut events = Vec::new();
    for member in members {
        let stream = if member == &human {
            owner_phone_uuid(owner)
        } else if let Some(character_id) = member.strip_prefix("character:") {
            match (state.phone_character_resolver)(character_id) {
                Some(character_uuid) => character_uuid,
                None => continue,
            }
        } else {
            continue;
        };
        let phone = state
            .store
            .load_phone_state(stream)
            .await
            .map_err(|error| PhoneApiError::internal(error.to_string()))?;
        if !phone.tracked.contains_key(&channel_id) {
            continue;
        }
        if stream == owner_phone_uuid(owner) {
            ensure_dek(state, stream).await?;
        }
        events.push(event_for(
            state,
            stream,
            EventPayload::Phone {
                action: PhoneAction::ChannelUntracked { channel_id },
            },
        )?);
    }
    Ok(events)
}

async fn human_channel_context(
    state: &ApiState,
    owner: &str,
    channel_id: Uuid,
) -> PhoneResult<(ChannelState, TrackedChannel)> {
    let channel = state
        .store
        .load_channel_state(channel_id)
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?
        .ok_or_else(|| PhoneApiError::not_found(format!("unknown channel `{channel_id}`")))?;
    if channel.kind != ChannelKind::Group {
        return Err(PhoneApiError::not_found("chat not found"));
    }
    let human = participant_user(owner);
    if !channel.members.contains(&human) {
        return Err(PhoneApiError::forbidden(
            "you are not a member of this group",
        ));
    }
    let (dek_version, channel_dek) = active_dek(state, channel_id).await?;
    let track_events = build_track_events(
        state,
        owner,
        channel_id,
        channel.kind,
        dek_version,
        channel_dek,
        &[human],
    )
    .await?;
    if !track_events.is_empty() {
        state
            .store
            .append_local_batch(track_events)
            .await
            .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    }
    let phone = state
        .store
        .load_phone_state(owner_phone_uuid(owner))
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    let tracked = phone
        .tracked
        .get(&channel_id)
        .cloned()
        .ok_or_else(|| PhoneApiError::internal("human tracking missing"))?;
    Ok((channel, tracked))
}

async fn admin_channel(
    state: &ApiState,
    owner: &str,
    channel_id: Uuid,
) -> PhoneResult<(ChannelState, String)> {
    let (channel, _) = human_channel_context(state, owner, channel_id).await?;
    let human = participant_user(owner);
    if channel.dissolved {
        return Err(PhoneApiError::conflict("group is dissolved"));
    }
    if channel.admin.as_deref() != Some(human.as_str()) {
        return Err(PhoneApiError::forbidden(
            "only the group admin can perform this action",
        ));
    }
    Ok((channel, human))
}

pub(crate) fn spawn_phone_invites(
    state: &ApiState,
    owner: &str,
    channel_id: Uuid,
    channel_kind: ChannelKind,
    dek_version: u32,
    channel_dek: [u8; 32],
    members: &[String],
) {
    let Some(p2p) = state.p2p.clone() else {
        return;
    };
    let remote_characters: Vec<String> = members
        .iter()
        .filter_map(|member| member.strip_prefix("character:"))
        .filter(|character_id| (state.phone_character_resolver)(character_id).is_none())
        .map(str::to_string)
        .collect();
    if remote_characters.is_empty() {
        return;
    }
    let owner = owner.to_string();
    let local_endpoint = p2p.endpoint_id();
    for device in p2p.territory().list_devices() {
        if device.owner_user_id.as_deref() != Some(owner.as_str())
            || device.device_id == local_endpoint
        {
            continue;
        }
        let Some(address) = device.endpoint_addr else {
            continue;
        };
        let p2p = p2p.clone();
        let characters = remote_characters.clone();
        let payload_channel_kind = channel_kind;
        tokio::spawn(async move {
            for character_id in characters {
                let payload = json!({
                    "character_id": character_id,
                    "channel_id": channel_id,
                    "channel_kind": payload_channel_kind,
                    "dek_version": dek_version,
                    "channel_dek": channel_dek,
                });
                let request = crate::network::p2p::RpcRequest::ClientCall {
                    action: "phone_deliver_invite".to_string(),
                    payload_json: payload.to_string(),
                };
                let _ = p2p.call_peer(address.clone(), request).await;
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Shared core operations (also called by the P2P client RPC handler).
// ---------------------------------------------------------------------------

pub(crate) async fn phone_list_chats(state: &ApiState, owner: &str) -> PhoneResult<Value> {
    let phone = state
        .store
        .load_phone_state(owner_phone_uuid(owner))
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    let human = participant_user(owner);
    let mut rows = Vec::new();
    for (&channel_id, tracked) in &phone.tracked {
        let Some(channel) = state
            .store
            .load_channel_state(channel_id)
            .await
            .map_err(|error| PhoneApiError::internal(error.to_string()))?
        else {
            continue;
        };
        if channel.kind != ChannelKind::Group || !channel.members.contains(&human) {
            continue;
        }
        let unread_count = count_unread(&channel, tracked, &human);
        let mut item = json!({
            "channel_id": channel_id,
            "kind": "group",
            "name": channel.name.clone().unwrap_or_default(),
            "members": channel.members,
            "admin": channel.admin,
            "is_admin": channel.admin.as_deref() == Some(human.as_str()),
            "dissolved": channel.dissolved,
            "policy": tracked.policy,
            "unread_count": unread_count,
            "updated_at": channel.updated_at,
        });
        if let Some(last) = channel.messages.last() {
            item["last_message"] = json!({
                "event_id": last.event_id,
                "sender": last.sender,
                "text": last.text,
                "occurred_at": last.occurred_at,
            });
        }
        let sort_time = channel
            .messages
            .last()
            .map(|message| message.occurred_at)
            .unwrap_or(channel.updated_at);
        rows.push((sort_time, channel.updated_at, item));
    }
    rows.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
    Ok(Value::Array(
        rows.into_iter().map(|(_, _, item)| item).collect(),
    ))
}

pub(crate) async fn phone_create_group(
    state: &ApiState,
    owner: &str,
    body: &Value,
) -> PhoneResult<Value> {
    let name = string_field(body, "name")?.to_string();
    if !valid_group_name(&name) {
        return Err(PhoneApiError::bad_request(
            "group name must be non-blank and at most 128 bytes",
        ));
    }
    let human = participant_user(owner);
    let mut members = vec![human.clone()];
    let mut seen = BTreeSet::from([human.clone()]);
    for raw in string_array_field(body, "members")? {
        let member = normalize_participant(&raw);
        if seen.insert(member.clone()) {
            members.push(member);
        }
    }
    if members.len() < 2 {
        return Err(PhoneApiError::bad_request(
            "a group requires at least one other member",
        ));
    }
    let channel_id = Uuid::now_v7();
    let (dek_version, channel_dek) = ensure_dek(state, channel_id).await?;
    let mut events = vec![event_for(
        state,
        channel_id,
        EventPayload::Channel {
            action: ChannelAction::Created {
                channel_kind: ChannelKind::Group,
                name: Some(name),
                creator: human,
                members: members.clone(),
            },
        },
    )?];
    events.extend(
        build_track_events(
            state,
            owner,
            channel_id,
            ChannelKind::Group,
            dek_version,
            channel_dek,
            &members,
        )
        .await?,
    );
    state
        .store
        .append_local_batch(events)
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    spawn_phone_invites(
        state,
        owner,
        channel_id,
        ChannelKind::Group,
        dek_version,
        channel_dek,
        &members,
    );
    Ok(json!({ "channel_id": channel_id }))
}

pub(crate) async fn phone_get_chat(
    state: &ApiState,
    owner: &str,
    channel_id: Uuid,
    before: Option<&str>,
    limit: Option<&str>,
) -> PhoneResult<Value> {
    let (channel, tracked) = human_channel_context(state, owner, channel_id).await?;
    let limit = match limit {
        None | Some("") => 50usize,
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| PhoneApiError::bad_request("invalid `limit`"))?,
    };
    if !(1..=200).contains(&limit) {
        return Err(PhoneApiError::bad_request("`limit` must be between 1 and 200"));
    }
    let end = match before {
        None | Some("") => channel.timeline.len(),
        Some(raw) => {
            let event_id = Uuid::parse_str(raw)
                .map_err(|_| PhoneApiError::bad_request("invalid `before` event id"))?;
            channel
                .timeline
                .iter()
                .position(|entry| timeline_event_id(entry) == event_id)
                .ok_or_else(|| PhoneApiError::bad_request("`before` event not found"))?
        }
    };
    let start = end.saturating_sub(limit);
    let has_more = start > 0;
    let timeline: Vec<Value> = channel.timeline[start..end]
        .iter()
        .map(|entry| serde_json::to_value(entry).unwrap_or(Value::Null))
        .collect();
    let human = participant_user(owner);
    let owner_phone = state
        .store
        .load_phone_state(owner_phone_uuid(owner))
        .await
        .ok();
    let owner_display_name = owner_phone.and_then(|p| p.display_name);
    Ok(json!({
        "channel_id": channel_id,
        "name": channel.name,
        "members": channel.members,
        "admin": channel.admin,
        "is_admin": channel.admin.as_deref() == Some(human.as_str()),
        "dissolved": channel.dissolved,
        "policy": tracked.policy,
        "owner_display_name": owner_display_name,
        "timeline": timeline,
        "has_more": has_more,
    }))
}

pub(crate) async fn phone_send_message(
    state: &ApiState,
    owner: &str,
    channel_id: Uuid,
    body: &Value,
) -> PhoneResult<Value> {
    let (channel, _) = human_channel_context(state, owner, channel_id).await?;
    if channel.dissolved {
        return Err(PhoneApiError::conflict("group is dissolved"));
    }
    let raw_id = string_field(body, "id")?;
    let event_id = Uuid::parse_str(raw_id)
        .map_err(|_| PhoneApiError::bad_request("invalid message `id`"))?;
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let attachments: Vec<ChannelAttachment> = match body.get("attachments") {
        None | Some(Value::Null) => Vec::new(),
        Some(val) => serde_json::from_value(val.clone())
            .map_err(|_| PhoneApiError::bad_request("invalid `attachments`"))?,
    };
    if attachments.is_empty() && !valid_message_text(&text) {
        return Err(PhoneApiError::bad_request(
            "message text must be non-blank and at most 12000 bytes",
        ));
    }
    let human = participant_user(owner);
    let mut display_names = BTreeMap::new();
    if let Ok(owner_phone) = state.store.load_phone_state(owner_phone_uuid(owner)).await
        && let Some(name) = owner_phone.display_name
    {
        display_names.insert(human.clone(), name);
    }
    for config in state.list_characters().map_err(PhoneApiError::internal)? {
        display_names.insert(
            participant_character(&config.scope_key()),
            config.display_name.clone(),
        );
    }
    let (parsed_mentions, parsed_all) = parse_mentions(&text, &channel.members, &display_names);
    let mut matched: BTreeSet<String> = parsed_mentions.into_iter().collect();
    for raw in string_array_field(body, "mentions")? {
        let member = normalize_participant(&raw);
        if !channel.members.contains(&member) {
            return Err(PhoneApiError::bad_request(format!(
                "mention `{raw}` is not a member"
            )));
        }
        matched.insert(member);
    }
    let mentions: Vec<String> = channel
        .members
        .iter()
        .filter(|member| matched.contains(member.as_str()))
        .cloned()
        .collect();
    let mention_all = parsed_all || bool_field(body, "mention_all", false)?;
    let occurred_at = now_ms();
    let event = EventEnvelope::new(
        event_id,
        channel_id,
        occurred_at,
        state.config_snapshot().device_id,
        EventPayload::Channel {
            action: ChannelAction::MessagePosted {
                sender: human.clone(),
                text,
                mentions,
                mention_all,
                attachments,
            },
        },
    )
    .map_err(|error| PhoneApiError::bad_request(error.to_string()))?;
    let outcome = state
        .store
        .append_local(event)
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    let accepted = outcome != AppendOutcome::AlreadyExists;
    if accepted {
        let phone_id = owner_phone_uuid(owner);
        ensure_dek(state, phone_id).await?;
        let read_event = EventEnvelope::new(
            Uuid::now_v7(),
            phone_id,
            occurred_at,
            state.config_snapshot().device_id,
            EventPayload::Phone {
                action: PhoneAction::ReadAdvanced {
                    channel_id,
                    last_read_event_id: event_id,
                    last_read_at: occurred_at,
                },
            },
        )
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
        state
            .store
            .append_local(read_event)
            .await
            .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    }
    Ok(json!({ "event_id": event_id, "accepted": accepted }))
}

pub(crate) async fn phone_mark_read(
    state: &ApiState,
    owner: &str,
    channel_id: Uuid,
    body: &Value,
) -> PhoneResult<Value> {
    let _ = human_channel_context(state, owner, channel_id).await?;
    let last_read_event_id = Uuid::parse_str(string_field(body, "last_read_event_id")?)
        .map_err(|_| PhoneApiError::bad_request("invalid `last_read_event_id`"))?;
    let last_read_at = body
        .get("last_read_at")
        .and_then(Value::as_i64)
        .ok_or_else(|| PhoneApiError::bad_request("missing integer `last_read_at`"))?;
    let phone_id = owner_phone_uuid(owner);
    ensure_dek(state, phone_id).await?;
    let event = event_for(
        state,
        phone_id,
        EventPayload::Phone {
            action: PhoneAction::ReadAdvanced {
                channel_id,
                last_read_event_id,
                last_read_at,
            },
        },
    )?;
    state
        .store
        .append_local(event)
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    Ok(json!({ "ok": true }))
}

pub(crate) async fn phone_set_policy(
    state: &ApiState,
    owner: &str,
    channel_id: Uuid,
    body: &Value,
) -> PhoneResult<Value> {
    let _ = human_channel_context(state, owner, channel_id).await?;
    let policy = parse_policy(string_field(body, "policy")?)?;
    let phone_id = owner_phone_uuid(owner);
    ensure_dek(state, phone_id).await?;
    let event = event_for(
        state,
        phone_id,
        EventPayload::Phone {
            action: PhoneAction::PolicyUpdated { channel_id, policy },
        },
    )?;
    state
        .store
        .append_local(event)
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    Ok(json!({ "ok": true }))
}

pub(crate) async fn phone_rename_group(
    state: &ApiState,
    owner: &str,
    channel_id: Uuid,
    body: &Value,
) -> PhoneResult<Value> {
    let (channel, human) = admin_channel(state, owner, channel_id).await?;
    let name = string_field(body, "name")?.to_string();
    if !valid_group_name(&name) {
        return Err(PhoneApiError::bad_request(
            "group name must be non-blank and at most 128 bytes",
        ));
    }
    let event = event_for(
        state,
        channel.id,
        EventPayload::Channel {
            action: ChannelAction::Renamed {
                actor: human,
                name,
            },
        },
    )?;
    state
        .store
        .append_local(event)
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    Ok(json!({ "ok": true }))
}

pub(crate) async fn phone_add_member(
    state: &ApiState,
    owner: &str,
    channel_id: Uuid,
    body: &Value,
) -> PhoneResult<Value> {
    let (channel, human) = admin_channel(state, owner, channel_id).await?;
    let mut raw_members = string_array_field(body, "members")?;
    if let Some(member) = body.get("member").and_then(Value::as_str) {
        raw_members.push(member.to_string());
    }
    let mut new_members = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in raw_members {
        let member = normalize_participant(&raw);
        if channel.members.contains(&member) || !seen.insert(member.clone()) {
            continue;
        }
        new_members.push(member);
    }
    if new_members.is_empty() {
        return Err(PhoneApiError::bad_request("no new members to add"));
    }
    let (dek_version, channel_dek) = active_dek(state, channel_id).await?;
    let mut events = Vec::new();
    for member in &new_members {
        events.push(event_for(
            state,
            channel_id,
            EventPayload::Channel {
                action: ChannelAction::MemberAdded {
                    actor: human.clone(),
                    member: member.clone(),
                },
            },
        )?);
    }
    events.extend(
        build_track_events(
            state,
            owner,
            channel_id,
            ChannelKind::Group,
            dek_version,
            channel_dek,
            &new_members,
        )
        .await?,
    );
    state
        .store
        .append_local_batch(events)
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    spawn_phone_invites(
        state,
        owner,
        channel_id,
        ChannelKind::Group,
        dek_version,
        channel_dek,
        &new_members,
    );
    Ok(json!({ "ok": true }))
}

pub(crate) async fn phone_remove_member(
    state: &ApiState,
    owner: &str,
    channel_id: Uuid,
    participant_id: &str,
    next_admin: Option<&str>,
) -> PhoneResult<Value> {
    let (channel, _) = human_channel_context(state, owner, channel_id).await?;
    if channel.dissolved {
        return Err(PhoneApiError::conflict("group is dissolved"));
    }
    let human = participant_user(owner);
    let target = normalize_participant(participant_id);
    if !channel.members.contains(&target) {
        return Err(PhoneApiError::not_found("member not found"));
    }
    let leaving_self = target == human;
    if !leaving_self && channel.admin.as_deref() != Some(human.as_str()) {
        return Err(PhoneApiError::forbidden(
            "only the group admin can remove members",
        ));
    }
    let next_admin = next_admin.map(normalize_participant);
    if leaving_self
        && channel.admin.as_deref() == Some(human.as_str())
        && channel.members.len() > 1
    {
        let Some(next) = next_admin.as_ref() else {
            return Err(PhoneApiError::bad_request(
                "admin must specify `next_admin` before leaving",
            ));
        };
        if next == &human
            || !channel
                .members
                .iter()
                .any(|member| member == next && member != &human)
        {
            return Err(PhoneApiError::bad_request(
                "`next_admin` must be a remaining member",
            ));
        }
    }
    let mut events = vec![event_for(
        state,
        channel_id,
        EventPayload::Channel {
            action: ChannelAction::MemberRemoved {
                actor: human,
                member: target.clone(),
                next_admin,
            },
        },
    )?];
    events.extend(
        build_untrack_events(state, owner, channel_id, &[target]).await?,
    );
    state
        .store
        .append_local_batch(events)
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    Ok(json!({ "ok": true }))
}

pub(crate) async fn phone_transfer_admin(
    state: &ApiState,
    owner: &str,
    channel_id: Uuid,
    body: &Value,
) -> PhoneResult<Value> {
    let (channel, human) = admin_channel(state, owner, channel_id).await?;
    let new_admin = normalize_participant(string_field(body, "new_admin")?);
    if new_admin == human {
        return Err(PhoneApiError::bad_request("already the group admin"));
    }
    if !channel.members.contains(&new_admin) {
        return Err(PhoneApiError::bad_request(
            "`new_admin` must be a member of this group",
        ));
    }
    let event = event_for(
        state,
        channel_id,
        EventPayload::Channel {
            action: ChannelAction::AdminTransferred {
                actor: human,
                new_admin,
            },
        },
    )?;
    state
        .store
        .append_local(event)
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    Ok(json!({ "ok": true }))
}

pub(crate) async fn phone_dissolve_group(
    state: &ApiState,
    owner: &str,
    channel_id: Uuid,
) -> PhoneResult<Value> {
    let (channel, human) = admin_channel(state, owner, channel_id).await?;
    let event = event_for(
        state,
        channel.id,
        EventPayload::Channel {
            action: ChannelAction::Dissolved { actor: human },
        },
    )?;
    state
        .store
        .append_local(event)
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    Ok(json!({ "ok": true }))
}

pub(crate) async fn phone_manage_group(
    state: &ApiState,
    owner: &str,
    body: &Value,
) -> PhoneResult<Value> {
    let action = string_field(body, "action")?;
    if action == "create" {
        return phone_create_group(state, owner, body).await;
    }
    let channel_id = Uuid::parse_str(string_field(body, "channel_id")?)
        .map_err(|_| PhoneApiError::bad_request("invalid `channel_id`"))?;
    match action {
        "add_member" => phone_add_member(state, owner, channel_id, body).await,
        "remove_member" => {
            let member = string_field(body, "member")?;
            phone_remove_member(
                state,
                owner,
                channel_id,
                member,
                body.get("next_admin").and_then(Value::as_str),
            )
            .await
        }
        "rename" => phone_rename_group(state, owner, channel_id, body).await,
        "transfer_admin" => phone_transfer_admin(state, owner, channel_id, body).await,
        "leave" => {
            let human = participant_user(owner);
            phone_remove_member(
                state,
                owner,
                channel_id,
                &human,
                body.get("next_admin").and_then(Value::as_str),
            )
            .await
        }
        "dissolve" => phone_dissolve_group(state, owner, channel_id).await,
        other => Err(PhoneApiError::bad_request(format!(
            "unknown group action `{other}`"
        ))),
    }
}

fn approval_json(config: &crate::runtime::CharacterConfig, approval: &FoldedApproval) -> Value {
    json!({
        "request_id": approval.request_id,
        "character_uuid": config.resolved_uuid(),
        "character_id": config.scope_key(),
        "action": approval.action,
        "channel_id": approval.channel_id,
        "group_name": approval.group_name,
        "target_members": approval.target_members,
        "reason": approval.reason,
        "created_at": approval.created_at,
        "status": approval.status,
        "resolved_channel_id": approval.resolved_channel_id,
    })
}

pub(crate) async fn phone_list_approvals(
    state: &ApiState,
    owner: &str,
    filter: Option<&str>,
) -> PhoneResult<Value> {
    let mut items = Vec::new();
    for config in state.list_characters().map_err(PhoneApiError::internal)? {
        let uuid = config.resolved_uuid();
        if !character_owned_by(state, uuid, owner).await {
            continue;
        }
        if let Some(filter) = filter
            && filter != config.character_id
            && filter != config.scope_key()
            && filter != uuid.to_string()
        {
            continue;
        }
        let phone = state
            .store
            .load_phone_state(uuid)
            .await
            .map_err(|error| PhoneApiError::internal(error.to_string()))?;
        for approval in phone.approvals.values() {
            items.push(approval_json(&config, approval));
        }
    }
    items.sort_by(|a, b| {
        b["created_at"]
            .as_i64()
            .cmp(&a["created_at"].as_i64())
            .then_with(|| {
                b["request_id"]
                    .as_str()
                    .cmp(&a["request_id"].as_str())
            })
    });
    Ok(Value::Array(items))
}

fn short_participant(participant: &str) -> &str {
    if let Some(rest) = participant.strip_prefix("user:") {
        if rest.starts_with("u1:") && rest.len() > 16 {
            return "主人";
        }
        return rest;
    }
    participant.strip_prefix("character:").unwrap_or(participant)
}

fn approval_notice_prompt(
    approved: bool,
    action: MemberApprovalKind,
    group_name: &str,
    channel_id: Option<Uuid>,
    targets: &[String],
) -> String {
    let targets = targets
        .iter()
        .map(|member| short_participant(member))
        .collect::<Vec<_>>()
        .join("、");
    match (approved, action) {
        (true, MemberApprovalKind::CreateGroup) => format!(
            "[手机审批结果] 主人已同意你创建群聊「{group_name}」（channel_id: {}）。你现在可以用 phone 工具查看群聊并开始对话；如果无需向主人汇报，请回复 [NO_REPLY]。",
            channel_id.map(|id| id.to_string()).unwrap_or_default()
        ),
        (true, MemberApprovalKind::AddMember) => format!(
            "[手机审批结果] 主人已同意将 {targets} 加入群聊「{group_name}」（channel_id: {}）。你现在可以用 phone 工具继续管理群聊；如果无需向主人汇报，请回复 [NO_REPLY]。",
            channel_id.map(|id| id.to_string()).unwrap_or_default()
        ),
        (false, MemberApprovalKind::CreateGroup) => format!(
            "[手机审批结果] 主人拒绝了创建群聊「{group_name}」的请求。如果无需向主人汇报，请回复 [NO_REPLY]。"
        ),
        (false, MemberApprovalKind::AddMember) => format!(
            "[手机审批结果] 主人拒绝了将 {targets} 加入群聊「{group_name}」的请求。如果无需向主人汇报，请回复 [NO_REPLY]。"
        ),
    }
}

pub(crate) async fn phone_resolve_approval(
    state: &ApiState,
    owner: &str,
    request_id: Uuid,
    body: &Value,
) -> PhoneResult<Value> {
    let approved = bool_field(body, "approved", false)?;
    let device_id = state.config_snapshot().device_id;
    let notice: (crate::runtime::CharacterConfig, String);
    let mut resolved_channel_id: Option<Uuid> = None;

    {
        let _guard = state.phone_approval_lock.lock().await;
        let characters = state.list_characters().map_err(PhoneApiError::internal)?;
        let mut found: Option<(crate::runtime::CharacterConfig, FoldedApproval)> = None;
        for config in characters {
            let phone = state
                .store
                .load_phone_state(config.resolved_uuid())
                .await
                .map_err(|error| PhoneApiError::internal(error.to_string()))?;
            if let Some(approval) = phone.approvals.get(&request_id) {
                found = Some((config, approval.clone()));
                break;
            }
        }
        let Some((config, approval)) = found else {
            return Err(PhoneApiError::not_found("approval request not found"));
        };
        if !character_owned_by(state, config.resolved_uuid(), owner).await {
            return Err(PhoneApiError::forbidden(
                "approval request belongs to another owner",
            ));
        }
        if approval.status != ApprovalStatus::Pending {
            return Err(PhoneApiError::conflict("approval already resolved"));
        }
        let requester_uuid = config.resolved_uuid();
        let requester_participant = participant_character(&config.scope_key());
        let human = participant_user(owner);

        if !approved {
            let resolution = EventEnvelope::new(
                Uuid::now_v7(),
                requester_uuid,
                now_ms(),
                &device_id,
                EventPayload::Phone {
                    action: PhoneAction::MemberApprovalResolved {
                        request_id,
                        approved: false,
                        resolved_channel_id: None,
                    },
                },
            )
            .map_err(|error| PhoneApiError::internal(error.to_string()))?;
            state
                .store
                .append_local(resolution)
                .await
                .map_err(|error| PhoneApiError::internal(error.to_string()))?;
            notice = (
                config.clone(),
                approval_notice_prompt(
                    false,
                    approval.action,
                    &approval.group_name,
                    None,
                    &approval.target_members,
                ),
            );
        } else {
            match approval.action {
                MemberApprovalKind::CreateGroup => {
                    let channel_id = Uuid::now_v7();
                    let (dek_version, channel_dek) = ensure_dek(state, channel_id).await?;
                    let mut members = vec![requester_participant.clone(), human.clone()];
                    let mut seen: BTreeSet<String> =
                        BTreeSet::from([requester_participant.clone(), human.clone()]);
                    for raw in &approval.target_members {
                        let member = normalize_participant(raw);
                        if seen.insert(member.clone()) {
                            members.push(member);
                        }
                    }
                    let mut events = vec![EventEnvelope::new(
                        Uuid::now_v7(),
                        channel_id,
                        now_ms(),
                        &device_id,
                        EventPayload::Channel {
                            action: ChannelAction::Created {
                                channel_kind: ChannelKind::Group,
                                name: Some(approval.group_name.clone()),
                                creator: requester_participant.clone(),
                                members: members.clone(),
                            },
                        },
                    )
                    .map_err(|error| PhoneApiError::internal(error.to_string()))?];
                    events.extend(
                        build_track_events(
                            state,
                            owner,
                            channel_id,
                            ChannelKind::Group,
                            dek_version,
                            channel_dek,
                            &members,
                        )
                        .await?,
                    );
                    events.push(
                        EventEnvelope::new(
                            Uuid::now_v7(),
                            requester_uuid,
                            now_ms(),
                            &device_id,
                            EventPayload::Phone {
                                action: PhoneAction::MemberApprovalResolved {
                                    request_id,
                                    approved: true,
                                    resolved_channel_id: Some(channel_id),
                                },
                            },
                        )
                        .map_err(|error| PhoneApiError::internal(error.to_string()))?,
                    );
                    state
                        .store
                        .append_local_batch(events)
                        .await
                        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
                    spawn_phone_invites(
                        state,
                        owner,
                        channel_id,
                        ChannelKind::Group,
                        dek_version,
                        channel_dek,
                        &members,
                    );
                    resolved_channel_id = Some(channel_id);
                    notice = (
                        config.clone(),
                        approval_notice_prompt(
                            true,
                            MemberApprovalKind::CreateGroup,
                            &approval.group_name,
                            Some(channel_id),
                            &approval.target_members,
                        ),
                    );
                }
                MemberApprovalKind::AddMember => {
                    let Some(channel_id) = approval.channel_id else {
                        return Err(PhoneApiError::bad_request(
                            "approval is missing `channel_id`",
                        ));
                    };
                    let channel = state
                        .store
                        .load_channel_state(channel_id)
                        .await
                        .map_err(|error| PhoneApiError::internal(error.to_string()))?
                        .ok_or_else(|| PhoneApiError::not_found("group not found"))?;
                    if channel.kind != ChannelKind::Group || channel.dissolved {
                        return Err(PhoneApiError::conflict(
                            "group is unavailable for member additions",
                        ));
                    }
                    if channel.admin.as_deref() != Some(requester_participant.as_str()) {
                        return Err(PhoneApiError::conflict(
                            "requester is no longer the group admin",
                        ));
                    }
                    let (dek_version, channel_dek) = active_dek(state, channel_id).await?;
                    let mut new_members = Vec::new();
                    let mut seen = BTreeSet::new();
                    for raw in &approval.target_members {
                        let member = normalize_participant(raw);
                        if channel.members.contains(&member) || !seen.insert(member.clone()) {
                            continue;
                        }
                        new_members.push(member);
                    }
                    let mut events = Vec::new();
                    for member in &new_members {
                        events.push(
                            EventEnvelope::new(
                                Uuid::now_v7(),
                                channel_id,
                                now_ms(),
                                &device_id,
                                EventPayload::Channel {
                                    action: ChannelAction::MemberAdded {
                                        actor: requester_participant.clone(),
                                        member: member.clone(),
                                    },
                                },
                            )
                            .map_err(|error| PhoneApiError::internal(error.to_string()))?,
                        );
                    }
                    events.extend(
                        build_track_events(
                            state,
                            owner,
                            channel_id,
                            ChannelKind::Group,
                            dek_version,
                            channel_dek,
                            &new_members,
                        )
                        .await?,
                    );
                    events.push(
                        EventEnvelope::new(
                            Uuid::now_v7(),
                            requester_uuid,
                            now_ms(),
                            &device_id,
                            EventPayload::Phone {
                                action: PhoneAction::MemberApprovalResolved {
                                    request_id,
                                    approved: true,
                                    resolved_channel_id: Some(channel_id),
                                },
                            },
                        )
                        .map_err(|error| PhoneApiError::internal(error.to_string()))?,
                    );
                    state
                        .store
                        .append_local_batch(events)
                        .await
                        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
                    spawn_phone_invites(
                        state,
                        owner,
                        channel_id,
                        ChannelKind::Group,
                        dek_version,
                        channel_dek,
                        &new_members,
                    );
                    resolved_channel_id = Some(channel_id);
                    notice = (
                        config.clone(),
                        approval_notice_prompt(
                            true,
                            MemberApprovalKind::AddMember,
                            &approval.group_name,
                            Some(channel_id),
                            &approval.target_members,
                        ),
                    );
                }
            }
        }
    }

    let (config, prompt) = notice;
    state
        .phone_router
        .dispatch_approval_notice(
            config.resolved_uuid(),
            &config.scope_key(),
            request_id,
            prompt,
        )
        .await;
    Ok(json!({
        "status": if approved { "approved" } else { "rejected" },
        "channel_id": resolved_channel_id,
    }))
}

pub(crate) async fn phone_wait_updates(state: &ApiState, owner: &str) -> PhoneResult<Value> {
    let mut rx = state.phone_router.subscribe_ui();
    next_phone_update(state, owner, &mut rx).await
}

pub(crate) async fn next_phone_update(
    state: &ApiState,
    owner: &str,
    rx: &mut tokio::sync::broadcast::Receiver<PhoneUiEvent>,
) -> PhoneResult<Value> {
    let human = participant_user(owner);
    let event = tokio::time::timeout(Duration::from_secs(14), async {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    let allowed = match &event {
                        PhoneUiEvent::MessagePosted { channel_id }
                        | PhoneUiEvent::ChannelChanged { channel_id } => state
                            .store
                            .load_channel_state(*channel_id)
                            .await
                            .ok()
                            .flatten()
                            .is_some_and(|ch| ch.members.contains(&human)),
                        PhoneUiEvent::ApprovalChanged { character_uuid } => {
                            character_owned_by(state, *character_uuid, owner).await
                        }
                        PhoneUiEvent::PhoneChanged { character_uuid } => {
                            *character_uuid == owner_phone_uuid(owner)
                                || character_owned_by(state, *character_uuid, owner).await
                        }
                    };
                    if allowed {
                        return Some(json!({ "updated": true, "event": event }));
                    }
                }
                Err(RecvError::Lagged(_)) => return Some(json!({ "updated": true })),
                Err(RecvError::Closed) => return None,
            }
        }
    })
    .await
    .ok()
    .flatten();
    Ok(match event {
        Some(event) => event,
        None => json!({ "updated": false }),
    })
}

pub(crate) async fn phone_deliver_invite(
    state: &ApiState,
    caller: &CallerIdentity,
    body: &Value,
) -> PhoneResult<Value> {
    if caller.tier != DeviceTrustTier::FullTerritory {
        return Err(PhoneApiError::forbidden(
            "phone_deliver_invite requires full_territory",
        ));
    }
    let target_raw = body
        .get("character_uuid")
        .and_then(Value::as_str)
        .or_else(|| body.get("character_id").and_then(Value::as_str))
        .ok_or_else(|| PhoneApiError::bad_request("missing target character"))?;
    let config = state
        .list_characters()
        .map_err(PhoneApiError::internal)?
        .into_iter()
        .find(|config| {
            config.character_id == target_raw
                || config.scope_key() == target_raw
                || config.resolved_uuid().to_string() == target_raw
        })
        .ok_or_else(|| PhoneApiError::not_found("character is not hosted on this node"))?;
    let core = state
        .store
        .load_core_state(config.resolved_uuid())
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    if core.policy.owner_user_id != caller.user_id {
        return Err(PhoneApiError::forbidden(
            "phone_deliver_invite target belongs to another owner",
        ));
    }
    let channel_id = Uuid::parse_str(string_field(body, "channel_id")?)
        .map_err(|_| PhoneApiError::bad_request("invalid `channel_id`"))?;
    let channel_kind: ChannelKind =
        serde_json::from_value(body.get("channel_kind").cloned().unwrap_or(Value::Null))
            .map_err(|_| PhoneApiError::bad_request("invalid `channel_kind`"))?;
    let dek_version = body
        .get("dek_version")
        .and_then(Value::as_u64)
        .ok_or_else(|| PhoneApiError::bad_request("missing `dek_version`"))? as u32;
    let channel_dek: [u8; 32] =
        serde_json::from_value(body.get("channel_dek").cloned().unwrap_or(Value::Null))
            .map_err(|_| PhoneApiError::bad_request("invalid `channel_dek`"))?;
    let phone = state
        .store
        .load_phone_state(config.resolved_uuid())
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    if phone.tracked.contains_key(&channel_id) {
        return Ok(json!({ "ok": true, "delivered": false }));
    }
    let event = event_for(
        state,
        config.resolved_uuid(),
        EventPayload::Phone {
            action: PhoneAction::ChannelTracked {
                channel_id,
                channel_kind,
                dek_version,
                channel_dek,
            },
        },
    )?;
    state
        .store
        .append_local(event)
        .await
        .map_err(|error| PhoneApiError::internal(error.to_string()))?;
    Ok(json!({ "ok": true, "delivered": true }))
}

#[cfg(test)]
#[tokio::test]
async fn mobile_files_reach_the_workspace_or_channel() {
    use crate::runtime::{NodeConfig, PluginRegistry};
    use crate::storage::{DataPaths, SqliteStore, StoreHandle};
    use sha2::{Digest, Sha256};

    let dir = std::env::temp_dir().join(format!("animus-mobile-{}", Uuid::new_v4()));
    let paths = DataPaths::from_root(&dir);
    paths.ensure_dirs().unwrap();
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let cfg = NodeConfig::default_for_root(dir.join("workspace"));
    let state = ApiState::new(paths, store, PluginRegistry::new(), cfg);
    // A hosted node retains its device keys but has no copy of the owner's signing key.
    let owner_key = animus_crypto::HybridSigningKey::generate().unwrap();
    let owner = owner_key.user_id();
    let vault = state.store.vault().await.unwrap();
    {
        let mut guard = vault.write().unwrap();
        guard.clear_user_signing_key().unwrap();
        let delegation = animus_crypto::DeviceDelegation::sign(
            &owner_key, "vps", guard.device_sig_key().verify_key().clone(),
            guard.device_kem_key().public_key(), animus_crypto::DeviceTrustTier::FullTerritory,
            now_ms(), None,
        ).unwrap();
        let stranger = animus_crypto::HybridSigningKey::generate().unwrap();
        assert!(guard.bind_delegated_owner(&delegation, stranger.verify_key().clone(), now_ms()).is_err());
        assert!(guard.node_owner_id().is_none());
        guard.bind_delegated_owner(&delegation, owner_key.verify_key().clone(), now_ms()).unwrap();
        assert!(guard.user_signing_key().is_none());
    }
    assert_eq!(owner_user_id(&state).await.map_err(|e| e.message).unwrap(), owner);
    let mut body = json!({
        "name": "sample.png", "size": 3, "offset": 0, "mime_type": "image/png",
        "digest": Sha256::digest(b"abc").iter().map(|b| format!("{b:02x}")).collect::<String>(), "data": "YWJj"
    });
    assert!(upload_mobile_attachment(&state, "other", "phone", body.clone()).await.is_err());
    let mounted = upload_mobile_attachment(&state, &owner, "phone", body.clone()).await.unwrap();
    let path = mounted["attachment"]["path"].as_str().unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"abc");

    let group = phone_create_group(&state, &owner, &json!({
        "name": "Photos", "members": ["user:guest"]
    })).await.map_err(|e| e.message).unwrap();
    body["channel_id"] = group["channel_id"].clone();
    let uploaded = upload_mobile_attachment(&state, &owner, "phone", body).await.unwrap();
    let id = serde_json::from_value(group["channel_id"].clone()).unwrap();
    phone_send_message(&state, &owner, id, &json!({
        "id": Uuid::now_v7(), "text": "", "attachments": [uploaded["attachment"]]
    })).await.map_err(|e| e.message).unwrap();
    let chat = phone_get_chat(&state, &owner, id, None, None).await.map_err(|e| e.message).unwrap();
    let last = chat["timeline"].as_array().unwrap().last().unwrap();
    assert_eq!(last["attachments"][0]["filename"], "sample.png");
    assert!(state.store.files().await.unwrap().is_empty());
    let _ = std::fs::remove_dir_all(dir);
}
