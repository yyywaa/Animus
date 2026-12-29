use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use super::plugin_loader::access::{Access, CallScope, Candidate, choose_route};
use crate::core::ExecutionReceipt;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginVisibility {
    /// Global/cloud directory capability injected into the O(1) prompt prefix.
    #[default]
    Global,
    /// Node-scoped capability omitted from the prompt prefix and discovered on
    /// demand via `plugins.discover` (zero local privilege).
    Node,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitySpec {
    pub name: String,
    pub signature: String,
    pub description: String,
}

/// A single host capability exposed to the QuickJS sandbox via `callTool(name, args)`.
pub trait HostCapability: Send + Sync {
    /// Trusted, persisted configuration only. Tool arguments cannot opt in.
    fn allows_owner_memory(&self) -> bool {
        false
    }
    fn spec(&self) -> CapabilitySpec;
    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>>;
    /// A command may need to recheck its registration after cold startup.
    fn invoke_checked<'a>(
        &'a self,
        args: Value,
        current: &'a (dyn Fn() -> bool + Sync),
    ) -> BoxFuture<'a, Result<Value, String>> {
        if current() {
            self.invoke(args)
        } else {
            Box::pin(async { Err("Tool permissions changed".into()) })
        }
    }
    fn invoke_with_scope(
        &self,
        args: Value,
        _character_id: Option<&str>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke(args)
    }
    fn invoke_with_context(
        &self,
        args: Value,
        character_id: Option<&str>,
        _experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_scope(args, character_id)
    }
}

struct RegisteredCapability {
    access: Option<Arc<Access>>,
    operation: String,
    plugin_id: String,
    visibility: PluginVisibility,
    capability: Arc<dyn HostCapability>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredPluginInfo {
    pub plugin_id: String,
    pub visibility: PluginVisibility,
    pub character_scope: Option<String>,
    pub capabilities: Vec<CapabilitySpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSkillEntry {
    pub plugin_id: String,
    pub visibility: PluginVisibility,
    pub character_scope: Option<String>,
    pub slug: String,
    pub name: String,
    pub description: String,
    /// Map of relative path (`"SKILL.md"`, `"refs/..."`) -> content.
    pub files: BTreeMap<String, String>,
}

/// Optional router injected by the P2P network layer so any tool call carrying
/// `{ device: "<label-or-peer-id>" }` transparently forwards to that peer.
pub trait RemoteToolRouter: Send + Sync {
    fn local_device_id(&self) -> &str;
    fn local_endpoint_id(&self) -> &str;
    fn invoke_remote<'a>(
        &'a self,
        device_ref: &'a str,
        tool_name: &'a str,
        args: Value,
        cid_from_runtime: Option<String>,
    ) -> BoxFuture<'a, Result<Value, String>>;
    /// Authorized candidate accounts on other same-owner devices for one tool.
    /// Never exposes accounts or operations the character is not granted.
    fn route_candidates<'a>(
        &'a self,
        _actor: Uuid,
        _tool_name: &'a str,
    ) -> BoxFuture<'a, Vec<Candidate>> {
        Box::pin(async { Vec::new() })
    }
    /// Deliver one owner-private QQ read or send step to the selected device.
    fn invoke_qq_step<'a>(
        &'a self,
        _device: &'a str,
        _actor: Uuid,
        _step: super::qq::QqStep,
        _tool_name: &'a str,
        _args: Value,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async { Err("QQ steps are not supported by this router".into()) })
    }
}

/// Hot-pluggable capability registry.
/// Registering or unregistering a plugin immediately updates available tools
/// and cleans up all capabilities owned by that plugin.
#[derive(Clone, Default)]
pub struct PluginRegistry {
    // Set only on the per-turn clone or after bilateral RPC authorization.
    pub(super) actor_uuid: Option<Uuid>,
    pub(super) qq_remote_step: bool,
    pub(crate) webhook_delivery: bool,
    desktop_actor: Option<Uuid>,
    pub(super) qq_turn: Option<Arc<super::qq::QqTurn>>,
    inner: Arc<RwLock<BTreeMap<(String, Option<String>), RegisteredCapability>>>,
    skills: Arc<RwLock<BTreeMap<(String, String, Option<String>), PluginSkillEntry>>>,
    remote_router: Arc<RwLock<Option<Arc<dyn RemoteToolRouter>>>>,
    receipts: Arc<Mutex<Vec<ExecutionReceipt>>>,
    /// Account credentials whose OAuth token expires at the given epoch ms.
    account_expiries: Arc<RwLock<BTreeMap<String, i64>>>,
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start a fresh receipt log for one tool call and return its handle.
    pub fn start_receipts(&mut self) -> Arc<Mutex<Vec<ExecutionReceipt>>> {
        let log = Arc::new(Mutex::new(Vec::new()));
        self.receipts = Arc::clone(&log);
        log
    }

    fn record_receipt(&self, receipt: ExecutionReceipt) {
        if let Ok(mut guard) = self.receipts.lock() {
            guard.push(receipt);
        }
    }

    /// Record OAuth token expiry per plugin/account so routing can avoid
    /// selecting an expired login.
    pub(crate) fn set_account_expiries(&self, expiries: BTreeMap<String, i64>) {
        if let Ok(mut guard) = self.account_expiries.write() {
            *guard = expiries;
        }
    }

    pub(crate) fn with_desktop_actor(mut self, actor: Uuid) -> Self {
        self.desktop_actor = Some(actor);
        self
    }

    pub fn set_remote_router(&self, router: Arc<dyn RemoteToolRouter>) {
        if let Ok(mut guard) = self.remote_router.write() {
            *guard = Some(router);
        }
    }

    pub fn is_local_device(&self, device_ref: &str) -> bool {
        let router = self
            .remote_router
            .read()
            .ok()
            .and_then(|g| g.clone());
        match router {
            Some(r) => {
                device_ref.eq_ignore_ascii_case(r.local_device_id())
                    || device_ref == r.local_endpoint_id()
            }
            None => false,
        }
    }

    pub fn register_plugin(
        &self,
        plugin_id: impl Into<String>,
        cid_from_runtime: Option<String>,
        capabilities: Vec<Arc<dyn HostCapability>>,
    ) -> Result<Vec<String>, String> {
        self.register_plugin_with_visibility(
            plugin_id,
            cid_from_runtime,
            PluginVisibility::Global,
            capabilities,
        )
    }

    pub fn register_plugin_with_visibility(
        &self,
        plugin_id: impl Into<String>,
        cid_from_runtime: Option<String>,
        visibility: PluginVisibility,
        capabilities: Vec<Arc<dyn HostCapability>>,
    ) -> Result<Vec<String>, String> {
        self.register_managed(plugin_id, cid_from_runtime, visibility, capabilities, None, &BTreeMap::new())
    }

    pub(super) fn register_managed(
        &self, plugin_id: impl Into<String>, cid_from_runtime: Option<String>,
        visibility: PluginVisibility, capabilities: Vec<Arc<dyn HostCapability>>,
        access: Option<Arc<Access>>, permissions: &BTreeMap<String, String>,
    ) -> Result<Vec<String>, String> {
        let plugin_id = plugin_id.into();
        if plugin_id.trim().is_empty() {
            return Err("plugin_id must not be empty".to_string());
        }

        let mut guard = self
            .inner
            .write()
            .map_err(|_| "plugin registry lock poisoned".to_string())?;

        // Check for name collisions against other plugins before mutating.
        for cap in &capabilities {
            let name = cap.spec().name;
            if let Some(existing) = guard.get(&(name.clone(), cid_from_runtime.clone()))
                && existing.plugin_id != plugin_id
            {
                return Err(format!(
                    "capability `{name}` is already owned by plugin `{}` \
                    in scope {cid_from_runtime:?}",
                    existing.plugin_id
                ));
            }
        }

        // Replace any previous registration from the same plugin in the same scope (supports hot reload).
        guard.retain(|(_, cid), entry| entry.plugin_id != plugin_id || cid != &cid_from_runtime);

        let mut registered = Vec::with_capacity(capabilities.len());
        for cap in capabilities {
            let name = cap.spec().name;
            registered.push(name.clone());
            let short = name.strip_prefix(&format!("{plugin_id}.")).unwrap_or(&name);
            let operation = permissions.get(&name).or_else(|| permissions.get(short))
                .cloned().unwrap_or_else(|| "use".into());
            guard.insert(
                (name, cid_from_runtime.clone()),
                RegisteredCapability {
                    access: access.clone(),
                    operation,
                    plugin_id: plugin_id.clone(),
                    visibility,
                    capability: cap,
                },
            );
        }
        Ok(registered)
    }

    /// Removes all capabilities registered under `plugin_id` across every character scope.
    pub fn unregister_plugin_all_scopes(&self, plugin_id: &str) -> Result<Vec<String>, String> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| "plugin registry lock poisoned".to_string())?;
        let removed: Vec<String> = guard
            .iter()
            .filter(|(_, entry)| entry.plugin_id == plugin_id)
            .map(|((name, _), _)| name.clone())
            .collect();
        guard.retain(|_, entry| entry.plugin_id != plugin_id);
        if let Ok(mut sguard) = self.skills.write() {
            sguard.retain(|(pid, _, _), _| pid != plugin_id);
        }
        Ok(removed)
    }

    /// Registers read-only skill bundles shipped inside a plugin package.
    pub fn register_plugin_skills(
        &self,
        plugin_id: &str,
        cid_from_runtime: Option<String>,
        skills: Vec<PluginSkillEntry>,
    ) -> Result<Vec<String>, String> {
        let mut guard = self
            .skills
            .write()
            .map_err(|_| "plugin skill registry lock poisoned".to_string())?;
        guard.retain(|(pid, _, cid), _| pid != plugin_id || cid != &cid_from_runtime);
        let mut slugs = Vec::with_capacity(skills.len());
        for skill in skills {
            slugs.push(skill.slug.clone());
            guard.insert(
                (plugin_id.to_string(), skill.slug.clone(), cid_from_runtime.clone()),
                skill,
            );
        }
        Ok(slugs)
    }

    /// Plugin Center needs only the names, not the contents of every reference file.
    pub(super) fn skill_slugs(&self, id: &str, scope: Option<&str>) -> Vec<String> {
        let Ok(skills) = self.skills.read() else {
            return Vec::new();
        };
        skills.keys()
            .filter(|(pid, _, cid)| pid == id && cid.as_deref() == scope)
            .map(|(_, slug, _)| slug.clone())
            .collect()
    }

    /// Lists all read-only plugin skills visible to `cid_from_runtime`
    /// (global `None` skills plus character-scoped skills).
    pub fn list_plugin_skills(&self, cid_from_runtime: Option<&str>) -> Vec<PluginSkillEntry> {
        let Ok(guard) = self.skills.read() else {
            return Vec::new();
        };
        let mut by_slug: BTreeMap<String, PluginSkillEntry> = BTreeMap::new();
        for ((_, slug, cid), entry) in guard.iter() {
            if cid.is_none() {
                by_slug.insert(slug.clone(), entry.clone());
            }
        }
        if let Some(target_cid) = cid_from_runtime {
            for ((_, slug, cid), entry) in guard.iter() {
                if cid.as_deref() == Some(target_cid) {
                    by_slug.insert(slug.clone(), entry.clone());
                }
            }
        }
        by_slug.into_values().collect()
    }

    pub fn get_plugin_skill(
        &self,
        slug: &str,
        cid_from_runtime: Option<&str>,
    ) -> Option<PluginSkillEntry> {
        self.list_plugin_skills(cid_from_runtime)
            .into_iter()
            .find(|s| s.slug == slug)
    }

    /// Lists all currently registered plugins grouped by `(plugin_id, character_scope)`.
    pub fn list_registered_plugins(&self) -> Vec<RegisteredPluginInfo> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        let mut grouped: BTreeMap<(String, Option<String>), RegisteredPluginInfo> = BTreeMap::new();
        for ((_, cid), entry) in guard.iter() {
            let key = (entry.plugin_id.clone(), cid.clone());
            let info = grouped.entry(key).or_insert_with(|| RegisteredPluginInfo {
                plugin_id: entry.plugin_id.clone(),
                visibility: entry.visibility,
                character_scope: cid.clone(),
                capabilities: Vec::new(),
            });
            info.capabilities.push(entry.capability.spec());
        }
        grouped.into_values().collect()
    }

    /// Unregisters a plugin and disposes all capabilities it registered in the given scope.
    pub fn unregister_plugin(
        &self,
        plugin_id: &str,
        cid_from_runtime: Option<String>,
    ) -> Result<Vec<String>, String> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| "plugin registry lock poisoned".to_string())?;

        let removed: Vec<String> = guard
            .iter()
            .filter(|((_, cid), entry)| entry.plugin_id == plugin_id && cid == &cid_from_runtime)
            .map(|((name, _), _)| name.clone())
            .collect();

        guard.retain(|(_, cid), entry| entry.plugin_id != plugin_id || cid != &cid_from_runtime);
        if let Ok(mut sguard) = self.skills.write() {
            sguard.retain(|(pid, _, cid), _| pid != plugin_id || cid != &cid_from_runtime);
        }
        Ok(removed)
    }

    /// Lists all capabilities visible to `cid_from_runtime` (global `None` tools plus
    /// character-scoped tools, with character-scoped overriding global on name collision).
    pub fn list_specs(&self, cid_from_runtime: Option<&str>) -> Vec<CapabilitySpec> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        let mut merged: BTreeMap<String, CapabilitySpec> = BTreeMap::new();
        // Insert global specs first.
        for ((name, cid), entry) in guard.iter() {
            if cid.is_none() {
                merged.insert(name.clone(), entry.capability.spec());
            }
        }
        // Overlay character-scoped specs so they take precedence without duplicates.
        if let Some(target_cid) = cid_from_runtime {
            for ((name, cid), entry) in guard.iter() {
                if cid.as_deref() == Some(target_cid) {
                    merged.insert(name.clone(), entry.capability.spec());
                }
            }
        }
        merged.into_values().collect()
    }

    /// Lists only `PluginVisibility::Global` capabilities for the O(1) prompt prefix.
    /// Node-scoped plugins are intentionally omitted here and discovered via `plugins.discover`.
    pub fn list_global_specs(&self, cid_from_runtime: Option<&str>) -> Vec<CapabilitySpec> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        let mut merged: BTreeMap<String, CapabilitySpec> = BTreeMap::new();
        for ((name, cid), entry) in guard.iter() {
            if cid.is_none() && entry.visibility == PluginVisibility::Global {
                merged.insert(name.clone(), entry.capability.spec());
            }
        }
        if let Some(target_cid) = cid_from_runtime {
            for ((name, cid), entry) in guard.iter() {
                if cid.as_deref() == Some(target_cid)
                    && entry.visibility == PluginVisibility::Global
                {
                    merged.insert(name.clone(), entry.capability.spec());
                }
            }
        }
        merged.into_values().collect()
    }

    /// Compact summary-only directory injected at the top of `LocalContext`.
    /// Only global/cloud capabilities appear here (O(1) regardless of cluster size);
    /// node-scoped plugins are discovered on demand via `plugins.discover`.
    pub fn describe_for_context(&self, cid_from_runtime: Option<&str>) -> String {
        let specs = self.list_global_specs(cid_from_runtime);
        if specs.is_empty() {
            return "[available_js_tools] None registered.".to_string();
        }
        let mut lines = vec![
            "[available_js_tools] Inside `run_js`, call tools via `await callTool(name, args)`."
                .to_string(),
            "Most file/shell tools accept an optional `device` parameter (paired device label or peer_id); omit `device` to target the current machine. Call `await callTool(\"get-tool-docs\", { names: [\"...\"] })` for exact parameter docs, or `await callTool(\"plugins.discover\", { device?, query? })` to discover node-specific plugins across the cluster."
                .to_string(),
        ];
        for spec in specs {
            lines.push(format!("- {}: {}", spec.name, spec.description));
        }
        lines.join("\n")
    }

    /// Registers the built-in `get-tool-docs` discovery tool so agents can
    /// dynamically fetch full parameter documentation for loaded tools.
    pub fn register_tool_docs_capability(&self) -> Result<(), String> {
        let cap: Arc<dyn HostCapability> = Arc::new(GetToolDocsCapability {
            registry: self.clone(),
        });
        self.register_plugin("core.meta", None, vec![cap])?;
        Ok(())
    }

    /// Summarize the accounts and grants this actor may use for one tool on
    /// this device. Only accounts granted to the actor are described.
    pub fn route_candidates(
        &self,
        tool_name: &str,
        actor: Uuid,
        device: &str,
        label: &str,
        local: bool,
    ) -> Vec<Candidate> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        let mut rows: BTreeMap<(String, Option<String>, Option<String>), Candidate> =
            BTreeMap::new();
        for ((name, _), entry) in guard.iter() {
            if name != tool_name {
                continue;
            }
            let Some(policy) = entry.access.as_ref() else {
                continue;
            };
            let operation = entry.operation.clone();
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let expired_for = |alias: Option<&str>| -> bool {
                self.account_expiries
                    .read()
                    .ok()
                    .and_then(|map| {
                        alias
                            .and_then(|alias| {
                                map.get(&format!("{}:{alias}", entry.plugin_id)).copied()
                            })
                            .or_else(|| map.get(&format!("{}:*", entry.plugin_id)).copied())
                    })
                    .is_some_and(|expires_at| expires_at <= now_secs)
            };
            // Representing a referenced message or post also requires read access.
            let required: Vec<&str> = match name.as_str() {
                "qq.reply" => vec![operation.as_str(), "read"],
                "qq.comment" => vec![operation.as_str(), "space"],
                _ => vec![operation.as_str()],
            };
            if policy.accounts.is_empty() {
                let allowed = required
                    .iter()
                    .all(|op| policy.device_grants.allows(actor, op));
                rows.entry((entry.plugin_id.clone(), None, None))
                    .or_insert_with(|| Candidate {
                        device: device.to_string(),
                        label: label.to_string(),
                        account: None,
                        alias: None,
                        local,
                        ready: !expired_for(None),
                        allowed,
                        capable: true,
                        operations: if allowed {
                            required.iter().map(|op| op.to_string()).collect()
                        } else {
                            BTreeSet::new()
                        },
                    });
            } else {
                for binding in &policy.accounts {
                    // Enabling/disabling an account on one device is an
                    // independent state, not a grant disagreement.
                    let allowed = required
                        .iter()
                        .all(|op| binding.account.grants.allows(actor, op));
                    let expired = expired_for(Some(&binding.local_account_id));
                    let key = (
                        entry.plugin_id.clone(),
                        Some(binding.account.id.clone()),
                        Some(binding.local_account_id.clone()),
                    );
                    let row = rows.entry(key).or_insert_with(|| Candidate {
                        device: device.to_string(),
                        label: label.to_string(),
                        account: Some(binding.account.id.clone()),
                        alias: Some(binding.local_account_id.clone()),
                        local,
                        ready: binding.enabled && !expired,
                        allowed,
                        capable: true,
                        operations: BTreeSet::new(),
                    });
                    if allowed {
                        row.allowed = true;
                        row.operations
                            .extend(required.iter().map(|op| op.to_string()));
                    }
                    row.ready &= binding.enabled && !expired;
                }
            }
        }
        rows.into_values().collect()
    }

    pub async fn invoke(
        &self,
        tool_name: &str,
        args: Value,
        cid_from_runtime: Option<String>,
    ) -> Result<Value, String> {
        self.invoke_in_experience(tool_name, args, cid_from_runtime, None)
            .await
    }

    pub async fn invoke_in_experience(
        &self,
        tool_name: &str,
        mut args: Value,
        cid_from_runtime: Option<String>,
        experience_id: Option<Uuid>,
    ) -> Result<Value, String> {
        let cid_from_runtime = if super::tools::desktop::is_desktop_tool(tool_name) {
            let actor = self.desktop_actor.ok_or("desktop tools require an owner-private turn")?;
            Some(actor.to_string())
        } else {
            cid_from_runtime
        };
        if tool_name.starts_with("qq.")
            && !self.qq_remote_step
            && self.qq_turn.is_none()
            && !(self.webhook_delivery && tool_name.ends_with(".handle_webhook"))
        {
            return Err("QQ requires a local owner-private turn".into());
        }
        let target_device = args
            .as_object_mut()
            .and_then(|obj| obj.remove("device"))
            .and_then(|v| v.as_str().map(str::trim).map(str::to_string))
            .filter(|s| !s.is_empty());
        let router = self
            .remote_router
            .read()
            .ok()
            .and_then(|g| g.clone());
        let actor = self
            .actor_uuid
            .or_else(|| cid_from_runtime.as_deref().and_then(|cid| cid.parse().ok()));

        let (local_managed, operation_hint) = {
            let guard = self
                .inner
                .read()
                .map_err(|_| "plugin registry lock poisoned".to_string())?;
            match guard
                .get(&(tool_name.to_string(), cid_from_runtime.clone()))
                .or_else(|| guard.get(&(tool_name.to_string(), None)))
            {
                Some(entry) => (Some(entry.access.is_some()), Some(entry.operation.clone())),
                None => (
                    guard
                        .iter()
                        .any(|((name, _), _)| name == tool_name)
                        .then_some(false),
                    None,
                ),
            }
        };
        let mut routed_locally = false;
        if let (Some(router), Some(actor)) = (router.as_ref(), actor)
            && local_managed != Some(false)
            && !self.qq_remote_step
            && !self.webhook_delivery
            && !super::tools::desktop::is_desktop_tool(tool_name)
        {
            let local_key = router.local_endpoint_id().to_string();
            let local_label = router.local_device_id().to_string();
            let mut candidates = if local_managed == Some(true) {
                self.route_candidates(tool_name, actor, &local_key, &local_label, true)
            } else {
                Vec::new()
            };
            if !candidates.is_empty() || local_managed.is_none() {
                candidates.extend(router.route_candidates(actor, tool_name).await);
            }
            if !candidates.is_empty() {
                if tool_name == "mail.list_accounts" {
                    // Account discovery aggregates every granted account; it
                    // must not be blocked by the multi-account choice rule or
                    // expose a single device's partial view.
                    let accounts: BTreeSet<String> = candidates
                        .iter()
                        .filter(|candidate| candidate.ready && candidate.allowed && candidate.capable)
                        .filter_map(|candidate| candidate.account.clone())
                        .collect();
                    return Ok(serde_json::json!({
                        "accounts": accounts
                            .into_iter()
                            .map(|account| serde_json::json!({
                                "account_id": account,
                                "account_hint": account,
                            }))
                            .collect::<Vec<_>>()
                    }));
                }
                let scope = CallScope {
                    actor,
                    account: args
                        .get("account")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    operation: operation_hint
                        .clone()
                        .unwrap_or_else(|| tool_name.to_string()),
                };
                let route = choose_route(&scope, target_device.as_deref(), &candidates)?;
                let account_label = route.alias.clone().or(route.account.clone());
                if let Some(account) = account_label.clone()
                    && let Some(object) = args.as_object_mut()
                {
                    object.insert("account".into(), Value::String(account));
                }
                if route.device != local_key {
                    let result = if tool_name.starts_with("qq.") {
                        let turn = self
                            .qq_turn
                            .clone()
                            .ok_or("QQ owner turn unavailable")?;
                        turn.invoke_remote(Arc::clone(router), &route.device, tool_name, args, || true)
                            .await
                    } else {
                        router
                            .invoke_remote(&route.device, tool_name, args, cid_from_runtime)
                            .await
                    };
                    self.record_receipt(ExecutionReceipt {
                        attempted_device: route.label.clone(),
                        executed_device: result.as_ref().ok().map(|_| route.label.clone()),
                        account_label,
                        reason: route.reason.clone(),
                    });
                    return result;
                }
                self.record_receipt(ExecutionReceipt {
                    attempted_device: route.label.clone(),
                    executed_device: Some(route.label.clone()),
                    account_label,
                    reason: route.reason.clone(),
                });
                routed_locally = true;
            }
        }
        if !routed_locally && let Some(device_ref) = target_device {
            if tool_name.starts_with("memory.") || tool_name.starts_with("experience.") {
                return Err(format!(
                    "forbidden: character-local tool `{tool_name}` cannot be forwarded to remote device `{device_ref}`"
                ));
            }

            match router {
                Some(r)
                    if !device_ref.eq_ignore_ascii_case(r.local_device_id())
                        && device_ref != r.local_endpoint_id() =>
                {
                    let result = r
                        .invoke_remote(&device_ref, tool_name, args, cid_from_runtime)
                        .await;
                    self.record_receipt(ExecutionReceipt {
                        attempted_device: device_ref.clone(),
                        executed_device: result.as_ref().ok().map(|_| device_ref.clone()),
                        account_label: None,
                        reason: Some("explicitly selected device".into()),
                    });
                    return result;
                }
                Some(_) => {
                    // Explicitly addressed the current machine -> fall through to local execution.
                }
                None => {
                    return Err(format!(
                        "cannot route tool `{tool_name}` to remote device `{device_ref}`: P2P networking is not attached"
                    ));
                }
            }
        }

        // Scope-aware handling for `get-tool-docs` so a character sees its own scoped tool docs.
        if tool_name == GET_TOOL_DOCS_NAME {
            let registered = {
                let guard = self
                    .inner
                    .read()
                    .map_err(|_| "plugin registry lock poisoned".to_string())?;
                guard.contains_key(&(GET_TOOL_DOCS_NAME.to_string(), cid_from_runtime.clone()))
                    || guard.contains_key(&(GET_TOOL_DOCS_NAME.to_string(), None))
            };
            if registered {
                return Ok(render_tool_docs(self, args, cid_from_runtime.as_deref()));
            }
        }

        let lookup = || {
            let guard = self.inner.read().map_err(|_| "plugin registry lock poisoned".to_string())?;
            guard
                .get(&(tool_name.to_string(), cid_from_runtime.clone()))
                .or_else(|| guard.get(&(tool_name.to_string(), None)))
                .map(|entry| (Arc::clone(&entry.capability), entry.access.clone(), entry.operation.clone()))
                .ok_or_else(|| format!("unknown or unloaded tool `{tool_name}`"))
        };
        let (capability, access, operation) = lookup()?;
        if tool_name.ends_with(".handle_webhook") && self.webhook_delivery {
            return capability.invoke_with_context(args, cid_from_runtime.as_deref(), experience_id).await;
        }
        if let Some(policy) = access {
            if tool_name.ends_with(".handle_webhook") {
                return Err("Webhook delivery requires a verified inbound request".into());
            }
            let actor = self.actor_uuid.or_else(|| cid_from_runtime.as_deref()?.parse().ok())
                .ok_or("Plugin requires a character identity")?;
            if policy.accounts.is_empty() {
                if !policy.device_grants.allows(actor, &operation) {
                    return Err("Plugin operation not granted to this character".into());
                }
            } else if tool_name == "mail.list_accounts" {
                let accounts: Vec<_> = policy.accounts.iter().filter(|binding| {
                    binding.enabled && binding.account.grants.allows(actor, &operation)
                }).map(|binding| serde_json::json!({
                    "account_id":binding.local_account_id, "account_hint":binding.account.label
                })).collect();
                return Ok(serde_json::json!({"accounts":accounts}));
            } else {
                let selected = policy.select(actor, &operation, args.get("account").and_then(Value::as_str))?;
                if tool_name == "qq.reply" && !selected.account.grants.allows(actor, "read")
                    || tool_name == "qq.comment" && !selected.account.grants.allows(actor, "space")
                {
                    return Err("Missing permission to read the referenced content".into());
                }
                if tool_name.starts_with("mail.") {
                    args.as_object_mut().ok_or("Invalid mail arguments")?.insert(
                        "account".into(), Value::String(selected.local_account_id.clone()));
                } else if let Some(object) = args.as_object_mut() {
                    object.remove("account");
                }
            }
        }
        if tool_name.starts_with("qq.") && !self.qq_remote_step {
            return self.qq_turn.as_ref().ok_or("QQ owner turn unavailable")?
                .invoke(&capability, tool_name, args, || {
                    lookup().is_ok_and(|(current, _, _)| Arc::ptr_eq(&current, &capability))
                })
                .await;
        }
        capability
            .invoke_with_context(args, cid_from_runtime.as_deref(), experience_id)
            .await
    }
}


pub const GET_TOOL_DOCS_NAME: &str = "get-tool-docs";

struct GetToolDocsCapability {
    registry: PluginRegistry,
}

impl HostCapability for GetToolDocsCapability {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: GET_TOOL_DOCS_NAME.into(),
            signature: "{ names?: string[] } -> { tools: [{ name, signature, description }], missing?: string[] }".into(),
            description: "Inspect full parameter signatures and usage docs for dynamically loaded tools.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let registry = self.registry.clone();
        Box::pin(async move { Ok(render_tool_docs(&registry, args, None)) })
    }
}

fn render_tool_docs(
    registry: &PluginRegistry,
    args: Value,
    cid_from_runtime: Option<&str>,
) -> Value {
    let requested: Option<Vec<String>> = args
        .get("names")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        });

    let all = registry.list_specs(cid_from_runtime);
    let mut docs = Vec::new();
    let mut missing = Vec::new();

    match requested {
        None => {
            for spec in all {
                docs.push(serde_json::json!({
                    "name": spec.name,
                    "signature": spec.signature,
                    "description": spec.description,
                }));
            }
        }
        Some(names) => {
            for name in names {
                if let Some(spec) = all.iter().find(|s| s.name == name) {
                    docs.push(serde_json::json!({
                        "name": spec.name,
                        "signature": spec.signature,
                        "description": spec.description,
                    }));
                } else {
                    missing.push(name);
                }
            }
        }
    }

    let mut result = serde_json::json!({ "tools": docs });
    if !missing.is_empty() {
        result["missing"] = serde_json::json!(missing);
    }
    result
}
