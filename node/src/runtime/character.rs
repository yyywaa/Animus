use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const DEFAULT_AUTO_COMPACT_THRESHOLD_TOKENS: u64 = 100_000;

/// Static/hot-reloadable definition of an independent Character.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterConfig {
    #[serde(default)]
    pub character_uuid: Uuid,
    #[serde(default)]
    pub character_id: String,
    pub display_name: String,
    pub base_instructions: String,
    pub model: String,
    #[serde(default)]
    pub connection_id: Option<String>,
    #[serde(default)]
    pub background: String,
    #[serde(default)]
    pub fallback: String,
    #[serde(default = "default_max_steps")]
    pub max_steps: usize,
    #[serde(default = "default_max_recent_experiences")]
    pub max_recent_experiences: usize,
    /// Automatic ContextLimit compaction threshold in tokens. `0` disables auto-compact.
    #[serde(default = "default_auto_compact_threshold_tokens")]
    pub auto_compact_threshold_tokens: u64,
    /// Optional reasoning effort sent to the Responses API (`reasoning.effort`).
    /// Supported values: `none`, `minimal`, `light`, `low`, `medium`, `high`, `xhigh`, `max`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

fn default_max_steps() -> usize {
    12
}

fn default_max_recent_experiences() -> usize {
    20
}

fn default_auto_compact_threshold_tokens() -> u64 {
    DEFAULT_AUTO_COMPACT_THRESHOLD_TOKENS
}

impl CharacterConfig {
    pub fn new(
        character_id: impl Into<String>,
        display_name: impl Into<String>,
        base_instructions: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        let character_id = character_id.into();
        let character_uuid = crate::legacy_character_uuid(&character_id);
        Self {
            character_uuid,
            character_id,
            display_name: display_name.into(),
            base_instructions: base_instructions.into(),
            model: model.into(),
            connection_id: None,
            background: String::new(),
            fallback: String::new(),
            max_steps: default_max_steps(),
            max_recent_experiences: default_max_recent_experiences(),
            auto_compact_threshold_tokens: default_auto_compact_threshold_tokens(),
            reasoning_effort: None,
        }
    }

    pub fn new_with_uuid(
        character_uuid: Uuid,
        display_name: impl Into<String>,
        base_instructions: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            character_uuid,
            character_id: character_uuid.to_string(),
            display_name: display_name.into(),
            base_instructions: base_instructions.into(),
            model: model.into(),
            connection_id: None,
            background: String::new(),
            fallback: String::new(),
            max_steps: default_max_steps(),
            max_recent_experiences: default_max_recent_experiences(),
            auto_compact_threshold_tokens: default_auto_compact_threshold_tokens(),
            reasoning_effort: None,
        }
    }

    /// Normalizes and validates a reasoning effort string.
    /// Empty or whitespace-only input returns `Ok(None)` (use model default).
    pub fn normalize_reasoning_effort(raw: &str) -> Result<Option<String>, String> {
        let trimmed = raw.trim().to_ascii_lowercase();
        if trimmed.is_empty() {
            return Ok(None);
        }
        match trimmed.as_str() {
            "none" | "minimal" | "light" | "low" | "medium" | "high" | "xhigh" | "max" => {
                Ok(Some(trimmed))
            }
            _ => Err(format!(
                "invalid reasoning_effort `{raw}`: expected one of low, light, medium, high, xhigh, max, minimal, none"
            )),
        }
    }

    /// Returns the immutable `character_uuid`, falling back to legacy deterministic
    /// UUID derivation only when loading an unmigrated config with a nil UUID.
    pub fn resolved_uuid(&self) -> Uuid {
        if !self.character_uuid.is_nil() {
            self.character_uuid
        } else {
            crate::legacy_character_uuid(&self.character_id)
        }
    }

    /// Returns the character scope key used for plugin registrations and storage lookups.
    pub fn scope_key(&self) -> String {
        if !self.character_id.is_empty() {
            self.character_id.clone()
        } else {
            self.character_uuid.to_string()
        }
    }

    pub fn load_from_file(path: &Path) -> io::Result<Self> {
        let raw = fs::read_to_string(path)?;
        let mut cfg: Self = serde_json::from_str(&raw)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if cfg.character_uuid.is_nil() && !cfg.character_id.is_empty() {
            cfg.character_uuid = crate::legacy_character_uuid(&cfg.character_id);
        } else if cfg.character_id.is_empty() && !cfg.character_uuid.is_nil() {
            cfg.character_id = cfg.character_uuid.to_string();
        }
        Ok(cfg)
    }

    pub fn save_to_file(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(path, body)
    }

    pub fn validate_id(character_id: &str) -> Result<(), String> {
        if character_id.is_empty() || character_id.len() > 64 {
            return Err("character_id must be 1..=64 ASCII characters".to_string());
        }
        if !character_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(
                "character_id may only contain ASCII letters, digits, '-' and '_'".to_string(),
            );
        }
        Ok(())
    }

    pub fn default_config_path(data_root: &Path, character_id: &str) -> PathBuf {
        data_root
            .join("characters")
            .join(format!("{character_id}.json"))
    }

    pub fn default_config_path_for_uuid(data_root: &Path, character_uuid: Uuid) -> PathBuf {
        data_root
            .join("characters")
            .join(format!("{character_uuid}.json"))
    }
}
