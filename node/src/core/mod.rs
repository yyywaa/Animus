//! Pure functional core: immutable event definitions, validation invariants,
//! privacy-split memory slots, and deterministic state folding.
//! Must remain free of I/O and side effects.

pub mod context;
pub mod event;
pub mod jobs;
pub mod state;
#[cfg(test)]
mod tests;

pub use context::{
    ContextItem, ContextRole, DEFAULT_SOUL_BOOTSTRAP, FunctionCallOutputContent, InputContentPart,
    LocalContext, ReasoningSummaryPart,
};
pub use event::{
    CharacterAuthClaim, CharacterPolicy, CompactReference, CompactTrigger, CoreError,
    DEFAULT_WAKE_COOLDOWN_SECS, EventEnvelope, EventPayload, ExperienceKind, ExperienceStatus,
    GroupAccessRole, HybridSignature, HybridVerifyKey, InputOrigin, MAX_WAKE_RULES_PER_CHARACTER,
    MIN_WAKE_INTERVAL_SECS, MIN_WAKE_POLL_SECS, MediaAttachment, MediaKind, MemorySlot,
    MemoryUpdateSource, ModelOutputItem, PeerScope, StdoutMatchMode, SyncChannel, ToolCallResult,
    WakeRule, WakeTriggerKind, owner_key_rotation_signing_bytes, validate_readonly_bash_command,
};
pub use state::{CheckpointRecord, CoreState, ExperienceSummary, MemoryDoc, OpenConflict};
