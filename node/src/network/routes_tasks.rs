use super::ApiState;
use axum::{Json, Router, extract::{Path, State}, http::StatusCode, routing::{get, post}};
use serde_json::{Value, json};

pub(super) fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/tasks", get(list))
        .route("/api/v1/tasks/{id}/cancel", post(cancel))
}

async fn list(State(state): State<ApiState>) -> Result<Json<Value>, StatusCode> {
    let mut tasks = state.store.task_list().await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if let Some(manager) = state.task_manager {
        for task in &mut tasks {
            // A missing finish marker is not evidence that a process survived a restart.
            if task.finished.is_none() && manager.is_running(&task.id) {
                task.status = "running".into();
            }
        }
    }
    Ok(Json(json!(tasks)))
}

async fn cancel(State(state): State<ApiState>, Path(id): Path<String>) -> Result<Json<Value>, StatusCode> {
    let manager = state.task_manager.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    manager.kill(&id).map(Json).map_err(|_| StatusCode::NOT_FOUND)
}
