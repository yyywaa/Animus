//! Pure functional core: immutable event definitions, validation invariants,
//! privacy-split memory slots, and deterministic state folding.
//! Must remain free of I/O and side effects.

pub mod context;
pub mod event;
pub mod jobs;
pub mod phone;
pub mod skills;
pub mod state;
#[cfg(test)]
mod tests;

pub use context::{
    ContextItem, ContextRole, DEFAULT_SOUL_BOOTSTRAP, FunctionCallOutputContent, InputContentPart,
    LocalContext, ReasoningSummaryPart, append_step_outputs_and_results, build_identity_sections,
};
pub use event::{
    CharacterAuthClaim, CharacterPolicy, CompactReference, CompactTrigger, CoreError,
    DEFAULT_WAKE_COOLDOWN_SECS, EventEnvelope, EventPayload, ExperienceCategory, ExperienceKind,
    ExperienceStatus, GroupAccessRole, HybridSignature, HybridVerifyKey, InputOrigin,
    MAX_WAKE_RULES_PER_CHARACTER,
    MIN_WAKE_INTERVAL_SECS, MIN_WAKE_POLL_SECS, MediaAttachment, MediaKind, MemorySlot,
    MemoryUpdateSource, ModelOutputItem, PeerScope, StdoutMatchMode, SyncChannel, ToolCallResult,
    ExecutionReceipt,
    WakeRule, WakeTriggerKind, MAX_EXPERIENCE_SUMMARY_CHARS, normalize_experience_summary,
    normalize_experience_tag, normalize_experience_tags,
    owner_key_rotation_signing_bytes, validate_readonly_bash_command,
};
pub use phone::{
    ApprovalStatus, AttachmentKind, ChannelAction, ChannelAttachment, ChannelKind, ChannelMessage,
    ChannelState, ChannelTimelineEntry, FoldedApproval, MemberApprovalKind, NotifyPolicy,
    PhoneAction, PhoneState, TrackedChannel, direct_channel_uuid, fold_channel, fold_phone_state,
    owner_phone_uuid, parse_mentions, participant_character, participant_user, valid_group_name,
    valid_message_text,
};
pub use skills::{
    MAX_SKILL_FILE_BYTES, MAX_SKILL_FILES_PER_SKILL, SkillActor, SkillAuditEntry, SkillChangeOp,
    SkillDoc, is_habitat_notebook_slug, normalize_skill_slug, parse_skill_frontmatter,
    validate_skill_path,
};
pub use state::{
    CheckpointRecord, CoreState, CoreStateSnapshot, CORE_STATE_SNAPSHOT_VERSION, ExperienceSummary, ExperienceVisibilityScope, MemoryDoc,
    OpenConflict, is_experience_visible,
};
