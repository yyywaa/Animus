use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::runtime::{NodeConfigPatch, PublicNodeConfig};

use super::state::ApiState;

pub fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/usage", get(usage))
        .route("/api/v1/config", get(get_config).patch(patch_config))
        .route("/api/v1/tools", get(list_tools))
}

async fn get_config(State(state): State<ApiState>) -> Json<PublicNodeConfig> {
    Json(state.config_snapshot().to_public())
}

async fn usage(State(state): State<ApiState>) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let rows = state.config_snapshot().llm.policy.totals(&state.store).await.map_err(internal_err)?;
    Ok(Json(json!(rows)))
}

async fn patch_config(
    State(state): State<ApiState>,
    Json(patch): Json<NodeConfigPatch>,
) -> Result<Json<PublicNodeConfig>, (StatusCode, Json<Value>)> {
    let updated = {
        let mut guard = state.config.write().unwrap();
        guard.apply_patch(patch);
        guard.clone()
    };

    updated
        .save_atomic(&state.config_file_path())
        .map_err(internal_err)?;
    state.evict_all_runtimes();

    Ok(Json(updated.to_public()))
}

#[derive(Debug, Default, Deserialize)]
struct ScopeQuery {
    character_id: Option<String>,
}

async fn list_tools(
    State(state): State<ApiState>,
    Query(query): Query<ScopeQuery>,
) -> Json<Value> {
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
