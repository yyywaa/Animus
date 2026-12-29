use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::character::DEFAULT_AUTO_COMPACT_THRESHOLD_TOKENS;
use super::sandbox::SandboxConfig;
use super::tools::DEFAULT_BASH_WAIT_MS;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelBackend {
    Responses,
    ChatCompletions,
    Chatgpt,
    Agy,
}

impl Default for ModelBackend {
    fn default() -> Self {
        Self::Responses
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub name: String,
    pub backend: ModelBackend,
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub models: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "StoredModels")]
pub struct LlmSettings {
    pub policy: super::usage::ModelPolicy,
    pub connections: BTreeMap<String, Connection>,
    pub connection_id: String,
    pub default_model: String,
    pub max_steps: usize,
    pub max_recent_experiences: usize,
    pub auto_compact_threshold_tokens: u64,
    pub reasoning_effort: Option<String>,
}

#[derive(Deserialize)]
struct StoredModels {
    #[serde(default)]
    policy: super::usage::ModelPolicy,
    default_model: String,
    #[serde(flatten)]
    source: StoredConnections,
    max_steps: Option<usize>,
    max_recent_experiences: Option<usize>,
    auto_compact_threshold_tokens: Option<u64>,
    reasoning_effort: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredConnections {
    Current {
        connections: BTreeMap<String, Connection>,
        connection_id: String,
    },
    Legacy {
        #[serde(default)]
        backend: ModelBackend,
        base_url: String,
        api_key: String,
        #[serde(default)]
        api_keys: BTreeMap<String, String>,
    },
}

impl From<StoredModels> for LlmSettings {
    fn from(raw: StoredModels) -> Self {
        let (connections, connection_id) = match raw.source {
            StoredConnections::Current {
                connections,
                connection_id,
            } => (connections, connection_id),
            StoredConnections::Legacy {
                backend,
                base_url,
                api_key,
                mut api_keys,
            } => {
                let endpoint = base_url.trim_end_matches('/');
                if !matches!(backend, ModelBackend::Chatgpt | ModelBackend::Agy) {
                    api_keys.remove(endpoint);
                }
                let name = match backend {
                    ModelBackend::Chatgpt => "ChatGPT",
                    ModelBackend::Agy => "Antigravity",
                    _ => endpoint
                        .trim_start_matches("https://")
                        .split('/')
                        .next()
                        .unwrap_or(endpoint),
                }
                .to_string();
                let mut connections = BTreeMap::new();
                let initial = if endpoint == "https://api.openai.com/v1"
                    && backend == ModelBackend::Responses
                    && api_key.is_empty()
                    && raw.default_model == "gpt-5"
                {
                    String::new()
                } else {
                    connections.insert(
                        "initial".into(),
                        Connection {
                            name,
                            backend,
                            base_url,
                            api_key,
                            models: vec![raw.default_model.clone()],
                        },
                    );
                    "initial".into()
                };
                for (url, key) in api_keys {
                    let backend = if url.starts_with("https://generativelanguage.googleapis.com/") {
                        ModelBackend::ChatCompletions
                    } else {
                        ModelBackend::Responses
                    };
                    connections.insert(
                        format!("saved-{}", connections.len()),
                        Connection {
                            name: url
                                .trim_start_matches("https://")
                                .split('/')
                                .next()
                                .unwrap_or(&url)
                                .to_string(),
                            backend,
                            base_url: url,
                            api_key: key,
                            models: vec![],
                        },
                    );
                }
                (connections, initial)
            }
        };
        Self {
            connections,
            connection_id,
            policy: raw.policy,
            default_model: raw.default_model,
            max_steps: raw.max_steps.unwrap_or_default(),
            max_recent_experiences: raw.max_recent_experiences.unwrap_or(20),
            auto_compact_threshold_tokens: raw.auto_compact_threshold_tokens.unwrap_or(DEFAULT_AUTO_COMPACT_THRESHOLD_TOKENS),
            reasoning_effort: raw.reasoning_effort,
        }
    }
}

impl Default for LlmSettings {
    fn default() -> Self {
        Self {
            policy: Default::default(),
            connections: BTreeMap::new(),
            connection_id: String::new(),
            default_model: "gpt-5".into(),
            max_steps: 0,
            max_recent_experiences: 20,
            auto_compact_threshold_tokens: DEFAULT_AUTO_COMPACT_THRESHOLD_TOKENS,
            reasoning_effort: None,
        }
    }
}

impl LlmSettings {
    pub fn active_id(&self) -> Option<String> {
        (!self.connection_id.is_empty()).then(|| self.connection_id.clone())
    }

    pub fn resolve(&self, ch: &mut super::CharacterConfig) {
        // Old character files stored the model even when following node defaults.
        if ch.connection_id.is_none() {
            let follows = ch.model == self.default_model
                && matches!(ch.max_steps, 0 | 12) // Current and legacy defaults.
                && ch.max_recent_experiences == 20
                && ch.reasoning_effort.is_none();
            if !follows && !ch.model.is_empty() && !self.connection_id.is_empty() {
                ch.connection_id = Some(self.connection_id.clone());
                ch.background = self.policy.background.clone();
                ch.fallback = self.policy.fallback.clone();
            } else if follows || ch.model.is_empty() {
                ch.connection_id = Some("global".into());
            }
        }
        if ch.connection_id.as_deref() == Some("global") {
            ch.model = self.default_model.clone();
            ch.max_steps = self.max_steps;
            ch.max_recent_experiences = self.max_recent_experiences;
            ch.auto_compact_threshold_tokens = self.auto_compact_threshold_tokens;
            ch.reasoning_effort = self.reasoning_effort.clone();
            ch.background = self.policy.background.clone();
            ch.fallback = self.policy.fallback.clone();
        }
    }

    pub fn connection_for(&self, ch: &super::CharacterConfig) -> Option<&Connection> {
        let id = match ch.connection_id.as_deref() {
            Some("global") | None => &self.connection_id,
            Some(id) => id,
        };
        self.connections.get(id)
    }

    pub fn select_for_character(&mut self, ch: &mut super::CharacterConfig) {
        self.resolve(ch);
        if let Some(id) = &ch.connection_id
            && id != "global"
        {
            self.connection_id = id.clone();
            self.policy.background = ch.background.clone();
            self.policy.fallback = ch.fallback.clone();
        }
    }

    pub fn remember(&mut self, id: &str, model: &str) -> Result<(), String> {
        let conn = self.connections.get_mut(id).ok_or("Unknown connection")?;
        if model.trim().is_empty() {
            return Err("Missing model".into());
        }
        if !conn.models.iter().any(|m| m == model) {
            conn.models.push(model.into());
        }
        Ok(())
    }

    fn update(&mut self, patch: LlmSettingsPatch) -> Result<(), String> {
        if let Some(policy) = patch.policy {
            self.policy.rates = policy.rates;
            self.policy.monthly_tokens = policy.monthly_tokens;
            self.policy.monthly_budget_nanos = policy.monthly_budget_nanos;
        }
        if let Some(id) = patch.delete_connection {
            if self.connection_id == id {
                return Err("Connection in use by global default".into());
            }
            self.connections.remove(&id).ok_or("Unknown connection")?;
        }
        if let Some(edit) = patch.connection {
            let old = self.connections.get(&edit.id);
            if edit.id.is_empty()
                || edit.id == "global"
                || edit.name.trim().is_empty()
                || edit.base_url.trim().is_empty()
            {
                return Err("Missing connection details".into());
            }
            if old.is_some_and(|c| c.base_url != edit.base_url || c.backend != edit.backend) {
                return Err("Create a new connection to change endpoints".into());
            }
            if self.connections.iter().any(|(id, c)| {
                id != &edit.id
                    && (c.name == edit.name
                        || (matches!(edit.backend, ModelBackend::Chatgpt | ModelBackend::Agy)
                            && c.backend == edit.backend))
            }) {
                return Err("Duplicate connection".into());
            }
            let api_key = edit
                .api_key
                .or_else(|| old.map(|c| c.api_key.clone()))
                .unwrap_or_default();
            self.connections.insert(
                edit.id,
                Connection {
                    name: edit.name,
                    backend: edit.backend,
                    base_url: edit.base_url,
                    api_key,
                    models: old.map(|c| c.models.clone()).unwrap_or_default(),
                },
            );
        }
        if let Some(id) = patch.connection_id {
            if patch.default_model.is_none() {
                return Err("Select a model with the connection".into());
            }
            if id != self.connection_id {
                self.policy.background.clear();
                self.policy.fallback.clear();
            }
            self.connection_id = id;
        }
        if let Some(model) = patch.default_model {
            self.remember(&self.connection_id.clone(), &model)?;
            self.default_model = model;
        }
        if let Some(v) = patch.background {
            self.policy.background = v;
        }
        if let Some(v) = patch.fallback {
            self.policy.fallback = v;
        }
        if let Some(v) = patch.max_steps {
            self.max_steps = v;
        }
        if let Some(v) = patch.auto_compact_threshold_tokens {
            self.auto_compact_threshold_tokens = v;
        }
        if let Some(v) = patch.max_recent_experiences {
            self.max_recent_experiences = v.max(1);
        }
        if let Some(v) = patch.reasoning_effort {
            self.reasoning_effort = super::CharacterConfig::normalize_reasoning_effort(&v)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxSettings {
    pub memory_limit_mb: usize,
    pub default_timeout_ms: u64,
    pub max_timeout_ms: Option<u64>,
}

impl Default for SandboxSettings {
    fn default() -> Self {
        Self {
            memory_limit_mb: 32,
            default_timeout_ms: 60_000,
            max_timeout_ms: Some(600_000),
        }
    }
}

impl SandboxSettings {
    pub fn to_sandbox_config(&self) -> SandboxConfig {
        SandboxConfig {
            memory_limit_bytes: self.memory_limit_mb.saturating_mul(1024 * 1024),
            default_timeout: Duration::from_millis(self.default_timeout_ms),
            max_timeout: self.max_timeout_ms.map(Duration::from_millis),
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BashSettings {
    pub default_wait_ms: u64,
    /// Enable OS-level crown-jewel denylist sandbox for `bash` (macOS `sandbox-exec` / Linux `bwrap`).
    #[serde(default = "default_true")]
    pub sandbox_enabled: bool,
    /// Additional sensitive paths to deny for both `bash` and file tools.
    #[serde(default)]
    pub extra_denied_paths: Vec<String>,
    /// Enable isolated clean-context LLM approval guard for matched high-risk commands.
    #[serde(default = "default_true")]
    pub guard_enabled: bool,
    /// Optional model override for the isolated bash safety guard (defaults to `llm.default_model`).
    #[serde(default)]
    pub guard_model: Option<String>,
}

impl Default for BashSettings {
    fn default() -> Self {
        Self {
            default_wait_ms: DEFAULT_BASH_WAIT_MS,
            sandbox_enabled: true,
            extra_denied_paths: Vec::new(),
            guard_enabled: true,
            guard_model: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum P2pRelayMode {
    #[default]
    Default,
    Custom,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct P2pSettings {
    #[serde(default)]
    pub relay_mode: P2pRelayMode,
    /// Self-hosted VPS relay URL (e.g. `https://relay.example.com`) when `relay_mode == custom`.
    #[serde(default)]
    pub relay_url: Option<String>,
    /// Optional fixed UDP port for direct QUIC inbound (useful when opening one firewall port on a VPS).
    #[serde(default)]
    pub udp_port: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MeteredStreamPolicy {
    /// Ask the user before uploading large Stream data on a metered network.
    #[default]
    Ask,
    /// Always allow Stream uploads even on a metered network ("don't remind me again").
    Allow,
    /// Always skip cloud Stream uploads on a metered network ("don't remind me again").
    Block,
}

fn default_backup_retention_count() -> usize {
    7
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudSettings {
    /// Cloudflare Workers authoritative ledger base URL (e.g. `https://animus-sync.example.workers.dev`).
    #[serde(default)]
    pub sync_url: Option<String>,
    /// Optional Bearer token verified by the Cloudflare Worker.
    #[serde(default)]
    pub sync_token: Option<String>,
    /// Optional manual override for metered network detection (`None` = auto-detect OS state).
    #[serde(default)]
    pub metered_network_override: Option<bool>,
    /// Policy governing cloud Stream uploads when on a metered network.
    #[serde(default)]
    pub metered_stream_policy: MeteredStreamPolicy,
    /// Number of rolling local SQLite backup snapshots to keep.
    #[serde(default = "default_backup_retention_count")]
    pub backup_retention_count: usize,
}

impl Default for CloudSettings {
    fn default() -> Self {
        Self {
            sync_url: None,
            sync_token: None,
            metered_network_override: None,
            metered_stream_policy: MeteredStreamPolicy::Ask,
            backup_retention_count: default_backup_retention_count(),
        }
    }
}

/// Full hot-configurable settings for a local Animus node (`config.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeConfig {
    pub device_id: String,
    pub workspace_root: PathBuf,
    #[serde(default)]
    pub llm: LlmSettings,
    #[serde(default)]
    pub sandbox: SandboxSettings,
    #[serde(default)]
    pub bash: BashSettings,
    #[serde(default)]
    pub p2p: P2pSettings,
    #[serde(default)]
    pub cloud: CloudSettings,
}

impl NodeConfig {
    pub fn default_for_root(workspace_root: PathBuf) -> Self {
        Self {
            device_id: format!("node-{}", Uuid::now_v7()),
            workspace_root,
            llm: LlmSettings::default(),
            sandbox: SandboxSettings::default(),
            bash: BashSettings::default(),
            p2p: P2pSettings::default(),
            cloud: CloudSettings::default(),
        }
    }

    pub fn load_or_create(path: &Path, default_workspace: PathBuf) -> Result<Self, String> {
        if path.is_file() {
            let raw = fs::read_to_string(path)
                .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
            serde_json::from_str(&raw)
                .map_err(|e| format!("failed to parse `{}`: {e}", path.display()))
        } else {
            let cfg = Self::default_for_root(default_workspace);
            cfg.save_atomic(path)?;
            Ok(cfg)
        }
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| format!("failed to create config dir: {e}"))?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize config: {e}"))?;
        let tmp = path.with_file_name(format!(".config.json.tmp-{}", Uuid::now_v7()));
        let res = (|| -> Result<(), String> {
            let mut f = File::create(&tmp).map_err(|e| format!("create tmp config: {e}"))?;
            f.write_all(body.as_bytes())
                .map_err(|e| format!("write tmp config: {e}"))?;
            f.sync_all().map_err(|e| format!("fsync tmp config: {e}"))?;
            drop(f);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
            }
            fs::rename(&tmp, path).map_err(|e| format!("rename tmp config: {e}"))?;
            Ok(())
        })();
        if res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        res
    }

    pub fn apply_patch(&mut self, patch: NodeConfigPatch) -> Result<(), String> {
        if let Some(device_id) = patch.device_id {
            self.device_id = device_id;
        }
        if let Some(workspace_root) = patch.workspace_root {
            self.workspace_root = workspace_root;
        }
        if let Some(llm) = patch.llm {
            self.llm.update(llm)?;
        }
        if let Some(sandbox) = patch.sandbox {
            if let Some(v) = sandbox.memory_limit_mb {
                self.sandbox.memory_limit_mb = v;
            }
            if let Some(v) = sandbox.default_timeout_ms {
                self.sandbox.default_timeout_ms = v;
            }
            if let Some(v) = sandbox.max_timeout_ms {
                self.sandbox.max_timeout_ms = v;
            }
        }
        if let Some(bash) = patch.bash {
            if let Some(v) = bash.default_wait_ms {
                self.bash.default_wait_ms = v;
            }
            if let Some(v) = bash.sandbox_enabled {
                self.bash.sandbox_enabled = v;
            }
            if let Some(v) = bash.extra_denied_paths {
                self.bash.extra_denied_paths = v;
            }
            if let Some(v) = bash.guard_enabled {
                self.bash.guard_enabled = v;
            }
            if let Some(v) = bash.guard_model {
                self.bash.guard_model = v;
            }
        }
        if let Some(p2p) = patch.p2p {
            if let Some(v) = p2p.relay_mode {
                self.p2p.relay_mode = v;
            }
            if let Some(v) = p2p.relay_url {
                self.p2p.relay_url = v;
            }
            if let Some(v) = p2p.udp_port {
                self.p2p.udp_port = v;
            }
        }
        if let Some(cloud) = patch.cloud {
            if let Some(v) = cloud.sync_url {
                self.cloud.sync_url = v;
            }
            if let Some(v) = cloud.sync_token {
                self.cloud.sync_token = v;
            }
            if let Some(v) = cloud.metered_network_override {
                self.cloud.metered_network_override = v;
            }
            if let Some(v) = cloud.metered_stream_policy {
                self.cloud.metered_stream_policy = v;
            }
            if let Some(v) = cloud.backup_retention_count {
                self.cloud.backup_retention_count = v.clamp(1, 100);
            }
        }
        Ok(())
    }

    pub fn to_public(&self) -> PublicNodeConfig {
        PublicNodeConfig {
            device_id: self.device_id.clone(),
            workspace_root: self.workspace_root.clone(),
            llm: PublicLlmSettings {
                policy: self.llm.policy.clone(),
                connection_id: self.llm.connection_id.clone(),
                max_steps: self.llm.max_steps,
                max_recent_experiences: self.llm.max_recent_experiences,
                auto_compact_threshold_tokens: self.llm.auto_compact_threshold_tokens,
                reasoning_effort: self.llm.reasoning_effort.clone(),
                connections: self
                    .llm
                    .connections
                    .iter()
                    .map(|(id, c)| PublicConnection {
                        id: id.clone(),
                        name: c.name.clone(),
                        backend: c.backend.clone(),
                        base_url: c.base_url.clone(),
                        api_key_set: !c.api_key.is_empty(),
                        models: c.models.clone(),
                    })
                    .collect(),
                default_model: self.llm.default_model.clone(),
            },
            sandbox: self.sandbox.clone(),
            bash: self.bash.clone(),
            p2p: self.p2p.clone(),
            cloud: PublicCloudSettings {
                sync_url: self.cloud.sync_url.clone(),
                sync_token_set: self
                    .cloud
                    .sync_token
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                metered_network_override: self.cloud.metered_network_override,
                metered_stream_policy: self.cloud.metered_stream_policy,
                backup_retention_count: self.cloud.backup_retention_count,
            },
        }
    }
}

/// Redacted view returned by `GET /api/v1/config` so secrets never leak to UI logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicNodeConfig {
    pub device_id: String,
    pub workspace_root: PathBuf,
    pub llm: PublicLlmSettings,
    pub sandbox: SandboxSettings,
    pub bash: BashSettings,
    pub p2p: P2pSettings,
    pub cloud: PublicCloudSettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicCloudSettings {
    pub sync_url: Option<String>,
    pub sync_token_set: bool,
    pub metered_network_override: Option<bool>,
    pub metered_stream_policy: MeteredStreamPolicy,
    pub backup_retention_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicLlmSettings {
    pub policy: super::usage::ModelPolicy,
    pub connections: Vec<PublicConnection>,
    pub connection_id: String,
    pub default_model: String,
    pub max_steps: usize,
    pub max_recent_experiences: usize,
    pub auto_compact_threshold_tokens: u64,
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicConnection {
    pub id: String,
    pub name: String,
    pub backend: ModelBackend,
    pub base_url: String,
    pub api_key_set: bool,
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct NodeConfigPatch {
    pub device_id: Option<String>,
    pub workspace_root: Option<PathBuf>,
    pub llm: Option<LlmSettingsPatch>,
    pub sandbox: Option<SandboxSettingsPatch>,
    pub bash: Option<BashSettingsPatch>,
    pub p2p: Option<P2pSettingsPatch>,
    pub cloud: Option<CloudSettingsPatch>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CloudSettingsPatch {
    pub sync_url: Option<Option<String>>,
    pub sync_token: Option<Option<String>>,
    pub metered_network_override: Option<Option<bool>>,
    pub metered_stream_policy: Option<MeteredStreamPolicy>,
    pub backup_retention_count: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct P2pSettingsPatch {
    pub relay_mode: Option<P2pRelayMode>,
    pub relay_url: Option<Option<String>>,
    pub udp_port: Option<Option<u16>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmSettingsPatch {
    pub policy: Option<super::usage::ModelPolicy>,
    pub connection: Option<ConnectionEdit>,
    pub delete_connection: Option<String>,
    pub connection_id: Option<String>,
    pub default_model: Option<String>,
    pub background: Option<String>,
    pub fallback: Option<String>,
    pub max_steps: Option<usize>,
    pub max_recent_experiences: Option<usize>,
    pub auto_compact_threshold_tokens: Option<u64>,
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ConnectionEdit {
    pub id: String,
    pub name: String,
    pub backend: ModelBackend,
    pub base_url: String,
    pub api_key: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SandboxSettingsPatch {
    pub memory_limit_mb: Option<usize>,
    pub default_timeout_ms: Option<u64>,
    pub max_timeout_ms: Option<Option<u64>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct BashSettingsPatch {
    pub default_wait_ms: Option<u64>,
    pub sandbox_enabled: Option<bool>,
    pub extra_denied_paths: Option<Vec<String>>,
    pub guard_enabled: Option<bool>,
    pub guard_model: Option<Option<String>>,
}

#[test]
fn legacy_connections_preserve_secrets_only_on_disk() {
    let mut cfg = NodeConfig::default_for_root(PathBuf::new());
    cfg.llm = serde_json::from_value(serde_json::json!({
        "base_url": "https://example.com/v1/", "api_key": "private", "default_model": "legacy",
        "api_keys":{"https://example.com/v1":"private", "https://other.example":"private2"}
    }))
    .unwrap();
    assert_eq!(cfg.llm.connections.len(), 2);
    assert_eq!(cfg.llm.connections["initial"].api_key, "private");
    assert_eq!(
        serde_json::from_str::<NodeConfig>(&serde_json::to_string(&cfg).unwrap()).unwrap(),
        cfg
    );
    assert!(
        !serde_json::to_string(&cfg.to_public())
            .unwrap()
            .contains("private")
    );
}
