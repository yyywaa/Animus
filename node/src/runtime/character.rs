use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_AUTO_COMPACT_THRESHOLD_TOKENS: u64 = 100_000;

/// Static/hot-reloadable definition of an independent Character.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterConfig {
    pub character_id: String,
    pub display_name: String,
    pub base_instructions: String,
    pub model: String,
    #[serde(default = "default_max_steps")]
    pub max_steps: usize,
    #[serde(default = "default_max_recent_experiences")]
    pub max_recent_experiences: usize,
    /// Automatic ContextLimit compaction threshold in tokens. `0` disables auto-compact.
    #[serde(default = "default_auto_compact_threshold_tokens")]
    pub auto_compact_threshold_tokens: u64,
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
        Self {
            character_id: character_id.into(),
            display_name: display_name.into(),
            base_instructions: base_instructions.into(),
            model: model.into(),
            max_steps: default_max_steps(),
            max_recent_experiences: default_max_recent_experiences(),
            auto_compact_threshold_tokens: default_auto_compact_threshold_tokens(),
        }
    }

    pub fn load_from_file(path: &Path) -> io::Result<Self> {
        let raw = fs::read_to_string(path)?;
        serde_json::from_str(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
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
}
