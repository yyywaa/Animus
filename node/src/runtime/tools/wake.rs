use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;

use crate::core::{
    CoreState, DEFAULT_WAKE_COOLDOWN_SECS, EventEnvelope, EventPayload,
    MAX_WAKE_RULES_PER_CHARACTER, MIN_WAKE_INTERVAL_SECS, MIN_WAKE_POLL_SECS, StdoutMatchMode,
    WakeRule, WakeTriggerKind, validate_readonly_bash_command,
};
use crate::runtime::plugin::{BoxFuture, CapabilitySpec, HostCapability, PluginRegistry};
use crate::runtime::tools::bash_guard::match_high_risk_command;
use crate::storage::StoreHandle;

pub const CORE_WAKE_PLUGIN_ID: &str = "core.wake";
pub const MAX_WAKE_STDOUT_BYTES: usize = 16 * 1024;
pub const WAKE_POLL_TIMEOUT_SECS: u64 = 10;

/// Registers the character-scoped self-wakeup tools (`wake.list`, `wake.create`,
/// `wake.delete`) into `PluginRegistry`.
pub fn register_wake_tools(
    registry: &PluginRegistry,
    character_id: impl Into<String>,
    device_id: impl Into<String>,
    store: StoreHandle,
    priority_notifier: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<(), String> {
    let character_id = character_id.into();
    register_wake_tools_for_uuid(
        registry,
        crate::legacy_character_uuid(&character_id),
        character_id,
        device_id,
        store,
        priority_notifier,
    )
}

/// Returns the plugin's `character_scope` if it is restricted to a single character.
pub type PluginScopeChecker = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub fn register_wake_tools_for_uuid(
    registry: &PluginRegistry,
    character_uuid: Uuid,
    character_id: String,
    device_id: impl Into<String>,
    store: StoreHandle,
    priority_notifier: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<(), String> {
    register_wake_tools_for_uuid_with_scope_checker(
        registry,
        character_uuid,
        character_id,
        device_id,
        store,
        priority_notifier,
        None,
    )
}

pub fn register_wake_tools_for_uuid_with_scope_checker(
    registry: &PluginRegistry,
    character_uuid: Uuid,
    character_id: String,
    device_id: impl Into<String>,
    store: StoreHandle,
    priority_notifier: Option<Arc<dyn Fn() + Send + Sync>>,
    plugin_scope_checker: Option<PluginScopeChecker>,
) -> Result<(), String> {
    let ctx = WakeToolContext {
        character_uuid,
        character_id: character_id.clone(),
        device_id: device_id.into(),
        store,
        priority_notifier,
        plugin_scope_checker,
    };
    let capabilities: Vec<Arc<dyn HostCapability>> = vec![
        Arc::new(WakeListTool(ctx.clone())),
        Arc::new(WakeCreateTool(ctx.clone())),
        Arc::new(WakeDeleteTool(ctx)),
    ];
    registry.register_plugin(CORE_WAKE_PLUGIN_ID, Some(character_id), capabilities)?;
    Ok(())
}

/// Validates a `BashCondition` command with both core read-only rules and the
/// high-risk command matcher.
pub fn validate_wake_poll_command(command: &str) -> Result<(), String> {
    validate_readonly_bash_command(command)?;
    let risks = match_high_risk_command(command);
    if let Some(first) = risks.first() {
        return Err(format!(
            "command rejected by high-risk guard ({}): {}",
            first.category, first.detail
        ));
    }
    Ok(())
}

/// Executes a validated read-only bash condition command with a strict timeout
/// and capped stdout capture (16 KiB).
pub async fn execute_readonly_poll_command(
    command: &str,
    workspace_root: &Path,
) -> Result<String, String> {
    validate_wake_poll_command(command)?;

    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(command)
        .current_dir(workspace_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let output = timeout(Duration::from_secs(WAKE_POLL_TIMEOUT_SECS), cmd.output())
        .await
        .map_err(|_| format!("wake poll command timed out after {WAKE_POLL_TIMEOUT_SECS}s"))?
        .map_err(|e| format!("failed to spawn wake poll command: {e}"))?;

    let mut bytes = output.stdout;
    if bytes.len() > MAX_WAKE_STDOUT_BYTES {
        bytes.truncate(MAX_WAKE_STDOUT_BYTES);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[derive(Clone)]
struct WakeToolContext {
    character_uuid: Uuid,
    character_id: String,
    device_id: String,
    store: StoreHandle,
    priority_notifier: Option<Arc<dyn Fn() + Send + Sync>>,
    plugin_scope_checker: Option<PluginScopeChecker>,
}

impl WakeToolContext {
    async fn load_state(&self) -> Result<CoreState, String> {
        let state = self
            .store
            .load_core_state(self.character_uuid)
            .await
            .map_err(|e| format!("failed to load events: {e}"))?;
        Ok(state)
    }

    fn now_ms() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    fn make_envelope(&self, payload: EventPayload) -> Result<EventEnvelope, String> {
        EventEnvelope::new(
            Uuid::now_v7(),
            self.character_uuid,
            Self::now_ms(),
            self.device_id.clone(),
            payload,
        )
        .map_err(|e| format!("invalid wake event: {e}"))
    }

    fn notify_priority(&self) {
        if let Some(cb) = &self.priority_notifier {
            cb();
        }
    }

    fn webhook_path(&self, rule_id: Uuid) -> String {
        format!("/api/v1/webhooks/{}/{}", self.character_id, rule_id)
    }
}

struct WakeListTool(WakeToolContext);

impl HostCapability for WakeListTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "wake.list".into(),
            signature: "{} -> { rules: WakeRuleSummary[] }".into(),
            description: "List all active self-wakeup rules (timers, webhooks, read-only bash conditions) synced across devices.".into(),
        }
    }

    fn invoke(&self, _args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let state = ctx.load_state().await?;
            let rules: Vec<Value> = state
                .wake_rules
                .values()
                .map(|r| {
                    let mut entry = json!({
                        "rule_id": r.rule_id,
                        "name": r.name,
                        "prompt": r.prompt,
                        "kind": match &r.kind {
                            WakeTriggerKind::Webhook { .. } => json!({"type": "webhook"}),
                            kind => json!(kind),
                        },
                        "target_device": r.target_device,
                        "cooldown_secs": r.cooldown_secs,
                        "enabled": r.enabled,
                    });
                    if matches!(r.kind, WakeTriggerKind::Webhook { .. })
                        && let Some(obj) = entry.as_object_mut()
                    {
                        obj.insert(
                            "webhook_path".to_string(),
                            Value::String(ctx.webhook_path(r.rule_id)),
                        );
                    }
                    entry
                })
                .collect();
            Ok(json!({ "rules": rules }))
        })
    }
}

struct WakeCreateTool(WakeToolContext);

impl HostCapability for WakeCreateTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "wake.create".into(),
            signature: "{ name: string, prompt: string, kind: 'once'|'interval'|'webhook'|'bash_condition'|'plugin_event', delay_secs?: number, fire_at_ms?: number, every_secs?: number, command?: string, interval_secs?: number, match_mode?: 'contains'|'not_contains'|'equals'|'non_empty'|'glob', pattern?: string, edge_triggered?: boolean, plugin_id?: string, event_type?: string, source?: string, channel?: string, filters?: Record<string,string>, target_device?: string, cooldown_secs?: number } -> { rule_id, ... }".into(),
            description: "Create a cloud-synced self-wakeup rule: one-shot/interval timer, incoming webhook, plugin event subscription, or read-only bash stdout polling condition.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let state = ctx.load_state().await?;
            if state.wake_rules.len() >= MAX_WAKE_RULES_PER_CHARACTER {
                return Err(format!(
                    "wake rule limit reached ({MAX_WAKE_RULES_PER_CHARACTER}); delete an unused rule first"
                ));
            }

            let name = args
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing non-empty string `name`".to_string())?
                .to_string();

            let prompt = args
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing non-empty string `prompt`".to_string())?
                .to_string();

            let target_device = args
                .get("target_device")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let cooldown_secs = args
                .get("cooldown_secs")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_WAKE_COOLDOWN_SECS);

            let kind_str = args
                .get("kind")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing string `kind`".to_string())?;

            let now_ms = WakeToolContext::now_ms();
            let mut webhook_token_out: Option<String> = None;

            let kind = match kind_str {
                "once" => {
                    let fire_at_ms = if let Some(ts) = args.get("fire_at_ms").and_then(Value::as_i64)
                    {
                        ts
                    } else if let Some(delay) = args.get("delay_secs").and_then(Value::as_u64) {
                        now_ms + (delay as i64) * 1000
                    } else {
                        return Err("`once` requires `delay_secs` or `fire_at_ms`".to_string());
                    };
                    WakeTriggerKind::Once { fire_at_ms }
                }
                "interval" => {
                    let every_secs = args
                        .get("every_secs")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| "`interval` requires integer `every_secs`".to_string())?;
                    if every_secs < MIN_WAKE_INTERVAL_SECS {
                        return Err(format!(
                            "`every_secs` must be at least {MIN_WAKE_INTERVAL_SECS}s"
                        ));
                    }
                    WakeTriggerKind::Interval {
                        every_secs,
                        anchor_ms: now_ms,
                    }
                }
                "webhook" => {
                    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
                    webhook_token_out = Some(token.clone());
                    WakeTriggerKind::Webhook {
                        secret_token: token,
                    }
                }
                "bash_condition" => {
                    let command = args
                        .get("command")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "`bash_condition` requires string `command`".to_string())?
                        .to_string();
                    validate_wake_poll_command(&command)?;

                    let interval_secs = args
                        .get("interval_secs")
                        .and_then(Value::as_u64)
                        .unwrap_or(DEFAULT_WAKE_COOLDOWN_SECS);
                    if interval_secs < MIN_WAKE_POLL_SECS {
                        return Err(format!(
                            "`interval_secs` must be at least {MIN_WAKE_POLL_SECS}s"
                        ));
                    }

                    let match_mode = match args
                        .get("match_mode")
                        .and_then(Value::as_str)
                        .unwrap_or("contains")
                    {
                        "contains" => StdoutMatchMode::Contains,
                        "not_contains" => StdoutMatchMode::NotContains,
                        "equals" => StdoutMatchMode::Equals,
                        "non_empty" => StdoutMatchMode::NonEmpty,
                        "glob" => StdoutMatchMode::Glob,
                        other => return Err(format!("unknown `match_mode`: {other}")),
                    };

                    let pattern = args
                        .get("pattern")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let edge_triggered = args
                        .get("edge_triggered")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);

                    WakeTriggerKind::BashCondition {
                        command,
                        interval_secs,
                        match_mode,
                        pattern,
                        edge_triggered,
                    }
                }
                "plugin_event" => {
                    let plugin_id = args
                        .get("plugin_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "`plugin_event` requires non-empty string `plugin_id`".to_string())?
                        .to_string();

                    if let Some(checker) = &ctx.plugin_scope_checker
                        && let Some(scoped_char) = checker(&plugin_id)
                        && scoped_char != ctx.character_id
                    {
                        return Err(format!(
                            "plugin `{plugin_id}` is scoped to character `{scoped_char}` and cannot be subscribed by `{}`",
                            ctx.character_id
                        ));
                    }

                    let event_type = args
                        .get("event_type")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let source = args
                        .get("source")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let channel = args
                        .get("channel")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let mut filters = BTreeMap::new();
                    if let Some(obj) = args.get("filters").and_then(Value::as_object) {
                        for (k, v) in obj {
                            let Some(s) = v.as_str() else {
                                return Err(format!("`filters.{k}` must be a string"));
                            };
                            if !k.trim().is_empty() && !s.trim().is_empty() {
                                filters.insert(k.trim().to_string(), s.trim().to_string());
                            }
                        }
                    }

                    WakeTriggerKind::PluginEvent {
                        plugin_id,
                        event_type,
                        source,
                        channel,
                        filters,
                    }
                }
                other => return Err(format!("unknown wake `kind`: {other}")),
            };

            let rule_id = Uuid::now_v7();
            let rule = WakeRule {
                rule_id,
                name,
                prompt,
                kind,
                target_device: target_device.clone(),
                cooldown_secs,
                enabled: true,
            };

            let envelope = ctx.make_envelope(EventPayload::WakeRuleUpserted { rule })?;
            ctx.store
                .append_local(envelope)
                .await
                .map_err(|e| format!("failed to persist wake rule: {e}"))?;
            ctx.notify_priority();

            let mut out = json!({
                "rule_id": rule_id,
                "created": true,
                "target_device": target_device,
            });
            if let Some(token) = webhook_token_out
                && let Some(obj) = out.as_object_mut()
            {
                obj.insert(
                    "webhook_path".to_string(),
                    Value::String(ctx.webhook_path(rule_id)),
                );
                obj.insert("webhook_token".to_string(), Value::String(token));
            }
            Ok(out)
        })
    }
}

struct WakeDeleteTool(WakeToolContext);

impl HostCapability for WakeDeleteTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "wake.delete".into(),
            signature: "{ rule_id: string } -> { rule_id, deleted: true }".into(),
            description: "Delete an existing self-wakeup rule across all synced devices.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let rule_id_str = args
                .get("rule_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing string `rule_id`".to_string())?;
            let rule_id = Uuid::parse_str(rule_id_str)
                .map_err(|e| format!("invalid `rule_id` UUID: {e}"))?;

            let envelope = ctx.make_envelope(EventPayload::WakeRuleDeleted { rule_id })?;
            ctx.store
                .append_local(envelope)
                .await
                .map_err(|e| format!("failed to delete wake rule: {e}"))?;
            ctx.notify_priority();

            Ok(json!({ "rule_id": rule_id, "deleted": true }))
        })
    }
}

#[cfg(test)]
mod plugin_event_wake_tests {
    use super::*;
    use crate::storage::DataPaths;
    use crate::storage::SqliteStore;

    #[tokio::test]
    async fn wake_create_plugin_event_enforces_character_scope() {
        let dir = std::env::temp_dir().join(format!("animus-wake-test-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = DataPaths::from_root(dir.clone());
        let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
        let registry = PluginRegistry::new();
        let char_uuid = Uuid::now_v7();
        store
            .vault()
            .await
            .unwrap()
            .write()
            .unwrap()
            .ensure_character_dek(char_uuid)
            .unwrap();
        let checker: PluginScopeChecker = Arc::new(|pid| {
            if pid == "private_mail" {
                Some("char_other".to_string())
            } else {
                None
            }
        });
        register_wake_tools_for_uuid_with_scope_checker(
            &registry,
            char_uuid,
            "char_self".to_string(),
            "dev-1",
            store,
            None,
            Some(checker),
        )
        .unwrap();

        let ok_res = registry
            .invoke(
                "wake.create",
                json!({
                    "name": "Mail alert",
                    "prompt": "Check mail",
                    "kind": "plugin_event",
                    "plugin_id": "mail",
                    "event_type": "mail.received",
                    "filters": { "subject": "*urgent*" }
                }),
                Some("char_self".to_string()),
            )
            .await;
        assert!(ok_res.is_ok(), "expected ok, got {ok_res:?}");

        let denied = registry
            .invoke(
                "wake.create",
                json!({
                    "name": "Cross scope",
                    "prompt": "Should fail",
                    "kind": "plugin_event",
                    "plugin_id": "private_mail"
                }),
                Some("char_self".to_string()),
            )
            .await;
        assert!(denied.is_err());
        assert!(denied.unwrap_err().contains("scoped to character"));
    }
}
