use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use super::state::ApiState;

pub(super) fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/jobs/{character}", get(list_jobs).post(create_job))
        .route("/api/v1/jobs/{character}/{id}", post(control_job))
        .route("/api/v1/tasks", get(list))
        .route("/api/v1/tasks/{id}/cancel", post(cancel))
        .route("/api/v1/tasks/{id}/pause", post(pause))
}

async fn list(State(state): State<ApiState>) -> Result<Json<Value>, StatusCode> {
    let mut tasks = state
        .store
        .task_list()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if let Some(manager) = state.task_manager {
        for task in &mut tasks {
            // A missing finish marker is not evidence that a process survived a restart.
            if task.finished.is_none()
                && let Some(status) = manager.live_status(&task.id)
            {
                task.status = status.into();
            }
        }
    }
    Ok(Json(json!(tasks)))
}

async fn pause(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(paused): Json<bool>,
) -> Result<Json<bool>, StatusCode> {
    let manager = state
        .task_manager
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    manager
        .set_paused(&id, paused)
        .await
        .map_err(|_| StatusCode::CONFLICT)?;
    Ok(Json(true))
}

async fn cancel(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    let manager = state
        .task_manager
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    manager
        .kill(&id)
        .map(Json)
        .map_err(|_| StatusCode::NOT_FOUND)
}

async fn list_jobs(
    State(state): State<ApiState>,
    Path(character): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let jobs = state
        .list_jobs_for_character(&character)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({
        "device": state.config_snapshot().device_id,
        "jobs": jobs,
    })))
}

async fn create_job(
    State(state): State<ApiState>,
    Path(character): Path<String>,
    Json(body): Json<super::jobs::NewJob>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let id = state
        .create_job(&character, body)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "id": id })))
}

async fn control_job(
    State(state): State<ApiState>,
    Path((character, id)): Path<(String, uuid::Uuid)>,
    Json(command): Json<super::jobs::Command>,
) -> Result<Json<bool>, (StatusCode, String)> {
    state
        .control_job(&character, id, command)
        .await
        .map_err(|e| (StatusCode::CONFLICT, e))?;
    Ok(Json(true))
}
