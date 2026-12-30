//! Plugin-runtime message injection API.
//!
//! A plugin process authenticates with its ephemeral plugin runtime token and
//! asks the node to inject an external trigger into the active owner Direct
//! Experience of characters that have read access to the plugin's account.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::runtime::CharacterConfig;
use crate::runtime::plugin_loader::access::Access;
use crate::runtime::plugin_loader::PluginStatus;

use super::state::ApiState;

const MAX_EVENT_TYPE_BYTES: usize = 128;
const MAX_TEXT_BYTES: usize = 12_000;
const MAX_ACCOUNT_BYTES: usize = 128;
const MAX_DEDUP_KEY_BYTES: usize = 256;

pub fn public_router() -> Router<ApiState> {
    Router::new().route(
        "/api/v1/plugins/{plugin_id}/inject",
        post(inject_message),
    )
}

#[derive(Debug, Deserialize)]
struct InjectRequest {
    event_type: String,
    text: String,
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    dedup_key: Option<String>,
}

fn error_response(status: StatusCode, message: impl Into<String>) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": message.into() })))
}

fn clean_optional(
    value: Option<String>,
    max_bytes: usize,
    field: &str,
) -> Result<Option<String>, (StatusCode, Json<Value>)> {
    let Some(value) = value else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > max_bytes {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            format!("`{field}` exceeds {max_bytes} bytes"),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

pub(crate) fn injection_targets(
    access: Option<&Access>,
    character_scope: Option<&str>,
    read_permission: bool,
    account: Option<&str>,
    characters: &[CharacterConfig],
) -> Vec<String> {
    if !read_permission {
        return Vec::new();
    }
    let Some(access) = access else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    for character in characters {
        if let Some(scope) = character_scope
            && character.character_id != scope
            && character.scope_key() != scope
        {
            continue;
        }
        let uuid = character.resolved_uuid();
        let allowed = if let Some(account) = account {
            access.accounts.iter().any(|binding| {
                binding.enabled
                    && (binding.account.id == account || binding.local_account_id == account)
                    && binding.account.grants.allows(uuid, "read")
            })
        } else if !access.accounts.is_empty() {
            access.accounts.iter().any(|binding| {
                binding.enabled && binding.account.grants.allows(uuid, "read")
            })
        } else {
            access.device_grants.allows(uuid, "read")
        };
        if allowed {
            targets.push(character.character_id.clone());
        }
    }
    targets
}

async fn inject_message(
    State(state): State<ApiState>,
    AxumPath(plugin_id): AxumPath<String>,
    headers: HeaderMap,
    Json(body): Json<InjectRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let record = state
        .plugin_manager
        .list_plugins()
        .into_iter()
        .find(|plugin| plugin.id == plugin_id)
        .ok_or_else(|| error_response(StatusCode::NOT_FOUND, "unknown plugin"))?;
    if !record.enabled || record.status != PluginStatus::Loaded {
        return Err(error_response(
            StatusCode::NOT_FOUND,
            "plugin is not enabled",
        ));
    }

    let provided = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("");
    if !state
        .plugin_manager
        .verify_runtime_token(&plugin_id, provided)
    {
        return Err(error_response(
            StatusCode::UNAUTHORIZED,
            "invalid plugin runtime token",
        ));
    }

    let event_type = body.event_type.trim();
    if event_type.is_empty() || event_type.len() > MAX_EVENT_TYPE_BYTES {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "invalid `event_type`",
        ));
    }
    if body.text.trim().is_empty() || body.text.len() > MAX_TEXT_BYTES {
        return Err(error_response(StatusCode::BAD_REQUEST, "invalid `text`"));
    }
    let account = clean_optional(body.account, MAX_ACCOUNT_BYTES, "account")?;
    let dedup_key = clean_optional(body.dedup_key, MAX_DEDUP_KEY_BYTES, "dedup_key")?;
    let characters = state
        .list_characters()
        .map_err(|error| error_response(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let targets = injection_targets(
        record.access.as_ref(),
        record.character_scope.as_deref(),
        record.permissions.get("read") == Some(&true),
        account.as_deref(),
        &characters,
    );
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0);
    let synthetic_rule_id = Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("plugin-runtime-inject:{plugin_id}:{event_type}").as_bytes(),
    );
    let mut injected = 0usize;
    let mut deduped = 0usize;
    for character_id in targets {
        if let Some(key) = &dedup_key {
            let key = match &account {
                Some(account) => format!("{account}:{key}"),
                None => key.clone(),
            };
            if !state
                .plugin_webhooks
                .check_and_record_dedup(&character_id, synthetic_rule_id, &key, now_ms)
            {
                deduped += 1;
                continue;
            }
        }
        state.spawn_owner_push(character_id, body.text.clone());
        injected += 1;
    }
    Ok(Json(json!({
        "accepted": true,
        "injected": injected,
        "deduped": deduped,
    })))
}

#[cfg(test)]
mod tests {
    use super::injection_targets;
    use crate::runtime::CharacterConfig;
    use crate::runtime::plugin_loader::access::Access;
    use serde_json::json;
    use uuid::Uuid;

    fn character(id: &str, uuid: Uuid) -> CharacterConfig {
        CharacterConfig {
            character_uuid: uuid,
            ..CharacterConfig::new(id, id, "", "model")
        }
    }

    #[test]
    fn injection_targets_filters_account_read_grant_and_scope() {
        let alice = Uuid::now_v7();
        let bob = Uuid::now_v7();
        let carol = Uuid::now_v7();
        let characters = vec![
            character("alice", alice),
            character("bob", bob),
            character("carol", carol),
        ];
        let access: Access = serde_json::from_value(json!({
            "accounts": [{
                "account": {
                    "id": "10001",
                    "label": "10001",
                    "devices": [],
                    "grants": {
                        alice.to_string(): ["read", "send"],
                        bob.to_string(): ["send"],
                        carol.to_string(): ["read"]
                    }
                },
                "local_account_id": "10001",
                "enabled": true
            }],
            "device_grants": {}
        }))
        .unwrap();

        assert_eq!(
            injection_targets(Some(&access), None, true, Some("10001"), &characters),
            vec!["alice".to_string(), "carol".to_string()]
        );
        assert!(
            injection_targets(Some(&access), None, false, Some("10001"), &characters).is_empty()
        );
        assert!(injection_targets(Some(&access), None, true, Some("99999"), &characters).is_empty());
        assert_eq!(
            injection_targets(Some(&access), Some("alice"), true, Some("10001"), &characters),
            vec!["alice".to_string()]
        );
        assert!(
            injection_targets(Some(&access), Some("bob"), true, Some("10001"), &characters)
                .is_empty()
        );
    }

    #[test]
    fn injection_targets_supports_device_grants_without_accounts() {
        let alice = Uuid::now_v7();
        let characters = vec![character("alice", alice)];
        let access: Access = serde_json::from_value(json!({
            "accounts": [],
            "device_grants": {
                alice.to_string(): ["read"]
            }
        }))
        .unwrap();

        assert_eq!(
            injection_targets(Some(&access), None, true, None, &characters),
            vec!["alice".to_string()]
        );
    }
}
