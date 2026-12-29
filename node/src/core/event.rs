use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub use animus_crypto::{
    CharacterAuthClaim, HybridSignature, HybridVerifyKey, PeerScope, SyncChannel,
};
use animus_crypto::compute_user_id;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Immutable event envelope. Sync metadata such as `cloud_seq` lives in
/// `storage` wrappers so core logic and LLM prompts never observe it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub event_id: Uuid,
    pub character_uuid: Uuid,
    pub occurred_at: i64,
    pub source_device_id: String,
    pub payload: EventPayload,
}

impl EventEnvelope {
    pub fn new(
        event_id: Uuid,
        character_uuid: Uuid,
        occurred_at: i64,
        source_device_id: impl Into<String>,
        payload: EventPayload,
    ) -> Result<Self, CoreError> {
        let envelope = Self {
            event_id,
            character_uuid,
            occurred_at,
            source_device_id: source_device_id.into(),
            payload,
        };
        envelope.validate()?;
        envelope.payload.validate_new()?;
        Ok(envelope)
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.character_uuid.is_nil() {
            return Err(CoreError::EmptyField("character_uuid"));
        }
        if self.source_device_id.trim().is_empty() {
            return Err(CoreError::EmptyField("source_device_id"));
        }
        if let EventPayload::CharacterPolicyUpdated {
            policy,
            base_revision,
            auth_claim: Some(claim),
        } = &self.payload
        {
            if claim.character_uuid != self.character_uuid {
                return Err(CoreError::InvalidAuthClaim(format!(
                    "auth_claim character_uuid `{}` does not match envelope `{}`",
                    claim.character_uuid, self.character_uuid
                )));
            }
            if claim.owner_user_id != policy.owner_user_id {
                return Err(CoreError::InvalidAuthClaim(format!(
                    "auth_claim owner_user_id `{}` does not match policy `{}`",
                    claim.owner_user_id, policy.owner_user_id
                )));
            }
            let expected_rev = base_revision.saturating_add(1);
            if claim.policy_revision != expected_rev {
                return Err(CoreError::InvalidAuthClaim(format!(
                    "auth_claim policy_revision `{}` does not match expected `{expected_rev}`",
                    claim.policy_revision
                )));
            }
            if claim.active_dek_version != policy.active_dek_version {
                return Err(CoreError::InvalidAuthClaim(format!(
                    "auth_claim active_dek_version `{}` does not match policy `{}`",
                    claim.active_dek_version, policy.active_dek_version
                )));
            }
            if claim.sync_device_ids != policy.sync_device_ids {
                return Err(CoreError::InvalidAuthClaim(
                    "auth_claim sync_device_ids does not match policy".into(),
                ));
            }
            if claim.territory_grants != policy.territory_grants {
                return Err(CoreError::InvalidAuthClaim(
                    "auth_claim territory_grants does not match policy".into(),
                ));
            }
        }
        self.payload.validate()
    }
}

/// Privacy-split global memory slots for a character.
/// Each slot has an independent optimistic-locking revision keyed by `slot_key()`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemorySlot {
    /// 1. Pure self: character's personality, stance, taste, and worldview.
    /// Must never contain any specific user's private facts.
    Soul,
    /// 2. Non-private social impression of a user: public impression, address,
    /// interaction style, expertise. Must never contain private secrets.
    Relationship { user_id: String },
    /// 3. Strictly private long-term memory accumulated only in 1:1 Direct chat
    /// with `user_id`.
    PrivateLongTerm { user_id: String },
    /// 4. Strictly private recent memory accumulated only in 1:1 Direct chat
    /// with `user_id`.
    PrivateRecent { user_id: String },
}

impl MemorySlot {
    /// Canonical storage/optimistic-lock key:
    /// `"soul"`, `"rel:<uid>"`, `"priv_lt:<uid>"`, `"priv_rc:<uid>"`.
    pub fn slot_key(&self) -> String {
        match self {
            MemorySlot::Soul => "soul".to_string(),
            MemorySlot::Relationship { user_id } => format!("rel:{user_id}"),
            MemorySlot::PrivateLongTerm { user_id } => format!("priv_lt:{user_id}"),
            MemorySlot::PrivateRecent { user_id } => format!("priv_rc:{user_id}"),
        }
    }

    /// Parses a canonical `slot_key` back into a [`MemorySlot`].
    pub fn from_slot_key(key: &str) -> Result<Self, CoreError> {
        if key == "soul" {
            return Ok(MemorySlot::Soul);
        }
        if let Some(uid) = key.strip_prefix("rel:") {
            if uid.trim().is_empty() {
                return Err(CoreError::InvalidSlotKey(key.to_string()));
            }
            return Ok(MemorySlot::Relationship {
                user_id: uid.to_string(),
            });
        }
        if let Some(uid) = key.strip_prefix("priv_lt:") {
            if uid.trim().is_empty() {
                return Err(CoreError::InvalidSlotKey(key.to_string()));
            }
            return Ok(MemorySlot::PrivateLongTerm {
                user_id: uid.to_string(),
            });
        }
        if let Some(uid) = key.strip_prefix("priv_rc:") {
            if uid.trim().is_empty() {
                return Err(CoreError::InvalidSlotKey(key.to_string()));
            }
            return Ok(MemorySlot::PrivateRecent {
                user_id: uid.to_string(),
            });
        }
        Err(CoreError::InvalidSlotKey(key.to_string()))
    }

    pub fn user_id(&self) -> Option<&str> {
        match self {
            MemorySlot::Soul => None,
            MemorySlot::Relationship { user_id }
            | MemorySlot::PrivateLongTerm { user_id }
            | MemorySlot::PrivateRecent { user_id } => Some(user_id.as_str()),
        }
    }

    pub fn is_private(&self) -> bool {
        matches!(
            self,
            MemorySlot::PrivateLongTerm { .. } | MemorySlot::PrivateRecent { .. }
        )
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if let Some(uid) = self.user_id()
            && uid.trim().is_empty()
        {
            return Err(CoreError::EmptyField("slot.user_id"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryUpdateSource {
    Manual,
    AgentTool,
    Dreaming,
    ConflictFix,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExperienceCategory {
    #[default]
    Conversation,
    Dream,
}

impl ExperienceCategory {
    pub fn is_default(&self) -> bool {
        matches!(self, Self::Conversation)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExperienceKind {
    /// 1:1 private conversation with `peer_user_id` (when `peer_user_id == owner_user_id`,
    /// this is the owner's private solo conversation).
    Direct { peer_user_id: String },
    /// Multi-party collaborative/group conversation.
    Group,
}

impl ExperienceKind {
    pub fn validate(&self) -> Result<(), CoreError> {
        match self {
            ExperienceKind::Direct { peer_user_id } => {
                if peer_user_id.trim().is_empty() {
                    return Err(CoreError::EmptyField("experience.peer_user_id"));
                }
                Ok(())
            }
            ExperienceKind::Group => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupAccessRole {
    Chat,
    Observe,
}

fn default_dek_version() -> u32 {
    1
}

/// Owner-managed authorization and sharing policy for a character.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterPolicy {
    pub owner_user_id: String,
    #[serde(default)]
    pub direct_chat_users: BTreeSet<String>,
    #[serde(default)]
    pub group_members: BTreeMap<String, GroupAccessRole>,
    #[serde(default)]
    pub share_owner_private_memory_externally: bool,
    #[serde(default)]
    pub sync_device_ids: BTreeSet<String>,
    #[serde(default)]
    pub territory_grants: BTreeMap<String, BTreeSet<PeerScope>>,
    #[serde(default)]
    pub revoked_device_ids: BTreeSet<String>,
    #[serde(default = "default_dek_version")]
    pub active_dek_version: u32,
}

impl Default for CharacterPolicy {
    fn default() -> Self {
        Self {
            owner_user_id: String::new(),
            direct_chat_users: BTreeSet::new(),
            group_members: BTreeMap::new(),
            share_owner_private_memory_externally: false,
            sync_device_ids: BTreeSet::new(),
            territory_grants: BTreeMap::new(),
            revoked_device_ids: BTreeSet::new(),
            active_dek_version: 1,
        }
    }
}

impl CharacterPolicy {
    pub fn new(owner_user_id: impl Into<String>) -> Self {
        Self {
            owner_user_id: owner_user_id.into(),
            ..Self::default()
        }
    }

    pub fn is_owner(&self, user_id: &str) -> bool {
        !self.owner_user_id.is_empty() && self.owner_user_id == user_id
    }

    pub fn can_direct_chat(&self, user_id: &str) -> bool {
        self.is_owner(user_id) || self.direct_chat_users.contains(user_id)
    }

    pub fn group_role(&self, user_id: &str) -> Option<GroupAccessRole> {
        if self.is_owner(user_id) {
            Some(GroupAccessRole::Chat)
        } else {
            self.group_members.get(user_id).copied()
        }
    }

    pub fn is_visible_user(&self, user_id: &str) -> bool {
        self.can_direct_chat(user_id) || self.group_members.contains_key(user_id)
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.owner_user_id.trim().is_empty() {
            return Err(CoreError::EmptyField("policy.owner_user_id"));
        }
        if self.direct_chat_users.iter().any(|u| u.trim().is_empty()) {
            return Err(CoreError::EmptyField("policy.direct_chat_users"));
        }
        if self.group_members.keys().any(|u| u.trim().is_empty()) {
            return Err(CoreError::EmptyField("policy.group_members"));
        }
        if self.sync_device_ids.iter().any(|d| d.trim().is_empty()) {
            return Err(CoreError::EmptyField("policy.sync_device_ids"));
        }
        if self.territory_grants.keys().any(|d| d.trim().is_empty()) {
            return Err(CoreError::EmptyField("policy.territory_grants"));
        }
        if self.revoked_device_ids.iter().any(|d| d.trim().is_empty()) {
            return Err(CoreError::EmptyField("policy.revoked_device_ids"));
        }
        Ok(())
    }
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
    PluginEvent {
        plugin_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        event_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        filters: BTreeMap<String, String>,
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
                return Err(
                    "output redirection (`>`) is forbidden in read-only wake polling".to_string(),
                );
            }
            b'&' if !in_single && !in_double => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'&' {
                    i += 1;
                } else {
                    return Err(
                        "backgrounding (`&`) is forbidden in read-only wake polling".to_string(),
                    );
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
        "commit",
        "push",
        "reset",
        "checkout",
        "clean",
        "merge",
        "rebase",
        "pull",
        "add",
        "rm",
        "mv",
        "stash",
        "apply",
        "cherry-pick",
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
            return Err(format!(
                "command `{cmd}` is not allowed in read-only wake polling"
            ));
        }
        if (cmd == "sed" || cmd == "perl")
            && tokens[idx + 1..]
                .iter()
                .any(|arg| *arg == "-i" || arg.starts_with("-i"))
        {
            return Err(format!(
                "in-place `{cmd} -i` is not allowed in read-only wake polling"
            ));
        }
        if cmd == "git"
            && let Some(&sub) = tokens.get(idx + 1)
            && FORBIDDEN_GIT_SUBS.contains(&sub)
        {
            return Err(format!(
                "`git {sub}` is not allowed in read-only wake polling"
            ));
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
/// Inline bytes are transient. Backup archives can hold independent image
/// files, but no image bytes are serialized into ledger events or D1.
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
    /// Every plugin execution receipt reported during this tool call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub receipts: Vec<ExecutionReceipt>,
}

/// Where a plugin operation was attempted and, when confirmed, executed.
/// `executed_device` stays `None` when the outcome is unknown so a lost
/// receipt never looks like a successful execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionReceipt {
    pub attempted_device: String,
    #[serde(default)]
    pub executed_device: Option<String>,
    #[serde(default)]
    pub account_label: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventPayload {
    MemoryUpdated {
        slot: MemorySlot,
        source: MemoryUpdateSource,
        content: String,
        base_revision: u64,
        digested_event_ids: Vec<Uuid>,
        /// Only a deliberate manual edit may change auto-update protection.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        locked: Option<bool>,
        resolves_conflict_id: Option<Uuid>,
    },
    ConflictRecorded {
        slot: MemorySlot,
        rejected_event_id: Uuid,
        base_revision: u64,
        cloud_revision: u64,
        local_content: String,
    },
    ExperienceCreated {
        experience_id: Uuid,
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        kind: ExperienceKind,
        #[serde(default)]
        participants: BTreeSet<String>,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        tags: BTreeSet<String>,
        #[serde(default, skip_serializing_if = "ExperienceCategory::is_default")]
        category: ExperienceCategory,
    },
    ExperienceUpdated {
        experience_id: Uuid,
        /// Last known stream event, not a cursor. Details remain on the Stream channel.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stream_tip: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_endpoint: Option<String>,
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        status: Option<ExperienceStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        participants: Option<BTreeSet<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tags: Option<BTreeSet<String>>,
    },
    InputRecorded {
        experience_id: Uuid,
        origin: InputOrigin,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speaker_user_id: Option<String>,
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
    CharacterPolicyUpdated {
        policy: CharacterPolicy,
        base_revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_claim: Option<CharacterAuthClaim>,
    },
    /// Lightweight dreaming progress marker when all inspected slots returned
    /// `should_update: false`. Advances `digested_event_ids` and `last_dreamed_at`
    /// without bumping any `MemorySlot` revision.
    DreamCheckpointRecorded {
        experience_id: Uuid,
        digested_event_ids: Vec<Uuid>,
    },
    /// Cryptographic root owner key rotation preserving `character_uuid`.
    OwnerKeyRotated {
        previous_owner_user_id: String,
        new_owner_user_id: String,
        new_owner_public_key: HybridVerifyKey,
        rotation_signature: HybridSignature,
    },
    /// Thin scheduling checkpoint for a delegated job backed by `job.experience_id`.
    JobChanged {
        base_revision: u64,
        job: Box<crate::core::jobs::Job>,
    },
    /// Monotonic append-only pointer for proactive replies and read receipts.
    InboxReceipt {
        message_id: Uuid,
        read: bool,
    },
    /// Event on an independent encrypted channel stream (group or character direct).
    Channel {
        action: super::phone::ChannelAction,
    },
    /// Per-character/per-owner subjective phone state event.
    Phone {
        action: super::phone::PhoneAction,
    },
    /// Immutable audit-backed skill file/bundle mutation (character-scoped, E2EE priority channel).
    SkillChanged {
        op: super::skills::SkillChangeOp,
        actor: super::skills::SkillActor,
        reason: String,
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

    /// Strict validation applied only to newly constructed events via [`EventEnvelope::new`],
    /// allowing legacy deserialized events to retain `speaker_user_id: None`.
    pub fn validate_new(&self) -> Result<(), CoreError> {
        if let EventPayload::InputRecorded {
            origin: InputOrigin::UserClient,
            speaker_user_id,
            ..
        } = self
        {
            match speaker_user_id {
                Some(uid) if !uid.trim().is_empty() => {}
                _ => return Err(CoreError::EmptyField("speaker_user_id")),
            }
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        match self {
            EventPayload::MemoryUpdated {
                slot,
                source,
                locked,
                ..
            } => {
                if locked.is_some() && *source != MemoryUpdateSource::Manual {
                    return Err(CoreError::InvalidWakeRule(
                        "only manual memory updates may change lock state".into(),
                    ));
                }
                slot.validate()
            }
            EventPayload::ConflictRecorded { slot, .. } => slot.validate(),
            EventPayload::ExperienceCreated {
                kind,
                participants,
                tags,
                summary,
                ..
            } => {
                kind.validate()?;
                if participants.iter().any(|p| p.trim().is_empty()) {
                    return Err(CoreError::EmptyField("participants"));
                }
                if let ExperienceKind::Direct { peer_user_id } = kind
                    && participants.iter().any(|p| p != peer_user_id)
                {
                    return Err(CoreError::InvalidExperienceTransition(format!(
                        "Direct experience for `{peer_user_id}` cannot include other participants"
                    )));
                }
                validate_experience_tags(tags)?;
                if let Some(s) = summary {
                    validate_experience_summary(s)?;
                }
                Ok(())
            }
            EventPayload::ExperienceUpdated {
                participants,
                tags,
                summary,
                ..
            } => {
                if let Some(parts) = participants
                    && parts.iter().any(|p| p.trim().is_empty())
                {
                    return Err(CoreError::EmptyField("participants"));
                }
                if let Some(t) = tags {
                    validate_experience_tags(t)?;
                }
                if let Some(s) = summary {
                    validate_experience_summary(s)?;
                }
                Ok(())
            }
            EventPayload::InputRecorded {
                speaker_user_id, ..
            } => {
                if let Some(uid) = speaker_user_id
                    && uid.trim().is_empty()
                {
                    return Err(CoreError::EmptyField("speaker_user_id"));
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
                    WakeTriggerKind::PluginEvent {
                        plugin_id, filters, ..
                    } => {
                        let pid = plugin_id.trim();
                        if pid.is_empty()
                            || !pid.chars().all(|c| {
                                c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
                            })
                        {
                            return Err(CoreError::InvalidWakeRule(
                                "plugin_event.plugin_id must be non-empty alphanumeric/._-".into(),
                            ));
                        }
                        if filters.len() > 16 {
                            return Err(CoreError::InvalidWakeRule(
                                "plugin_event.filters must have at most 16 entries".into(),
                            ));
                        }
                        for (k, v) in filters {
                            if k.trim().is_empty() || v.trim().is_empty() {
                                return Err(CoreError::InvalidWakeRule(
                                    "plugin_event.filters keys and values must be non-empty".into(),
                                ));
                            }
                        }
                    }
                }
                Ok(())
            }
            EventPayload::CharacterPolicyUpdated { policy, .. } => policy.validate(),
            EventPayload::OwnerKeyRotated {
                previous_owner_user_id,
                new_owner_user_id,
                new_owner_public_key,
                ..
            } => {
                if previous_owner_user_id.trim().is_empty() {
                    return Err(CoreError::EmptyField("previous_owner_user_id"));
                }
                if new_owner_user_id.trim().is_empty() {
                    return Err(CoreError::EmptyField("new_owner_user_id"));
                }
                let expected = compute_user_id(new_owner_public_key);
                if *new_owner_user_id != expected {
                    return Err(CoreError::InvalidOwnerKeyRotation(format!(
                        "new_owner_user_id `{new_owner_user_id}` does not match public key fingerprint `{expected}`"
                    )));
                }
                Ok(())
            }
            EventPayload::JobChanged { job, .. } => job
                .validate()
                .map_err(CoreError::InvalidWakeRule),
            EventPayload::EventRevoked { .. }
            | EventPayload::WakeRuleDeleted { .. }
            | EventPayload::DreamCheckpointRecorded { .. }
            | EventPayload::InboxReceipt { .. } => Ok(()),
            EventPayload::Channel { action } => action.validate(),
            EventPayload::Phone { action } => action.validate(),
            EventPayload::SkillChanged { op, reason, .. } => {
                super::skills::validate_skill_change(op, reason)
            }
        }
    }

    pub fn sync_channel(&self) -> SyncChannel {
        match self {
            EventPayload::MemoryUpdated { .. }
            | EventPayload::ConflictRecorded { .. }
            | EventPayload::ExperienceCreated { .. }
            | EventPayload::ExperienceUpdated { .. }
            | EventPayload::WakeRuleUpserted { .. }
            | EventPayload::WakeRuleDeleted { .. }
            | EventPayload::CharacterPolicyUpdated { .. }
            | EventPayload::DreamCheckpointRecorded { .. }
            | EventPayload::OwnerKeyRotated { .. }
            | EventPayload::JobChanged { .. }
            | EventPayload::InboxReceipt { .. }
            | EventPayload::Channel { .. }
            | EventPayload::Phone { .. }
            | EventPayload::SkillChanged { .. } => SyncChannel::Priority,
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
            | EventPayload::WakeRuleDeleted { .. }
            | EventPayload::CharacterPolicyUpdated { .. }
            | EventPayload::OwnerKeyRotated { .. }
            | EventPayload::InboxReceipt { .. }
            | EventPayload::Channel { .. }
            | EventPayload::Phone { .. }
            | EventPayload::SkillChanged { .. } => None,
            EventPayload::ExperienceCreated { experience_id, .. }
            | EventPayload::ExperienceUpdated { experience_id, .. }
            | EventPayload::InputRecorded { experience_id, .. }
            | EventPayload::AgentStepCompleted { experience_id, .. }
            | EventPayload::CompactCheckpoint { experience_id, .. }
            | EventPayload::EventRevoked { experience_id, .. }
            | EventPayload::DreamCheckpointRecorded { experience_id, .. } => Some(*experience_id),
            EventPayload::JobChanged { job, .. } => Some(job.experience_id),
        }
    }

    pub fn slot_key(&self) -> Option<String> {
        match self {
            EventPayload::MemoryUpdated { slot, .. }
            | EventPayload::ConflictRecorded { slot, .. } => Some(slot.slot_key()),
            EventPayload::JobChanged { job, .. } => Some(job.slot_key()),
            _ => None,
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

/// Deterministic domain-separated canonical transcript signed by the previous owner
/// when issuing [`EventPayload::OwnerKeyRotated`].
pub fn owner_key_rotation_signing_bytes(
    character_uuid: Uuid,
    previous_owner_user_id: &str,
    new_owner_user_id: &str,
    new_owner_public_key: &HybridVerifyKey,
    effective_at: i64,
) -> Vec<u8> {
    const DOMAIN: &[u8] = b"animus-owner-key-rotated-v2:";
    let pk_bytes = new_owner_public_key.canonical_bytes();
    let mut buf = Vec::with_capacity(
        DOMAIN.len()
            + 16
            + 4
            + previous_owner_user_id.len()
            + 4
            + new_owner_user_id.len()
            + 4
            + pk_bytes.len()
            + 8,
    );
    buf.extend_from_slice(DOMAIN);
    buf.extend_from_slice(character_uuid.as_bytes());
    buf.extend_from_slice(&(previous_owner_user_id.len() as u32).to_be_bytes());
    buf.extend_from_slice(previous_owner_user_id.as_bytes());
    buf.extend_from_slice(&(new_owner_user_id.len() as u32).to_be_bytes());
    buf.extend_from_slice(new_owner_user_id.as_bytes());
    buf.extend_from_slice(&(pk_bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(&pk_bytes);
    buf.extend_from_slice(&effective_at.to_be_bytes());
    buf
}

pub const MAX_EXPERIENCE_TAGS: usize = 16;
pub const MAX_EXPERIENCE_TAG_CHARS: usize = 48;

/// Normalizes a single experience tag (trimmed, stripped of leading `#`, lowercased).
/// Returns `None` if empty or invalid (control chars or exceeding length limit).
pub fn normalize_experience_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('#').trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_EXPERIENCE_TAG_CHARS
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(trimmed.to_lowercase())
}

/// Normalizes a collection of raw tags into a bounded, deduplicated `BTreeSet`.
pub fn normalize_experience_tags<I, S>(raw: I) -> Result<BTreeSet<String>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out = BTreeSet::new();
    for item in raw {
        let s = item.as_ref();
        if s.trim().is_empty() {
            continue;
        }
        let Some(norm) = normalize_experience_tag(s) else {
            return Err(format!(
                "invalid experience tag `{s}` (1..={MAX_EXPERIENCE_TAG_CHARS} non-control chars)"
            ));
        };
        out.insert(norm);
        if out.len() > MAX_EXPERIENCE_TAGS {
            return Err(format!(
                "too many experience tags (max {MAX_EXPERIENCE_TAGS})"
            ));
        }
    }
    Ok(out)
}

fn validate_experience_tags(tags: &BTreeSet<String>) -> Result<(), CoreError> {
    if tags.len() > MAX_EXPERIENCE_TAGS {
        return Err(CoreError::EmptyField("tags (max 16)"));
    }
    for tag in tags {
        if normalize_experience_tag(tag).is_none() {
            return Err(CoreError::EmptyField("tags"));
        }
    }
    Ok(())
}

pub const MAX_EXPERIENCE_SUMMARY_CHARS: usize = 1000;

/// Normalizes an experience summary string: trims outer whitespace and enforces
/// the character limit and absence of NUL bytes. An empty string is allowed so
/// callers can explicitly clear an existing summary.
pub fn normalize_experience_summary(raw: &str) -> Result<String, String> {
    if raw.contains('\0') {
        return Err("experience summary must not contain NUL bytes".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.chars().count() > MAX_EXPERIENCE_SUMMARY_CHARS {
        return Err(format!(
            "experience summary too long (max {MAX_EXPERIENCE_SUMMARY_CHARS} chars)"
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_experience_summary(summary: &str) -> Result<(), CoreError> {
    if summary.contains('\0') || summary.trim().chars().count() > MAX_EXPERIENCE_SUMMARY_CHARS {
        return Err(CoreError::EmptyField("summary (max 1000 chars)"));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    InvalidChannel(String),
    InvalidPhoneAction(String),
    InvalidSkill(String),
    EmptyField(&'static str),
    InvalidSlotKey(String),
    InvalidExperienceTransition(String),
    InvalidAuthClaim(String),
    InvalidOwnerKeyRotation(String),
    DuplicateToolCallId(String),
    DuplicateToolResultId(String),
    MissingToolResult(String),
    UnexpectedToolResult(String),
    InvalidWakeRule(String),
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoreError::InvalidChannel(msg) => write!(f, "invalid channel event: {msg}"),
            CoreError::InvalidPhoneAction(msg) => write!(f, "invalid phone action: {msg}"),
            CoreError::InvalidSkill(msg) => write!(f, "invalid skill change: {msg}"),
            CoreError::EmptyField(field) => write!(f, "required field `{field}` must not be empty"),
            CoreError::InvalidSlotKey(key) => write!(f, "invalid memory slot key `{key}`"),
            CoreError::InvalidExperienceTransition(msg) => {
                write!(f, "invalid experience transition: {msg}")
            }
            CoreError::InvalidAuthClaim(msg) => {
                write!(f, "invalid character auth claim: {msg}")
            }
            CoreError::InvalidOwnerKeyRotation(msg) => {
                write!(f, "invalid owner key rotation: {msg}")
            }
            CoreError::DuplicateToolCallId(id) => {
                write!(f, "duplicate tool call_id `{id}` in step")
            }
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

#[cfg(test)]
mod plugin_event_tests {
    use super::*;

    #[test]
    fn plugin_event_wake_rule_roundtrip_and_validation() {
        let mut filters = BTreeMap::new();
        filters.insert("subject".into(), "*DFT*".into());
        let rule = WakeRule {
            rule_id: Uuid::now_v7(),
            name: "DFT mail".into(),
            prompt: "Summarize new DFT email".into(),
            kind: WakeTriggerKind::PluginEvent {
                plugin_id: "mail".into(),
                event_type: Some("mail.received".into()),
                source: Some("work".into()),
                channel: None,
                filters,
            },
            target_device: None,
            cooldown_secs: 60,
            enabled: true,
        };
        let json_val = serde_json::to_value(&rule).unwrap();
        assert_eq!(json_val["kind"]["type"], "plugin_event");
        assert!(json_val["kind"].get("channel").is_none());
        let parsed: WakeRule = serde_json::from_value(json_val).unwrap();
        assert_eq!(parsed, rule);

        let env = EventEnvelope::new(
            Uuid::now_v7(),
            Uuid::now_v7(),
            1_700_000_000_000,
            "dev-1",
            EventPayload::WakeRuleUpserted { rule },
        );
        assert!(env.is_ok());

        let bad_rule = WakeRule {
            rule_id: Uuid::now_v7(),
            name: "Bad".into(),
            prompt: "x".into(),
            kind: WakeTriggerKind::PluginEvent {
                plugin_id: "bad/plugin".into(),
                event_type: None,
                source: None,
                channel: None,
                filters: BTreeMap::new(),
            },
            target_device: None,
            cooldown_secs: 60,
            enabled: true,
        };
        let bad_env = EventEnvelope::new(
            Uuid::now_v7(),
            Uuid::now_v7(),
            1_700_000_000_000,
            "dev-1",
            EventPayload::WakeRuleUpserted { rule: bad_rule },
        );
        assert!(bad_env.is_err());
    }
}
