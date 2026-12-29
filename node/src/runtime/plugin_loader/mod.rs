pub mod access;
mod catalog;
pub mod cmd_driver;
pub mod js_driver;
pub mod mcp_driver;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::{
    MAX_SKILL_FILE_BYTES, MAX_SKILL_FILES_PER_SKILL, normalize_skill_slug, parse_skill_frontmatter,
    validate_skill_path,
};
use crate::runtime::oauth::{
    OAuthManager, OAuthOwner, OAuthResolvedCredentials, OAuthSpec, OAuthStatus,
};
use crate::runtime::plugin::{
    CapabilitySpec, PluginRegistry, PluginSkillEntry, PluginVisibility,
};
use crate::runtime::tools::guardrails::SecurityGuardrails;

use self::cmd_driver::{PluginRuntimeAccess, build_command_capabilities};
use self::js_driver::{build_js_capabilities, invoke_js_configure};
use self::mcp_driver::{McpConfig, build_mcp_capabilities};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    Builtin,
    Js,
    Command,
    Mcp,
    Skill,
    Bundle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginScope {
    /// Cloud/global directory plugin injected into the O(1) prompt prefix.
    Global,
    /// Node-scoped plugin omitted from prompt prefix; discovered via `plugins.discover`.
    #[default]
    Node,
}

impl PluginScope {
    pub fn to_visibility(self) -> PluginVisibility {
        match self {
            Self::Global => PluginVisibility::Global,
            Self::Node => PluginVisibility::Node,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginStatus {
    Loaded,
    Disabled,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestCapability {
    pub name: String,
    #[serde(default = "default_signature")]
    pub signature: String,
    #[serde(default)]
    pub description: String,
    /// Optional exported JS function name (defaults to last dot segment of `name`).
    #[serde(default)]
    pub export: Option<String>,
}

fn default_signature() -> String {
    "{ ...args } -> any".to_string()
}

fn default_schema_version() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginConfigFieldType {
    String,
    Secret,
    Number,
    Boolean,
    Select,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginConfigField {
    pub key: String,
    pub label: String,
    #[serde(rename = "type", default = "default_config_field_type")]
    pub field_type: PluginConfigFieldType,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

fn default_config_field_type() -> PluginConfigFieldType {
    PluginConfigFieldType::String
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPermissionDecl {
    pub key: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub scope: PluginScope,
    pub kind: PluginKind,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub mcp: Option<McpConfig>,
    /// Optional relative directory inside the plugin package containing skill folders
    /// (`<skills_dir>/<slug>/SKILL.md` + optional `refs/`). Defaults to `"skills"` when present.
    #[serde(default)]
    pub skills_dir: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub config_schema: Vec<PluginConfigField>,
    /// Declarative permission toggles (e.g. `read`, `write`, `webhook`) shown in Plugin Center.
    #[serde(default)]
    pub permissions: Vec<PluginPermissionDecl>,
    /// Maps tool names (short name or `<plugin_id>.<tool>`) to a permission key in `permissions`.
    #[serde(default)]
    pub tool_permissions: BTreeMap<String, String>,
    /// Optional webhook auth mode (`"node"` default, or `"plugin"` when the plugin verifies signatures itself).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_auth_mode: Option<String>,
    /// Optional OAuth 2.0 browser / device-code login specification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<OAuthSpec>,
    /// Optional exported JS function name invoked to validate/normalize settings on save.
    #[serde(default)]
    pub configure: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<ManifestCapability>,
}

fn default_version() -> String {
    "0.1.0".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedPluginConfig {
    #[serde(default)]
    pub revision: u64,
    // Missing means legacy character_scope. An explicit empty policy denies all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<access::Access>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub character_scope: Option<String>,
    #[serde(default)]
    pub settings: Value,
    #[serde(default)]
    pub permissions: BTreeMap<String, bool>,
}

fn default_true() -> bool {
    true
}

impl Default for PersistedPluginConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            access: None,
            revision: 0,
            character_scope: None,
            settings: Value::Object(serde_json::Map::new()),
            permissions: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PluginsStateFile {
    #[serde(default)]
    plugins: BTreeMap<String, PersistedPluginConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<access::Access>,
    #[serde(default)]
    pub revision: u64,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub scope: PluginScope,
    pub kind: PluginKind,
    pub builtin: bool,
    #[serde(default)]
    pub bundled: bool,
    pub enabled: bool,
    pub status: PluginStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub character_scope: Option<String>,
    #[serde(default)]
    pub settings: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_schema: Vec<PluginConfigField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub configured_secrets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permission_schema: Vec<PluginPermissionDecl>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub permissions: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_status: Option<OAuthStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    pub capabilities: Vec<CapabilitySpec>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PluginPatch {
    pub access: Option<access::Access>,
    pub expected_revision: Option<u64>,
    pub enabled: Option<bool>,
    pub character_scope: Option<Option<String>>,
    pub settings: Option<Value>,
    pub permissions: Option<BTreeMap<String, bool>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginReloadSummary {
    pub loaded: Vec<String>,
    pub disabled: Vec<String>,
    pub errors: BTreeMap<String, String>,
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn validate_plugin_id(raw: &str) -> Result<String, String> {
    let id = raw.trim();
    if id.is_empty() || id == "." || id == ".." || id.contains("..") {
        return Err(format!("invalid plugin id `{raw}`"));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!(
            "invalid plugin id `{raw}`: use lowercase letters, digits, `.`, `_`, or `-`"
        ));
    }
    Ok(id.to_string())
}

fn ensure_no_symlinks(dir: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(dir)
        .map_err(|e| format!("failed to inspect `{}`: {e}", dir.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "symlinks are not allowed inside plugin folder: `{}`",
            dir.display()
        ));
    }
    if meta.is_dir() {
        for entry in fs::read_dir(dir)
            .map_err(|e| format!("failed to read `{}`: {e}", dir.display()))?
        {
            let entry = entry.map_err(|e| format!("read_dir entry error: {e}"))?;
            ensure_no_symlinks(&entry.path())?;
        }
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("failed to create `{}`: {e}", dst.display()))?;
    for entry in fs::read_dir(src).map_err(|e| format!("failed to read `{}`: {e}", src.display()))? {
        let entry = entry.map_err(|e| format!("read_dir entry error: {e}"))?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&src_path)
            .map_err(|e| format!("failed to stat `{}`: {e}", src_path.display()))?;
        if meta.file_type().is_symlink() {
            return Err("symlinks are not allowed in imported plugin directories".to_string());
        }
        if meta.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if meta.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|e| {
                format!(
                    "failed to copy `{}` to `{}`: {e}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
        }
    }
    Ok(())
}

/// Manages disk-backed external capability plugins (`<data_dir>/plugins/<id>/manifest.json`),
/// persisted settings (`<data_dir>/plugins.json`), and hot registration/unregistration
/// against `PluginRegistry`.
#[derive(Clone)]
pub struct PluginManager {
    plugins_dir: PathBuf,
    state_file: PathBuf,
    data_root: PathBuf,
    registry: PluginRegistry,
    guardrails: SecurityGuardrails,
    oauth: OAuthManager,
    records: Arc<RwLock<BTreeMap<String, PluginRecord>>>,
    writes: Arc<tokio::sync::Mutex<()>>,
    persisted: Arc<RwLock<PluginsStateFile>>,
    runtime_url: Arc<Mutex<Option<String>>>,
    runtime_tokens: Arc<Mutex<BTreeMap<String, String>>>,
}

impl PluginManager {
    pub fn new(
        data_root: &Path,
        registry: PluginRegistry,
        guardrails: SecurityGuardrails,
    ) -> Self {
        let oauth = OAuthManager::new(data_root);
        Self::with_oauth(data_root, registry, guardrails, oauth)
    }

    pub fn with_oauth(
        data_root: &Path,
        registry: PluginRegistry,
        guardrails: SecurityGuardrails,
        oauth: OAuthManager,
    ) -> Self {
        let data_root = data_root.to_path_buf();
        let plugins_dir = data_root.join("plugins");
        let state_file = data_root.join("plugins.json");
        let _ = fs::create_dir_all(&plugins_dir);
        let initial_state = load_state_file(&state_file);
        Self {
            plugins_dir,
            state_file,
            data_root,
            registry,
            guardrails,
            oauth,
            records: Arc::new(RwLock::new(BTreeMap::new())),
            writes: Default::default(),
            persisted: Arc::new(RwLock::new(initial_state)),
            runtime_url: Arc::new(Mutex::new(None)),
            runtime_tokens: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    pub fn set_runtime_url(&self, url: impl Into<String>) {
        if let Ok(mut guard) = self.runtime_url.lock() {
            *guard = Some(url.into().trim_end_matches('/').to_string());
        }
    }

    pub fn runtime_url(&self) -> String {
        self.runtime_url
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
            .unwrap_or_else(|| "http://127.0.0.1:8787".to_string())
    }

    pub fn runtime_token(&self, plugin_id: &str) -> String {
        let mut guard = self
            .runtime_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .entry(plugin_id.to_string())
            .or_insert_with(|| {
                format!(
                    "{}{}",
                    uuid::Uuid::new_v4().simple(),
                    uuid::Uuid::new_v4().simple()
                )
            })
            .clone()
    }

    pub fn verify_runtime_token(&self, plugin_id: &str, provided: &str) -> bool {
        let Ok(guard) = self.runtime_tokens.lock() else {
            return false;
        };
        let Some(expected) = guard.get(plugin_id) else {
            return false;
        };
        constant_time_eq(expected.as_bytes(), provided.as_bytes())
    }

    pub fn plugins_dir(&self) -> &Path {
        &self.plugins_dir
    }

    pub fn plugin_dir(&self, id: &str) -> PathBuf {
        let imported = self.plugins_dir.join(id);
        if imported.exists() || !catalog::SERVICES.iter().any(|s| s.id == id) {
            return imported;
        }
        self.plugins_dir.with_file_name("bundled-plugins").join(id)
    }

    pub fn plugin_data_dir(&self, id: &str) -> PathBuf {
        self.data_root.join("plugin-data").join(id)
    }

    pub fn ensure_plugin_data_dir(&self, id: &str) -> Result<PathBuf, String> {
        let dir = self.plugin_data_dir(id);
        fs::create_dir_all(&dir)
            .map_err(|e| format!("failed to create plugin data directory: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
        Ok(dir)
    }

    pub fn catalog_ids(&self) -> Vec<&'static str> {
        catalog::SERVICES.iter().map(|s| s.id).collect()
    }

    /// Scans bundled services and `<data_dir>/plugins/`, synchronizes every external plugin with
    /// `PluginRegistry`, and returns a summary of loaded/disabled/errored plugins.
    pub async fn reload_all(&self) -> PluginReloadSummary {
        let _ = fs::create_dir_all(&self.plugins_dir);

        // Unregister previously managed external plugins that are no longer on disk.
        let prev_ids: BTreeSet<String> = self
            .records
            .read()
            .map(|g| g.keys().cloned().collect())
            .unwrap_or_default();

        let mut next_records: BTreeMap<String, PluginRecord> = BTreeMap::new();
        let mut summary = PluginReloadSummary {
            loaded: Vec::new(),
            disabled: Vec::new(),
            errors: BTreeMap::new(),
        };

        let mut dirs: Vec<PathBuf> = fs::read_dir(&self.plugins_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();

        for service in catalog::SERVICES {
            let dir = self.plugin_dir(service.id);
            if dir.starts_with(&self.plugins_dir) {
                continue; // An existing local installation takes precedence.
            }
            if let Err(e) = service.unpack(&dir) {
                let err = format!("failed to unpack {}: {e}", service.id);
                summary.errors.insert(service.id.into(), err.clone());
                let mut record = error_record(service.id, err);
                record.bundled = true;
                record.enabled = false;
                next_records.insert(service.id.into(), record);
                let _ = self.registry.unregister_plugin_all_scopes(service.id);
                continue;
            }
            dirs.push(dir);
        }

        for dir in dirs {
            let bundled = !dir.starts_with(&self.plugins_dir);
            let folder_name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_string();
            let manifest_path = dir.join("manifest.json");
            if !manifest_path.is_file() {
                continue;
            }

            if let Err(err) = ensure_no_symlinks(&dir) {
                summary.errors.insert(folder_name.clone(), err.clone());
                next_records.insert(
                    folder_name.clone(),
                    error_record(&folder_name, err),
                );
                continue;
            }

            let raw = match fs::read_to_string(&manifest_path) {
                Ok(s) => s,
                Err(e) => {
                    let err = format!("failed to read manifest.json: {e}");
                    summary.errors.insert(folder_name.clone(), err.clone());
                    next_records.insert(folder_name.clone(), error_record(&folder_name, err));
                    continue;
                }
            };

            let manifest: PluginManifest = match serde_json::from_str(&raw) {
                Ok(m) => m,
                Err(e) => {
                    let err = format!("invalid manifest.json: {e}");
                    summary.errors.insert(folder_name.clone(), err.clone());
                    next_records.insert(folder_name.clone(), error_record(&folder_name, err));
                    continue;
                }
            };

            let id = match validate_plugin_id(&manifest.id) {
                Ok(v) => v,
                Err(err) => {
                    summary.errors.insert(folder_name.clone(), err.clone());
                    next_records.insert(folder_name.clone(), error_record(&folder_name, err));
                    continue;
                }
            };

            let mut cfg = self
                .persisted
                .read()
                .ok()
                .and_then(|g| g.plugins.get(&id).cloned())
                .unwrap_or_else(|| PersistedPluginConfig {
                    enabled: !bundled,
                    ..Default::default()
                });

            cfg.access = access::connected_access(&id, &self.oauth, &cfg);
            // Always clean up prior registration before re-registering or disabling.
            let _ = self.registry.unregister_plugin_all_scopes(&id);

            if !cfg.enabled {
                let specs = manifest
                    .capabilities
                    .iter()
                    .map(|c| CapabilitySpec {
                        name: c.name.clone(),
                        signature: c.signature.clone(),
                        description: c.description.clone(),
                    })
                    .collect();
                let effective_permissions =
                    apply_permission_defaults(&cfg.permissions, &manifest.permissions);
                let auth_status = manifest
                    .auth
                    .as_ref()
                    .map(|spec| self.oauth.status(&OAuthOwner::Plugin(id.clone()), spec));
                let (public_settings, configured_secrets) =
                    sanitize_settings_for_api(&cfg.settings, &manifest.config_schema);
                summary.disabled.push(id.clone());
                next_records.insert(
                    id.clone(),
                    PluginRecord {
                        access: cfg.access.clone(),
                        revision: cfg.revision,
                        id,
                        name: manifest.name,
                        version: manifest.version,
                        description: manifest.description,
                        author: manifest.author,
                        scope: manifest.scope,
                        kind: manifest.kind,
                        builtin: false,
                        bundled,
                        enabled: false,
                        status: PluginStatus::Disabled,
                        error: None,
                        character_scope: cfg.character_scope,
                        settings: public_settings,
                        config_schema: manifest.config_schema,
                        configured_secrets,
                        permission_schema: manifest.permissions,
                        permissions: effective_permissions,
                        auth_status,
                        skills: Vec::new(),
                        capabilities: specs,
                    },
                );
                continue;
            }

            let effective_settings =
                apply_schema_defaults(&cfg.settings, &manifest.config_schema);
            let effective_permissions =
                apply_permission_defaults(&cfg.permissions, &manifest.permissions);
            let mut effective_cfg = cfg.clone();
            effective_cfg.settings = effective_settings;
            effective_cfg.permissions = effective_permissions.clone();
            let (public_settings, configured_secrets) =
                sanitize_settings_for_api(&effective_cfg.settings, &manifest.config_schema);

            let auth_status = manifest
                .auth
                .as_ref()
                .map(|spec| self.oauth.status(&OAuthOwner::Plugin(id.clone()), spec));

            match self.instantiate_and_register(&dir, &manifest, &effective_cfg).await {
                Ok((specs, loaded_skills)) => {
                    summary.loaded.push(id.clone());
                    next_records.insert(
                        id.clone(),
                        PluginRecord {
                            access: cfg.access.clone(),
                            revision: cfg.revision,
                            id,
                            name: manifest.name,
                            version: manifest.version,
                            description: manifest.description,
                            author: manifest.author,
                            scope: manifest.scope,
                            kind: manifest.kind,
                            builtin: false,
                            bundled,
                            enabled: true,
                            status: PluginStatus::Loaded,
                            error: None,
                            character_scope: cfg.character_scope,
                            settings: public_settings,
                            config_schema: manifest.config_schema,
                            configured_secrets,
                            permission_schema: manifest.permissions,
                            permissions: effective_permissions,
                            auth_status,
                            skills: loaded_skills,
                            capabilities: specs,
                        },
                    );
                }
                Err(err) => {
                    summary.errors.insert(id.clone(), err.clone());
                    next_records.insert(
                        id.clone(),
                        PluginRecord {
                            access: cfg.access.clone(),
                            revision: cfg.revision,
                            id,
                            name: manifest.name,
                            version: manifest.version,
                            description: manifest.description,
                            author: manifest.author,
                            scope: manifest.scope,
                            kind: manifest.kind,
                            builtin: false,
                            bundled,
                            enabled: true,
                            status: PluginStatus::Error,
                            error: Some(err),
                            character_scope: cfg.character_scope,
                            settings: public_settings,
                            config_schema: manifest.config_schema,
                            configured_secrets,
                            permission_schema: manifest.permissions,
                            permissions: effective_permissions,
                            auth_status,
                            skills: Vec::new(),
                            capabilities: Vec::new(),
                        },
                    );
                }
            }
        }

        // Remove any previously loaded external plugin whose directory disappeared.
        for old_id in prev_ids {
            if !next_records.contains_key(&old_id) {
                let _ = self.registry.unregister_plugin_all_scopes(&old_id);
            }
        }

        let expiries: BTreeMap<String, i64> = next_records
            .iter()
            .flat_map(|(plugin_id, record)| {
                let mut entries = Vec::new();
                if let Some(status) = &record.auth_status {
                    for account in &status.accounts {
                        if let Some(expires_at) = account.expires_at {
                            entries.push((format!("{plugin_id}:{}", account.account_id), expires_at));
                        }
                    }
                    if status.accounts.is_empty()
                        && let Some(expires_at) = status.expires_at
                    {
                        entries.push((format!("{plugin_id}:*"), expires_at));
                    }
                }
                entries
            })
            .collect();
        if let Ok(mut guard) = self.records.write() {
            *guard = next_records;
        }
        self.registry.set_account_expiries(expiries);
        summary
    }

    async fn instantiate_and_register(
        &self,
        dir: &Path,
        manifest: &PluginManifest,
        cfg: &PersistedPluginConfig,
    ) -> Result<(Vec<CapabilitySpec>, Vec<String>), String> {
        let mut caps = Vec::new();
        match manifest.kind {
            PluginKind::Js => {
                caps.extend(self.build_js_from_manifest(dir, manifest, cfg)?);
            }
            PluginKind::Command => {
                caps.extend(self.build_command_from_manifest(dir, manifest, cfg)?);
            }
            PluginKind::Mcp => {
                caps.extend(self.build_mcp_from_manifest(dir, manifest, cfg).await?);
            }
            PluginKind::Skill => {
                // Skill-only plugin package; capabilities remain empty.
            }
            PluginKind::Bundle => {
                // Multi-integration bundle: load any combination of MCP, JS, Command, and Skills.
                if manifest.mcp.is_some() {
                    caps.extend(self.build_mcp_from_manifest(dir, manifest, cfg).await?);
                }
                if manifest.entry.as_deref().is_some_and(|e| !e.trim().is_empty())
                    && !manifest.capabilities.is_empty()
                {
                    caps.extend(self.build_js_from_manifest(dir, manifest, cfg)?);
                } else if !manifest.command.is_empty() && !manifest.capabilities.is_empty() {
                    caps.extend(self.build_command_from_manifest(dir, manifest, cfg)?);
                }
            }
            PluginKind::Builtin => {
                return Err("external manifest cannot declare kind `builtin`".into());
            }
        }

        let skills = load_plugin_skills_from_dir(dir, manifest, cfg.character_scope.clone())?;
        if manifest.kind == PluginKind::Skill && skills.is_empty() {
            return Err("skill plugin package must contain at least one valid skill under `skills/<slug>/SKILL.md`".into());
        }
        if manifest.kind == PluginKind::Bundle && caps.is_empty() && skills.is_empty() {
            return Err("bundle plugin package must provide at least one tool integration or skill".into());
        }

        // Gate exposed capabilities strictly by user-enabled permission switches.
        caps.retain(|cap| {
            if manifest.id == "qq" {
                match cap.spec().name.as_str() {
                    "qq.reply" if cfg.permissions.get("read") != Some(&true) => return false,
                    "qq.comment" if cfg.permissions.get("space") != Some(&true) => return false,
                    _ => {}
                }
            }
            is_tool_permitted(
                &manifest.id,
                &cap.spec().name,
                &manifest.tool_permissions,
                &cfg.permissions,
            )
        });

        let specs: Vec<CapabilitySpec> = caps.iter().map(|c| c.spec()).collect();
        if !caps.is_empty() {
            self.registry.register_managed(
                &manifest.id,
                cfg.character_scope.clone(),
                manifest.scope.to_visibility(),
                caps,
                cfg.access.clone().map(Arc::new),
                &manifest.tool_permissions,
            )?;
        }
        let skill_slugs = if !skills.is_empty() {
            self.registry.register_plugin_skills(
                &manifest.id,
                cfg.character_scope.clone(),
                skills,
            )?
        } else {
            Vec::new()
        };
        Ok((specs, skill_slugs))
    }

    fn build_js_from_manifest(
        &self,
        dir: &Path,
        manifest: &PluginManifest,
        cfg: &PersistedPluginConfig,
    ) -> Result<Vec<Arc<dyn crate::runtime::HostCapability>>, String> {
        let entry = manifest
            .entry
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("index.js");
        if manifest.capabilities.is_empty() {
            return Err("JS plugin manifest must declare at least one capability".into());
        }
        let pairs: Vec<(CapabilitySpec, String)> = manifest
            .capabilities
            .iter()
            .map(|c| {
                let export_key = c.export.clone().unwrap_or_else(|| {
                    c.name.rsplit('.').next().unwrap_or(&c.name).to_string()
                });
                (
                    CapabilitySpec {
                        name: c.name.clone(),
                        signature: c.signature.clone(),
                        description: c.description.clone(),
                    },
                    export_key,
                )
            })
            .collect();
        build_js_capabilities(
            dir,
            entry,
            &pairs,
            &cfg.settings,
            &self.registry,
            manifest.timeout_ms,
        )
    }

    fn build_command_from_manifest(
        &self,
        dir: &Path,
        manifest: &PluginManifest,
        cfg: &PersistedPluginConfig,
    ) -> Result<Vec<Arc<dyn crate::runtime::HostCapability>>, String> {
        if manifest.capabilities.is_empty() {
            return Err("command plugin manifest must declare at least one capability".into());
        }
        let specs: Vec<CapabilitySpec> = manifest
            .capabilities
            .iter()
            .map(|c| CapabilitySpec {
                name: c.name.clone(),
                signature: c.signature.clone(),
                description: c.description.clone(),
            })
            .collect();
        let data_dir = self.ensure_plugin_data_dir(&manifest.id)?;
        let auth = manifest
            .auth
            .as_ref()
            .map(|_| (self.oauth.clone(), OAuthOwner::Plugin(manifest.id.clone())));
        let runtime = PluginRuntimeAccess {
            inject_url: format!(
                "{}/api/v1/plugins/{}/inject",
                self.runtime_url().trim_end_matches('/'),
                manifest.id
            ),
            token: self.runtime_token(&manifest.id),
        };
        build_command_capabilities(
            &dir.to_path_buf(),
            &data_dir,
            &manifest.command,
            &specs,
            &cfg.settings,
            auth,
            Some(runtime),
            &self.guardrails,
            manifest.timeout_ms,
        )
    }

    async fn build_mcp_from_manifest(
        &self,
        dir: &Path,
        manifest: &PluginManifest,
        cfg: &PersistedPluginConfig,
    ) -> Result<Vec<Arc<dyn crate::runtime::HostCapability>>, String> {
        let mcp_cfg = manifest
            .mcp
            .as_ref()
            .ok_or_else(|| "MCP plugin manifest missing `mcp` config block".to_string())?;
        let mut accounts_file: Option<PathBuf> = None;
        let mut pre_invoke: Option<mcp_driver::PreInvokeHook> = None;
        let auth_token = if let Some(spec) = manifest.auth.as_ref() {
            if spec.multi_account {
                if let Ok(path) = self
                    .oauth
                    .sync_plugin_accounts_snapshot(&manifest.id, spec, &cfg.settings)
                    .await
                {
                    accounts_file = Some(path);
                }
                let oauth_clone = self.oauth.clone();
                let pid_clone = manifest.id.clone();
                let spec_clone = spec.clone();
                let settings_clone = cfg.settings.clone();
                pre_invoke = Some(Arc::new(move || {
                    let oauth = oauth_clone.clone();
                    let pid = pid_clone.clone();
                    let sp = spec_clone.clone();
                    let st = settings_clone.clone();
                    Box::pin(async move {
                        let _ = oauth.sync_plugin_accounts_snapshot(&pid, &sp, &st).await;
                    })
                }));
                None
            } else {
                let owner = OAuthOwner::Plugin(manifest.id.clone());
                if spec.is_credentials() {
                    self.oauth.get_token(&owner)
                } else {
                    let client_id = spec
                        .client_id_field
                        .as_deref()
                        .and_then(|k| cfg.settings.get(k).and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .or_else(|| spec.client_id.clone())
                        .unwrap_or_default();
                    let client_secret = spec
                        .client_secret_field
                        .as_deref()
                        .and_then(|k| cfg.settings.get(k).and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let creds = OAuthResolvedCredentials {
                        client_id,
                        client_secret,
                    };
                    self.oauth
                        .ensure_fresh_token(&owner, spec, &creds)
                        .await
                        .ok()
                        .flatten()
                        .or_else(|| self.oauth.get_token(&owner))
                }
            }
        } else {
            None
        };
        build_mcp_capabilities(
            &manifest.id,
            dir.to_path_buf(),
            mcp_cfg,
            &cfg.settings,
            auth_token.as_ref(),
            accounts_file.as_deref(),
            pre_invoke,
            &self.guardrails,
            manifest.timeout_ms,
        )
        .await
    }

    /// Lists all plugins on this node: built-in core plugins (from `PluginRegistry`)
    /// plus external managed plugins.
    pub fn list_plugins(&self) -> Vec<PluginRecord> {
        let external = self
            .records
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();

        let mut out: Vec<PluginRecord> = Vec::new();
        let mut seen_builtin = BTreeSet::new();
        for reg in self.registry.list_registered_plugins() {
            if external.contains_key(&reg.plugin_id) || !seen_builtin.insert(reg.plugin_id.clone()) {
                continue;
            }
            let (name, desc) = builtin_metadata(&reg.plugin_id);
            let skills = self.registry.skill_slugs(&reg.plugin_id, reg.character_scope.as_deref());
            out.push(PluginRecord {
                access: None,
                revision: 0,
                id: reg.plugin_id,
                name: name.to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                description: desc.to_string(),
                author: Some("Animus Core".to_string()),
                scope: match reg.visibility {
                    PluginVisibility::Global => PluginScope::Global,
                    PluginVisibility::Node => PluginScope::Node,
                },
                kind: PluginKind::Builtin,
                builtin: true,
                bundled: false,
                enabled: true,
                status: PluginStatus::Loaded,
                error: None,
                character_scope: reg.character_scope,
                settings: Value::Object(serde_json::Map::new()),
                config_schema: Vec::new(),
                configured_secrets: Vec::new(),
                permission_schema: Vec::new(),
                permissions: BTreeMap::new(),
                auth_status: None,
                skills,
                capabilities: reg.capabilities,
            });
        }

        out.extend(external.into_values());
        out
    }

    pub async fn patch_plugin(&self, id: &str, patch: PluginPatch) -> Result<PluginRecord, String> {
        let id = validate_plugin_id(id)?;
        let _write = self.writes.lock().await;
        self.check_revision(&id, patch.expected_revision)?;
        let is_external = self
            .records
            .read()
            .map(|g| g.contains_key(&id))
            .unwrap_or(false);
        if !is_external {
            return Err(format!(
                "plugin `{id}` not found or is a built-in core plugin"
            ));
        }

        let dir = self.plugin_dir(&id);
        let manifest = fs::read_to_string(dir.join("manifest.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<PluginManifest>(&raw).ok());

        let merged_settings = if let Some(incoming) = patch.settings {
            let existing_settings = self
                .persisted
                .read()
                .ok()
                .and_then(|g| g.plugins.get(&id).map(|p| p.settings.clone()))
                .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
            let schema = manifest
                .as_ref()
                .map(|m| m.config_schema.as_slice())
                .unwrap_or(&[]);
            let mut merged = merge_settings_preserving_secrets(&existing_settings, &incoming, schema);
            if let Some(m) = manifest.as_ref()
                && let Some(configure_fn) = m.configure.as_deref()
                && m.kind == PluginKind::Js
                && let Some(entry) = m.entry.as_deref()
            {
                merged = invoke_js_configure(
                    &dir,
                    entry,
                    configure_fn,
                    merged,
                    &self.registry,
                    m.timeout_ms,
                )
                .await?;
            }
            Some(merged)
        } else {
            None
        };

        {
            let mut guard = self
                .persisted
                .write()
                .map_err(|_| "plugin state lock poisoned".to_string())?;
            let mut next = guard.clone();
            let entry = next.plugins.entry(id.clone()).or_insert_with(|| PersistedPluginConfig {
                enabled: dir.starts_with(&self.plugins_dir),
                ..Default::default()
            });
            if let Some(enabled) = patch.enabled {
                entry.enabled = enabled;
            }
            if let Some(access) = patch.access {
                entry.access = Some(access);
                // Keep the legacy scope until an explicit migration replaces
                // it, so saving grants cannot widen skills or webhook fan-out.
            }
            if let Some(scope) = patch.character_scope {
                entry.character_scope = scope;
            }
            if let Some(settings) = merged_settings {
                entry.settings = settings;
            }
            if let Some(perms) = patch.permissions {
                for (k, v) in perms {
                    entry.permissions.insert(k, v);
                }
            }
            entry.revision += 1;
            save_state_file(&self.state_file, &next)?;
            *guard = next;
        }

        let _ = self.reload_all().await;
        self.records
            .read()
            .ok()
            .and_then(|g| g.get(&id).cloned())
            .ok_or_else(|| format!("plugin `{id}` disappeared after reload"))
    }

    pub async fn import_plugin_dir(&self, source_dir: &Path) -> Result<PluginRecord, String> {
        let _write = self.writes.lock().await;
        if !source_dir.is_dir() {
            return Err(format!(
                "plugin source `{}` is not a directory",
                source_dir.display()
            ));
        }
        ensure_no_symlinks(source_dir)?;
        let manifest_path = source_dir.join("manifest.json");
        let raw = fs::read_to_string(&manifest_path)
            .map_err(|e| format!("failed to read `{}`: {e}", manifest_path.display()))?;
        let manifest: PluginManifest = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid manifest.json: {e}"))?;
        let id = validate_plugin_id(&manifest.id)?;

        let dest = self.plugins_dir.join(&id);
        let src_canon = fs::canonicalize(source_dir).unwrap_or_else(|_| source_dir.to_path_buf());
        if dest.exists() {
            let dst_canon = fs::canonicalize(&dest).unwrap_or_else(|_| dest.clone());
            if src_canon == dst_canon {
                return Err("cannot import a plugin directory onto itself".to_string());
            }
            fs::remove_dir_all(&dest)
                .map_err(|e| format!("failed to replace existing plugin `{id}`: {e}"))?;
        }
        copy_dir_recursive(source_dir, &dest)?;

        let _ = self.reload_all().await;
        self.records
            .read()
            .ok()
            .and_then(|g| g.get(&id).cloned())
            .ok_or_else(|| format!("imported plugin `{id}` did not load"))
    }

    fn check_revision(&self, id: &str, expected: Option<u64>) -> Result<(), String> {
        let state = self.persisted.read().map_err(|_| "plugin state lock poisoned")?;
        let current = state.plugins.get(id).map_or(0, |p| p.revision);
        if expected.is_some_and(|rev| rev != current) {
            return Err("plugin revision conflict: refresh before saving".into());
        }
        Ok(())
    }

    pub async fn delete_plugin(&self, id: &str) -> Result<Vec<String>, String> {
        self.delete_at_revision(id, None).await
    }

    pub async fn delete_at_revision(&self, id: &str, expected: Option<u64>) -> Result<Vec<String>, String> {
        let _write = self.writes.lock().await;
        self.check_revision(id, expected)?;
        let id = validate_plugin_id(id)?;
        let is_external = self
            .records
            .read()
            .map(|g| g.contains_key(&id))
            .unwrap_or(false);
        if !is_external {
            return Err(format!(
                "cannot delete `{id}`: built-in core plugin or not found"
            ));
        }

        if !self.plugin_dir(&id).starts_with(&self.plugins_dir) {
            return Err(format!("disable bundled service `{id}` instead of deleting it"));
        }
        let removed = self.registry.unregister_plugin_all_scopes(&id)?;
        let dir = self.plugins_dir.join(&id);
        if dir.exists() {
            fs::remove_dir_all(&dir)
                .map_err(|e| format!("failed to remove plugin directory `{}`: {e}", dir.display()))?;
        }
        {
            let mut guard = self.persisted.write().map_err(|_| "plugin state lock poisoned")?;
            let mut next = guard.clone();
            next.plugins.remove(&id);
            save_state_file(&self.state_file, &next)?;
            *guard = next;
        }
        if let Ok(mut guard) = self.records.write() {
            guard.remove(&id);
        }
        if catalog::SERVICES.iter().any(|s| s.id == id) {
            self.reload_all().await;
        }
        Ok(removed)
    }

    /// Returns true if the given external plugin is enabled, loaded, and has `permission` turned on.
    pub fn is_permission_enabled(&self, plugin_id: &str, permission: &str) -> bool {
        self.records
            .read()
            .ok()
            .and_then(|g| {
                g.get(plugin_id)
                    .filter(|rec| rec.enabled && rec.status == PluginStatus::Loaded)
                    .and_then(|rec| rec.permissions.get(permission).copied())
            })
            .unwrap_or(false)
    }

    /// Reads a raw string setting (including secret values) for an external plugin on this node.
    pub fn plugin_setting_str(&self, plugin_id: &str, key: &str) -> Option<String> {
        let dir = self.plugin_dir(plugin_id);
        let manifest = fs::read_to_string(dir.join("manifest.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<PluginManifest>(&raw).ok());
        let raw_settings = self
            .persisted
            .read()
            .ok()
            .and_then(|g| g.plugins.get(plugin_id).map(|p| p.settings.clone()))
            .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
        let effective = match manifest {
            Some(m) => apply_schema_defaults(&raw_settings, &m.config_schema),
            None => raw_settings,
        };
        effective
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    }

    /// Reads the disk `manifest.json` for a managed plugin if present and valid.
    pub fn read_manifest(&self, plugin_id: &str) -> Option<PluginManifest> {
        let id = validate_plugin_id(plugin_id).ok()?;
        let raw = fs::read_to_string(self.plugin_dir(&id).join("manifest.json")).ok()?;
        serde_json::from_str::<PluginManifest>(&raw).ok()
    }

    /// Returns the plugin's `character_scope` if it is restricted to a single character.
    pub fn character_scope_for(&self, plugin_id: &str) -> Option<String> {
        self.records
            .read()
            .ok()
            .and_then(|g| g.get(plugin_id).and_then(|r| r.character_scope.clone()))
            .or_else(|| {
                self.persisted
                    .read()
                    .ok()
                    .and_then(|g| g.plugins.get(plugin_id).and_then(|p| p.character_scope.clone()))
            })
    }

    /// Returns the plugin's declared `webhook_auth_mode` (`"node"` by default, or `"plugin"`).
    pub fn webhook_auth_mode_for(&self, plugin_id: &str) -> String {
        self.read_manifest(plugin_id)
            .and_then(|m| m.webhook_auth_mode)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "node".to_string())
    }

    /// Returns the effective permission map for a managed plugin (defaults overlaid with persisted choices).
    pub fn effective_permissions_for(&self, plugin_id: &str) -> BTreeMap<String, bool> {
        let schema = self
            .read_manifest(plugin_id)
            .map(|m| m.permissions)
            .unwrap_or_default();
        let persisted = self
            .persisted
            .read()
            .ok()
            .and_then(|g| g.plugins.get(plugin_id).map(|p| p.permissions.clone()))
            .unwrap_or_default();
        apply_permission_defaults(&persisted, &schema)
    }
}

fn apply_permission_defaults(
    persisted: &BTreeMap<String, bool>,
    schema: &[PluginPermissionDecl],
) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    for decl in schema {
        let val = persisted.get(&decl.key).copied().unwrap_or(decl.default);
        out.insert(decl.key.clone(), val);
    }
    for (k, v) in persisted {
        out.entry(k.clone()).or_insert(*v);
    }
    out
}

fn is_tool_permitted(
    plugin_id: &str,
    tool_name: &str,
    tool_permissions: &BTreeMap<String, String>,
    effective_permissions: &BTreeMap<String, bool>,
) -> bool {
    let prefix = format!("{plugin_id}.");
    let short_name = tool_name.strip_prefix(&prefix).unwrap_or(tool_name);
    let required_perm = tool_permissions
        .get(tool_name)
        .or_else(|| tool_permissions.get(short_name));
    match required_perm {
        Some(perm_key) => effective_permissions.get(perm_key).copied().unwrap_or(false),
        None => true,
    }
}

fn builtin_metadata(plugin_id: &str) -> (&'static str, &'static str) {
    match plugin_id {
        "core.coding" => (
            "Core File & Shell",
            "Built-in read, write, edit, bash, and background task tools.",
        ),
        "core.p2p" => (
            "Core Iroh P2P",
            "Built-in peer discovery and cross-device tool routing.",
        ),
        "core.habitat" => (
            "Nest Field Guide",
            "Private device notes, plugin location and a guide to making tools.",
        ),
        "core.memory" => (
            "Core Memory & Experience",
            "Built-in memory layers, experience timeline, and compact expansion tools.",
        ),
        "core.wake" => (
            "Core Self-Wakeup",
            "Built-in cloud-synced self-wakeup triggers (timers, peer webhooks, read-only bash polling).",
        ),
        "core.plugins" => (
            "Core Plugin Controls",
            "Built-in agent tool (`plugins.reload`) to hot-reload disk plugins without invalidating Prefix Cache.",
        ),
        "core.meta" => (
            "Core Meta Discovery",
            "Built-in on-demand tool documentation (`get-tool-docs`) and cluster plugin discovery.",
        ),
        _ => ("Built-in Plugin", "Built-in node capability plugin."),
    }
}

fn error_record(id: &str, err: String) -> PluginRecord {
    PluginRecord {
        access: None,
        revision: 0,
        id: id.to_string(),
        name: id.to_string(),
        version: "0.0.0".to_string(),
        description: String::new(),
        author: None,
        scope: PluginScope::Node,
        kind: PluginKind::Js,
        builtin: false,
        bundled: false,
        enabled: true,
        status: PluginStatus::Error,
        error: Some(err),
        character_scope: None,
        settings: Value::Object(serde_json::Map::new()),
        config_schema: Vec::new(),
        configured_secrets: Vec::new(),
        permission_schema: Vec::new(),
        permissions: BTreeMap::new(),
        auth_status: None,
        skills: Vec::new(),
        capabilities: Vec::new(),
    }
}

/// Scans `<plugin_dir>/<skills_dir or "skills">/<slug>/SKILL.md` plus optional `refs/**`
/// files inside a plugin package, enforcing per-file byte limits and rejecting symlinks.
fn load_plugin_skills_from_dir(
    plugin_dir: &Path,
    manifest: &PluginManifest,
    character_scope: Option<String>,
) -> Result<Vec<PluginSkillEntry>, String> {
    let rel_dir = manifest
        .skills_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("skills");
    if rel_dir.contains(['\\', ':', '\0'])
        || rel_dir.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(format!("invalid `skills_dir` `{rel_dir}` in plugin `{}`", manifest.id));
    }
    let root = plugin_dir.join(rel_dir);
    if !root.exists() {
        return Ok(Vec::new());
    }
    if !root
        .symlink_metadata()
        .map_err(|e| e.to_string())?
        .is_dir()
    {
        return Err(format!("plugin `{}` skills_dir must be a regular directory", manifest.id));
    }

    let mut out = Vec::new();
    let entries = fs::read_dir(&root).map_err(|e| format!("read plugin skills dir: {e}"))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if !path.symlink_metadata().map_err(|e| e.to_string())?.is_dir() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let Some(slug) = normalize_skill_slug(&dir_name) else {
            continue;
        };
        let main_file = path.join("SKILL.md");
        if !main_file.exists()
            || !main_file
                .symlink_metadata()
                .map_err(|e| e.to_string())?
                .is_file()
        {
            continue;
        }
        let main_bytes = fs::read(&main_file).map_err(|e| format!("read `{}`: {e}", main_file.display()))?;
        if main_bytes.len() > MAX_SKILL_FILE_BYTES {
            return Err(format!(
                "plugin `{}` skill `{slug}` SKILL.md exceeds {MAX_SKILL_FILE_BYTES} bytes",
                manifest.id
            ));
        }
        let main_content = String::from_utf8(main_bytes)
            .map_err(|_| format!("plugin `{}` skill `{slug}` SKILL.md must be valid UTF-8", manifest.id))?;
        let (fm_name, fm_desc) = parse_skill_frontmatter(&main_content);

        let mut files = BTreeMap::new();
        files.insert("SKILL.md".to_string(), main_content);

        let refs_dir = path.join("refs");
        if refs_dir.exists()
            && refs_dir
                .symlink_metadata()
                .map_err(|e| e.to_string())?
                .is_dir()
        {
            collect_skill_refs(&refs_dir, "refs", &mut files)?;
        }

        out.push(PluginSkillEntry {
            plugin_id: manifest.id.clone(),
            visibility: manifest.scope.to_visibility(),
            character_scope: character_scope.clone(),
            name: fm_name.unwrap_or_else(|| slug.clone()),
            description: fm_desc.unwrap_or_default(),
            slug,
            files,
        });
    }
    out.sort_by(|a, b| a.slug.cmp(&b.slug));
    Ok(out)
}

fn collect_skill_refs(
    dir: &Path,
    prefix: &str,
    files: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = format!("{prefix}/{name}");
        if meta.is_dir() {
            collect_skill_refs(&path, &rel, files)?;
        } else if meta.is_file() {
            if files.len() >= MAX_SKILL_FILES_PER_SKILL {
                return Err(format!("skill exceeds max {MAX_SKILL_FILES_PER_SKILL} files"));
            }
            let validated = validate_skill_path(&rel, false).map_err(|e| e.to_string())?;
            let bytes = fs::read(&path).map_err(|e| e.to_string())?;
            if bytes.len() > MAX_SKILL_FILE_BYTES {
                return Err(format!("skill ref `{validated}` exceeds {MAX_SKILL_FILE_BYTES} bytes"));
            }
            let text = String::from_utf8(bytes)
                .map_err(|_| format!("skill ref `{validated}` must be valid UTF-8"))?;
            files.insert(validated, text);
        }
    }
    Ok(())
}

fn apply_schema_defaults(settings: &Value, schema: &[PluginConfigField]) -> Value {
    let mut map = settings.as_object().cloned().unwrap_or_default();
    for field in schema {
        let missing = match map.get(&field.key) {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) if s.is_empty() => true,
            _ => false,
        };
        if missing && let Some(def) = &field.default {
            map.insert(field.key.clone(), def.clone());
        }
    }
    Value::Object(map)
}

fn merge_settings_preserving_secrets(
    existing: &Value,
    incoming: &Value,
    schema: &[PluginConfigField],
) -> Value {
    let mut out = existing.as_object().cloned().unwrap_or_default();
    let secret_keys: BTreeSet<&str> = schema
        .iter()
        .filter(|f| f.field_type == PluginConfigFieldType::Secret)
        .map(|f| f.key.as_str())
        .collect();
    if let Some(inc_map) = incoming.as_object() {
        for (k, v) in inc_map {
            if secret_keys.contains(k.as_str()) {
                let is_empty = match v {
                    Value::Null => true,
                    Value::String(s) => s.trim().is_empty(),
                    _ => false,
                };
                if is_empty {
                    continue;
                }
            }
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

fn sanitize_settings_for_api(
    settings: &Value,
    schema: &[PluginConfigField],
) -> (Value, Vec<String>) {
    let mut public = settings.as_object().cloned().unwrap_or_default();
    let mut configured_secrets = Vec::new();
    for field in schema {
        if field.field_type == PluginConfigFieldType::Secret
            && let Some(val) = public.remove(&field.key)
        {
            let present = match val {
                Value::String(s) => !s.trim().is_empty(),
                Value::Null => false,
                _ => true,
            };
            if present {
                configured_secrets.push(field.key.clone());
            }
        }
    }
    (Value::Object(public), configured_secrets)
}

fn load_state_file(path: &Path) -> PluginsStateFile {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<PluginsStateFile>(&raw).ok())
        .unwrap_or_default()
}

fn save_state_file(path: &Path, state: &PluginsStateFile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let body = serde_json::to_string_pretty(state)
        .map_err(|e| format!("failed to serialize plugins.json: {e}"))?;
    use std::io::Write;
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::now_v7()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write = || -> std::io::Result<()> {
        let mut file = options.open(&tmp)?;
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    };
    write().map_err(|err| {
        let _ = fs::remove_file(&tmp);
        format!("failed to write plugins.json: {err}")
    })
}

pub const CORE_PLUGINS_PLUGIN_ID: &str = "core.plugins";

/// Registers the built-in `plugins.reload` tool so an agent can hot-reload
/// disk-backed plugins on the current device without
/// rebuilding its warm Prefix Cache.
pub fn register_plugin_reload_tool(
    registry: &PluginRegistry,
    manager: PluginManager,
) -> Result<(), String> {
    let cap: Arc<dyn crate::runtime::plugin::HostCapability> = Arc::new(PluginReloadTool(manager));
    let _ = registry.unregister_plugin_all_scopes(CORE_PLUGINS_PLUGIN_ID);
    registry.register_plugin(CORE_PLUGINS_PLUGIN_ID, None, vec![cap])?;
    Ok(())
}

struct PluginReloadTool(PluginManager);

impl crate::runtime::plugin::HostCapability for PluginReloadTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "plugins.reload".into(),
            signature: "{ plugin_id?: string } -> { loaded, disabled, errors, plugins }".into(),
            description: "Hot-reload disk-backed plugins (`js`, `command`, `mcp`) on this device only. All plugins are rescanned. plugin_id filters the returned plugin details.".into(),
        }
    }

    fn invoke(&self, args: Value) -> crate::runtime::plugin::BoxFuture<'_, Result<Value, String>> {
        let manager = self.0.clone();
        Box::pin(async move {
            let filter_id = args
                .get("plugin_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let summary = manager.reload_all().await;
            let plugins: Vec<Value> = manager
                .list_plugins()
                .into_iter()
                .filter(|p| !p.builtin)
                .filter(|p| filter_id.as_deref().is_none_or(|id| p.id == id))
                .map(|p| {
                    let tools: Vec<Value> = p
                        .capabilities
                        .iter()
                        .map(|c| serde_json::json!({ "name": c.name, "description": c.description }))
                        .collect();
                    serde_json::json!({
                        "id": p.id,
                        "scope": p.scope,
                        "enabled": p.enabled,
                        "status": p.status,
                        "error": p.error,
                        "tools": tools,
                    })
                })
                .collect();

            Ok(serde_json::json!({
                "loaded": summary.loaded,
                "disabled": summary.disabled,
                "errors": summary.errors,
                "plugins": plugins,
            }))
        })
    }
}

#[cfg(test)]
mod permission_gating_tests {
    use super::*;
    use crate::runtime::PluginRegistry;
    use crate::runtime::tools::guardrails::SecurityGuardrails;

    #[test]
    fn permission_gating_matches_short_and_qualified_tool_names() {
        let mut map = BTreeMap::new();
        map.insert("read".to_string(), "read".to_string());
        map.insert("channels.send".to_string(), "write".to_string());

        let mut perms = BTreeMap::new();
        perms.insert("read".to_string(), true);
        perms.insert("write".to_string(), false);

        assert!(is_tool_permitted("channels", "channels.read", &map, &perms));
        assert!(is_tool_permitted("channels", "read", &map, &perms));
        assert!(!is_tool_permitted("channels", "channels.send", &map, &perms));
        // Unmapped tools remain available for backwards compatibility.
        assert!(is_tool_permitted("channels", "channels.info", &map, &perms));
    }

    #[tokio::test]
    async fn permission_gating_reload_registers_and_unregisters_tools() {
        let root = std::env::temp_dir().join(format!(
            "animus-perm-test-{}",
            uuid::Uuid::new_v4()
        ));
        let plugins_dir = root.join("plugins");
        let plugin_dir = plugins_dir.join("demo_perm");
        fs::create_dir_all(&plugin_dir).unwrap();

        fs::write(
            plugin_dir.join("index.js"),
            r#"
            export function read_items() { return { ok: true, mode: "read" }; }
            export function send_item() { return { ok: true, mode: "write" }; }
            "#,
        )
        .unwrap();

        let manifest = serde_json::json!({
            "schema_version": 1,
            "id": "demo_perm",
            "name": "Demo Permission Plugin",
            "scope": "node",
            "kind": "js",
            "entry": "index.js",
            "permissions": [
                {"key": "read", "label": "Read", "default": true},
                {"key": "write", "label": "Write", "default": false}
            ],
            "tool_permissions": {
                "demo_perm.read": "read",
                "demo_perm.send": "write"
            },
            "capabilities": [
                {"name": "demo_perm.read", "export": "read_items", "signature": "() -> object", "description": "Read items"},
                {"name": "demo_perm.send", "export": "send_item", "signature": "() -> object", "description": "Send item"}
            ]
        });
        fs::write(
            plugin_dir.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let registry = PluginRegistry::new();
        let manager = PluginManager::new(&root, registry.clone(), SecurityGuardrails::default());
        manager.reload_all().await;

        let specs: Vec<String> = registry
            .list_specs(None)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(specs.contains(&"demo_perm.read".to_string()));
        assert!(!specs.contains(&"demo_perm.send".to_string()));
        assert!(manager.is_permission_enabled("demo_perm", "read"));
        assert!(!manager.is_permission_enabled("demo_perm", "write"));

        // Enable write -> send tool becomes immediately callable.
        let mut patch_perms = BTreeMap::new();
        patch_perms.insert("write".to_string(), true);
        let rec = manager
            .patch_plugin(
                "demo_perm",
                PluginPatch {
                    permissions: Some(patch_perms),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(rec.permissions.get("write"), Some(&true));
        let specs_after_enable: Vec<String> = registry
            .list_specs(None)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(specs_after_enable.contains(&"demo_perm.send".to_string()));

        // Disable write -> send tool is removed without restarting the node.
        let mut disable_perms = BTreeMap::new();
        disable_perms.insert("write".to_string(), false);
        manager
            .patch_plugin(
                "demo_perm",
                PluginPatch {
                    permissions: Some(disable_perms),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let specs_after_disable: Vec<String> = registry
            .list_specs(None)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(specs_after_disable.contains(&"demo_perm.read".to_string()));
        assert!(!specs_after_disable.contains(&"demo_perm.send".to_string()));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn xuexitong_manifest_parses_with_credentials_auth_and_permission_gates() {
        let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("plugins")
            .join("xuexitong")
            .join("manifest.json");
        let raw = fs::read_to_string(&manifest_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", manifest_path.display()));
        let manifest: PluginManifest = serde_json::from_str(&raw).unwrap();

        assert_eq!(manifest.id, "xuexitong");
        assert!(manifest.auth.as_ref().unwrap().is_credentials());

        let read = manifest
            .permissions
            .iter()
            .find(|p| p.key == "read")
            .expect("read permission declared");
        assert!(read.default);
        let download = manifest
            .permissions
            .iter()
            .find(|p| p.key == "download")
            .expect("download permission declared");
        assert!(!download.default);

        assert_eq!(manifest.tool_permissions.len(), 15);
        assert!(!manifest.tool_permissions.contains_key("login"));
        assert_eq!(
            manifest.tool_permissions.get("download_material").map(String::as_str),
            Some("download")
        );
        assert_eq!(
            manifest.tool_permissions.get("get_profile").map(String::as_str),
            Some("read")
        );
    }

    #[test]
    fn mail_manifest_parses_multi_account_profiles_and_permission_gates() {
        let manifest_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("plugins")
            .join("mail")
            .join("manifest.json");
        let raw = fs::read_to_string(&manifest_path).expect("read plugins/mail/manifest.json");
        let manifest: PluginManifest =
            serde_json::from_str(&raw).expect("parse plugins/mail/manifest.json");
        assert_eq!(manifest.id, "mail");
        assert_eq!(manifest.webhook_auth_mode.as_deref(), Some("plugin"));
        let auth = manifest.auth.as_ref().expect("mail declares auth");
        assert!(auth.multi_account);
        let qq = auth.resolve_profile(Some("qq_oauth")).unwrap();
        assert!(qq.registration_url.is_some() && qq.pkce);
        assert_eq!(qq.extra_auth_params["resource"], qq.extra_token_params["resource"]);
        assert!(auth.resolve_profile(Some("fastmail_oauth")).unwrap().pkce);
        assert_eq!(manifest.permissions.len(), 6);
        assert_eq!(manifest.tool_permissions.len(), 18);
        assert_eq!(
            manifest.tool_permissions.get("send_email").map(String::as_str),
            Some("send")
        );
        assert_eq!(
            manifest.tool_permissions.get("handle_webhook").map(String::as_str),
            Some("webhook")
        );
    }
}
