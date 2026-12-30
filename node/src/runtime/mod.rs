//! Imperative shell / microkernel runtime: character definitions, hot-pluggable
//! capability registry, restricted QuickJS sandbox, stateless Responses API
//! client, and event-centric character execution loop.

pub mod character;
pub mod compact;
pub mod config;
pub mod dreaming;
pub mod engine;
pub mod fix;
pub mod health;
pub mod llm;
pub mod oauth;
pub mod phone_router;
pub mod plugin;
pub mod plugin_loader;
mod qq;
pub mod sandbox;
pub mod scheduler;
pub mod tools;
pub mod usage;

pub use character::CharacterConfig;
pub use compact::{CompactEngine, CompactOutcome};
pub use config::{
    BashSettings, BashSettingsPatch, CloudSettings, CloudSettingsPatch, LlmSettings,
    LlmSettingsPatch, MeteredStreamPolicy, NodeConfig, NodeConfigPatch, P2pRelayMode, P2pSettings,
    P2pSettingsPatch, PublicCloudSettings, PublicLlmSettings, PublicNodeConfig, SandboxSettings,
    SandboxSettingsPatch,
};
pub use dreaming::{
    DreamOutcome, DreamRunConfig, DreamRunResult, DreamStopReason, DreamingEngine,
};
pub use engine::{CharacterRuntime, PendingInput, RuntimeStreamEvent, TurnControl, TurnOutcome};
pub use fix::{ConflictFixEngine, ConflictFixOutcome};
pub use llm::{
    LlmProvider, ModelCompletion, ModelRequest, RUN_JS_TOOL_NAME, ResponsesClient, StreamDelta,
    StreamDeltaField, TokenUsage, ToolTurnSession, run_js_tool_definition,
};
pub use oauth::{
    FlowBinding, OAuthFlowKind, OAuthFlowStatusKind, OAuthFlowStatusView, OAuthManager, OAuthOwner,
    OAuthResolvedCredentials, OAuthSpec, OAuthStartResult, OAuthStatus, OAuthTokenRecord,
    TokenRequestFormat,
};
pub use qq::{QqStep, execute_qq_step};
pub use phone_router::{
    DEFAULT_LONG_CHAT_REMINDER_THRESHOLD, DEFAULT_PHONE_DEBOUNCE_MS, DEFAULT_PHONE_MAX_WAIT_MS,
    LocalCharacterResolver, PHONE_WAKE_LEASE_TTL_SECS, PhoneRouter, PhoneRouterConfig,
    PhoneUiEvent, PhoneWakeDispatcher, WakeLeaseAcquirer,
};
pub use plugin::{
    BoxFuture, CapabilitySpec, GET_TOOL_DOCS_NAME, HostCapability, PluginRegistry,
    PluginSkillEntry, PluginVisibility, RegisteredPluginInfo, RemoteToolRouter,
};
pub use plugin_loader::{
    CORE_PLUGINS_PLUGIN_ID, ManifestCapability, PluginConfigField, PluginConfigFieldType,
    PluginKind, PluginManager, PluginManifest, PluginPatch, PluginRecord, PluginReloadSummary,
    PluginScope, PluginStatus, register_plugin_reload_tool,
};
pub use sandbox::{JsSandbox, SandboxConfig, SandboxOutput};
pub use scheduler::{
    BACKUP_INTERVAL_MS, BackgroundCoordinator, BackupSyncStatus, FullBackupOutcome,
    MeteredDecision, MeteredPromptScope, PendingMeteredPrompt, StreamUploadOutcome,
    detect_metered_network,
};
pub use tools::{
    APPROVE_TOOL_NAME, BackgroundTaskManager, BashCommandGuard, CORE_CODING_PLUGIN_ID,
    CORE_MEMORY_PLUGIN_ID, CORE_PHONE_PLUGIN_ID, CORE_SKILLS_PLUGIN_ID, CORE_WAKE_PLUGIN_ID,
    CharacterUuidResolver, DENY_TOOL_NAME, GuardDecision, LlmBashGuard,
    MAX_WAKE_STDOUT_BYTES, PhoneEventCallback, PhoneRuntimeNotice, RiskMatch,
    SecurityGuardrails, TaskCompletionNotice, describe_skills_for_context,
    execute_readonly_poll_command, match_high_risk_command, register_coding_tools,
    register_coding_tools_with_guardrails, register_default_toolset, register_memory_tools,
    register_memory_tools_for_uuid, register_phone_tools, register_phone_tools_for_uuid,
    register_phone_tools_for_uuid_with_display_names,
    PluginScopeChecker, register_skill_tools_for_uuid, register_wake_tools,
    register_wake_tools_for_uuid, register_wake_tools_for_uuid_with_scope_checker,
    validate_wake_poll_command,
};
