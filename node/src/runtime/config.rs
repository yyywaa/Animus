use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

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
    fn default() -> Self { Self::Responses }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmSettings {
    #[serde(default)]
    pub policy: super::usage::ModelPolicy,
    #[serde(default)]
    pub backend: ModelBackend,
    pub base_url: String,
    pub api_key: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub api_keys: BTreeMap<String, String>,
    pub default_model: String,
}

fn normalize_endpoint(url: &str) -> &str {
    url.trim().trim_end_matches('/')
}

impl Default for LlmSettings {
    fn default() -> Self {
        Self {
            policy: Default::default(),
            backend: ModelBackend::default(),
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: String::new(),
            api_keys: BTreeMap::new(),
            default_model: "gpt-5".to_string(),
        }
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

    pub fn apply_patch(&mut self, patch: NodeConfigPatch) {
        if let Some(device_id) = patch.device_id {
            self.device_id = device_id;
        }
        if let Some(workspace_root) = patch.workspace_root {
            self.workspace_root = workspace_root;
        }
        if let Some(llm) = patch.llm {
            if let Some(policy) = llm.policy {
                self.llm.policy = policy;
            }
            if let Some(v) = llm.base_url {
                let old_ep = normalize_endpoint(&self.llm.base_url).to_string();
                let new_ep = normalize_endpoint(&v).to_string();
                if old_ep != new_ep {
                    if !old_ep.is_empty() && !self.llm.api_key.trim().is_empty() {
                        self.llm.api_keys.insert(old_ep, self.llm.api_key.clone());
                    }
                    self.llm.api_key = self
                        .llm
                        .api_keys
                        .get(&new_ep)
                        .cloned()
                        .unwrap_or_default();
                }
                self.llm.base_url = v;
            }
            if let Some(backend) = llm.backend {
                self.llm.backend = backend;
            }
            if let Some(v) = llm.api_key {
                let ep = normalize_endpoint(&self.llm.base_url).to_string();
                if !ep.is_empty() {
                    if v.trim().is_empty() {
                        self.llm.api_keys.remove(&ep);
                    } else {
                        self.llm.api_keys.insert(ep, v.clone());
                    }
                }
                self.llm.api_key = v;
            }
            if let Some(v) = llm.default_model {
                self.llm.default_model = v;
            }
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
    }

    pub fn to_public(&self) -> PublicNodeConfig {
        let mut api_key_endpoints: BTreeSet<String> = self
            .llm
            .api_keys
            .iter()
            .filter(|(_, k)| !k.trim().is_empty())
            .map(|(ep, _)| ep.clone())
            .collect();
        let active_ep = normalize_endpoint(&self.llm.base_url);
        if !active_ep.is_empty() && !self.llm.api_key.trim().is_empty() {
            api_key_endpoints.insert(active_ep.to_string());
        }
        PublicNodeConfig {
            device_id: self.device_id.clone(),
            workspace_root: self.workspace_root.clone(),
            llm: PublicLlmSettings {
                policy: self.llm.policy.clone(),
                backend: self.llm.backend.clone(),
                base_url: self.llm.base_url.clone(),
                api_key_set: !self.llm.api_key.trim().is_empty(),
                api_key_endpoints: api_key_endpoints.into_iter().collect(),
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
    #[serde(default)]
    pub policy: super::usage::ModelPolicy,
    #[serde(default)]
    pub backend: ModelBackend,
    pub base_url: String,
    pub api_key_set: bool,
    #[serde(default)]
    pub api_key_endpoints: Vec<String>,
    pub default_model: String,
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
pub struct LlmSettingsPatch {
    pub policy: Option<super::usage::ModelPolicy>,
    pub backend: Option<ModelBackend>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub default_model: Option<String>,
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
fn legacy_config_keeps_responses_and_caches_keys_per_endpoint() {
    let mut config = NodeConfig::default_for_root(PathBuf::new());
    config.llm = serde_json::from_value(serde_json::json!({
        "base_url": "https://example.com/v1", "api_key": "private", "default_model": "legacy"
    })).unwrap();
    assert_eq!(config.llm.backend, ModelBackend::Responses);
    for (url, expected) in [
        ("https://example.com/v1/", "private"),
        ("https://other.example/v1", ""),
        ("https://example.com/v1", "private"),
    ] {
        config.apply_patch(NodeConfigPatch {
            llm: Some(LlmSettingsPatch { base_url: Some(url.into()), ..Default::default() }),
            ..Default::default()
        });
        assert_eq!(config.llm.api_key, expected);
        let public = config.to_public();
        assert!(public.llm.api_key_endpoints.contains(&"https://example.com/v1".to_string()));
        assert!(!serde_json::to_string(&public).unwrap().contains("private"));
    }
}
