use std::fs;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::ApiState;
use crate::core::{
    CoreState, EventEnvelope, EventPayload,
    projects::{self, Change, Item},
};
use crate::runtime::{
    BoxFuture, CapabilitySpec, CharacterConfig, HostCapability, NodeConfig, PluginRegistry,
    SecurityGuardrails,
    tools::{ReadTool, guardrails::resolve_guarded_path},
};
use crate::storage::StoreHandle;

pub(super) fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/characters/{id}/projects", get(list).post(change))
        .route("/api/v1/characters/{id}/projects/{project}/root", put(bind))
}

#[derive(Clone)]
struct Local {
    character: String,
    data: PathBuf,
    config: Arc<RwLock<NodeConfig>>,
    store: StoreHandle,
}

impl Local {
    fn new(state: &ApiState, id: &str) -> Result<Self, String> {
        CharacterConfig::validate_id(id)?;
        Ok(Self {
            character: id.into(),
            data: state.paths.root.clone(),
            config: state.config.clone(),
            store: state.store.clone(),
        })
    }

    fn binding(&self, id: Uuid) -> PathBuf {
        self.data
            .join("project_roots")
            .join(&self.character)
            .join(format!("{id}.json"))
    }

    fn guard(&self) -> SecurityGuardrails {
        let cfg = self.config.read().unwrap();
        SecurityGuardrails::default_for_data_dir(
            Some(&self.data),
            &cfg.bash.extra_denied_paths,
            None,
            cfg.bash.sandbox_enabled,
        )
    }

    fn validate_root(&self, root: &FsPath) -> Result<PathBuf, String> {
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let ws = self
            .config
            .read()
            .unwrap()
            .workspace_root
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !root.starts_with(ws) || !root.is_dir() || self.guard().is_denied(&root) {
            return Err("Choose a folder inside the configured workspace".into());
        }
        Ok(root)
    }

    fn root(&self, id: Uuid) -> Result<PathBuf, String> {
        let data = fs::read(self.binding(id)).map_err(|_| "Choose a local project folder first")?;
        let stored: PathBuf = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
        let root = self.validate_root(&stored)?;
        if root != stored {
            return Err("Bound directory changed; select it again".into());
        }
        Ok(root)
    }

    fn resolve(&self, id: Uuid, path: &str) -> Result<PathBuf, String> {
        let root = self.root(id)?;
        let resolved = resolve_guarded_path(&root, path, &self.guard())?
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !resolved.starts_with(&root) || !resolved.is_file() || self.guard().is_denied(&resolved)
        {
            return Err("File outside authorized project directory".into());
        }
        Ok(resolved)
    }

    async fn events(&self) -> Result<Vec<EventEnvelope>, String> {
        self.store
            .load_for_fold(&self.character)
            .await
            .map_err(|e| e.to_string())
    }
}

type ApiResult = Result<Json<Value>, (StatusCode, String)>;
fn invalid(e: String) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, e)
}

async fn list(State(state): State<ApiState>, Path(id): Path<String>) -> ApiResult {
    state.load_character(&id).map_err(invalid)?;
    let local = Local::new(&state, &id).map_err(invalid)?;
    let projects = projects::fold(&id, &local.events().await.map_err(invalid)?);
    let roots: std::collections::BTreeMap<_, _> = projects
        .keys()
        .filter_map(|key| local.root(*key).ok().map(|path| (*key, path)))
        .collect();
    let jobs = state
        .store
        .project_jobs(id)
        .await
        .map_err(|e| invalid(e.to_string()))?;
    Ok(Json(
        json!({"projects":projects.into_values().rev().collect::<Vec<_>>(),"roots":roots,"jobs":jobs}),
    ))
}

#[derive(Deserialize)]
struct Folder {
    path: Option<PathBuf>,
}

async fn bind(
    State(state): State<ApiState>,
    Path((id, project)): Path<(String, Uuid)>,
    Json(body): Json<Folder>,
) -> ApiResult {
    state.load_character(&id).map_err(invalid)?;
    let local = Local::new(&state, &id).map_err(invalid)?;
    if !projects::fold(&id, &local.events().await.map_err(invalid)?).contains_key(&project) {
        return Err((StatusCode::NOT_FOUND, "Unknown project".into()));
    }
    let target = local.binding(project);
    if let Some(input) = body.path {
        let root = local.validate_root(&input).map_err(invalid)?;
        fs::create_dir_all(target.parent().unwrap()).map_err(|e| invalid(e.to_string()))?;
        let tmp = target.with_extension(Uuid::new_v4().to_string());
        fs::write(
            &tmp,
            serde_json::to_vec(&root).map_err(|e| invalid(e.to_string()))?,
        )
        .and_then(|_| fs::rename(&tmp, &target))
        .map_err(|e| invalid(e.to_string()))?;
    } else if target.exists() {
        fs::remove_file(&target).map_err(|e| invalid(e.to_string()))?;
    }
    Ok(Json(json!(true)))
}

async fn change(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(mut body): Json<Change>,
) -> ApiResult {
    state.load_character(&id).map_err(invalid)?;
    let local = Local::new(&state, &id).map_err(invalid)?;
    let events = local.events().await.map_err(invalid)?;
    let current = projects::fold(&id, &events);
    let missing = || (StatusCode::NOT_FOUND, "Unknown project or entry".to_owned());
    match &mut body {
        Change::Create { .. } => {}
        Change::Link { project, item } => {
            let p = current.get(project).ok_or_else(missing)?;
            match item {
                Item::File { relative } => {
                    let path = local.resolve(*project, relative).map_err(invalid)?;
                    *relative = path
                        .strip_prefix(local.root(*project).map_err(invalid)?)
                        .map_err(|e| invalid(e.to_string()))?
                        .to_str()
                        .ok_or_else(missing)?
                        .replace('\\', "/");
                }
                Item::Experience { id: exp } => {
                    if !CoreState::fold(&id, &events).experiences.contains_key(exp) {
                        return Err(missing());
                    }
                }
                Item::Job { id: job } => {
                    let jobs = state
                        .store
                        .project_jobs(id.clone())
                        .await
                        .map_err(|e| invalid(e.to_string()))?;
                    if !jobs.iter().any(|row| row["id"] == job.to_string()) {
                        return Err(missing());
                    }
                }
                Item::Todo { .. } => {}
            }
            if p.items.values().any(|old| old == item) {
                return Err((StatusCode::CONFLICT, "Already linked".into()));
            }
        }
        Change::Unlink { project, link } => {
            if !current
                .get(project)
                .is_some_and(|p| p.items.contains_key(link))
            {
                return Err(missing());
            }
        }
        Change::Finish { project, link } => {
            if !matches!(
                current.get(project).and_then(|p| p.items.get(link)),
                Some(Item::Todo { .. })
            ) {
                return Err(missing());
            }
        }
        Change::Archive { project } => {
            if !current.contains_key(project) {
                return Err(missing());
            }
        }
    }
    let key = Uuid::now_v7();
    let ev = EventEnvelope::new(
        key,
        id,
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64,
        state.config_snapshot().device_id,
        EventPayload::Project { change: body },
    )
    .map_err(|e| invalid(e.to_string()))?;
    state
        .store
        .append_local(ev)
        .await
        .map_err(|e| invalid(e.to_string()))?;
    state.coordinator.notify_priority_change();
    Ok(Json(json!({"id":key})))
}

struct Tool(Local, &'static str);

impl HostCapability for Tool {
    fn spec(&self) -> CapabilitySpec {
        let (signature, description) = match self.1 {
            "project.list" => (
                "{} -> { projects }",
                "List this character's active projects.",
            ),
            "project.open" => (
                "{ id: string } -> { project, folder_bound }",
                "Read the project brief, tasks, relative files and experience IDs. Use experience.open for conversation details.",
            ),
            _ => (
                "{ id: string, link: string, offset?: number, limit?: number } -> { content }",
                "Read a linked file from the folder explicitly bound on this machine.",
            ),
        };
        CapabilitySpec {
            name: self.1.into(),
            signature: signature.into(),
            description: description.into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let local = self.0.clone();
        let action = self.1;
        Box::pin(async move {
            let mut catalog = projects::fold(&local.character, &local.events().await?);
            if action == "project.list" {
                return Ok(
                    json!({"projects":catalog.values().map(|p|json!({"id":p.id,"name":p.name})).collect::<Vec<_>>()}),
                );
            }
            let id =
                serde_json::from_value(args["id"].clone()).map_err(|_| "Invalid project ID")?;
            let project = catalog.remove(&id).ok_or("Unknown project")?;
            if action == "project.open" {
                let jobs = local
                    .store
                    .project_jobs(local.character.clone())
                    .await
                    .map_err(|e| e.to_string())?;
                let linked: Vec<_> = jobs
                    .into_iter()
                    .filter(|job| {
                        project
                            .items
                            .values()
                            .any(|v| matches!(v,Item::Job{id} if job["id"] == id.to_string()))
                    })
                    .collect();
                return Ok(
                    json!({"project":project,"folder_bound":local.root(id).is_ok(),"jobs":linked}),
                );
            }
            let link: Uuid =
                serde_json::from_value(args["link"].clone()).map_err(|_| "Invalid link")?;
            let Some(Item::File { relative }) = project.items.get(&link) else {
                return Err("File is not linked".into());
            };
            let path = local.resolve(id, relative)?;
            let tool = ReadTool::with_guardrails(local.root(id)?, local.guard());
            tool.invoke(json!({"path":path,"offset":args["offset"],"limit":args["limit"]}))
                .await
        })
    }
}

pub(super) fn register(state: &ApiState, plugins: &PluginRegistry, id: &str) -> Result<(), String> {
    let local = Local::new(state, id)?;
    let tools: Vec<Arc<dyn HostCapability>> = ["project.list", "project.open", "project.read"]
        .into_iter()
        .map(|name| Arc::new(Tool(local.clone(), name)) as Arc<dyn HostCapability>)
        .collect();
    plugins.register_plugin("core.projects", Some(id.into()), tools)?;
    Ok(())
}
