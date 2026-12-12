use axum::{Router, Json, extract::{Query, State}, http::StatusCode, routing::{get, post}};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use super::ApiState;
use crate::runtime::{SecurityGuardrails, tools::guardrails::resolve_guarded_path};

pub(super) fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/vault", get(list).post(upload))
        .route("/api/v1/vault/download", post(download))
        .route("/api/v1/vault/local", get(local_backups))
}

#[derive(Deserialize)]
struct Page { page: u32 }

type ResultJson = Result<Json<Value>, (StatusCode, String)>;

fn unavailable() -> (StatusCode, String) {
    (StatusCode::SERVICE_UNAVAILABLE, "Cloud sync not configured".into())
}

async fn local_backups(State(state): State<ApiState>) -> ResultJson {
    let mut files = Vec::new();
    let entries = std::fs::read_dir(&state.paths.backups_dir)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR,e.to_string()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "animus")
            && entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            files.push(path);
        }
    }
    files.sort_unstable_by(|a,b| b.cmp(a));
    Ok(Json(json!(files)))
}

async fn list(State(state): State<ApiState>, Query(page): Query<Page>) -> ResultJson {
    let cloud = state.coordinator.cloud_client().ok_or_else(unavailable)?;
    let rows = cloud.vault_list(page.page).await.map_err(|e| (StatusCode::BAD_GATEWAY,e))?;
    Ok(Json(json!(rows)))
}

#[derive(Deserialize)]
struct Upload { path: String }

async fn upload(State(state): State<ApiState>, Json(body): Json<Upload>) -> ResultJson {
    let _lock = state.vault_lock.try_lock().map_err(|_| (StatusCode::CONFLICT,"Transfer busy".into()))?;
    let cloud = state.coordinator.cloud_client().ok_or_else(unavailable)?;
    let cfg = state.config_snapshot();
    let canonical = std::fs::canonicalize(&body.path).map_err(|e| (StatusCode::BAD_REQUEST,e.to_string()))?;
    let archive = state.paths.backups_dir.symlink_metadata().is_ok_and(|m| m.is_dir())
        && canonical.parent() == state.paths.backups_dir.canonicalize().ok().as_deref();
    let path = if archive {
        canonical
    } else {
        let guard = SecurityGuardrails::default_for_data_dir(
            Some(state.paths.root()), &cfg.bash.extra_denied_paths, None, true,
        );
        let path = resolve_guarded_path(&cfg.workspace_root, &body.path, &guard)
            .map_err(|e| (StatusCode::FORBIDDEN,e))?;
        if !cfg.workspace_root.canonicalize().is_ok_and(|root| canonical.starts_with(root))
            || canonical != path || !canonical.is_file() {
            return Err((StatusCode::FORBIDDEN, "Choose a regular file inside your workspace".into()));
        }
        canonical
    };
    let row = cloud.vault_upload(path, archive).await.map_err(|e| (StatusCode::BAD_GATEWAY,e))?;
    Ok(Json(json!(row)))
}

#[derive(Deserialize)]
struct Download { id: Uuid }

async fn download(State(state): State<ApiState>, Json(body): Json<Download>) -> ResultJson {
    let _lock = state.vault_lock.try_lock().map_err(|_| (StatusCode::CONFLICT,"Transfer busy".into()))?;
    let cloud = state.coordinator.cloud_client().ok_or_else(unavailable)?;
    let path = cloud.vault_download(&state.paths, body.id).await.map_err(|e| (StatusCode::BAD_GATEWAY,e))?;
    Ok(Json(json!({"path":path})))
}
