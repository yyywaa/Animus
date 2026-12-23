use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::runtime::{NodeConfigPatch, PublicNodeConfig, config::ModelBackend, oauth::chatgpt};

use super::state::ApiState;

pub fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/usage", get(usage))
        .route("/api/v1/diagnostics", get(diagnostics))
        .route("/api/v1/config", get(get_config).patch(patch_config))
        .route("/api/v1/tools", get(list_tools))
}

async fn get_config(State(state): State<ApiState>) -> Json<PublicNodeConfig> {
    Json(state.config_snapshot().to_public())
}

async fn usage(State(state): State<ApiState>) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let rows = state
        .config_snapshot()
        .llm
        .policy
        .totals(&state.store)
        .await
        .map_err(internal_err)?;
    Ok(Json(json!(rows)))
}

async fn diagnostics(
    State(state): State<ApiState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let settings = serde_json::to_value(state.config_snapshot().to_public())
        .map_err(|e| internal_err(e.to_string()))?;
    let policy = &settings["llm"]["policy"];
    let mut db = state
        .store
        .diagnostics(policy["rates"].to_string())
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    db["ledger_bytes"]=serde_json::json!(state.paths.ledger_db.metadata().ok().map(|m|m.len()));
    db["d1_bytes"]=serde_json::json!(state.store.d1_bytes.load(std::sync::atomic::Ordering::Relaxed));
    Ok(Json(state.health.report(
        db,
        policy,
        state.shell_observer.running(),
    )))
}

async fn patch_config(
    State(state): State<ApiState>,
    Json(patch): Json<NodeConfigPatch>,
) -> Result<Json<PublicNodeConfig>, (StatusCode, Json<Value>)> {
    let invalid = |msg: String| (StatusCode::BAD_REQUEST, Json(json!({"error":msg})));
    let models_only = patch.llm.is_some()
        && patch.device_id.is_none()
        && patch.workspace_root.is_none()
        && patch.sandbox.is_none()
        && patch.bash.is_none()
        && patch.cloud.is_none()
        && patch.p2p.is_none();
    let mut affected = Vec::new();
    let updated = {
        let mut guard = state.config.write().unwrap();
        let mut next = guard.clone();
        let deleted = patch.llm.as_ref().and_then(|p| p.delete_connection.clone());
        if let Some(c) = patch.llm.as_ref().and_then(|p| p.connection.as_ref())
            && c.backend == ModelBackend::Chatgpt
            && (c.base_url != chatgpt::RESOURCE
                || state.oauth.get_token(&chatgpt::owner()).is_none())
        {
            return Err(invalid("Sign in with ChatGPT first".into()));
        }
        next.apply_patch(patch).map_err(invalid)?;
        if next.llm != guard.llm {
            for mut ch in state.stored_characters().map_err(internal_err)? {
                let legacy = ch.connection_id.is_none();
                guard.llm.resolve(&mut ch);
                if deleted.is_some() && ch.connection_id == deleted {
                    return Err(invalid(format!("Connection in use by {}", ch.display_name)));
                }
                // Pin old per-character choices before replacing the node default.
                if legacy && ch.connection_id.is_some() {
                    state.save_character(&ch).map_err(internal_err)?;
                }
                let mut after = ch.clone();
                next.llm.resolve(&mut after);
                let old = guard.llm.connection_for(&ch);
                let new = next.llm.connection_for(&after);
                if ch != after || old != new || guard.llm.policy != next.llm.policy {
                    affected.push(ch.scope_key());
                }
            }
        }
        next.save_atomic(&state.config_file_path())
            .map_err(internal_err)?;
        *guard = next.clone();
        next
    };
    if models_only {
        for id in affected {
            state.evict_runtime(&id);
        }
    } else {
        state.evict_all_runtimes();
    }

    Ok(Json(updated.to_public()))
}

#[derive(Debug, Default, Deserialize)]
struct ScopeQuery {
    character_id: Option<String>,
}

async fn list_tools(State(state): State<ApiState>, Query(query): Query<ScopeQuery>) -> Json<Value> {
    let specs: Vec<Value> = state
        .plugins
        .list_specs(query.character_id.as_deref())
        .into_iter()
        .map(|s| {
            json!({
                "name": s.name,
                "signature": s.signature,
                "description": s.description,
            })
        })
        .collect();
    Json(json!({ "tools": specs }))
}

fn internal_err(msg: String) -> (StatusCode, Json<Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": msg })),
    )
}
