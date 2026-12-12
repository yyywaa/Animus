use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Immutable event envelope. Sync metadata such as `cloud_seq` lives in
/// `storage` wrappers so core logic and LLM prompts never observe it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub event_id: Uuid,
    pub character_id: String,
    pub occurred_at: i64,
    pub source_device_id: String,
    pub payload: EventPayload,
}

impl EventEnvelope {
    pub fn new(
        event_id: Uuid,
        character_id: impl Into<String>,
        occurred_at: i64,
        source_device_id: impl Into<String>,
        payload: EventPayload,
    ) -> Result<Self, CoreError> {
        let envelope = Self {
            event_id,
            character_id: character_id.into(),
            occurred_at,
            source_device_id: source_device_id.into(),
            payload,
        };
        envelope.validate()?;
        Ok(envelope)
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.character_id.trim().is_empty() {
            return Err(CoreError::EmptyField("character_id"));
        }
        if self.source_device_id.trim().is_empty() {
            return Err(CoreError::EmptyField("source_device_id"));
        }
        self.payload.validate()
    }
}

/// Three global memory layers ordered from slowest decay (most cache-stable)
/// to fastest decay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryLayer {
    #[serde(alias = "self_identity")]
    Soul,
    UserLongTerm,
    UserRecent,
}

impl MemoryLayer {
    pub const ALL: [MemoryLayer; 3] = [
        MemoryLayer::Soul,
        MemoryLayer::UserLongTerm,
        MemoryLayer::UserRecent,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryUpdateSource {
    Manual,
    AgentTool,
    Dreaming,
    ConflictFix,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExperienceStatus {
    Active,
    Completed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StdoutMatchMode {
    Contains,
    NotContains,
    Equals,
    NonEmpty,
    Glob,
}

impl StdoutMatchMode {
    pub fn matches(self, stdout: &str, pattern: &str) -> bool {
        match self {
            StdoutMatchMode::Contains => stdout.contains(pattern),
            StdoutMatchMode::NotContains => !stdout.contains(pattern),
            StdoutMatchMode::Equals => stdout.trim() == pattern.trim(),
            StdoutMatchMode::NonEmpty => !stdout.trim().is_empty(),
            StdoutMatchMode::Glob => glob_match(pattern, stdout.trim()),
        }
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub const MIN_WAKE_INTERVAL_SECS: u64 = 60;
pub const MIN_WAKE_POLL_SECS: u64 = 30;
pub const DEFAULT_WAKE_COOLDOWN_SECS: u64 = 60;
pub const MAX_WAKE_RULES_PER_CHARACTER: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WakeTriggerKind {
    Once {
        fire_at_ms: i64,
    },
    Interval {
        every_secs: u64,
        anchor_ms: i64,
    },
    Webhook {
        secret_token: String,
    },
    BashCondition {
        command: String,
        interval_secs: u64,
        match_mode: StdoutMatchMode,
        #[serde(default)]
        pattern: String,
        #[serde(default = "default_true")]
        edge_triggered: bool,
    },
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeRule {
    pub rule_id: Uuid,
    pub name: String,
    pub prompt: String,
    pub kind: WakeTriggerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_device: Option<String>,
    #[serde(default = "default_wake_cooldown_secs")]
    pub cooldown_secs: u64,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_wake_cooldown_secs() -> u64 {
    DEFAULT_WAKE_COOLDOWN_SECS
}

/// Static read-only guard for background `BashCondition` polling commands.
pub fn validate_readonly_bash_command(command: &str) -> Result<(), String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err("bash condition command must not be empty".to_string());
    }
    if trimmed.contains('\n') || trimmed.contains('\r') {
        return Err("bash condition command must be a single line".to_string());
    }
    let bytes = trimmed.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'\\' if !in_single => {
                i += 1;
            }
            b'>' if !in_single && !in_double => {
                return Err("output redirection (`>`) is forbidden in read-only wake polling".to_string());
            }
            b'&' if !in_single && !in_double => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'&' {
                    i += 1;
                } else {
                    return Err("backgrounding (`&`) is forbidden in read-only wake polling".to_string());
                }
            }
            _ => {}
        }
        i += 1;
    }

    const FORBIDDEN_BINS: &[&str] = &[
        "rm", "mv", "cp", "mkdir", "rmdir", "touch", "chmod", "chown", "chgrp", "tee", "dd",
        "truncate", "kill", "pkill", "killall", "sudo", "su", "ln", "install", "mkfs", "mount",
        "umount", "shutdown", "reboot", "eval", "exec",
    ];
    const FORBIDDEN_GIT_SUBS: &[&str] = &[
        "commit", "push", "reset", "checkout", "clean", "merge", "rebase", "pull", "add", "rm",
        "mv", "stash", "apply", "cherry-pick",
    ];

    for segment in trimmed.split([';', '|']).flat_map(|s| s.split("&&")) {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        let mut idx = 0usize;
        while idx < tokens.len() && tokens[idx].contains('=') && !tokens[idx].starts_with('-') {
            idx += 1;
        }
        let Some(&cmd_raw) = tokens.get(idx) else {
            continue;
        };
        let cmd = cmd_raw.rsplit('/').next().unwrap_or(cmd_raw);
        if FORBIDDEN_BINS.contains(&cmd) {
            return Err(format!("command `{cmd}` is not allowed in read-only wake polling"));
        }
        if (cmd == "sed" || cmd == "perl")
            && tokens[idx + 1..]
                .iter()
                .any(|arg| *arg == "-i" || arg.starts_with("-i"))
        {
            return Err(format!("in-place `{cmd} -i` is not allowed in read-only wake polling"));
        }
        if cmd == "git"
            && let Some(&sub) = tokens.get(idx + 1)
            && FORBIDDEN_GIT_SUBS.contains(&sub)
        {
            return Err(format!("`git {sub}` is not allowed in read-only wake polling"));
        }
    }

    Ok(())
}

/// Semantic origin of non-model inputs. Mapping to LLM API roles is handled
/// later by the rendering layer, never stored as raw roles here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputOrigin {
    UserClient,
    SystemPrompt,
    PostToolGuidance,
    ExternalTrigger,
    SyncDirectoryHint,
    PeerRelay,
    RuntimeNotice,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelOutputItem {
    Reasoning {
        item_id: Option<String>,
        summary: Vec<String>,
        encrypted_content: Option<String>,
    },
    ToolCall {
        call_id: String,
        tool_name: String,
        arguments_json: String,
    },
    Message {
        text: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Image,
}

/// Lightweight multimodal attachment reference persisted in the event ledger.
/// Binary/base64 payloads live strictly in memory (`inline_data_url`) and are
/// never serialized into SQLite or Cloudflare D1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaAttachment {
    pub kind: MediaKind,
    pub mime_type: String,
    pub bytes: u64,
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_device_id: Option<String>,
    #[serde(skip)]
    pub inline_data_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallResult {
    pub call_id: String,
    pub output: String,
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<MediaAttachment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactTrigger {
    ContextLimit,
    Manual,
}

/// Pointer to external context (skill, file, prior experience, etc.) that was
/// loaded before compaction and may need re-reading when resuming work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactReference {
    pub kind: String,
    pub target: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncChannel {
    Priority,
    Stream,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventPayload {
    MemoryUpdated {
        layer: MemoryLayer,
        source: MemoryUpdateSource,
        content: String,
        base_revision: u64,
        digested_event_ids: Vec<Uuid>,
        resolves_conflict_id: Option<Uuid>,
    },
    ConflictRecorded {
        layer: MemoryLayer,
        rejected_event_id: Uuid,
        base_revision: u64,
        cloud_revision: u64,
        local_content: String,
    },
    ExperienceCreated {
        experience_id: Uuid,
        title: Option<String>,
    },
    ExperienceUpdated {
        experience_id: Uuid,
        title: Option<String>,
        status: Option<ExperienceStatus>,
    },
    SkillSaved {
        source: Uuid,
        title: String,
        guide: String,
    },
    SkillRetired { skill_id: Uuid },
    InputRecorded {
        experience_id: Uuid,
        origin: InputOrigin,
        content: String,
    },
    AgentStepCompleted {
        experience_id: Uuid,
        model: String,
        outputs: Vec<ModelOutputItem>,
        tool_results: Vec<ToolCallResult>,
    },
    CompactCheckpoint {
        experience_id: Uuid,
        trigger: CompactTrigger,
        model: String,
        previous_checkpoint_id: Option<Uuid>,
        covered_event_ids: Vec<Uuid>,
        references: Vec<CompactReference>,
        summary: String,
    },
    /// Immutable tombstone revoking one or more prior stream events without
    /// mutating or deleting history. Rebuilt contexts omit revoked events.
    EventRevoked {
        experience_id: Uuid,
        target_event_ids: Vec<Uuid>,
        #[serde(default)]
        reason: Option<String>,
    },
    WakeRuleUpserted {
        rule: WakeRule,
    },
    WakeRuleDeleted {
        rule_id: Uuid,
    },
}

impl EventPayload {
    pub fn agent_step_completed(
        experience_id: Uuid,
        model: impl Into<String>,
        outputs: Vec<ModelOutputItem>,
        tool_results: Vec<ToolCallResult>,
    ) -> Result<Self, CoreError> {
        let payload = Self::AgentStepCompleted {
            experience_id,
            model: model.into(),
            outputs,
            tool_results,
        };
        payload.validate()?;
        Ok(payload)
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        match self {
            EventPayload::MemoryUpdated { layer, source, .. } => {
                // Live agent tool calls may update Layer 1 (Soul) and Layer 3 (UserRecent),
                // while Layer 2 (UserLongTerm) is reserved for Dreaming, Manual, or ConflictFix.
                if *source == MemoryUpdateSource::AgentTool
                    && !matches!(layer, MemoryLayer::Soul | MemoryLayer::UserRecent)
                {
                    return Err(CoreError::ForbiddenMemoryWrite {
                        layer: *layer,
                        source: *source,
                    });
                }
                Ok(())
            }
            EventPayload::AgentStepCompleted {
                model,
                outputs,
                tool_results,
                ..
            } => {
                if model.trim().is_empty() {
                    return Err(CoreError::EmptyField("model"));
                }
                validate_tool_call_pairing(outputs, tool_results)
            }
            EventPayload::CompactCheckpoint { model, .. } => {
                if model.trim().is_empty() {
                    return Err(CoreError::EmptyField("model"));
                }
                Ok(())
            }
            EventPayload::SkillSaved { title, guide, .. } => {
                if title.trim().is_empty() || title.len() > 240 {
                    return Err(CoreError::EmptyField("skill.title (1–240 bytes)"));
                }
                if guide.trim().is_empty() || guide.len() > 16384 {
                    return Err(CoreError::EmptyField("skill.guide (1–16384 bytes)"));
                }
                Ok(())
            }
            EventPayload::WakeRuleUpserted { rule } => {
                if rule.name.trim().is_empty() {
                    return Err(CoreError::EmptyField("wake_rule.name"));
                }
                if rule.prompt.trim().is_empty() {
                    return Err(CoreError::EmptyField("wake_rule.prompt"));
                }
                if let Some(dev) = &rule.target_device
                    && dev.trim().is_empty()
                {
                    return Err(CoreError::EmptyField("wake_rule.target_device"));
                }
                match &rule.kind {
                    WakeTriggerKind::Once { fire_at_ms } => {
                        if *fire_at_ms <= 0 {
                            return Err(CoreError::InvalidWakeRule(
                                "once.fire_at_ms must be a positive Unix ms timestamp".into(),
                            ));
                        }
                    }
                    WakeTriggerKind::Interval { every_secs, .. } => {
                        if *every_secs < MIN_WAKE_INTERVAL_SECS {
                            return Err(CoreError::InvalidWakeRule(format!(
                                "interval.every_secs must be at least {MIN_WAKE_INTERVAL_SECS}s"
                            )));
                        }
                    }
                    WakeTriggerKind::Webhook { secret_token } => {
                        if secret_token.trim().len() < 16 {
                            return Err(CoreError::InvalidWakeRule(
                                "webhook.secret_token must be at least 16 characters".into(),
                            ));
                        }
                    }
                    WakeTriggerKind::BashCondition {
                        command,
                        interval_secs,
                        match_mode,
                        pattern,
                        ..
                    } => {
                        if *interval_secs < MIN_WAKE_POLL_SECS {
                            return Err(CoreError::InvalidWakeRule(format!(
                                "bash_condition.interval_secs must be at least {MIN_WAKE_POLL_SECS}s"
                            )));
                        }
                        if *match_mode != StdoutMatchMode::NonEmpty && pattern.is_empty() {
                            return Err(CoreError::InvalidWakeRule(
                                "bash_condition.pattern must not be empty for this match_mode"
                                    .into(),
                            ));
                        }
                        validate_readonly_bash_command(command)
                            .map_err(CoreError::InvalidWakeRule)?;
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub fn sync_channel(&self) -> SyncChannel {
        match self {
            EventPayload::MemoryUpdated { .. }
            | EventPayload::ConflictRecorded { .. }
            | EventPayload::ExperienceCreated { .. }
            | EventPayload::ExperienceUpdated { .. }
            | EventPayload::WakeRuleUpserted { .. }
            | EventPayload::WakeRuleDeleted { .. } => SyncChannel::Priority,
            EventPayload::SkillSaved { .. } | EventPayload::SkillRetired { .. } => SyncChannel::Priority,
            EventPayload::InputRecorded { .. }
            | EventPayload::AgentStepCompleted { .. }
            | EventPayload::CompactCheckpoint { .. }
            | EventPayload::EventRevoked { .. } => SyncChannel::Stream,
        }
    }

    pub fn experience_id(&self) -> Option<Uuid> {
        match self {
            EventPayload::MemoryUpdated { .. }
            | EventPayload::ConflictRecorded { .. }
            | EventPayload::WakeRuleUpserted { .. }
            | EventPayload::WakeRuleDeleted { .. } => None,
            EventPayload::SkillSaved { .. } | EventPayload::SkillRetired { .. } => None,
            EventPayload::ExperienceCreated { experience_id, .. }
            | EventPayload::ExperienceUpdated { experience_id, .. }
            | EventPayload::InputRecorded { experience_id, .. }
            | EventPayload::AgentStepCompleted { experience_id, .. }
            | EventPayload::CompactCheckpoint { experience_id, .. }
            | EventPayload::EventRevoked { experience_id, .. } => Some(*experience_id),
        }
    }
}

fn validate_tool_call_pairing(
    outputs: &[ModelOutputItem],
    tool_results: &[ToolCallResult],
) -> Result<(), CoreError> {
    let mut called_ids = BTreeSet::new();
    for item in outputs {
        if let ModelOutputItem::ToolCall { call_id, .. } = item {
            if call_id.trim().is_empty() {
                return Err(CoreError::EmptyField("call_id"));
            }
            if !called_ids.insert(call_id.as_str()) {
                return Err(CoreError::DuplicateToolCallId(call_id.clone()));
            }
        }
    }

    let mut result_ids = BTreeSet::new();
    for result in tool_results {
        if result.call_id.trim().is_empty() {
            return Err(CoreError::EmptyField("call_id"));
        }
        if !result_ids.insert(result.call_id.as_str()) {
            return Err(CoreError::DuplicateToolResultId(result.call_id.clone()));
        }
        if !called_ids.contains(result.call_id.as_str()) {
            return Err(CoreError::UnexpectedToolResult(result.call_id.clone()));
        }
    }

    for call_id in called_ids {
        if !result_ids.contains(call_id) {
            return Err(CoreError::MissingToolResult(call_id.to_string()));
        }
    }

    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    EmptyField(&'static str),
    ForbiddenMemoryWrite {
        layer: MemoryLayer,
        source: MemoryUpdateSource,
    },
    DuplicateToolCallId(String),
    DuplicateToolResultId(String),
    MissingToolResult(String),
    UnexpectedToolResult(String),
    InvalidWakeRule(String),
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoreError::EmptyField(field) => write!(f, "required field `{field}` must not be empty"),
            CoreError::ForbiddenMemoryWrite { layer, source } => write!(
                f,
                "memory layer `{layer:?}` cannot be modified by `{source:?}`"
            ),
            CoreError::DuplicateToolCallId(id) => write!(f, "duplicate tool call_id `{id}` in step"),
            CoreError::DuplicateToolResultId(id) => {
                write!(f, "duplicate tool result call_id `{id}` in step")
            }
            CoreError::MissingToolResult(id) => {
                write!(f, "tool call `{id}` has no matching tool result")
            }
            CoreError::UnexpectedToolResult(id) => {
                write!(f, "tool result `{id}` does not match any tool call in step")
            }
            CoreError::InvalidWakeRule(msg) => write!(f, "invalid wake rule: {msg}"),
        }
    }
}

impl std::error::Error for CoreError {}
