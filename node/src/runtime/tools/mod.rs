//! Pi-inspired minimalist toolset (`read`, `write`, `edit`, `bash`) plus
//! event-injected background task controls (`task.status`, `task.kill`).

pub mod bash_guard;
pub mod desktop;
pub mod fs;
pub mod guardrails;
pub mod memory;
pub mod phone;
pub mod skills;
pub mod tasks;
pub mod truncate;
pub mod wake;

use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::mpsc;

use crate::runtime::plugin::{HostCapability, PluginRegistry};
use crate::storage::StoreHandle;

pub use bash_guard::{
    APPROVE_TOOL_NAME, BashCommandGuard, DENY_TOOL_NAME, GuardDecision, GuardLlmResolver,
    LlmBashGuard, RiskMatch, guard_tool_definitions, match_high_risk_command,
};
pub use fs::{EditTool, ReadTool, WriteTool};
pub use guardrails::SecurityGuardrails;
pub use memory::{CORE_MEMORY_PLUGIN_ID, register_memory_tools, register_memory_tools_for_uuid};
pub use phone::{
    CORE_PHONE_PLUGIN_ID, CharacterUuidResolver, DisplayNamesProvider, PhoneEventCallback,
    PhoneRuntimeNotice, register_phone_tools, register_phone_tools_for_uuid,
    register_phone_tools_for_uuid_with_display_names,
};
pub use skills::{
    CORE_SKILLS_PLUGIN_ID, describe_skills_for_context, register_skill_tools_for_uuid,
};
pub use tasks::{
    BackgroundTaskManager, BashTool, DEFAULT_BASH_WAIT_MS, TaskCompletionNotice, TaskKillTool,
    TaskState, TaskStatusTool,
};
pub use truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, HeadSlice, TailSlice};
pub use wake::{
    CORE_WAKE_PLUGIN_ID, MAX_WAKE_STDOUT_BYTES, PluginScopeChecker, execute_readonly_poll_command,
    register_wake_tools, register_wake_tools_for_uuid,
    register_wake_tools_for_uuid_with_scope_checker, validate_wake_poll_command,
};

pub const CORE_CODING_PLUGIN_ID: &str = "core.coding";

/// Registers the default Animus toolset (`get-tool-docs`, `core.coding`,
/// character-scoped `core.memory`, and character-scoped `core.wake`) into a `PluginRegistry`.
pub fn register_default_toolset(
    registry: &PluginRegistry,
    character_id: impl Into<String>,
    device_id: impl Into<String>,
    workspace_root: PathBuf,
    blobs_dir: PathBuf,
    store: StoreHandle,
    completion_tx: Option<mpsc::Sender<TaskCompletionNotice>>,
) -> Result<BackgroundTaskManager, String> {
    let character_id = character_id.into();
    let device_id = device_id.into();
    registry.register_tool_docs_capability()?;
    let manager = register_coding_tools(registry, workspace_root, blobs_dir, completion_tx)?;
    register_memory_tools(
        registry,
        character_id.clone(),
        device_id.clone(),
        store.clone(),
        None,
        None,
    )?;
    register_phone_tools(
        registry,
        character_id.clone(),
        device_id.clone(),
        store.clone(),
        None,
        None,
    )?;
    register_wake_tools(registry, character_id, device_id, store, None)?;
    Ok(manager)
}

/// Registers the Pi-inspired file & shell toolset into `PluginRegistry` using
/// default crown-jewel guardrails (protecting `blobs_dir`'s parent Animus data dir
/// and standard user credential directories).
pub fn register_coding_tools(
    registry: &PluginRegistry,
    workspace_root: PathBuf,
    blobs_dir: PathBuf,
    completion_tx: Option<mpsc::Sender<TaskCompletionNotice>>,
) -> Result<BackgroundTaskManager, String> {
    let guardrails =
        SecurityGuardrails::default_for_data_dir(blobs_dir.parent(), &[], None, true);
    register_coding_tools_with_guardrails(
        registry,
        workspace_root,
        blobs_dir,
        guardrails,
        completion_tx,
    )
}

/// Registers the Pi-inspired file & shell toolset with explicit `SecurityGuardrails`.
pub fn register_coding_tools_with_guardrails(
    registry: &PluginRegistry,
    default_cwd: PathBuf,
    blobs_dir: PathBuf,
    guardrails: SecurityGuardrails,
    completion_tx: Option<mpsc::Sender<TaskCompletionNotice>>,
) -> Result<BackgroundTaskManager, String> {
    let manager = BackgroundTaskManager::with_guardrails(
        blobs_dir,
        default_cwd.clone(),
        guardrails.clone(),
        completion_tx,
    );
    let capabilities: Vec<Arc<dyn HostCapability>> = vec![
        Arc::new(ReadTool::with_guardrails(
            default_cwd.clone(),
            guardrails.clone(),
        )),
        Arc::new(WriteTool::with_guardrails(
            default_cwd.clone(),
            guardrails.clone(),
        )),
        Arc::new(EditTool::with_guardrails(default_cwd, guardrails)),
        Arc::new(BashTool::new(manager.clone())),
        Arc::new(TaskStatusTool::new(manager.clone())),
        Arc::new(TaskKillTool::new(manager.clone())),
    ];
    registry.register_plugin(CORE_CODING_PLUGIN_ID, None, capabilities)?;
    Ok(manager)
}
