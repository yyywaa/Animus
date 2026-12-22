//! Agent-facing Skill tools (`skill.list`, `skill.read`, `skill.upsert_file`,
//! `skill.delete_file`, `skill.delete`) and prompt directory formatter.
//!
//! - Read-only plugin skills (shipped inside any Plugin bundle) are visible everywhere
//!   the plugin is scoped.
//! - Character self-authored skills are strictly owner-private (never exposed in Group
//!   or external friend contexts) and every mutation is recorded as an immutable
//!   `EventPayload::SkillChanged` event with `actor: SkillActor::Agent` and `reason`.

pub mod habitat;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use uuid::Uuid;

use crate::core::{
    CoreState, EventEnvelope, EventPayload, ExperienceKind, SkillActor, SkillChangeOp,
    normalize_skill_slug, parse_skill_frontmatter, validate_skill_path,
};
use crate::runtime::plugin::{BoxFuture, CapabilitySpec, HostCapability, PluginRegistry};
use crate::storage::StoreHandle;

pub const CORE_SKILLS_PLUGIN_ID: &str = "core.skills";

pub fn register_skill_tools_for_uuid(
    registry: &PluginRegistry,
    character_uuid: Uuid,
    scope_key: impl Into<String>,
    device_id: impl Into<String>,
    store: StoreHandle,
) -> Result<(), String> {
    let scope_key = scope_key.into();
    let ctx = SkillToolContext {
        character_uuid,
        scope_key: scope_key.clone(),
        device_id: device_id.into(),
        store,
        plugins: registry.clone(),
    };
    let capabilities: Vec<Arc<dyn HostCapability>> = vec![
        Arc::new(SkillListTool(ctx.clone())),
        Arc::new(SkillReadTool(ctx.clone())),
        Arc::new(SkillUpsertFileTool(ctx.clone())),
        Arc::new(SkillDeleteFileTool(ctx.clone())),
        Arc::new(SkillDeleteTool(ctx)),
    ];
    registry.register_plugin(CORE_SKILLS_PLUGIN_ID, Some(scope_key), capabilities)?;
    Ok(())
}

/// Formats a compact, cache-friendly Skill directory and methodology guidance
/// for injection into the character's system instructions.
pub fn describe_skills_for_context(
    state: &CoreState,
    plugins: &PluginRegistry,
    scope_key: &str,
    include_self_skills: bool,
) -> String {
    let plugin_skills = plugins.list_plugin_skills(Some(scope_key));
    let mut lines = vec![
        "[available_skills] Skills are reusable methodology guides (`SKILL.md` + optional `refs/*` files).".to_string(),
        "Call `await callTool(\"skill.read\", { slug, path? })` before starting a task that matches an existing skill. Only maintain your own skills via `skill.upsert_file` / `skill.delete_file` / `skill.delete` when you discover genuinely reusable methodology or non-obvious troubleshooting lessons (never log trivial one-off Q&A), and always provide a clear `reason` for user auditability.".to_string(),
    ];

    let mut count = 0usize;
    for ps in &plugin_skills {
        let ref_count = ps.files.len().saturating_sub(1);
        let desc = if ps.description.is_empty() {
            "(no description)"
        } else {
            ps.description.as_str()
        };
        lines.push(format!(
            "- skill://{} [plugin:{}, readonly, {} refs]: {} — {}",
            ps.slug, ps.plugin_id, ref_count, ps.name, desc
        ));
        count += 1;
    }

    if include_self_skills {
        for doc in state.skills.values() {
            let ref_count = doc.files.len().saturating_sub(1);
            let desc = if doc.description.is_empty() {
                "(no description)"
            } else {
                doc.description.as_str()
            };
            lines.push(format!(
                "- skill://{} [self, {} refs]: {} — {}",
                doc.slug, ref_count, doc.name, desc
            ));
            count += 1;
        }
    }

    if count == 0 {
        lines.push("- (none yet — use `skill.upsert_file` when a reusable methodology emerges)".to_string());
    }
    lines.join("\n")
}

#[derive(Clone)]
struct SkillToolContext {
    character_uuid: Uuid,
    scope_key: String,
    device_id: String,
    store: StoreHandle,
    plugins: PluginRegistry,
}

impl SkillToolContext {
    async fn load_state(&self) -> Result<CoreState, String> {
        let events = self
            .store
            .load_events(self.character_uuid)
            .await
            .map_err(|e| format!("failed to load events: {e}"))?;
        Ok(CoreState::fold(self.character_uuid, &events))
    }

    fn is_owner_direct_context(state: &CoreState, active_experience_id: Option<Uuid>) -> bool {
        let Some(exp_id) = active_experience_id else {
            return false;
        };
        let Some(exp) = state.experiences.get(&exp_id) else {
            return false;
        };
        match &exp.kind {
            ExperienceKind::Direct { peer_user_id } => {
                state.policy.owner_user_id.is_empty() || peer_user_id == &state.policy.owner_user_id
            }
            ExperienceKind::Group => false,
        }
    }

    async fn append_change(&self, op: SkillChangeOp, reason: String) -> Result<Uuid, String> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let event_id = Uuid::now_v7();
        let envelope = EventEnvelope::new(
            event_id,
            self.character_uuid,
            now_ms,
            self.device_id.clone(),
            EventPayload::SkillChanged {
                op,
                actor: SkillActor::Agent,
                reason,
            },
        )
        .map_err(|e| format!("invalid skill change: {e}"))?;
        self.store
            .append_local(envelope)
            .await
            .map_err(|e| format!("failed to persist skill change: {e}"))?;
        Ok(event_id)
    }
}

struct SkillListTool(SkillToolContext);

impl HostCapability for SkillListTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "skill.list".into(),
            signature: "{} -> { skills }".into(),
            description: "List all available skills (read-only plugin skills and character self-maintained skills) along with their files.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(args, None, None)
    }

    fn invoke_with_context(
        &self,
        _args: Value,
        _character_id: Option<&str>,
        experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let state = ctx.load_state().await?;
            let allow_self = SkillToolContext::is_owner_direct_context(&state, experience_id);
            let mut merged: BTreeMap<String, Value> = BTreeMap::new();

            for ps in ctx.plugins.list_plugin_skills(Some(&ctx.scope_key)) {
                let files: Vec<String> = ps.files.keys().cloned().collect();
                merged.insert(
                    ps.slug.clone(),
                    json!({
                        "slug": ps.slug,
                        "uri": format!("skill://{}", ps.slug),
                        "name": ps.name,
                        "description": ps.description,
                        "source": format!("plugin:{}", ps.plugin_id),
                        "readonly": true,
                        "files": files,
                    }),
                );
            }

            if allow_self {
                for doc in state.skills.values() {
                    let files: Vec<String> = doc.files.keys().cloned().collect();
                    merged.insert(
                        doc.slug.clone(),
                        json!({
                            "slug": doc.slug,
                            "uri": format!("skill://{}", doc.slug),
                            "name": doc.name,
                            "description": doc.description,
                            "source": "self",
                            "readonly": false,
                            "files": files,
                            "updated_at": doc.updated_at,
                            "updated_by": doc.updated_by,
                        }),
                    );
                }
            }

            Ok(json!({ "skills": merged.into_values().collect::<Vec<_>>() }))
        })
    }
}

struct SkillReadTool(SkillToolContext);

impl HostCapability for SkillReadTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "skill.read".into(),
            signature: "{ slug: string, path?: string } -> { slug, path, name, description, source, readonly, content, files }".into(),
            description: "Read a skill's `SKILL.md` (default) or a specific `refs/<rel_path>` file.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(args, None, None)
    }

    fn invoke_with_context(
        &self,
        args: Value,
        _character_id: Option<&str>,
        experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let raw_slug = args
                .get("slug")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `slug`".to_string())?;
            let slug = normalize_skill_slug(raw_slug.trim_start_matches("skill://"))
                .ok_or_else(|| format!("invalid skill slug `{raw_slug}`"))?;
            let raw_path = args.get("path").and_then(Value::as_str).unwrap_or("SKILL.md");
            let path = validate_skill_path(raw_path, true).map_err(|e| e.to_string())?;

            let state = ctx.load_state().await?;
            let allow_self = SkillToolContext::is_owner_direct_context(&state, experience_id);

            if allow_self && let Some(doc) = state.skills.get(&slug) {
                let content = doc
                    .files
                    .get(&path)
                    .ok_or_else(|| format!("file `{path}` not found in skill `{slug}`"))?;
                return Ok(json!({
                    "slug": doc.slug,
                    "path": path,
                    "name": doc.name,
                    "description": doc.description,
                    "source": "self",
                    "readonly": false,
                    "content": content,
                    "files": doc.files.keys().collect::<Vec<_>>(),
                }));
            }

            if let Some(ps) = ctx.plugins.get_plugin_skill(&slug, Some(&ctx.scope_key)) {
                let content = ps
                    .files
                    .get(&path)
                    .ok_or_else(|| format!("file `{path}` not found in plugin skill `{slug}`"))?;
                return Ok(json!({
                    "slug": ps.slug,
                    "path": path,
                    "name": ps.name,
                    "description": ps.description,
                    "source": format!("plugin:{}", ps.plugin_id),
                    "readonly": true,
                    "content": content,
                    "files": ps.files.keys().collect::<Vec<_>>(),
                }));
            }

            Err(format!("skill `{slug}` not found"))
        })
    }
}

struct SkillUpsertFileTool(SkillToolContext);

impl HostCapability for SkillUpsertFileTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "skill.upsert_file".into(),
            signature: "{ slug: string, path?: 'SKILL.md'|'refs/...', name?: string, description?: string, content: string, reason: string } -> { event_id, slug, path }".into(),
            description: "Create or update `SKILL.md` or a `refs/` file in one of your own skills. Always provide a concise `reason` for user audit logs. Cannot modify read-only plugin skills.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(args, None, None)
    }

    fn invoke_with_context(
        &self,
        args: Value,
        _character_id: Option<&str>,
        experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let state = ctx.load_state().await?;
            if !SkillToolContext::is_owner_direct_context(&state, experience_id) {
                return Err("forbidden: self skills can only be modified in owner direct context".into());
            }
            let raw_slug = args
                .get("slug")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `slug`".to_string())?;
            let slug = normalize_skill_slug(raw_slug.trim_start_matches("skill://"))
                .ok_or_else(|| format!("invalid skill slug `{raw_slug}`"))?;
            if ctx.plugins.get_plugin_skill(&slug, Some(&ctx.scope_key)).is_some() {
                return Err(format!("forbidden: skill `{slug}` belongs to a read-only plugin package"));
            }
            let raw_path = args.get("path").and_then(Value::as_str).unwrap_or("SKILL.md");
            let path = validate_skill_path(raw_path, true).map_err(|e| e.to_string())?;
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `content`".to_string())?
                .to_string();
            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `reason` for audit log".to_string())?
                .trim()
                .to_string();

            let (fm_name, fm_desc) = if path == "SKILL.md" {
                parse_skill_frontmatter(&content)
            } else {
                (None, None)
            };
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or(fm_name);
            let description = args
                .get("description")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .or(fm_desc);

            let event_id = ctx
                .append_change(
                    SkillChangeOp::UpsertFile {
                        slug: slug.clone(),
                        path: path.clone(),
                        name,
                        description,
                        content,
                    },
                    reason,
                )
                .await?;
            Ok(json!({ "event_id": event_id, "slug": slug, "path": path, "updated": true }))
        })
    }
}

struct SkillDeleteFileTool(SkillToolContext);

impl HostCapability for SkillDeleteFileTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "skill.delete_file".into(),
            signature: "{ slug: string, path: 'refs/...', reason: string } -> { event_id, deleted: true }".into(),
            description: "Delete a `refs/` reference file from one of your own skills with an audit `reason`.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(args, None, None)
    }

    fn invoke_with_context(
        &self,
        args: Value,
        _character_id: Option<&str>,
        experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let state = ctx.load_state().await?;
            if !SkillToolContext::is_owner_direct_context(&state, experience_id) {
                return Err("forbidden: self skills can only be modified in owner direct context".into());
            }
            let raw_slug = args
                .get("slug")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `slug`".to_string())?;
            let slug = normalize_skill_slug(raw_slug.trim_start_matches("skill://"))
                .ok_or_else(|| format!("invalid skill slug `{raw_slug}`"))?;
            let raw_path = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `path`".to_string())?;
            let path = validate_skill_path(raw_path, false).map_err(|e| e.to_string())?;
            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `reason` for audit log".to_string())?
                .trim()
                .to_string();

            let event_id = ctx
                .append_change(SkillChangeOp::DeleteFile { slug, path }, reason)
                .await?;
            Ok(json!({ "event_id": event_id, "deleted": true }))
        })
    }
}

struct SkillDeleteTool(SkillToolContext);

impl HostCapability for SkillDeleteTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "skill.delete".into(),
            signature: "{ slug: string, reason: string } -> { event_id, deleted: true }".into(),
            description: "Delete an entire self-maintained skill when it is obsolete, with an audit `reason`.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(args, None, None)
    }

    fn invoke_with_context(
        &self,
        args: Value,
        _character_id: Option<&str>,
        experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let state = ctx.load_state().await?;
            if !SkillToolContext::is_owner_direct_context(&state, experience_id) {
                return Err("forbidden: self skills can only be modified in owner direct context".into());
            }
            let raw_slug = args
                .get("slug")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `slug`".to_string())?;
            let slug = normalize_skill_slug(raw_slug.trim_start_matches("skill://"))
                .ok_or_else(|| format!("invalid skill slug `{raw_slug}`"))?;
            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `reason` for audit log".to_string())?
                .trim()
                .to_string();

            let event_id = ctx
                .append_change(SkillChangeOp::DeleteSkill { slug }, reason)
                .await?;
            Ok(json!({ "event_id": event_id, "deleted": true }))
        })
    }
}
