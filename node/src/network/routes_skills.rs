use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::core::{
    EventEnvelope, EventPayload, SkillActor, SkillChangeOp, normalize_skill_slug,
    parse_skill_frontmatter, validate_skill_path,
};

use super::ApiState;

pub(super) fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/characters/{id}/skills", get(list_skills))
        .route("/api/v1/characters/{id}/skills/files", post(upsert_skill_file))
        .route(
            "/api/v1/characters/{id}/skills/{slug}/files",
            delete(delete_skill_file),
        )
        .route("/api/v1/characters/{id}/skills/{slug}", delete(delete_skill))
}

fn resolve_char(state: &ApiState, id: &str) -> Result<(Uuid, String), (StatusCode, String)> {
    let cfg = state
        .load_character(id)
        .map_err(|e| (StatusCode::NOT_FOUND, e))?;
    Ok((cfg.resolved_uuid(), cfg.scope_key()))
}

async fn list_skills(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let (char_uuid, scope_key) = resolve_char(&state, &id)?;
    let core = state
        .store
        .load_core_state(char_uuid)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut skills = Vec::new();
    for ps in state.plugins.list_plugin_skills(Some(&scope_key)) {
        skills.push(json!({
            "slug": ps.slug,
            "name": ps.name,
            "description": ps.description,
            "source": format!("plugin:{}", ps.plugin_id),
            "readonly": true,
            "files": ps.files,
        }));
    }
    for doc in core.skills.values() {
        skills.push(json!({
            "slug": doc.slug,
            "name": doc.name,
            "description": doc.description,
            "source": "self",
            "readonly": false,
            "files": doc.files,
            "updated_at": doc.updated_at,
            "updated_by": doc.updated_by,
        }));
    }

    let mut audit = core.skill_audit;
    audit.reverse();

    Ok(Json(json!({
        "skills": skills,
        "audit": audit,
    })))
}

#[derive(Deserialize)]
struct UpsertFileBody {
    slug: String,
    #[serde(default = "default_main_path")]
    path: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    content: String,
    #[serde(default)]
    reason: String,
}

fn default_main_path() -> String {
    "SKILL.md".to_string()
}

async fn upsert_skill_file(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<UpsertFileBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let (char_uuid, scope_key) = resolve_char(&state, &id)?;
    let slug = normalize_skill_slug(&body.slug)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, format!("invalid slug `{}`", body.slug)))?;
    if state.plugins.get_plugin_skill(&slug, Some(&scope_key)).is_some() {
        return Err((
            StatusCode::FORBIDDEN,
            format!("skill `{slug}` belongs to a read-only plugin package"),
        ));
    }
    let path = validate_skill_path(&body.path, true)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let (fm_name, fm_desc) = if path == "SKILL.md" {
        parse_skill_frontmatter(&body.content)
    } else {
        (None, None)
    };
    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(fm_name);
    let description = body
        .description
        .as_deref()
        .map(str::trim)
        .map(str::to_string)
        .or(fm_desc);
    let reason = if body.reason.trim().is_empty() {
        format!("Updated `{slug}/{path}` via desktop UI")
    } else {
        body.reason.trim().to_string()
    };

    let event_id = append_user_skill_change(
        &state,
        &id,
        char_uuid,
        SkillChangeOp::UpsertFile {
            slug: slug.clone(),
            path: path.clone(),
            name,
            description,
            content: body.content,
        },
        reason,
    )
    .await?;

    Ok(Json(json!({ "event_id": event_id, "slug": slug, "path": path })))
}

#[derive(Deserialize)]
struct DeleteFileQuery {
    path: String,
    #[serde(default)]
    reason: String,
}

async fn delete_skill_file(
    State(state): State<ApiState>,
    Path((id, slug)): Path<(String, String)>,
    Query(q): Query<DeleteFileQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let (char_uuid, _) = resolve_char(&state, &id)?;
    let norm_slug = normalize_skill_slug(&slug)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, format!("invalid slug `{slug}`")))?;
    let path = validate_skill_path(&q.path, false)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let reason = if q.reason.trim().is_empty() {
        format!("Deleted `{norm_slug}/{path}` via desktop UI")
    } else {
        q.reason.trim().to_string()
    };
    let event_id = append_user_skill_change(
        &state,
        &id,
        char_uuid,
        SkillChangeOp::DeleteFile {
            slug: norm_slug,
            path,
        },
        reason,
    )
    .await?;
    Ok(Json(json!({ "event_id": event_id, "deleted": true })))
}

#[derive(Deserialize)]
struct DeleteSkillQuery {
    #[serde(default)]
    reason: String,
}

async fn delete_skill(
    State(state): State<ApiState>,
    Path((id, slug)): Path<(String, String)>,
    Query(q): Query<DeleteSkillQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let (char_uuid, _) = resolve_char(&state, &id)?;
    let norm_slug = normalize_skill_slug(&slug)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, format!("invalid slug `{slug}`")))?;
    let reason = if q.reason.trim().is_empty() {
        format!("Deleted skill `{norm_slug}` via desktop UI")
    } else {
        q.reason.trim().to_string()
    };
    let event_id = append_user_skill_change(
        &state,
        &id,
        char_uuid,
        SkillChangeOp::DeleteSkill { slug: norm_slug },
        reason,
    )
    .await?;
    Ok(Json(json!({ "event_id": event_id, "deleted": true })))
}

async fn append_user_skill_change(
    state: &ApiState,
    character_id: &str,
    char_uuid: Uuid,
    op: SkillChangeOp,
    reason: String,
) -> Result<Uuid, (StatusCode, String)> {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let event_id = Uuid::now_v7();
    let envelope = EventEnvelope::new(
        event_id,
        char_uuid,
        now_ms,
        state.config_snapshot().device_id,
        EventPayload::SkillChanged {
            op,
            actor: SkillActor::User,
            reason,
        },
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    state
        .store
        .append_local(envelope)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    state.evict_runtime(character_id);
    state.coordinator.notify_priority_change();
    Ok(event_id)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::sync::{Arc, RwLock};

    use serde_json::json;
    use uuid::Uuid;

    use crate::core::{
        CoreState, EventEnvelope, EventPayload, ExperienceKind, SkillActor, SkillChangeOp,
    };
    use crate::runtime::{
        PluginManager, PluginRegistry, SecurityGuardrails, register_skill_tools_for_uuid,
    };
    use crate::storage::{DataPaths, LocalVault, SqliteStore, StoreHandle, VaultUnlockMode};

    #[tokio::test]
    async fn plugin_bundle_loads_tools_and_skills_and_agent_crud_records_audit() {
        let root = std::env::temp_dir().join(format!("animus-skills-test-{}", Uuid::new_v4()));
        let paths = DataPaths::from_root(root.clone());
        paths.ensure_dirs().unwrap();
        let vault = LocalVault::unlock_or_init(
            &root.join("vault.enc"),
            VaultUnlockMode::KeyFile(root.join("vault.key")),
        )
        .unwrap();
        let db_key = vault.db_key();
        let char_uuid = Uuid::now_v7();
        let vault_arc = Arc::new(RwLock::new(vault));
        vault_arc
            .write()
            .unwrap()
            .ensure_character_dek(char_uuid)
            .unwrap();
        let store = StoreHandle::spawn(
            SqliteStore::open_encrypted(&paths.ledger_db, db_key, vault_arc).unwrap(),
        );

        // 1. Create a multi-integration `bundle` plugin with JS tool + skill (`SKILL.md` + `refs/`).
        let pkg_dir = root.join("plugins").join("chem-bundle");
        fs::create_dir_all(pkg_dir.join("skills/dft-guide/refs")).unwrap();
        fs::write(
            pkg_dir.join("manifest.json"),
            r#"{
                "id": "chem-bundle",
                "name": "Chem Bundle",
                "kind": "bundle",
                "scope": "global",
                "entry": "index.js",
                "capabilities": [{ "name": "chem.ping", "description": "Ping test" }]
            }"#,
        )
        .unwrap();
        fs::write(pkg_dir.join("index.js"), "export function ping() { return { ok: true }; }")
            .unwrap();
        fs::write(
            pkg_dir.join("skills/dft-guide/SKILL.md"),
            "---\nname: DFT Guide\ndescription: How to run DFT cleanly\n---\n# Core steps\nCheck imaginary freq.\n",
        )
        .unwrap();
        fs::write(
            pkg_dir.join("skills/dft-guide/refs/errors.md"),
            "# Common SCF errors\nUse damp or xqc.\n",
        )
        .unwrap();

        let registry = PluginRegistry::new();
        let guardrails = SecurityGuardrails::default_for_data_dir(Some(&root), &[], None, true);
        let pm = PluginManager::new(&root, registry.clone(), guardrails.clone());
        let summary = pm.reload_all().await;
        assert!(summary.errors.is_empty(), "errors: {:?}", summary.errors);
        assert!(summary.loaded.contains(&"chem-bundle".to_string()));
        assert_eq!(registry.list_plugin_skills(None).len(), 1);
        assert!(registry.list_specs(None).iter().any(|s| s.name == "chem.ping"));

        // 2. Register character skill tools and seed an owner Direct experience + a Group experience.
        register_skill_tools_for_uuid(&registry, char_uuid, "cloudra", "mac", store.clone())
            .unwrap();
        let direct_exp = Uuid::now_v7();
        let group_exp = Uuid::now_v7();
        store
            .append_local(
                EventEnvelope::new(
                    Uuid::now_v7(),
                    char_uuid,
                    1_000,
                    "mac",
                    EventPayload::ExperienceCreated {
                        category: crate::core::ExperienceCategory::Conversation,
                        experience_id: direct_exp,
                        title: Some("Owner chat".into()),
                        summary: None,
                        kind: ExperienceKind::Direct {
                            peer_user_id: "usr_owner".into(),
                        },
                        participants: BTreeSet::from(["usr_owner".into()]),
                        tags: BTreeSet::new(),
                    },
                )
                .unwrap(),
            )
            .await
            .unwrap();
        store
            .append_local(
                EventEnvelope::new(
                    Uuid::now_v7(),
                    char_uuid,
                    1_100,
                    "mac",
                    EventPayload::ExperienceCreated {
                        category: crate::core::ExperienceCategory::Conversation,
                        experience_id: group_exp,
                        title: Some("Group chat".into()),
                        summary: None,
                        kind: ExperienceKind::Group,
                        participants: BTreeSet::from(["usr_owner".into(), "usr_bob".into()]),
                        tags: BTreeSet::new(),
                    },
                )
                .unwrap(),
            )
            .await
            .unwrap();

        // Agent cannot overwrite read-only plugin skill.
        assert!(
            registry
                .invoke_in_experience(
                    "skill.upsert_file",
                    json!({ "slug": "dft-guide", "content": "hack", "reason": "overwrite" }),
                    Some("cloudra".into()),
                    Some(direct_exp),
                )
                .await
                .is_err()
        );

        // Agent creates a multi-file self skill with `SKILL.md` + `refs/pitfalls.md`.
        registry
            .invoke_in_experience(
                "skill.upsert_file",
                json!({
                    "slug": "rust-debug",
                    "path": "SKILL.md",
                    "name": "Rust Debugging",
                    "description": "Systematic borrow-checker & SQLCipher debugging",
                    "content": "# Workflow\nRead compiler span first.",
                    "reason": "Distilled from repeated SQLCipher transaction debugging"
                }),
                Some("cloudra".into()),
                Some(direct_exp),
            )
            .await
            .unwrap();
        registry
            .invoke_in_experience(
                "skill.upsert_file",
                json!({
                    "slug": "rust-debug",
                    "path": "refs/pitfalls.md",
                    "content": "# Pitfall\nClone Arc<RwLock<LocalVault>> before conn.transaction().",
                    "reason": "Document borrow split error pattern"
                }),
                Some("cloudra".into()),
                Some(direct_exp),
            )
            .await
            .unwrap();

        // Group context only sees the plugin skill, never the private self skill.
        let group_list = registry
            .invoke_in_experience(
                "skill.list",
                json!({}),
                Some("cloudra".into()),
                Some(group_exp),
            )
            .await
            .unwrap();
        let group_slugs: Vec<&str> = group_list["skills"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["slug"].as_str())
            .collect();
        assert_eq!(group_slugs, vec!["dft-guide"]);

        // Owner Direct context sees both skills and can read `refs/pitfalls.md` and plugin `refs/errors.md`.
        let ref_doc = registry
            .invoke_in_experience(
                "skill.read",
                json!({ "slug": "rust-debug", "path": "refs/pitfalls.md" }),
                Some("cloudra".into()),
                Some(direct_exp),
            )
            .await
            .unwrap();
        assert!(ref_doc["content"].as_str().unwrap().contains("Clone Arc"));

        let plugin_ref = registry
            .invoke_in_experience(
                "skill.read",
                json!({ "slug": "dft-guide", "path": "refs/errors.md" }),
                Some("cloudra".into()),
                Some(direct_exp),
            )
            .await
            .unwrap();
        assert!(plugin_ref["content"].as_str().unwrap().contains("damp"));

        // Audit trail captured both Agent mutations with reasons.
        let events = store.load_events(char_uuid).await.unwrap();
        let folded = CoreState::fold(char_uuid, &events);
        assert_eq!(folded.skill_audit.len(), 2);
        assert_eq!(folded.skill_audit[0].actor, SkillActor::Agent);
        assert!(matches!(
            folded.skill_audit[1].op,
            SkillChangeOp::UpsertFile { ref path, .. } if path == "refs/pitfalls.md"
        ));

        // Unregistering the bundle removes both tools and plugin skills atomically.
        registry.unregister_plugin_all_scopes("chem-bundle").unwrap();
        assert!(registry.list_plugin_skills(None).is_empty());
        assert!(!registry.list_specs(None).iter().any(|s| s.name == "chem.ping"));

        // The built-in guide must work from its shipped files in an actual nest.
        crate::runtime::register_plugin_reload_tool(&registry, pm.clone()).unwrap();
        let register_nest = |device| {
            crate::runtime::tools::skills::habitat::register(
                &registry, char_uuid, "cloudra".into(), device, store.clone(),
                pm.plugins_dir().to_owned(),
            ).unwrap();
        };
        register_nest("mac");
        let call = |name, args, exp| {
            registry.invoke_in_experience(name, args, Some("cloudra".into()), Some(exp))
        };
        let here = call("habitat.here", json!({}), direct_exp).await.unwrap();
        assert_eq!(here["plugins_dir"], json!(pm.plugins_dir()));
        let dir = std::path::Path::new(here["plugins_dir"].as_str().unwrap()).join("first-light");
        registry.register_plugin(
            "core.coding", None,
            vec![Arc::new(crate::runtime::tools::WriteTool::with_guardrails(root.clone(), guardrails))],
        ).unwrap();
        for file in ["index.js", "manifest.json"] {
            let example = call(
                "skill.read",
                json!({"slug":"animus-habitat","path":format!("refs/{file}")}),
                direct_exp,
            ).await.unwrap();
            assert_eq!(example["readonly"], true);
            call("write", json!({"path":dir.join(file), "content":example["content"]}), direct_exp)
                .await.unwrap();
        }
        let reload = call("plugins.reload", json!({}), direct_exp).await.unwrap();
        assert_eq!(reload["errors"], json!({}));
        let reply = call("first-light.greet", json!({}), direct_exp).await.unwrap();
        assert_eq!(reply["greeting"], "Good morning, little ghost.");

        let note = json!({"notes":"First Light works here", "reason":"tested locally"});
        assert!(call("habitat.record", note.clone(), group_exp).await.is_err());
        call("habitat.record", note.clone(), direct_exp).await.unwrap();
        assert!(call("habitat.here", json!({}), group_exp).await.is_err());
        let page = json!({"slug":here["slug"]});
        assert!(call("skill.read", page.clone(), group_exp).await.is_err());
        register_nest("vps");
        let away = call("habitat.here", json!({}), direct_exp).await.unwrap();
        assert_ne!(here["slug"], away["slug"]);
        assert!(away["notes"].is_null());
        let mac = call("skill.read", page, direct_exp).await.unwrap();
        assert_eq!(mac["content"], note["notes"]);
        register_nest("mac");
        let home = call("habitat.here", json!({}), direct_exp).await.unwrap();
        assert_eq!(home["notes"], note["notes"]);

        let _ = fs::remove_dir_all(root);
    }
}
