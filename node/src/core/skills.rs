//! Core Skill data model, validation invariants, and deterministic event folding.
//!
//! A Skill is a multi-file methodology bundle identified by a normalized `slug`:
//! - `SKILL.md` (main entry with `name`, `description`, and full methodology)
//! - optional `refs/<rel_path>` reference files (checklists, error patterns, templates)
//!
//! Size limits are enforced per-file (`MAX_SKILL_FILE_BYTES`) rather than capping
//! the whole skill to a tiny flat string. Every mutation is recorded as an immutable
//! `EventPayload::SkillChanged` event with explicit `actor` and `reason` for full auditability.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::event::CoreError;

pub const MAX_SKILL_SLUG_CHARS: usize = 64;
pub const MAX_SKILL_NAME_CHARS: usize = 120;
pub const MAX_SKILL_DESC_CHARS: usize = 400;
pub const MAX_SKILL_REASON_CHARS: usize = 500;
pub const MAX_SKILL_FILE_BYTES: usize = 128 * 1024;
pub const MAX_SKILL_FILES_PER_SKILL: usize = 32;
pub const MAX_SKILL_PATH_CHARS: usize = 180;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillActor {
    Agent,
    User,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SkillChangeOp {
    UpsertFile {
        slug: String,
        /// Must be `"SKILL.md"` or `"refs/<relative_path>"`.
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        content: String,
    },
    DeleteFile {
        slug: String,
        /// Must be `"refs/<relative_path>"` (use `DeleteSkill` to remove the whole skill).
        path: String,
    },
    DeleteSkill {
        slug: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDoc {
    pub slug: String,
    pub name: String,
    pub description: String,
    /// Map of relative path (`"SKILL.md"`, `"refs/..."`) -> file content.
    pub files: BTreeMap<String, String>,
    pub updated_at: i64,
    pub updated_by: SkillActor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillAuditEntry {
    pub event_id: Uuid,
    pub occurred_at: i64,
    pub source_device_id: String,
    pub actor: SkillActor,
    pub reason: String,
    pub op: SkillChangeOp,
}

/// Validates and normalizes a skill slug (`a-z0-9-_`, 1..=64 chars).
pub fn normalize_skill_slug(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_lowercase();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_SKILL_SLUG_CHARS {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return None;
    }
    if trimmed.starts_with('-') || trimmed.starts_with('_') {
        return None;
    }
    Some(trimmed)
}

/// Returns true when `raw_slug` normalizes to a Habitat nest notebook slug
/// (`nest-` followed by 32 lowercase hex characters). Used to keep Dreaming's
/// Skill Reflection from editing or deleting a nest's private field notes.
pub fn is_habitat_notebook_slug(raw_slug: &str) -> bool {
    normalize_skill_slug(raw_slug).is_some_and(|slug| {
        slug.strip_prefix("nest-").is_some_and(|hex| {
            hex.len() == 32
                && hex
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
    })
}

impl SkillChangeOp {
    pub fn slug(&self) -> &str {
        match self {
            SkillChangeOp::UpsertFile { slug, .. }
            | SkillChangeOp::DeleteFile { slug, .. }
            | SkillChangeOp::DeleteSkill { slug } => slug,
        }
    }
}

/// Validates a relative path inside a skill bundle.
/// Allows `"SKILL.md"` or `"refs/<clean_relative_path>"` (no traversal, no backslashes, no control chars).
pub fn validate_skill_path(raw: &str, allow_main: bool) -> Result<String, CoreError> {
    let path = raw.trim();
    if path.is_empty()
        || path.len() > MAX_SKILL_PATH_CHARS
        || path.contains(['\\', ':', '\0'])
        || path.chars().any(char::is_control)
    {
        return Err(CoreError::InvalidSkill("invalid skill file path".into()));
    }
    if path == "SKILL.md" {
        if allow_main {
            return Ok("SKILL.md".to_string());
        }
        return Err(CoreError::InvalidSkill(
            "cannot delete SKILL.md directly; use delete_skill instead".into(),
        ));
    }
    let Some(rest) = path.strip_prefix("refs/") else {
        return Err(CoreError::InvalidSkill(
            "skill file path must be `SKILL.md` or under `refs/`".into(),
        ));
    };
    if rest.is_empty()
        || rest
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(CoreError::InvalidSkill(
            "invalid relative path under `refs/`".into(),
        ));
    }
    Ok(path.to_string())
}

pub fn validate_skill_change(op: &SkillChangeOp, reason: &str) -> Result<(), CoreError> {
    let reason_trimmed = reason.trim();
    if reason_trimmed.is_empty() || reason_trimmed.chars().count() > MAX_SKILL_REASON_CHARS {
        return Err(CoreError::InvalidSkill(format!(
            "skill change reason must be 1..={MAX_SKILL_REASON_CHARS} characters"
        )));
    }
    match op {
        SkillChangeOp::UpsertFile {
            slug,
            path,
            name,
            description,
            content,
        } => {
            if normalize_skill_slug(slug).is_none() {
                return Err(CoreError::InvalidSkill(format!(
                    "invalid skill slug `{slug}` (use lowercase a-z, 0-9, '-', '_')"
                )));
            }
            validate_skill_path(path, true)?;
            if let Some(n) = name
                && (n.trim().is_empty() || n.chars().count() > MAX_SKILL_NAME_CHARS)
            {
                return Err(CoreError::InvalidSkill(format!(
                    "skill name must be 1..={MAX_SKILL_NAME_CHARS} characters"
                )));
            }
            if let Some(d) = description
                && d.chars().count() > MAX_SKILL_DESC_CHARS
            {
                return Err(CoreError::InvalidSkill(format!(
                    "skill description must be at most {MAX_SKILL_DESC_CHARS} characters"
                )));
            }
            if content.len() > MAX_SKILL_FILE_BYTES {
                return Err(CoreError::InvalidSkill(format!(
                    "skill file exceeds per-file limit ({MAX_SKILL_FILE_BYTES} bytes)"
                )));
            }
            Ok(())
        }
        SkillChangeOp::DeleteFile { slug, path } => {
            if normalize_skill_slug(slug).is_none() {
                return Err(CoreError::InvalidSkill(format!(
                    "invalid skill slug `{slug}`"
                )));
            }
            validate_skill_path(path, false)?;
            Ok(())
        }
        SkillChangeOp::DeleteSkill { slug } => {
            if normalize_skill_slug(slug).is_none() {
                return Err(CoreError::InvalidSkill(format!(
                    "invalid skill slug `{slug}`"
                )));
            }
            Ok(())
        }
    }
}

/// Applies a single `SkillChanged` event onto the character's skill map and audit log.
pub fn apply_skill_change(
    skills: &mut BTreeMap<String, SkillDoc>,
    audit: &mut Vec<SkillAuditEntry>,
    event_id: Uuid,
    occurred_at: i64,
    source_device_id: &str,
    op: &SkillChangeOp,
    actor: SkillActor,
    reason: &str,
) {
    audit.push(SkillAuditEntry {
        event_id,
        occurred_at,
        source_device_id: source_device_id.to_string(),
        actor,
        reason: reason.to_string(),
        op: op.clone(),
    });

    match op {
        SkillChangeOp::UpsertFile {
            slug,
            path,
            name,
            description,
            content,
        } => {
            let Some(norm_slug) = normalize_skill_slug(slug) else {
                return;
            };
            let Ok(norm_path) = validate_skill_path(path, true) else {
                return;
            };
            let entry = skills.entry(norm_slug.clone()).or_insert_with(|| SkillDoc {
                slug: norm_slug.clone(),
                name: name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&norm_slug)
                    .to_string(),
                description: description
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string(),
                files: BTreeMap::new(),
                updated_at: occurred_at,
                updated_by: actor,
            });
            if let Some(n) = name
                && !n.trim().is_empty()
            {
                entry.name = n.trim().to_string();
            }
            if let Some(d) = description {
                entry.description = d.trim().to_string();
            }
            if entry.files.contains_key(&norm_path) || entry.files.len() < MAX_SKILL_FILES_PER_SKILL
            {
                entry.files.insert(norm_path, content.clone());
            }
            if occurred_at >= entry.updated_at {
                entry.updated_at = occurred_at;
                entry.updated_by = actor;
            }
        }
        SkillChangeOp::DeleteFile { slug, path } => {
            let Some(norm_slug) = normalize_skill_slug(slug) else {
                return;
            };
            let Ok(norm_path) = validate_skill_path(path, false) else {
                return;
            };
            if let Some(entry) = skills.get_mut(&norm_slug) {
                entry.files.remove(&norm_path);
                if occurred_at >= entry.updated_at {
                    entry.updated_at = occurred_at;
                    entry.updated_by = actor;
                }
            }
        }
        SkillChangeOp::DeleteSkill { slug } => {
            if let Some(norm_slug) = normalize_skill_slug(slug) {
                skills.remove(&norm_slug);
            }
        }
    }
}

/// Extracts optional YAML frontmatter (`name` and `description`) from a `SKILL.md` file.
pub fn parse_skill_frontmatter(content: &str) -> (Option<String>, Option<String>) {
    let trimmed = content.trim_start();
    let Some(rest) = trimmed.strip_prefix("---") else {
        return (None, None);
    };
    let Some(after_first_nl) = rest.strip_prefix('\n').or_else(|| rest.strip_prefix("\r\n")) else {
        return (None, None);
    };
    let mut name = None;
    let mut description = None;
    for line in after_first_nl.lines() {
        let l = line.trim();
        if l == "---" {
            break;
        }
        if let Some(val) = l.strip_prefix("name:") {
            let v = val.trim().trim_matches('"').trim_matches('\'').trim();
            if !v.is_empty() {
                name = Some(v.to_string());
            }
        } else if let Some(val) = l.strip_prefix("description:") {
            let v = val.trim().trim_matches('"').trim_matches('\'').trim();
            if !v.is_empty() {
                description = Some(v.to_string());
            }
        }
    }
    (name, description)
}
