//! The field guide is read-only. Each nest's working notes are a normal private
//! self skill, so edits, audit, sync and deletion follow the same ledger path.
use super::{SkillToolContext, SkillUpsertFileTool};
use crate::runtime::plugin::{
    BoxFuture, CapabilitySpec, HostCapability, PluginRegistry, PluginSkillEntry, PluginVisibility,
};
use crate::storage::StoreHandle;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc};
use uuid::Uuid;

const ID: &str = "core.habitat";

pub fn register(
    registry: &PluginRegistry,
    character_uuid: Uuid,
    scope_key: String,
    device_id: &str,
    store: StoreHandle,
    plugins_dir: PathBuf,
) -> Result<(), String> {
    let ctx = SkillToolContext {
        character_uuid,
        scope_key: scope_key.clone(),
        device_id: device_id.into(),
        store,
        plugins: registry.clone(),
    };
    registry.register_plugin(
        ID,
        Some(scope_key.clone()),
        vec![
            Arc::new(Here(ctx.clone(), plugins_dir)),
            Arc::new(Record(ctx)),
        ],
    )?;
    let guide = PluginSkillEntry {
        plugin_id: ID.into(),
        visibility: PluginVisibility::Global,
        character_scope: Some(scope_key.clone()),
        slug: "animus-habitat".into(),
        name: "A field guide to your nests".into(),
        description: "Choose a device, keep private field notes, and build and reload a plugin."
            .into(),
        files: [
            ("SKILL.md".into(), include_str!("habitat.md").into()),
            (
                "refs/manifest.json".into(),
                include_str!("manifest.json").into(),
            ),
            ("refs/index.js".into(), include_str!("index.js").into()),
        ]
        .into(),
    };
    registry.register_plugin_skills(ID, Some(scope_key), vec![guide])?;
    Ok(())
}

// Labels can change and arbitrary device IDs need not be valid skill slugs.
fn notebook(device_id: &str) -> String {
    format!(
        "nest-{}",
        hex::encode(&Sha256::digest(device_id.as_bytes())[..16])
    )
}

struct Here(SkillToolContext, PathBuf);

impl HostCapability for Here {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "habitat.here".into(),
            signature: "{} -> { device_id, plugins_dir, slug, notes }".into(),
            description: "Read the current nest's private field notes and actual plugin directory in owner chat.".into(),
        }
    }

    fn invoke(&self, _: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(Value::Null, None, None)
    }

    fn invoke_with_context(
        &self,
        _: Value,
        _: Option<&str>,
        exp: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            let state = self.0.load_state().await?;
            if !SkillToolContext::is_owner_direct_context(&state, exp) {
                return Err("forbidden: nest details require owner direct chat".into());
            }
            let slug = notebook(&self.0.device_id);
            let notes = state
                .skills
                .get(&slug)
                .and_then(|s| s.files.get("SKILL.md"));
            Ok(
                json!({"device_id": self.0.device_id, "plugins_dir": self.1, "slug": slug, "notes": notes}),
            )
        })
    }
}

struct Record(SkillToolContext);

impl HostCapability for Record {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "habitat.record".into(),
            signature: "{ notes: string, reason: string } -> { event_id, slug, path }".into(),
            description: "Replace this nest's private working notes in owner chat. Read habitat.here first and preserve useful guidance.".into(),
        }
    }

    fn invoke(&self, _: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(Value::Null, None, None)
    }

    fn invoke_with_context(
        &self,
        args: Value,
        cid: Option<&str>,
        exp: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let tool = SkillUpsertFileTool(self.0.clone());
        let args = json!({
            "slug": notebook(&self.0.device_id),
            "name": "Nest field notes",
            "description": format!("Working practices for {}", self.0.device_id.chars().take(100).collect::<String>()),
            "content": args["notes"],
            "reason": args["reason"],
        });
        let cid = cid.map(str::to_owned);
        Box::pin(async move { tool.invoke_with_context(args, cid.as_deref(), exp).await })
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::is_habitat_notebook_slug;

    #[test]
    fn habitat_notebook_slug_is_protected_in_all_normalized_forms() {
        let slug = notebook("any-device");
        assert!(is_habitat_notebook_slug(&slug));
        assert!(is_habitat_notebook_slug(&slug.to_uppercase()));
        assert!(is_habitat_notebook_slug(&format!("  {}  ", slug.to_uppercase())));
        assert!(!is_habitat_notebook_slug("nest-not-hex"));
        assert!(!is_habitat_notebook_slug("ordinary-skill"));
    }
}
