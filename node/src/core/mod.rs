//! Pure functional core: immutable event definitions, validation invariants,
//! and deterministic state folding across the five-layer memory model.
//! Must remain free of I/O and side effects.

pub mod context;
pub mod event;
pub mod state;
pub mod projects;

pub use context::{
    ContextItem, ContextRole, FunctionCallOutputContent, InputContentPart, LocalContext,
    ReasoningSummaryPart,
};
pub use event::{
    CompactReference, CompactTrigger, CoreError, DEFAULT_WAKE_COOLDOWN_SECS, EventEnvelope,
    EventPayload, ExperienceStatus, InputOrigin, MAX_WAKE_RULES_PER_CHARACTER,
    MIN_WAKE_INTERVAL_SECS, MIN_WAKE_POLL_SECS, MediaAttachment, MediaKind, MemoryLayer,
    MemoryUpdateSource, ModelOutputItem, StdoutMatchMode, SyncChannel, ToolCallResult, WakeRule,
    WakeTriggerKind, validate_readonly_bash_command,
};
pub use state::{CheckpointRecord, CoreState, ExperienceSummary, MemoryDoc, OpenConflict};
