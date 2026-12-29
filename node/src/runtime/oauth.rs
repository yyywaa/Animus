//! Extensible node-level OAuth 2.0 manager supporting both plugin integrations
//! (`OAuthOwner::Plugin`) and future model-provider subscription logins
//! (`OAuthOwner::Provider`, e.g., ChatGPT/Claude/Copilot subscriptions).
//!
//! Supported flows:
//! - Authorization Code + PKCE (S256) with local loopback callback and manual
//!   callback URL/code paste fallback for headless/remote VPS nodes.
//! - Device Authorization Grant (RFC 8628) with background polling.
//! - Single-flight per-owner token refresh lock to protect rotating refresh tokens.

pub mod chatgpt;
pub mod qr;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::process::Stdio;
use tokio::io::{
    AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader,
};
use tokio::process::Command as TokioCommand;
use tokio::sync::{Mutex as AsyncMutex, oneshot};
use uuid::Uuid;

const DEFAULT_FLOW_TTL: Duration = Duration::from_secs(600);
const REFRESH_SKEW_SECS: i64 = 60;
const VERIFY_COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_VERIFY_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_VERIFY_ERROR_CHARS: usize = 1024;
const QR_FLOW_TTL: Duration = Duration::from_secs(300);
const QR_EVENT_MAX_LINE_BYTES: usize = 64 * 1024;
const QR_COMMAND_STOP_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OAuthOwner {
    Plugin(String),
    PluginAccount {
        plugin_id: String,
        account_id: String,
    },
    Provider(String),
}

pub fn validate_account_id(raw: &str) -> Result<String, String> {
    let id = raw.trim();
    if id.is_empty() || id.len() > 64 {
        return Err("account_id must be 1..=64 characters".to_string());
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        || id.contains("..")
    {
        return Err("account_id may only contain ASCII alphanumeric, '.', '_', '-'".to_string());
    }
    Ok(id.to_string())
}

impl Serialize for OAuthOwner {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match self {
            Self::Plugin(id) => {
                let mut m = serializer.serialize_map(Some(2))?;
                m.serialize_entry("kind", "plugin")?;
                m.serialize_entry("id", id)?;
                m.end()
            }
            Self::PluginAccount {
                plugin_id,
                account_id,
            } => {
                let mut m = serializer.serialize_map(Some(3))?;
                m.serialize_entry("kind", "plugin_account")?;
                m.serialize_entry("plugin_id", plugin_id)?;
                m.serialize_entry("account_id", account_id)?;
                m.end()
            }
            Self::Provider(id) => {
                let mut m = serializer.serialize_map(Some(2))?;
                m.serialize_entry("kind", "provider")?;
                m.serialize_entry("id", id)?;
                m.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for OAuthOwner {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(deserializer)?;
        let kind = v
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| serde::de::Error::missing_field("kind"))?;
        match kind {
            "plugin" => {
                let id = v
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| serde::de::Error::missing_field("id"))?;
                Ok(Self::Plugin(id.to_string()))
            }
            "plugin_account" => {
                let plugin_id = v
                    .get("plugin_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| serde::de::Error::missing_field("plugin_id"))?;
                let account_id = v
                    .get("account_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| serde::de::Error::missing_field("account_id"))?;
                Ok(Self::PluginAccount {
                    plugin_id: plugin_id.to_string(),
                    account_id: account_id.to_string(),
                })
            }
            "provider" => {
                let id = v
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| serde::de::Error::missing_field("id"))?;
                Ok(Self::Provider(id.to_string()))
            }
            other => Err(serde::de::Error::custom(format!(
                "unknown OAuthOwner kind `{other}`"
            ))),
        }
    }
}

impl OAuthOwner {
    pub fn storage_key(&self) -> String {
        match self {
            Self::Plugin(id) => format!("plugin:{id}"),
            Self::PluginAccount {
                plugin_id,
                account_id,
            } => format!("plugin:{plugin_id}:account:{account_id}"),
            Self::Provider(id) => format!("provider:{id}"),
        }
    }

    pub fn plugin_id(&self) -> Option<&str> {
        match self {
            Self::Plugin(id) => Some(id.as_str()),
            Self::PluginAccount { plugin_id, .. } => Some(plugin_id.as_str()),
            Self::Provider(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OAuthFlowKind {
    #[default]
    AuthorizationCode,
    DeviceCode,
    Credentials,
    Qr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TokenRequestFormat {
    #[default]
    Form,
    Json,
}

/// Declarative login form field for plugin-driven `credentials` auth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthFieldDecl {
    pub key: String,
    pub label: String,
    #[serde(rename = "type", default = "default_auth_field_type")]
    pub field_type: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

fn default_auth_field_type() -> String {
    "string".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthSpec {
    #[serde(skip)]
    pub profile_id: Option<String>,
    #[serde(default = "default_oauth_kind")]
    pub kind: String,
    pub provider_label: String,
    #[serde(default)]
    pub flow: OAuthFlowKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorize_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_authorization_url: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub scope_by_permission: BTreeMap<String, Vec<String>>,
    /// Optional embedded public OAuth client_id (for public PKCE/device clients).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// Optional plugin setting key holding user-provided client_id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id_field: Option<String>,
    /// Optional plugin setting key holding user-provided client_secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret_field: Option<String>,
    #[serde(default = "default_true")]
    pub pkce: bool,
    #[serde(default)]
    pub token_request_format: TokenRequestFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri_override: Option<String>,
    #[serde(default)]
    pub extra_auth_params: BTreeMap<String, String>,
    #[serde(default)]
    pub extra_token_params: BTreeMap<String, String>,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
    /// Login form fields for `kind: "credentials"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<AuthFieldDecl>,
    /// Optional plugin-owned verification command for `kind: "credentials"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verify_command: Vec<String>,
    /// Plugin-owned command used by an interactive QR login flow.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub login_command: Vec<String>,
    /// Plugin-owned command run when the account is disconnected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logout_command: Vec<String>,
    /// Optional documentation link shown next to the login form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help_url: Option<String>,
    /// When true, this plugin supports binding multiple independent accounts.
    #[serde(default)]
    pub multi_account: bool,
    /// Optional list of auth profiles (e.g. `imap_smtp`, `gmail_oauth`, `outlook_oauth`, `webhook_only`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<AuthProfileSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthProfileSpec {
    pub id: String,
    pub label: String,
    #[serde(default = "default_oauth_kind")]
    pub kind: String,
    #[serde(default)]
    pub flow: OAuthFlowKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorize_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_authorization_url: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub scope_by_permission: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret_field: Option<String>,
    #[serde(default = "default_true")]
    pub pkce: bool,
    #[serde(default)]
    pub token_request_format: TokenRequestFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri_override: Option<String>,
    #[serde(default)]
    pub extra_auth_params: BTreeMap<String, String>,
    #[serde(default)]
    pub extra_token_params: BTreeMap<String, String>,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<AuthFieldDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verify_command: Vec<String>,
}

impl AuthProfileSpec {
    pub fn to_oauth_spec(&self) -> OAuthSpec {
        OAuthSpec {
            profile_id: Some(self.id.clone()),
            kind: self.kind.clone(),
            provider_label: self.label.clone(),
            flow: self.flow,
            authorize_url: self.authorize_url.clone(),
            token_url: self.token_url.clone(),
            registration_url: self.registration_url.clone(),
            device_authorization_url: self.device_authorization_url.clone(),
            scopes: self.scopes.clone(),
            scope_by_permission: self.scope_by_permission.clone(),
            client_id: self.client_id.clone(),
            client_id_field: self.client_id_field.clone(),
            client_secret_field: self.client_secret_field.clone(),
            pkce: self.pkce,
            token_request_format: self.token_request_format,
            redirect_uri_override: self.redirect_uri_override.clone(),
            extra_auth_params: self.extra_auth_params.clone(),
            extra_token_params: self.extra_token_params.clone(),
            extra_headers: self.extra_headers.clone(),
            fields: self.fields.clone(),
            verify_command: self.verify_command.clone(),
            login_command: Vec::new(),
            logout_command: Vec::new(),
            help_url: None,
            multi_account: false,
            profiles: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthProfileView {
    pub id: String,
    pub label: String,
    pub auth_kind: String,
    pub flow: OAuthFlowKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<AuthFieldDecl>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginAccountSummary {
    pub account_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    pub connected: bool,
    pub is_default: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

fn default_oauth_kind() -> String {
    "oauth2".to_string()
}

fn default_true() -> bool {
    true
}

impl OAuthSpec {
    pub fn is_credentials(&self) -> bool {
        self.kind.eq_ignore_ascii_case("credentials")
    }

    pub fn resolve_profile(&self, profile_id: Option<&str>) -> Result<OAuthSpec, String> {
        if self.profiles.is_empty() {
            return Ok(self.clone());
        }
        let wanted = profile_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| self.profiles.first().map(|p| p.id.as_str()))
            .ok_or_else(|| "no auth profile available".to_string())?;
        self.profiles
            .iter()
            .find(|p| p.id == wanted)
            .map(AuthProfileSpec::to_oauth_spec)
            .ok_or_else(|| format!("unknown auth profile `{wanted}`"))
    }

    pub fn profile_views(&self) -> Vec<AuthProfileView> {
        self.profiles
            .iter()
            .map(|p| AuthProfileView {
                id: p.id.clone(),
                label: p.label.clone(),
                auth_kind: p.kind.clone(),
                flow: if p.kind.eq_ignore_ascii_case("credentials") {
                    OAuthFlowKind::Credentials
                } else {
                    p.flow
                },
                fields: if p.kind.eq_ignore_ascii_case("credentials") {
                    p.fields.clone()
                } else {
                    Vec::new()
                },
            })
            .collect()
    }

    pub fn effective_scopes(&self, enabled_permissions: &BTreeMap<String, bool>) -> Vec<String> {
        let mut seen = std::collections::BTreeSet::new();
        let mut out = Vec::new();
        for s in &self.scopes {
            let trimmed = s.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                out.push(trimmed.to_string());
            }
        }
        for (perm, scopes) in &self.scope_by_permission {
            if enabled_permissions.get(perm).copied().unwrap_or(false) {
                for s in scopes {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                        out.push(trimmed.to_string());
                    }
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, Default)]
pub struct OAuthResolvedCredentials {
    pub client_id: String,
    pub client_secret: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthTokenRecord {
    #[serde(default)]
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    #[serde(default = "default_bearer")]
    pub token_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub granted_scopes: Vec<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secrets: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub is_default: bool,
}

fn default_bearer() -> String {
    "Bearer".to_string()
}

impl OAuthTokenRecord {
    pub fn is_expired_within(&self, skew_secs: i64) -> bool {
        let Some(exp) = self.expires_at else {
            return false;
        };
        now_unix_secs() + skew_secs >= exp
    }

    pub fn account_hint(&self) -> Option<String> {
        for key in [
            "account_hint",
            "email",
            "preferred_username",
            "name",
            "account_id",
            "sub",
        ] {
            if let Some(val) = self.metadata.get(key)
                && !val.trim().is_empty()
            {
                return Some(val.clone());
            }
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthStatus {
    pub provider_label: String,
    pub flow: OAuthFlowKind,
    #[serde(default = "default_oauth_kind")]
    pub auth_kind: String,
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub granted_scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<AuthFieldDecl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help_url: Option<String>,
    #[serde(default)]
    pub multi_account: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<AuthProfileView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<PluginAccountSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthStartResult {
    pub flow_id: String,
    pub flow: OAuthFlowKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorize_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_uri_complete: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    pub expires_in: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthFlowStatusKind {
    Pending,
    Completed,
    Failed,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthFlowStatusView {
    pub flow_id: String,
    pub owner: OAuthOwner,
    pub status: OAuthFlowStatusKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qr_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Externally verified identity reported by the plugin (never a credential).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_identity: Option<String>,
}

/// Who initiated a login flow and what must still hold when it completes.
#[derive(Debug, Clone, Default)]
pub struct FlowBinding {
    pub initiating_device: Option<String>,
    pub expected_account: Option<String>,
    pub expected_revision: Option<u64>,
}

/// Identity a plugin reports as verified in a credential record. Plugins that
/// cannot prove an external identity return `None` and can only create a new
/// independent account.
pub(crate) fn verified_identity_for(plugin_id: &str, record: &OAuthTokenRecord) -> Option<String> {
    let key = match plugin_id {
        "mail" | "channels" => "email",
        "qq" => "uin",
        "xuexitong" => "uid",
        _ => return None,
    };
    let raw = record.metadata.get(key)?.trim();
    if raw.is_empty() {
        return None;
    }
    Some(if plugin_id == "mail" {
        raw.to_lowercase()
    } else {
        raw.to_string()
    })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct OAuthTokensFile {
    #[serde(default)]
    tokens: BTreeMap<String, OAuthTokenRecord>,
}

#[derive(Debug, Clone)]
struct PendingFlow {
    initiating_device: Option<String>,
    expected_account: Option<String>,
    expected_revision: Option<u64>,
    verified_identity: Option<String>,
    flow_id: String,
    owner: OAuthOwner,
    spec: OAuthSpec,
    creds: OAuthResolvedCredentials,
    state: Option<String>,
    code_verifier: Option<String>,
    redirect_uri: Option<String>,
    created_at: Instant,
    ttl: Duration,
    status: OAuthFlowStatusKind,
    error: Option<String>,
    qr_url: Option<String>,
    stage: Option<String>,
    message: Option<String>,
}

enum QrOutcome {
    Done(OAuthTokenRecord),
    Cancelled,
    Expired,
    Error(String),
}

#[derive(Clone)]
pub struct OAuthManager {
    chatgpt_login: Arc<RwLock<Option<chatgpt::Login>>>,
    tokens_file: PathBuf,
    tokens: Arc<RwLock<OAuthTokensFile>>,
    flows: Arc<RwLock<HashMap<String, PendingFlow>>>,
    state_to_flow: Arc<RwLock<HashMap<String, String>>>,
    refresh_locks: Arc<RwLock<HashMap<String, Arc<AsyncMutex<()>>>>>,
    qr_cancels: Arc<RwLock<HashMap<String, oneshot::Sender<()>>>>,
    http: reqwest::Client,
}

impl OAuthManager {
    pub fn new(data_root: &Path) -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self::with_client(data_root, http)
    }

    fn with_client(data_root: &Path, http: reqwest::Client) -> Self {
        let tokens_file = data_root.join("oauth_tokens.json");
        let initial = load_tokens_file(&tokens_file);
        Self {
            chatgpt_login: Default::default(),
            tokens_file,
            tokens: Arc::new(RwLock::new(initial)),
            flows: Arc::new(RwLock::new(HashMap::new())),
            state_to_flow: Arc::new(RwLock::new(HashMap::new())),
            refresh_locks: Arc::new(RwLock::new(HashMap::new())),
            qr_cancels: Arc::new(RwLock::new(HashMap::new())),
            http,
        }
    }

    pub fn get_token(&self, owner: &OAuthOwner) -> Option<OAuthTokenRecord> {
        let key = owner.storage_key();
        self.tokens
            .read()
            .ok()
            .and_then(|g| g.tokens.get(&key).cloned())
    }

    pub fn status(&self, owner: &OAuthOwner, spec: &OAuthSpec) -> OAuthStatus {
        let flow = if spec.is_credentials() {
            OAuthFlowKind::Credentials
        } else {
            spec.flow
        };
        let fields = if spec.is_credentials() || flow == OAuthFlowKind::Qr {
            spec.fields.clone()
        } else {
            Vec::new()
        };
        let profiles = spec.profile_views();
        if spec.multi_account
            && let Some(pid) = owner.plugin_id()
        {
            let accounts = self.list_plugin_accounts(pid);
            let connected = !accounts.is_empty();
            let account_hint = accounts
                .iter()
                .find(|a| a.is_default)
                .or_else(|| accounts.first())
                .and_then(|a| a.account_hint.clone().or_else(|| Some(a.account_id.clone())));
            return OAuthStatus {
                provider_label: spec.provider_label.clone(),
                flow,
                auth_kind: spec.kind.clone(),
                connected,
                account_hint,
                expires_at: None,
                granted_scopes: Vec::new(),
                fields,
                help_url: spec.help_url.clone(),
                multi_account: true,
                profiles,
                accounts,
            };
        }
        match self.get_token(owner) {
            Some(tok) => OAuthStatus {
                provider_label: spec.provider_label.clone(),
                flow,
                auth_kind: spec.kind.clone(),
                connected: true,
                account_hint: tok.account_hint(),
                expires_at: tok.expires_at,
                granted_scopes: tok.granted_scopes,
                fields,
                help_url: spec.help_url.clone(),
                multi_account: spec.multi_account,
                profiles,
                accounts: Vec::new(),
            },
            None => OAuthStatus {
                provider_label: spec.provider_label.clone(),
                flow,
                auth_kind: spec.kind.clone(),
                connected: false,
                account_hint: None,
                expires_at: None,
                granted_scopes: Vec::new(),
                fields,
                help_url: spec.help_url.clone(),
                multi_account: spec.multi_account,
                profiles,
                accounts: Vec::new(),
            },
        }
    }

    pub fn list_plugin_accounts(&self, plugin_id: &str) -> Vec<PluginAccountSummary> {
        let prefix = format!("plugin:{plugin_id}:account:");
        let Ok(guard) = self.tokens.read() else {
            return Vec::new();
        };
        let mut out: Vec<PluginAccountSummary> = guard
            .tokens
            .iter()
            .filter_map(|(k, rec)| {
                let account_id = k.strip_prefix(&prefix)?;
                Some(PluginAccountSummary {
                    account_id: account_id.to_string(),
                    profile_id: rec.profile_id.clone(),
                    connected: true,
                    is_default: rec.is_default,
                    account_hint: rec.account_hint(),
                    expires_at: rec.expires_at,
                    metadata: rec.metadata.clone(),
                })
            })
            .collect();
        out.sort_by(|a, b| {
            b.is_default
                .cmp(&a.is_default)
                .then_with(|| a.account_id.cmp(&b.account_id))
        });
        out
    }

    pub fn set_default_plugin_account(
        &self,
        plugin_id: &str,
        account_id: &str,
    ) -> Result<(), String> {
        let target_key = OAuthOwner::PluginAccount {
            plugin_id: plugin_id.to_string(),
            account_id: account_id.to_string(),
        }
        .storage_key();
        let prefix = format!("plugin:{plugin_id}:account:");
        let mut guard = self
            .tokens
            .write()
            .map_err(|_| "oauth token store lock poisoned".to_string())?;
        if !guard.tokens.contains_key(&target_key) {
            return Err(format!("account `{account_id}` not found for plugin `{plugin_id}`"));
        }
        for (k, rec) in guard.tokens.iter_mut() {
            if k.starts_with(&prefix) {
                rec.is_default = k == &target_key;
            }
        }
        save_tokens_file(&self.tokens_file, &guard)
    }

    pub fn disconnect(&self, owner: &OAuthOwner) -> Result<(), String> {
        let key = owner.storage_key();
        let mut guard = self
            .tokens
            .write()
            .map_err(|_| "oauth token store lock poisoned".to_string())?;
        let removed = guard.tokens.remove(&key);
        if let OAuthOwner::PluginAccount { plugin_id, .. } = owner
            && removed.as_ref().is_some_and(|r| r.is_default)
        {
            let prefix = format!("plugin:{plugin_id}:account:");
            if let Some((_, first)) = guard
                .tokens
                .iter_mut()
                .find(|(k, _)| k.starts_with(&prefix))
            {
                first.is_default = true;
            }
        }
        save_tokens_file(&self.tokens_file, &guard)
    }

    /// Refreshes any expiring OAuth accounts for `plugin_id` and atomically writes
    /// a `0600` runtime snapshot file at `data_root/runtime_auth/{plugin_id}_accounts.json`.
    pub async fn sync_plugin_accounts_snapshot(
        &self,
        plugin_id: &str,
        spec: &OAuthSpec,
        settings: &Value,
    ) -> Result<PathBuf, String> {
        let prefix = format!("plugin:{plugin_id}:account:");
        let account_ids: Vec<(String, Option<String>)> = {
            let guard = self
                .tokens
                .read()
                .map_err(|_| "oauth token store lock poisoned".to_string())?;
            guard
                .tokens
                .iter()
                .filter_map(|(k, rec)| {
                    let aid = k.strip_prefix(&prefix)?;
                    Some((aid.to_string(), rec.profile_id.clone()))
                })
                .collect()
        };

        for (aid, prof_id) in &account_ids {
            if let Ok(resolved) = spec.resolve_profile(prof_id.as_deref())
                && !resolved.is_credentials()
            {
                let owner = OAuthOwner::PluginAccount {
                    plugin_id: plugin_id.to_string(),
                    account_id: aid.clone(),
                };
                let client_id = resolved
                    .client_id_field
                    .as_deref()
                    .and_then(|k| settings.get(k).and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .or_else(|| resolved.client_id.clone())
                    .unwrap_or_default();
                let client_secret = resolved
                    .client_secret_field
                    .as_deref()
                    .and_then(|k| settings.get(k).and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let mut creds = OAuthResolvedCredentials {
                    client_id,
                    client_secret,
                };
                // A dynamically registered client ID belongs to this account's refresh token.
                if resolved.registration_url.is_some()
                    && let Some(token) = self.get_token(&owner)
                    && let Some(id) = token.metadata.get("oauth_client_id")
                {
                    creds.client_id = id.clone();
                }
                let _ = self.ensure_fresh_token(&owner, &resolved, &creds).await;
            }
        }

        let accounts_json: Vec<Value> = {
            let guard = self
                .tokens
                .read()
                .map_err(|_| "oauth token store lock poisoned".to_string())?;
            let mut items: Vec<(bool, String, Value)> = guard
                .tokens
                .iter()
                .filter_map(|(k, rec)| {
                    let aid = k.strip_prefix(&prefix)?;
                    let val = serde_json::json!({
                        "account_id": aid,
                        "profile_id": rec.profile_id,
                        "is_default": rec.is_default,
                        "account_hint": rec.account_hint(),
                        "access_token": rec.access_token,
                        "token_type": rec.token_type,
                        "expires_at": rec.expires_at,
                        "granted_scopes": rec.granted_scopes,
                        "metadata": rec.metadata,
                        "secrets": rec.secrets,
                    });
                    Some((rec.is_default, aid.to_string(), val))
                })
                .collect();
            items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            items.into_iter().map(|(_, _, v)| v).collect()
        };

        let snapshot_dir = self
            .tokens_file
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("runtime_auth");
        fs::create_dir_all(&snapshot_dir)
            .map_err(|e| format!("failed to create runtime_auth dir: {e}"))?;
        let target = snapshot_dir.join(format!("{plugin_id}_accounts.json"));
        let tmp = snapshot_dir.join(format!(
            ".{plugin_id}_accounts.{}.tmp",
            Uuid::new_v4().simple()
        ));
        let payload = serde_json::json!({
            "plugin_id": plugin_id,
            "accounts": accounts_json,
        });
        let bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|e| format!("failed to serialize accounts snapshot: {e}"))?;
        fs::write(&tmp, &bytes).map_err(|e| format!("failed to write accounts snapshot: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, &target)
            .map_err(|e| format!("failed to replace accounts snapshot: {e}"))?;
        Ok(target)
    }

    /// Cancel pending login flows for an account that is being removed.
    pub(crate) fn cancel_pending_plugin_flows(&self, plugin_id: &str, account_id: Option<&str>) {
        let ids: Vec<String> = self
            .flows
            .read()
            .ok()
            .map(|flows| {
                flows
                    .values()
                    .filter(|flow| {
                        flow.status == OAuthFlowStatusKind::Pending
                            && flow.owner.plugin_id() == Some(plugin_id)
                            && account_id.is_none_or(|alias| {
                                matches!(
                                    &flow.owner,
                                    OAuthOwner::PluginAccount { account_id, .. } if account_id == alias
                                ) || matches!(&flow.owner, OAuthOwner::Plugin(_))
                            })
                    })
                    .map(|flow| flow.flow_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        for id in ids {
            self.cancel_flow_internal(&id, "Account removed".into());
        }
    }

    pub(crate) fn flow_expected_revision(&self, flow_id: &str) -> Option<u64> {
        self.flows
            .read()
            .ok()?
            .get(flow_id)
            .and_then(|flow| flow.expected_revision)
    }

    pub(crate) fn plugin_flow_on_device(&self, flow_id: &str, device: &str) -> bool {
        self.flows.read().is_ok_and(|flows| flows.get(flow_id).is_some_and(|flow| {
            flow.owner.plugin_id().is_some() && flow.initiating_device.as_deref() == Some(device)
        }))
    }

    /// Revision stored by the plugin manager on disk. A never-persisted plugin
    /// starts at revision 0; a missing or corrupt file fails closed.
    fn current_plugin_revision(&self, plugin_id: &str) -> Option<u64> {
        let root = self.tokens_file.parent()?;
        let raw = match fs::read_to_string(root.join("plugins.json")) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Some(0),
            Err(_) => return None,
        };
        let value: Value = serde_json::from_str(&raw).ok()?;
        let plugins = value.get("plugins")?;
        Some(
            plugins
                .get(plugin_id)
                .and_then(|plugin| plugin.get("revision"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
        )
    }

    /// Identity a plugin reported as verified for this credential record.
    fn verified_identity(owner: &OAuthOwner, record: &OAuthTokenRecord) -> Option<String> {
        owner
            .plugin_id()
            .and_then(|plugin| verified_identity_for(plugin, record))
    }

    /// Re-check the flow's expected account and plugin revision immediately
    /// before a token is stored. A mismatch leaves the previous connection
    /// untouched and fails the flow.
    fn validate_flow_commit(&self, flow_id: &str, record: &OAuthTokenRecord) -> Result<(), String> {
        let flow = {
            let flows = self
                .flows
                .read()
                .map_err(|_| "oauth flows lock poisoned".to_string())?;
            flows
                .get(flow_id)
                .cloned()
                .ok_or_else(|| "OAuth flow not found".to_string())?
        };
        if flow.status != OAuthFlowStatusKind::Pending {
            return Err("OAuth flow is no longer pending".to_string());
        }
        if let Some(expected) = flow.expected_revision {
            let unchanged = flow
                .owner
                .plugin_id()
                .is_some_and(|plugin| self.current_plugin_revision(plugin) == Some(expected));
            if !unchanged {
                return Err("Plugin configuration changed; restart login in Plugin Center".into());
            }
        }
        let identity = Self::verified_identity(&flow.owner, record);
        if let Some(expected) = flow.expected_account.as_deref() {
            let Some(actual) = identity.as_deref() else {
                return Err("The plugin did not verify the account; nothing was changed".into());
            };
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(format!(
                    "Signed in as {actual}, expected {expected}; nothing was changed"
                ));
            }
        }
        if let Some(identity) = identity
            && let Ok(mut flows) = self.flows.write()
            && let Some(flow) = flows.get_mut(flow_id)
        {
            flow.verified_identity = Some(identity);
        }
        Ok(())
    }

    pub fn flow_status(&self, flow_id: &str) -> Option<OAuthFlowStatusView> {
        let mut guard = self.flows.write().ok()?;
        let flow = guard.get_mut(flow_id)?;
        if flow.status == OAuthFlowStatusKind::Pending && flow.created_at.elapsed() >= flow.ttl {
            flow.status = OAuthFlowStatusKind::Expired;
        }
        Some(OAuthFlowStatusView {
            flow_id: flow.flow_id.clone(),
            owner: flow.owner.clone(),
            status: flow.status.clone(),
            error: flow.error.clone(),
            qr_url: flow.qr_url.clone(),
            stage: flow.stage.clone(),
            message: flow.message.clone(),
            verified_identity: flow.verified_identity.clone(),
        })
    }

    /// Starts either an Authorization Code (PKCE) or Device Code OAuth flow.
    pub async fn start_flow(
        &self,
        owner: OAuthOwner,
        spec: OAuthSpec,
        creds: OAuthResolvedCredentials,
        scopes: Vec<String>,
        default_redirect_uri: String,
    ) -> Result<OAuthStartResult, String> {
        self.start_flow_with_binding(
            owner,
            spec,
            creds,
            scopes,
            default_redirect_uri,
            FlowBinding::default(),
        )
        .await
    }

    /// Starts a flow whose completion is bound to an initiating device, an
    /// expected external account and the plugin revision it was based on.
    pub async fn start_flow_with_binding(
        &self,
        owner: OAuthOwner,
        spec: OAuthSpec,
        mut creds: OAuthResolvedCredentials,
        scopes: Vec<String>,
        default_redirect_uri: String,
        binding: FlowBinding,
    ) -> Result<OAuthStartResult, String> {
        if spec.is_credentials() {
            return Err("Credentials auth does not use OAuth flow start".to_string());
        }
        if spec
            .token_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            return Err("OAuth2 spec missing token_url".to_string());
        }
        if creds.client_id.trim().is_empty() {
            let endpoint = spec.registration_url.as_deref()
                .ok_or("OAuth client_id is not configured")?;
            let url = reqwest::Url::parse(endpoint).map_err(|_| "Invalid OAuth registration URL")?;
            let token = reqwest::Url::parse(spec.token_url.as_deref().unwrap_or_default())
                .map_err(|_| "Invalid OAuth token URL")?;
            if url.scheme() != "https" || url.origin() != token.origin() || !spec.pkce {
                return Err("Public OAuth registration requires HTTPS, same origin and PKCE".into());
            }
            let redirect = spec.redirect_uri_override.as_deref()
                .filter(|s| !s.trim().is_empty()).unwrap_or(&default_redirect_uri);
            let registration = serde_json::json!({
                "client_name": "Animus",
                "client_uri": "https://github.com/yyywaa/Animus",
                "redirect_uris": [redirect],
                "token_endpoint_auth_method": "none",
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "scope": scopes.join(" ")
            });
            let response = self.http.post(url).json(&registration).send().await
                .map_err(|e| format!("OAuth registration failed: {e}"))?;
            if !response.status().is_success() {
                return Err(format!("{} rejected Animus registration ({}). Configure a client ID or use IMAP.",
                    spec.provider_label, response.status()));
            }
            let info: Value = response.json().await.map_err(|_| "Invalid OAuth registration response")?;
            creds.client_id = info["client_id"].as_str().filter(|s| !s.is_empty())
                .ok_or("Missing OAuth client ID in registration response")?.to_string();
        }

        self.prune_expired_flows();

        match spec.flow {
            OAuthFlowKind::AuthorizationCode => {
                let auth_base = spec
                    .authorize_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "OAuth spec missing `authorize_url`".to_string())?;
                let redirect_uri = spec
                    .redirect_uri_override
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(default_redirect_uri);
                let state = random_urlsafe_token(32)?;
                let (code_verifier, code_challenge) = if spec.pkce {
                    let v = random_urlsafe_token(48)?;
                    let c = pkce_s256_challenge(&v);
                    (Some(v), Some(c))
                } else {
                    (None, None)
                };

                let mut params: Vec<(String, String)> = vec![
                    ("response_type".into(), "code".into()),
                    ("client_id".into(), creds.client_id.clone()),
                    ("redirect_uri".into(), redirect_uri.clone()),
                    ("state".into(), state.clone()),
                ];
                if !scopes.is_empty() {
                    params.push(("scope".into(), scopes.join(" ")));
                }
                if let Some(challenge) = &code_challenge {
                    params.push(("code_challenge".into(), challenge.clone()));
                    params.push(("code_challenge_method".into(), "S256".into()));
                }
                for (k, v) in &spec.extra_auth_params {
                    params.push((k.clone(), v.clone()));
                }
                let authorize_url = append_query_params(auth_base, &params);
                let flow_id = Uuid::new_v4().to_string();

                let pending = PendingFlow {
                    initiating_device: binding.initiating_device.clone(),
                    expected_account: binding.expected_account.clone(),
                    expected_revision: binding.expected_revision,
                    verified_identity: None,
                    flow_id: flow_id.clone(),
                    owner,
                    spec,
                    creds,
                    state: Some(state.clone()),
                    code_verifier,
                    redirect_uri: Some(redirect_uri),
                    created_at: Instant::now(),
                    ttl: DEFAULT_FLOW_TTL,
                    status: OAuthFlowStatusKind::Pending,
                    error: None,
                    qr_url: None,
                    stage: None,
                    message: None,
                };
                if let Ok(mut flows) = self.flows.write() {
                    flows.insert(flow_id.clone(), pending);
                }
                if let Ok(mut map) = self.state_to_flow.write() {
                    map.insert(state, flow_id.clone());
                }

                Ok(OAuthStartResult {
                    flow_id,
                    flow: OAuthFlowKind::AuthorizationCode,
                    authorize_url: Some(authorize_url),
                    verification_uri: None,
                    verification_uri_complete: None,
                    user_code: None,
                    expires_in: DEFAULT_FLOW_TTL.as_secs(),
                    interval: None,
                })
            }
            OAuthFlowKind::DeviceCode => {
                let device_url = spec
                    .device_authorization_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "OAuth spec missing `device_authorization_url`".to_string())?;

                let mut form: Vec<(String, String)> =
                    vec![("client_id".into(), creds.client_id.clone())];
                if !scopes.is_empty() {
                    form.push(("scope".into(), scopes.join(" ")));
                }
                for (k, v) in &spec.extra_auth_params {
                    form.push((k.clone(), v.clone()));
                }

                let mut req = self.http.post(device_url);
                for (k, v) in &spec.extra_headers {
                    req = req.header(k, v);
                }
                req = req.header("Accept", "application/json");
                let resp = match spec.token_request_format {
                    TokenRequestFormat::Form => req
                        .header("Content-Type", "application/x-www-form-urlencoded")
                        .body(encode_form_body(&form))
                        .send()
                        .await,
                    TokenRequestFormat::Json => {
                        let map: BTreeMap<String, String> = form.into_iter().collect();
                        req.json(&map).send().await
                    }
                }
                .map_err(|e| format!("device authorization request failed: {e}"))?;

                if !resp.status().is_success() {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    return Err(format!("device authorization rejected ({status}): {body}"));
                }
                let body: Value = resp
                    .json()
                    .await
                    .map_err(|e| format!("invalid device authorization JSON: {e}"))?;
                let device_code = body["device_code"]
                    .as_str()
                    .ok_or_else(|| "device authorization response missing `device_code`".to_string())?
                    .to_string();
                let user_code = body["user_code"]
                    .as_str()
                    .ok_or_else(|| "device authorization response missing `user_code`".to_string())?
                    .to_string();
                let verification_uri = body["verification_uri"]
                    .as_str()
                    .or_else(|| body["verification_url"].as_str())
                    .ok_or_else(|| {
                        "device authorization response missing `verification_uri`".to_string()
                    })?
                    .to_string();
                let verification_uri_complete = body["verification_uri_complete"]
                    .as_str()
                    .map(ToString::to_string);
                let expires_in = body["expires_in"].as_u64().unwrap_or(600).clamp(30, 1800);
                let interval = body["interval"].as_u64().unwrap_or(5).clamp(1, 30);

                let flow_id = Uuid::new_v4().to_string();
                let pending = PendingFlow {
                    initiating_device: binding.initiating_device.clone(),
                    expected_account: binding.expected_account.clone(),
                    expected_revision: binding.expected_revision,
                    verified_identity: None,
                    flow_id: flow_id.clone(),
                    owner: owner.clone(),
                    spec: spec.clone(),
                    creds: creds.clone(),
                    state: None,
                    code_verifier: None,
                    redirect_uri: None,
                    created_at: Instant::now(),
                    ttl: Duration::from_secs(expires_in),
                    status: OAuthFlowStatusKind::Pending,
                    error: None,
                    qr_url: None,
                    stage: None,
                    message: None,
                };
                if let Ok(mut flows) = self.flows.write() {
                    flows.insert(flow_id.clone(), pending);
                }

                // Spawn background poller for RFC 8628 device flow.
                let mgr = self.clone();
                let fid = flow_id.clone();
                tokio::spawn(async move {
                    mgr.poll_device_flow(fid, owner, spec, creds, device_code, interval, expires_in)
                        .await;
                });

                Ok(OAuthStartResult {
                    flow_id,
                    flow: OAuthFlowKind::DeviceCode,
                    authorize_url: verification_uri_complete.clone(),
                    verification_uri: Some(verification_uri),
                    verification_uri_complete,
                    user_code: Some(user_code),
                    expires_in,
                    interval: Some(interval),
                })
            }
            OAuthFlowKind::Credentials => {
                Err("Credentials auth does not use OAuth flow start".to_string())
            }
            OAuthFlowKind::Qr => {
                Err("QR auth uses start_qr_flow".to_string())
            }
        }
    }

    pub async fn start_qr_flow(
        &self,
        owner: OAuthOwner,
        spec: OAuthSpec,
        fields: BTreeMap<String, String>,
        plugin_dir: PathBuf,
        data_dir: PathBuf,
        settings: Value,
    ) -> Result<OAuthStartResult, String> {
        self.start_qr_flow_with_binding(
            owner,
            spec,
            fields,
            plugin_dir,
            data_dir,
            settings,
            FlowBinding::default(),
        )
        .await
    }

    pub async fn start_qr_flow_with_binding(
        &self,
        owner: OAuthOwner,
        spec: OAuthSpec,
        fields: BTreeMap<String, String>,
        plugin_dir: PathBuf,
        data_dir: PathBuf,
        settings: Value,
        binding: FlowBinding,
    ) -> Result<OAuthStartResult, String> {
        self.start_qr_flow_with_ttl(
            owner,
            spec,
            fields,
            plugin_dir,
            data_dir,
            settings,
            QR_FLOW_TTL,
            binding,
        )
        .await
    }

    async fn start_qr_flow_with_ttl(
        &self,
        owner: OAuthOwner,
        spec: OAuthSpec,
        provided_fields: BTreeMap<String, String>,
        plugin_dir: PathBuf,
        data_dir: PathBuf,
        settings: Value,
        ttl: Duration,
        binding: FlowBinding,
    ) -> Result<OAuthStartResult, String> {
        if spec.flow != OAuthFlowKind::Qr {
            return Err("QR auth requires flow `qr`".to_string());
        }
        if spec.login_command.is_empty() || spec.login_command[0].trim().is_empty() {
            return Err("QR auth spec missing `login_command`".to_string());
        }
        let existing = self.get_token(&owner);
        let fields = qr::resolve_qr_fields(&spec, &provided_fields, existing.as_ref())?;
        let settings = if settings.is_null() {
            serde_json::json!({})
        } else {
            settings
        };

        let previous: Vec<String> = self
            .flows
            .read()
            .ok()
            .map(|flows| {
                flows
                    .values()
                    .filter(|flow| {
                        flow.owner == owner
                            && flow.status == OAuthFlowStatusKind::Pending
                            && flow.spec.flow == OAuthFlowKind::Qr
                    })
                    .map(|flow| flow.flow_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        for flow_id in &previous {
            self.cancel_flow_internal(flow_id, "Superseded by a new login");
        }
        if !previous.is_empty() {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let still_stopping = self
                    .qr_cancels
                    .read()
                    .ok()
                    .map(|cancels| previous.iter().any(|id| cancels.contains_key(id)))
                    .unwrap_or(false);
                if !still_stopping {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err("Previous QQ login is still stopping".to_string());
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        let flow_id = Uuid::new_v4().to_string();
        let (cancel_tx, cancel_rx) = oneshot::channel();
        {
            let mut flows = self
                .flows
                .write()
                .map_err(|_| "oauth flows lock poisoned".to_string())?;
            flows.insert(
                flow_id.clone(),
                PendingFlow {
                    initiating_device: binding.initiating_device.clone(),
                    expected_account: binding.expected_account.clone(),
                    expected_revision: binding.expected_revision,
                    verified_identity: None,
                    flow_id: flow_id.clone(),
                    owner: owner.clone(),
                    spec: spec.clone(),
                    creds: OAuthResolvedCredentials::default(),
                    state: None,
                    code_verifier: None,
                    redirect_uri: None,
                    created_at: Instant::now(),
                    ttl,
                    status: OAuthFlowStatusKind::Pending,
                    error: None,
                    qr_url: None,
                    stage: None,
                    message: None,
                },
            );
        }
        if let Ok(mut cancels) = self.qr_cancels.write() {
            cancels.insert(flow_id.clone(), cancel_tx);
        }
        let mgr = self.clone();
        let fid = flow_id.clone();
        tokio::spawn(async move {
            mgr.run_qr_flow(
                fid, owner, spec, fields, plugin_dir, data_dir, settings, cancel_rx, ttl,
            )
            .await;
        });
        Ok(OAuthStartResult {
            flow_id,
            flow: OAuthFlowKind::Qr,
            authorize_url: None,
            verification_uri: None,
            verification_uri_complete: None,
            user_code: None,
            expires_in: ttl.as_secs(),
            interval: None,
        })
    }

    pub fn cancel_flow(&self, flow_id: &str) -> Result<(), String> {
        let status = self
            .flows
            .read()
            .ok()
            .and_then(|flows| flows.get(flow_id).map(|flow| flow.status.clone()));
        let Some(status) = status else {
            return Err("OAuth flow not found".to_string());
        };
        if status != OAuthFlowStatusKind::Pending {
            return Ok(());
        }
        self.cancel_flow_internal(flow_id, "Login cancelled");
        Ok(())
    }

    pub async fn run_logout_command(
        &self,
        plugin_dir: &Path,
        data_dir: &Path,
        command: &[String],
        settings: &Value,
    ) -> Result<(), String> {
        if command.is_empty() || command[0].trim().is_empty() {
            return Ok(());
        }
        let mut cmd = TokioCommand::new(&command[0]);
        cmd.args(&command[1..])
            .current_dir(plugin_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        apply_plugin_command_env(&mut cmd, data_dir);
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd
            .spawn()
            .map_err(|_| "Failed to start QQ logout cleanup".to_string())?;
        let Some(mut stdin) = child.stdin.take() else {
            terminate_process_tree(&mut child).await;
            return Err("QQ logout cleanup missing stdin".to_string());
        };
        let payload = serde_json::to_vec(&serde_json::json!({"settings": settings}))
            .map_err(|_| "Failed to encode QQ logout cleanup".to_string())?;
        if stdin.write_all(&payload).await.is_err() || stdin.write_all(b"\n").await.is_err() {
            drop(stdin);
            terminate_process_tree(&mut child).await;
            return Err("Failed to send QQ logout cleanup".to_string());
        }
        drop(stdin);
        let stdout_task = child.stdout.take().map(|stdout| {
            tokio::spawn(async move {
                let _ = drain_capped(stdout, 64 * 1024).await;
            })
        });
        let stderr_task = child.stderr.take().map(|stderr| {
            tokio::spawn(async move {
                let _ = drain_capped(stderr, 64 * 1024).await;
            })
        });
        let wait = tokio::time::timeout(Duration::from_secs(15), child.wait()).await;
        let result = match wait {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(_) => Err("QQ logout cleanup failed".to_string()),
            Err(_) => {
                terminate_process_tree(&mut child).await;
                Err("QQ logout cleanup timed out".to_string())
            }
        };
        if let Some(task) = stdout_task {
            task.abort();
        }
        if let Some(task) = stderr_task {
            task.abort();
        }
        result
    }

    fn cancel_flow_internal(&self, flow_id: &str, reason: &str) {
        if let Ok(mut flows) = self.flows.write()
            && let Some(flow) = flows.get_mut(flow_id)
            && flow.status == OAuthFlowStatusKind::Pending
        {
            flow.status = OAuthFlowStatusKind::Failed;
            flow.error = Some(reason.to_string());
        }
        if let Ok(mut cancels) = self.qr_cancels.write()
            && let Some(tx) = cancels.remove(flow_id)
        {
            let _ = tx.send(());
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_qr_flow(
        &self,
        flow_id: String,
        owner: OAuthOwner,
        spec: OAuthSpec,
        fields: BTreeMap<String, String>,
        plugin_dir: PathBuf,
        data_dir: PathBuf,
        settings: Value,
        cancel_rx: oneshot::Receiver<()>,
        ttl: Duration,
    ) {
        let outcome = self
            .drive_qr_command(
                &flow_id,
                &spec,
                &fields,
                &plugin_dir,
                &data_dir,
                &settings,
                cancel_rx,
                ttl,
            )
            .await;
        match outcome {
            QrOutcome::Done(record) => match self.validate_flow_commit(&flow_id, &record) {
                Ok(()) => match self.store_token(&owner, record) {
                    Ok(()) => self.mark_flow_completed(&flow_id),
                    Err(err) => self.fail_flow_if_pending(&flow_id, err),
                },
                Err(err) => self.fail_flow_if_pending(&flow_id, err),
            },
            QrOutcome::Cancelled => {
                self.fail_flow_if_pending(&flow_id, "Login cancelled".to_string())
            }
            QrOutcome::Expired => self.expire_flow_if_pending(&flow_id),
            QrOutcome::Error(err) => self.fail_flow_if_pending(&flow_id, err),
        }
        if let Ok(mut cancels) = self.qr_cancels.write() {
            cancels.remove(&flow_id);
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn drive_qr_command(
        &self,
        flow_id: &str,
        spec: &OAuthSpec,
        fields: &BTreeMap<String, String>,
        plugin_dir: &Path,
        data_dir: &Path,
        settings: &Value,
        mut cancel_rx: oneshot::Receiver<()>,
        ttl: Duration,
    ) -> QrOutcome {
        let mut cmd = TokioCommand::new(&spec.login_command[0]);
        cmd.args(&spec.login_command[1..])
            .current_dir(plugin_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        apply_plugin_command_env(&mut cmd, data_dir);
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(_) => return QrOutcome::Error("Failed to start QQ login command".to_string()),
        };
        let (Some(mut stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            terminate_process_tree(&mut child).await;
            return QrOutcome::Error("QQ login command missing pipes".to_string());
        };
        let payload = match serde_json::to_vec(
            &serde_json::json!({ "fields": fields, "settings": settings }),
        ) {
            Ok(payload) => payload,
            Err(_) => {
                terminate_process_tree(&mut child).await;
                return QrOutcome::Error("Failed to encode QQ login request".to_string());
            }
        };
        if stdin.write_all(&payload).await.is_err() || stdin.write_all(b"\n").await.is_err() {
            drop(stdin);
            terminate_process_tree(&mut child).await;
            return QrOutcome::Error("Failed to send QQ login request".to_string());
        }
        let stderr_task = tokio::spawn(async move {
            let _ = drain_capped(stderr, 64 * 1024).await;
        });
        let mut stdout = BufReader::new(stdout);
        let deadline = tokio::time::Instant::now() + ttl;
        let outcome = loop {
            tokio::select! {
                _ = &mut cancel_rx => break QrOutcome::Cancelled,
                _ = tokio::time::sleep_until(deadline) => break QrOutcome::Expired,
                line = read_qr_line_limited(&mut stdout, QR_EVENT_MAX_LINE_BYTES) => {
                    let event = match line {
                        Ok(Some(line)) => qr::parse_qr_event(&line),
                        Ok(None) => {
                            break QrOutcome::Error(
                                "QQ login command exited before login completed".to_string(),
                            );
                        }
                        Err(_) => break QrOutcome::Error("Invalid QQ login output".to_string()),
                    };
                    match event {
                        Ok(Some(qr::QrEvent::Stage { stage, message })) => {
                            if let Ok(mut flows) = self.flows.write()
                                && let Some(flow) = flows.get_mut(flow_id)
                            {
                                flow.stage = Some(stage);
                                if message.is_some() {
                                    flow.message = message;
                                }
                            }
                        }
                        Ok(Some(qr::QrEvent::Qr { url, .. })) => {
                            if let Ok(mut flows) = self.flows.write()
                                && let Some(flow) = flows.get_mut(flow_id)
                            {
                                flow.qr_url = Some(url);
                            }
                        }
                        Ok(Some(qr::QrEvent::Error { error })) => {
                            let safe = truncate_error(redact_credentials(&error, fields));
                            break QrOutcome::Error(safe);
                        }
                        Ok(Some(event @ qr::QrEvent::Done { .. })) => {
                            break match qr::token_record_from_done(spec, event) {
                                Ok(record) => QrOutcome::Done(record),
                                Err(err) => QrOutcome::Error(err),
                            };
                        }
                        Ok(None) => continue,
                        Err(_) => {
                            break QrOutcome::Error("Invalid QQ login output".to_string());
                        }
                    }
                }
            }
        };
        drop(stdin);
        match tokio::time::timeout(QR_COMMAND_STOP_GRACE, child.wait()).await {
            Ok(_) => {}
            Err(_) => terminate_process_tree(&mut child).await,
        }
        stderr_task.abort();
        outcome
    }

    fn fail_flow_if_pending(&self, flow_id: &str, err: String) {
        if let Ok(mut flows) = self.flows.write()
            && let Some(flow) = flows.get_mut(flow_id)
            && flow.status == OAuthFlowStatusKind::Pending
        {
            flow.status = OAuthFlowStatusKind::Failed;
            flow.error = Some(truncate_error(err));
        }
    }

    fn expire_flow_if_pending(&self, flow_id: &str) {
        if let Ok(mut flows) = self.flows.write()
            && let Some(flow) = flows.get_mut(flow_id)
            && flow.status == OAuthFlowStatusKind::Pending
        {
            flow.status = OAuthFlowStatusKind::Expired;
        }
    }

    async fn poll_device_flow(
        self,
        flow_id: String,
        owner: OAuthOwner,
        spec: OAuthSpec,
        creds: OAuthResolvedCredentials,
        device_code: String,
        mut interval_secs: u64,
        expires_in: u64,
    ) {
        let deadline = Instant::now() + Duration::from_secs(expires_in);
        while Instant::now() < deadline {
            tokio::time::sleep(Duration::from_secs(interval_secs)).await;
            let mut params: Vec<(String, String)> = vec![
                (
                    "grant_type".into(),
                    "urn:ietf:params:oauth:grant-type:device_code".into(),
                ),
                ("device_code".into(), device_code.clone()),
                ("client_id".into(), creds.client_id.clone()),
            ];
            if let Some(secret) = creds.client_secret.as_deref().filter(|s| !s.is_empty()) {
                params.push(("client_secret".into(), secret.to_string()));
            }
            for (k, v) in &spec.extra_token_params {
                params.push((k.clone(), v.clone()));
            }

            match self.request_token_raw(&spec, &params).await {
                Ok(val) => {
                    if let Some(err_code) = val.get("error").and_then(Value::as_str) {
                        match err_code {
                            "authorization_pending" => continue,
                            "slow_down" => {
                                interval_secs = (interval_secs + 5).min(30);
                                continue;
                            }
                            other => {
                                self.mark_flow_failed(&flow_id, format!("OAuth error: {other}"));
                                return;
                            }
                        }
                    }
                    match parse_token_response(&val, None) {
                        Ok(mut record) => {
                            record.profile_id = spec.profile_id.clone();
                            if let Err(e) = self.validate_flow_commit(&flow_id, &record) {
                                self.mark_flow_failed(&flow_id, e);
                            } else if let Err(e) = self.store_token(&owner, record) {
                                self.mark_flow_failed(&flow_id, e);
                            } else {
                                self.mark_flow_completed(&flow_id);
                            }
                            return;
                        }
                        Err(e) => {
                            self.mark_flow_failed(&flow_id, e);
                            return;
                        }
                    }
                }
                Err(e) => {
                    self.mark_flow_failed(&flow_id, e);
                    return;
                }
            }
        }
        if let Ok(mut flows) = self.flows.write()
            && let Some(flow) = flows.get_mut(&flow_id)
            && flow.status == OAuthFlowStatusKind::Pending
        {
            flow.status = OAuthFlowStatusKind::Expired;
        }
    }

    pub fn reject_callback(&self, state: &str) {
        if let Some(id) = self.state_to_flow.write().ok().and_then(|mut m| m.remove(state)) {
            self.mark_flow_failed(&id, "OAuth authorization denied or cancelled".into());
        }
    }

    /// Atomically consumes a one-time `state` and exchanges `code` for tokens.
    /// Returns the `OAuthOwner` on success so callers can reload plugins if needed.
    pub async fn complete_callback(&self, state: &str, code: &str) -> Result<OAuthOwner, String> {
        let state = state.trim();
        let code = code.trim();
        if state.is_empty() || code.is_empty() {
            return Err("Missing `state` or `code`".to_string());
        }
        let flow_id = {
            let mut map = self
                .state_to_flow
                .write()
                .map_err(|_| "oauth state map lock poisoned".to_string())?;
            map.remove(state)
                .ok_or_else(|| "Invalid or already used OAuth state".to_string())?
        };
        self.exchange_code_for_flow(&flow_id, code).await
    }

    /// Manual fallback for remote/headless nodes: accepts either a full pasted
    /// callback URL (`http://127.0.0.1:.../callback?code=...&state=...`) or a raw `code`.
    pub async fn complete_manual(
        &self,
        flow_id: &str,
        pasted_input: &str,
    ) -> Result<OAuthOwner, String> {
        let input = pasted_input.trim();
        if input.is_empty() {
            return Err("Callback URL or authorization code is required".to_string());
        }
        let (code, pasted_state) = extract_code_and_state(input);
        let expected_state = {
            let flows = self
                .flows
                .read()
                .map_err(|_| "oauth flows lock poisoned".to_string())?;
            let flow = flows
                .get(flow_id)
                .ok_or_else(|| "OAuth flow not found".to_string())?;
            if flow.status != OAuthFlowStatusKind::Pending {
                return Err("OAuth flow is no longer pending".to_string());
            }
            flow.state.clone()
        };
        if let (Some(got), Some(expected)) = (pasted_state.as_deref(), expected_state.as_deref())
            && got != expected
        {
            return Err("OAuth state mismatch".to_string());
        }
        // Consume state so loopback callback cannot replay it later.
        if let Some(st) = expected_state
            && let Ok(mut map) = self.state_to_flow.write()
        {
            map.remove(&st);
        }
        self.exchange_code_for_flow(flow_id, &code).await
    }

    async fn exchange_code_for_flow(&self, flow_id: &str, code: &str) -> Result<OAuthOwner, String> {
        let flow = {
            let mut flows = self
                .flows
                .write()
                .map_err(|_| "oauth flows lock poisoned".to_string())?;
            let entry = flows
                .get_mut(flow_id)
                .ok_or_else(|| "OAuth flow not found".to_string())?;
            if entry.status != OAuthFlowStatusKind::Pending {
                return Err("OAuth flow already finished".to_string());
            }
            if entry.created_at.elapsed() >= entry.ttl {
                entry.status = OAuthFlowStatusKind::Expired;
                return Err("OAuth state expired".to_string());
            }
            entry.clone()
        };

        let mut params: Vec<(String, String)> = vec![
            ("grant_type".into(), "authorization_code".into()),
            ("code".into(), code.to_string()),
            ("client_id".into(), flow.creds.client_id.clone()),
        ];
        if let Some(redirect) = &flow.redirect_uri {
            params.push(("redirect_uri".into(), redirect.clone()));
        }
        if let Some(secret) = flow.creds.client_secret.as_deref().filter(|s| !s.is_empty()) {
            params.push(("client_secret".into(), secret.to_string()));
        }
        if let Some(verifier) = &flow.code_verifier {
            params.push(("code_verifier".into(), verifier.clone()));
        }
        for (k, v) in &flow.spec.extra_token_params {
            params.push((k.clone(), v.clone()));
        }

        let res = self.request_token_raw(&flow.spec, &params).await;
        match res.and_then(|val| parse_token_response(&val, None)) {
            Ok(mut record) => {
                record.profile_id = flow.spec.profile_id.clone();
                if flow.spec.registration_url.is_some() {
                    record.metadata.insert("oauth_client_id".into(), flow.creds.client_id.clone());
                }
                if let Err(err) = self.validate_flow_commit(flow_id, &record) {
                    self.mark_flow_failed(flow_id, err.clone());
                    return Err(err);
                }
                self.store_token(&flow.owner, record)?;
                self.mark_flow_completed(flow_id);
                Ok(flow.owner)
            }
            Err(err) => {
                self.mark_flow_failed(flow_id, err.clone());
                Err(err)
            }
        }
    }

    /// Returns a fresh access token for `owner`, refreshing transparently under a
    /// per-owner single-flight async mutex when expired or within 60s of expiry.
    pub async fn ensure_fresh_token(
        &self,
        owner: &OAuthOwner,
        spec: &OAuthSpec,
        creds: &OAuthResolvedCredentials,
    ) -> Result<Option<OAuthTokenRecord>, String> {
        if spec.is_credentials() {
            return Ok(self.get_token(owner));
        }
        let Some(current) = self.get_token(owner) else {
            return Ok(None);
        };
        if !current.is_expired_within(REFRESH_SKEW_SECS) {
            return Ok(Some(current));
        }
        let Some(_) = current.refresh_token.as_deref().filter(|s| !s.is_empty()) else {
            return Ok(Some(current));
        };

        let lock = self.refresh_lock_for(owner);
        let _guard = lock.lock().await;

        // Re-check after acquiring single-flight lock: another caller may have refreshed it.
        let Some(latest) = self.get_token(owner) else {
            return Ok(None);
        };
        if !latest.is_expired_within(REFRESH_SKEW_SECS) {
            return Ok(Some(latest));
        }
        let Some(refresh_token) = latest.refresh_token.clone().filter(|s| !s.is_empty()) else {
            return Ok(Some(latest));
        };

        let mut params: Vec<(String, String)> = vec![
            ("grant_type".into(), "refresh_token".into()),
            ("refresh_token".into(), refresh_token.clone()),
            ("client_id".into(), creds.client_id.clone()),
        ];
        if let Some(secret) = creds.client_secret.as_deref().filter(|s| !s.is_empty()) {
            params.push(("client_secret".into(), secret.to_string()));
        }
        for (k, v) in &spec.extra_token_params {
            params.push((k.clone(), v.clone()));
        }

        let val = self.request_token_raw(spec, &params).await?;
        let refreshed = parse_token_response(&val, Some(&latest))?;
        // The account may have been disconnected or replaced while the
        // refresh request was in flight; never resurrect a removed token.
        let Some(still) = self.get_token(owner) else {
            return Ok(None);
        };
        if still.access_token != latest.access_token || still.refresh_token != latest.refresh_token {
            return Ok(Some(still));
        }
        self.store_token(owner, refreshed.clone())?;
        Ok(Some(refreshed))
    }

    async fn request_token_raw(
        &self,
        spec: &OAuthSpec,
        params: &[(String, String)],
    ) -> Result<Value, String> {
        let token_url = spec
            .token_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "OAuth2 spec missing token_url".to_string())?;
        let mut req = self.http.post(token_url);
        for (k, v) in &spec.extra_headers {
            req = req.header(k, v);
        }
        req = req.header("Accept", "application/json");
        let resp = match spec.token_request_format {
            TokenRequestFormat::Form => req
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(encode_form_body(params))
                .send()
                .await,
            TokenRequestFormat::Json => {
                let map: BTreeMap<String, String> = params.iter().cloned().collect();
                req.json(&map).send().await
            }
        }
        .map_err(|e| format!("OAuth token request failed: {e}"))?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("failed to read OAuth token response: {e}"))?;
        let parsed: Value = serde_json::from_str(&text)
            .map_err(|_| format!("OAuth token endpoint returned non-JSON ({status})"))?;
        if !status.is_success() {
            // For RFC 8628 device polling, 400 with `error: authorization_pending` is expected.
            if parsed.get("error").and_then(Value::as_str).is_some() {
                return Ok(parsed);
            }
            return Err(format!("OAuth token endpoint rejected request ({status})"));
        }
        Ok(parsed)
    }

    pub fn store_token(&self, owner: &OAuthOwner, mut record: OAuthTokenRecord) -> Result<(), String> {
        let key = owner.storage_key();
        let mut guard = self
            .tokens
            .write()
            .map_err(|_| "oauth token store lock poisoned".to_string())?;
        if let OAuthOwner::PluginAccount { plugin_id, .. } = owner {
            let prefix = format!("plugin:{plugin_id}:account:");
            let existing = guard.tokens.get(&key);
            let any_default = guard
                .tokens
                .iter()
                .any(|(k, r)| k.starts_with(&prefix) && k != &key && r.is_default);
            if !any_default {
                record.is_default = true;
            } else if record.is_default {
                for (k, r) in guard.tokens.iter_mut() {
                    if k.starts_with(&prefix) && k != &key {
                        r.is_default = false;
                    }
                }
            } else if let Some(prev) = existing {
                record.is_default = prev.is_default;
                if record.profile_id.is_none() {
                    record.profile_id = prev.profile_id.clone();
                }
            }
        }
        guard.tokens.insert(key, record);
        save_tokens_file(&self.tokens_file, &guard)
    }

    fn refresh_lock_for(&self, owner: &OAuthOwner) -> Arc<AsyncMutex<()>> {
        let key = owner.storage_key();
        if let Ok(guard) = self.refresh_locks.read()
            && let Some(lock) = guard.get(&key)
        {
            return Arc::clone(lock);
        }
        let mut guard = self
            .refresh_locks
            .write()
            .expect("oauth refresh_locks poisoned");
        Arc::clone(
            guard
                .entry(key)
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    fn mark_flow_completed(&self, flow_id: &str) {
        if let Ok(mut flows) = self.flows.write()
            && let Some(flow) = flows.get_mut(flow_id)
        {
            flow.status = OAuthFlowStatusKind::Completed;
            flow.error = None;
        }
    }

    fn mark_flow_failed(&self, flow_id: &str, err: String) {
        if let Ok(mut flows) = self.flows.write()
            && let Some(flow) = flows.get_mut(flow_id)
        {
            flow.status = OAuthFlowStatusKind::Failed;
            flow.error = Some(err);
        }
    }

    fn prune_expired_flows(&self) {
        let mut expired_states = Vec::new();
        if let Ok(mut flows) = self.flows.write() {
            flows.retain(|_, f| {
                let keep = f.created_at.elapsed() < f.ttl + Duration::from_secs(300);
                if !keep && let Some(st) = &f.state {
                    expired_states.push(st.clone());
                }
                keep
            });
        }
        if !expired_states.is_empty()
            && let Ok(mut map) = self.state_to_flow.write()
        {
            for st in expired_states {
                map.remove(&st);
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct VerifyCommandResponse {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    account_hint: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    secrets: Option<BTreeMap<String, String>>,
    #[serde(default)]
    metadata: Option<BTreeMap<String, String>>,
    #[serde(default)]
    expires_at: Option<i64>,
}

/// Runs a plugin-owned credential verification command in `plugin_dir`.
///
/// The command receives one JSON line on stdin (`{"fields": {...}}`) and must
/// print a JSON object on stdout with at least `{"ok": true}`. Only a bounded,
/// secret-redacted error string ever leaves this function.
pub async fn verify_credentials_command(
    plugin_dir: &Path,
    command: &[String],
    fields: &BTreeMap<String, String>,
) -> Result<OAuthTokenRecord, String> {
    verify_credentials_command_with_timeout(plugin_dir, command, fields, VERIFY_COMMAND_TIMEOUT)
        .await
}

async fn verify_credentials_command_with_timeout(
    plugin_dir: &Path,
    command: &[String],
    fields: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<OAuthTokenRecord, String> {
    if command.is_empty() {
        return Err("Credential verification command is empty".to_string());
    }
    let mut cmd = TokioCommand::new(&command[0]);
    cmd.args(&command[1..])
        .current_dir(plugin_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_clear();
    for key in ["PATH", "HOME", "LANG", "LC_ALL", "TMPDIR"] {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to start credential verification: {e}"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "credential verification process missing stdin".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "credential verification process missing stdout".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "credential verification process missing stderr".to_string())?;
    let payload = serde_json::to_vec(&serde_json::json!({ "fields": fields }))
        .map_err(|e| format!("failed to encode credential verification input: {e}"))?;

    let fut = async move {
        let stdin_task = tokio::spawn(async move {
            let mut stdin = stdin;
            let _ = stdin.write_all(&payload).await;
            drop(stdin);
        });
        let stderr_task = tokio::spawn(async move {
            let _ = read_capped(stderr, MAX_VERIFY_OUTPUT_BYTES).await;
        });
        let result = match read_capped(stdout, MAX_VERIFY_OUTPUT_BYTES).await {
            Ok(stdout_bytes) => {
                let status = child
                    .wait()
                    .await
                    .map_err(|e| format!("credential verification process failed: {e}"))?;
                let _ = stdin_task.await;
                stderr_task.abort();
                Ok((status, stdout_bytes))
            }
            Err(err) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stderr_task.abort();
                let _ = stdin_task.await;
                Err(err)
            }
        };
        result
    };
    let (status, stdout_bytes) = match tokio::time::timeout(timeout, fut).await {
        Ok(Ok(value)) => value,
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err("Credential verification timed out".to_string()),
    };

    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let Some(last_line) = stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
    else {
        return Err("Credential verification returned no output".to_string());
    };
    let resp: VerifyCommandResponse = match serde_json::from_str(last_line) {
        Ok(resp) => resp,
        Err(_) => {
            if !status.success() {
                return Err("Credential verification failed".to_string());
            }
            return Err("Credential verification returned invalid JSON".to_string());
        }
    };
    if !status.success() || !resp.ok {
        let raw = resp
            .error
            .unwrap_or_else(|| "Credential verification failed".to_string());
        return Err(truncate_error(redact_credentials(&raw, fields)));
    }
    let mut metadata = resp.metadata.unwrap_or_default();
    if let Some(hint) = resp
        .account_hint
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        metadata.insert("account_hint".to_string(), hint);
    }
    let secrets = resp.secrets.unwrap_or_else(|| fields.clone());
    Ok(OAuthTokenRecord {
        access_token: resp.access_token.unwrap_or_default(),
        refresh_token: None,
        id_token: None,
        token_type: "Bearer".to_string(),
        expires_at: resp.expires_at,
        granted_scopes: Vec::new(),
        metadata,
        secrets,
        profile_id: fields.get("_profile_id").cloned(),
        is_default: false,
    })
}

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut chunk)
            .await
            .map_err(|e| format!("credential verification process failed: {e}"))?;
        if n == 0 {
            break;
        }
        if buf.len() + n > limit {
            return Err("Credential verification output too large".to_string());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

fn apply_plugin_command_env(cmd: &mut TokioCommand, data_dir: &Path) {
    cmd.env_clear();
    for key in [
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "TERM",
        "TMPDIR",
        "TZ",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "SYSTEMROOT",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("ANIMUS_PLUGIN_DATA_DIR", data_dir);
}

async fn drain_capped<R: tokio::io::AsyncRead + Unpin>(mut reader: R, limit: usize) {
    let mut total = 0usize;
    let mut chunk = [0u8; 8192];
    loop {
        let Ok(n) = reader.read(&mut chunk).await else {
            break;
        };
        if n == 0 {
            break;
        }
        total += n;
        if total > limit {
            break;
        }
    }
}

async fn read_qr_line_limited<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> Result<Option<String>, String> {
    let mut out: Vec<u8> = Vec::new();
    loop {
        let buf = reader.fill_buf().await.map_err(|e| e.to_string())?;
        if buf.is_empty() {
            if out.is_empty() {
                return Ok(None);
            }
            return Ok(Some(
                String::from_utf8_lossy(&out).trim_end_matches('\r').to_string(),
            ));
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            if out.len() + pos > limit {
                return Err("QQ login event too large".to_string());
            }
            out.extend_from_slice(&buf[..pos]);
            reader.consume(pos + 1);
            return Ok(Some(
                String::from_utf8_lossy(&out).trim_end_matches('\r').to_string(),
            ));
        }
        let len = buf.len();
        if out.len() + len > limit {
            return Err("QQ login event too large".to_string());
        }
        out.extend_from_slice(buf);
        reader.consume(len);
    }
}

async fn terminate_process_tree(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .status();
    }
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .status();
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

fn redact_credentials(message: &str, fields: &BTreeMap<String, String>) -> String {
    let mut out = message.to_string();
    for value in fields.values() {
        if !value.is_empty() && out.contains(value) {
            out = out.replace(value, "[redacted]");
        }
    }
    out
}

fn truncate_error(message: String) -> String {
    if message.chars().count() <= MAX_VERIFY_ERROR_CHARS {
        message
    } else {
        let mut out: String = message.chars().take(MAX_VERIFY_ERROR_CHARS).collect();
        out.push('…');
        out
    }
}

fn parse_token_response(
    val: &Value,
    previous: Option<&OAuthTokenRecord>,
) -> Result<OAuthTokenRecord, String> {
    if let Some(err) = val.get("error").and_then(Value::as_str) {
        let desc = val
            .get("error_description")
            .and_then(Value::as_str)
            .unwrap_or(err);
        return Err(format!("OAuth provider error: {desc}"));
    }
    let access_token = val
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "OAuth token response missing `access_token`".to_string())?
        .to_string();

    let refresh_token = val
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| previous.and_then(|p| p.refresh_token.clone()));

    let id_token = val
        .get("id_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| previous.and_then(|p| p.id_token.clone()));

    let token_type = val
        .get("token_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(default_bearer);

    let expires_at = val
        .get("expires_in")
        .and_then(Value::as_i64)
        .map(|secs| now_unix_secs() + secs);

    let granted_scopes = val
        .get("scope")
        .and_then(Value::as_str)
        .map(|s| {
            s.split_whitespace()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty())
        .or_else(|| previous.map(|p| p.granted_scopes.clone()))
        .unwrap_or_default();

    let mut metadata = previous.map(|p| p.metadata.clone()).unwrap_or_default();
    if let Some(jwt) = id_token.as_deref() {
        extract_jwt_claims_metadata(jwt, &mut metadata);
    }

    Ok(OAuthTokenRecord {
        access_token,
        refresh_token,
        id_token,
        token_type,
        expires_at,
        granted_scopes,
        metadata,
        secrets: previous.map(|p| p.secrets.clone()).unwrap_or_default(),
        profile_id: previous.and_then(|p| p.profile_id.clone()),
        is_default: previous.map(|p| p.is_default).unwrap_or(false),
    })
}

fn extract_jwt_claims_metadata(jwt: &str, out: &mut BTreeMap<String, String>) {
    let mut parts = jwt.split('.');
    let _header = parts.next();
    let Some(payload_b64) = parts.next() else {
        return;
    };
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(payload_b64) else {
        return;
    };
    let Ok(claims) = serde_json::from_slice::<Value>(&bytes) else {
        return;
    };
    for key in ["email", "preferred_username", "name", "sub", "account_id", "org_id"] {
        if let Some(val) = claims.get(key).and_then(Value::as_str)
            && !val.trim().is_empty()
        {
            out.insert(key.to_string(), val.trim().to_string());
        }
    }
    // Also support nested OpenAI/OIDC auth claim objects if present.
    if let Some(auth_obj) = claims
        .get("https://api.openai.com/auth")
        .and_then(Value::as_object)
    {
        for (src, dst) in [
            ("chatgpt_account_id", "account_id"),
            ("chatgpt_plan_type", "plan_type"),
        ] {
            if let Some(val) = auth_obj.get(src).and_then(Value::as_str)
                && !val.trim().is_empty()
            {
                out.insert(dst.to_string(), val.trim().to_string());
            }
        }
    }
}

fn extract_code_and_state(input: &str) -> (String, Option<String>) {
    if let Some((_, query)) = input.split_once('?') {
        let query = query.split('#').next().unwrap_or(query);
        let mut code = None;
        let mut state = None;
        for pair in query.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            let decoded = percent_decode(v);
            match k {
                "code" => code = Some(decoded),
                "state" => state = Some(decoded),
                _ => {}
            }
        }
        if let Some(c) = code {
            return (c, state);
        }
    }
    (input.to_string(), None)
}

fn random_urlsafe_token(num_bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; num_bytes];
    getrandom::fill(&mut buf).map_err(|e| format!("CSPRNG failed: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

pub fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

fn append_query_params(base: &str, params: &[(String, String)]) -> String {
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}{}", encode_form_body(params))
}

fn encode_form_body(params: &[(String, String)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(val) = u8::from_str_radix(
                std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""),
                16,
            ) {
                out.push(val);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn load_tokens_file(path: &Path) -> OAuthTokensFile {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn save_tokens_file(path: &Path, data: &OAuthTokensFile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    let raw = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
    fs::write(&tmp, raw).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State as AxumState;
    use axum::routing::post;
    use axum::{Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    fn test_root() -> PathBuf {
        std::env::temp_dir().join(format!("animus-oauth-test-{}", Uuid::new_v4()))
    }

    fn test_manager(root: &Path) -> OAuthManager {
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        OAuthManager::with_client(root, http)
    }

    fn make_mock_id_token(payload: Value) -> String {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"none","typ":"JWT"}"#);
        let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
        format!("{header}.{body}.")
    }

    async fn spawn_mock_oauth_server() -> (String, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let refresh_hits = Arc::new(AtomicUsize::new(0));
        let device_polls = Arc::new(AtomicUsize::new(0));

        #[derive(Clone)]
        struct MockState {
            refresh_hits: Arc<AtomicUsize>,
            device_polls: Arc<AtomicUsize>,
        }

        async fn token_ep(
            AxumState(st): AxumState<MockState>,
            body: String,
        ) -> Json<Value> {
            let mut params = HashMap::new();
            for pair in body.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    params.insert(k.to_string(), percent_decode(v));
                }
            }
            match params.get("grant_type").map(String::as_str) {
                Some("authorization_code") => {
                    let jwt = make_mock_id_token(serde_json::json!({
                        "email": "alice@example.com",
                        "https://api.openai.com/auth": {
                            "chatgpt_account_id": "acct_123",
                            "chatgpt_plan_type": "plus"
                        }
                    }));
                    Json(serde_json::json!({
                        "access_token": "tok_initial",
                        "refresh_token": "ref_initial",
                        "id_token": jwt,
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "scope": "read write"
                    }))
                }
                Some("refresh_token") => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    st.refresh_hits.fetch_add(1, Ordering::SeqCst);
                    // Intentionally omit refresh_token to verify old refresh_token is preserved.
                    Json(serde_json::json!({
                        "access_token": "tok_refreshed",
                        "token_type": "Bearer",
                        "expires_in": 3600
                    }))
                }
                Some("urn:ietf:params:oauth:grant-type:device_code") => {
                    let n = st.device_polls.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        Json(serde_json::json!({ "error": "authorization_pending" }))
                    } else {
                        Json(serde_json::json!({
                            "access_token": "tok_device",
                            "refresh_token": "ref_device",
                            "token_type": "Bearer",
                            "expires_in": 3600
                        }))
                    }
                }
                _ => Json(serde_json::json!({ "error": "unsupported_grant_type" })),
            }
        }

        async fn device_ep() -> Json<Value> {
            Json(serde_json::json!({
                "device_code": "dev_code_1",
                "user_code": "ABCD-1234",
                "verification_uri": "https://example.com/device",
                "expires_in": 120,
                "interval": 1
            }))
        }

        let app = Router::new()
            .route("/token", post(token_ep))
            .route("/device", post(device_ep))
            .with_state(MockState {
                refresh_hits: Arc::clone(&refresh_hits),
                device_polls: Arc::clone(&device_polls),
            });

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), refresh_hits, device_polls)
    }

    #[tokio::test]
    async fn pkce_callback_replay_rejection_and_jwt_metadata() {
        let root = test_root();
        let (base, _, _) = spawn_mock_oauth_server().await;
        let mgr = test_manager(&root);

        let mut scope_by_perm = BTreeMap::new();
        scope_by_perm.insert("read".into(), vec!["gmail.readonly".into()]);
        scope_by_perm.insert("write".into(), vec!["gmail.send".into()]);

        let spec = OAuthSpec {
            profile_id: Some("gmail_oauth".into()),
            registration_url: None,
            kind: "oauth2".into(),
            provider_label: "Google".into(),
            flow: OAuthFlowKind::AuthorizationCode,
            authorize_url: Some("https://accounts.example.com/auth".into()),
            token_url: Some(format!("{base}/token")),
            device_authorization_url: None,
            scopes: vec!["openid".into()],
            scope_by_permission: scope_by_perm,
            client_id: Some("cid_1".into()),
            client_id_field: None,
            client_secret_field: None,
            pkce: true,
            token_request_format: TokenRequestFormat::Form,
            redirect_uri_override: None,
            extra_auth_params: BTreeMap::new(),
            extra_token_params: BTreeMap::new(),
            extra_headers: BTreeMap::new(),
            fields: Vec::new(),
            verify_command: Vec::new(),
            login_command: Vec::new(),
            logout_command: Vec::new(),
            help_url: None,
            multi_account: false,
            profiles: Vec::new(),
        };
        let mut perms = BTreeMap::new();
        perms.insert("read".into(), true);
        perms.insert("write".into(), false);
        let scopes = spec.effective_scopes(&perms);
        assert_eq!(scopes, vec!["openid", "gmail.readonly"]);

        let owner = OAuthOwner::Plugin("channels".into());
        let start = mgr
            .start_flow(
                owner.clone(),
                spec.clone(),
                OAuthResolvedCredentials {
                    client_id: "cid_1".into(),
                    client_secret: None,
                },
                scopes,
                "http://127.0.0.1:8787/api/v1/oauth/callback".into(),
            )
            .await
            .unwrap();
        let auth_url = start.authorize_url.as_deref().unwrap();
        assert!(auth_url.contains("code_challenge_method=S256"));
        let (_, state) = extract_code_and_state(&format!("{auth_url}&code=unused"));
        let state = state.unwrap();

        let completed_owner = mgr.complete_callback(&state, "auth_code_42").await.unwrap();
        assert_eq!(completed_owner, owner);

        // Replaying the same state must fail.
        let replay = mgr.complete_callback(&state, "auth_code_42").await;
        assert!(replay.is_err());

        // Check extracted metadata and redacted status.
        let tok = mgr.get_token(&owner).unwrap();
        assert_eq!(tok.profile_id.as_deref(), Some("gmail_oauth"));
        assert_eq!(tok.access_token, "tok_initial");
        assert_eq!(tok.metadata.get("email").map(String::as_str), Some("alice@example.com"));
        assert_eq!(tok.metadata.get("plan_type").map(String::as_str), Some("plus"));

        let status = mgr.status(&owner, &spec);
        let status_json = serde_json::to_string(&status).unwrap();
        assert!(status.connected);
        assert_eq!(status.account_hint.as_deref(), Some("alice@example.com"));
        assert!(!status_json.contains("tok_initial"));
        assert!(!status_json.contains("ref_initial"));

        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn flow_binding_rejects_wrong_identity_and_stale_revision() {
        let root = test_root();
        let (base, _, _) = spawn_mock_oauth_server().await;
        let mgr = test_manager(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("plugins.json"),
            serde_json::json!({"plugins": {"mail": {"revision": 3}}}).to_string(),
        )
        .unwrap();
        let spec = OAuthSpec {
            profile_id: Some("gmail_oauth".into()),
            registration_url: None,
            kind: "oauth2".into(),
            provider_label: "Google".into(),
            flow: OAuthFlowKind::AuthorizationCode,
            authorize_url: Some("https://accounts.example.com/auth".into()),
            token_url: Some(format!("{base}/token")),
            device_authorization_url: None,
            scopes: vec!["openid".into()],
            scope_by_permission: BTreeMap::new(),
            client_id: Some("cid_1".into()),
            client_id_field: None,
            client_secret_field: None,
            pkce: true,
            token_request_format: TokenRequestFormat::Form,
            redirect_uri_override: None,
            extra_auth_params: BTreeMap::new(),
            extra_token_params: BTreeMap::new(),
            extra_headers: BTreeMap::new(),
            fields: Vec::new(),
            verify_command: Vec::new(),
            login_command: Vec::new(),
            logout_command: Vec::new(),
            help_url: None,
            multi_account: false,
            profiles: Vec::new(),
        };
        let owner = OAuthOwner::Plugin("mail".into());
        for (expected_account, expected_revision, should_pass) in [
            ("alice@example.com", 3u64, true),
            ("bob@example.com", 3, false),
            ("alice@example.com", 2, false),
        ] {
            let _ = mgr.disconnect(&owner);
            let start = mgr
                .start_flow_with_binding(
                    owner.clone(),
                    spec.clone(),
                    OAuthResolvedCredentials {
                        client_id: "cid_1".into(),
                        client_secret: None,
                    },
                    spec.scopes.clone(),
                    "http://127.0.0.1:8787/api/v1/oauth/callback".into(),
                    FlowBinding {
                        initiating_device: Some("mac".into()),
                        expected_account: Some(expected_account.into()),
                        expected_revision: Some(expected_revision),
                    },
                )
                .await
                .unwrap();
            let (_, state) = extract_code_and_state(&format!(
                "{}&code=unused",
                start.authorize_url.as_deref().unwrap()
            ));
            let state = state.unwrap();
            let result = mgr.complete_callback(&state, "auth_code_42").await;
            assert_eq!(
                result.is_ok(),
                should_pass,
                "{expected_account} rev {expected_revision}: {result:?}"
            );
            let view = mgr.flow_status(&start.flow_id).unwrap();
            if should_pass {
                assert_eq!(view.verified_identity.as_deref(), Some("alice@example.com"));
                assert!(mgr.get_token(&owner).is_some());
            } else {
                assert!(mgr.get_token(&owner).is_none(), "a rejected flow must not store a token");
                assert_eq!(view.status, OAuthFlowStatusKind::Failed);
            }
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn manual_callback_paste_and_single_flight_refresh() {
        let root = test_root();
        let (base, refresh_hits, _) = spawn_mock_oauth_server().await;
        let mgr = test_manager(&root);

        let spec = OAuthSpec {
            profile_id: None,
            registration_url: None,
            kind: "oauth2".into(),
            provider_label: "OpenAI".into(),
            flow: OAuthFlowKind::AuthorizationCode,
            authorize_url: Some("https://auth.openai.example/authorize".into()),
            token_url: Some(format!("{base}/token")),
            device_authorization_url: None,
            scopes: vec!["openid".into()],
            scope_by_permission: BTreeMap::new(),
            client_id: Some("cid_openai".into()),
            client_id_field: None,
            client_secret_field: None,
            pkce: true,
            token_request_format: TokenRequestFormat::Form,
            redirect_uri_override: None,
            extra_auth_params: BTreeMap::new(),
            extra_token_params: BTreeMap::new(),
            extra_headers: BTreeMap::new(),
            fields: Vec::new(),
            verify_command: Vec::new(),
            login_command: Vec::new(),
            logout_command: Vec::new(),
            help_url: None,
            multi_account: false,
            profiles: Vec::new(),
        };
        let creds = OAuthResolvedCredentials {
            client_id: "cid_openai".into(),
            client_secret: None,
        };
        let owner = OAuthOwner::Provider("openai".into());
        let start = mgr
            .start_flow(
                owner.clone(),
                spec.clone(),
                creds.clone(),
                vec!["openid".into()],
                "http://127.0.0.1:8787/api/v1/oauth/callback".into(),
            )
            .await
            .unwrap();
        let (_, state) = extract_code_and_state(&format!(
            "{}&code=ignored",
            start.authorize_url.as_deref().unwrap()
        ));
        let pasted = format!(
            "http://127.0.0.1:8787/api/v1/oauth/callback?code=manual_code&state={}",
            state.unwrap()
        );
        mgr.complete_manual(&start.flow_id, &pasted).await.unwrap();

        // Force token expiry and fire 5 concurrent refreshes -> single-flight must call /token once.
        {
            let mut guard = mgr.tokens.write().unwrap();
            let rec = guard.tokens.get_mut(&owner.storage_key()).unwrap();
            rec.expires_at = Some(now_unix_secs() - 10);
        }

        let mut handles = Vec::new();
        for _ in 0..5 {
            let m = mgr.clone();
            let o = owner.clone();
            let s = spec.clone();
            let c = creds.clone();
            handles.push(tokio::spawn(async move {
                m.ensure_fresh_token(&o, &s, &c).await.unwrap().unwrap()
            }));
        }
        for h in handles {
            let rec = h.await.unwrap();
            assert_eq!(rec.access_token, "tok_refreshed");
            assert_eq!(rec.refresh_token.as_deref(), Some("ref_initial"));
        }
        assert_eq!(refresh_hits.load(Ordering::SeqCst), 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn device_code_flow_polls_until_completed() {
        let root = test_root();
        let (base, _, _) = spawn_mock_oauth_server().await;
        let mgr = test_manager(&root);

        let spec = OAuthSpec {
            profile_id: None,
            registration_url: None,
            kind: "oauth2".into(),
            provider_label: "GitHub".into(),
            flow: OAuthFlowKind::DeviceCode,
            authorize_url: None,
            token_url: Some(format!("{base}/token")),
            device_authorization_url: Some(format!("{base}/device")),
            scopes: vec!["read:user".into()],
            scope_by_permission: BTreeMap::new(),
            client_id: Some("cid_gh".into()),
            client_id_field: None,
            client_secret_field: None,
            pkce: false,
            token_request_format: TokenRequestFormat::Form,
            redirect_uri_override: None,
            extra_auth_params: BTreeMap::new(),
            extra_token_params: BTreeMap::new(),
            extra_headers: BTreeMap::new(),
            fields: Vec::new(),
            verify_command: Vec::new(),
            login_command: Vec::new(),
            logout_command: Vec::new(),
            help_url: None,
            multi_account: false,
            profiles: Vec::new(),
        };
        let owner = OAuthOwner::Provider("copilot".into());
        let start = mgr
            .start_flow(
                owner.clone(),
                spec,
                OAuthResolvedCredentials {
                    client_id: "cid_gh".into(),
                    client_secret: None,
                },
                vec!["read:user".into()],
                "http://127.0.0.1:8787/api/v1/oauth/callback".into(),
            )
            .await
            .unwrap();
        assert_eq!(start.user_code.as_deref(), Some("ABCD-1234"));

        let mut completed = false;
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if let Some(st) = mgr.flow_status(&start.flow_id)
                && st.status == OAuthFlowStatusKind::Completed
            {
                completed = true;
                break;
            }
        }
        assert!(completed);
        assert_eq!(mgr.get_token(&owner).unwrap().access_token, "tok_device");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn credentials_spec_and_legacy_oauth_spec_both_deserialize() {
        let legacy = r#"{
            "provider_label": "Google",
            "token_url": "https://oauth2.googleapis.com/token"
        }"#;
        let parsed_legacy: OAuthSpec = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed_legacy.kind, "oauth2");
        assert!(!parsed_legacy.is_credentials());
        assert_eq!(
            parsed_legacy.token_url.as_deref(),
            Some("https://oauth2.googleapis.com/token")
        );

        let creds = r#"{
            "kind": "credentials",
            "provider_label": "Xuexitong",
            "fields": [
                { "key": "phone", "label": "Phone", "type": "string", "required": true },
                { "key": "password", "label": "Password", "type": "secret", "required": true }
            ],
            "verify_command": ["python3", "auth_helper.py"]
        }"#;
        let parsed_creds: OAuthSpec = serde_json::from_str(creds).unwrap();
        assert!(parsed_creds.is_credentials());
        assert!(parsed_creds.token_url.is_none());
        assert_eq!(parsed_creds.fields.len(), 2);
        assert_eq!(parsed_creds.verify_command, vec!["python3", "auth_helper.py"]);
    }

    #[test]
    fn legacy_tokens_file_without_secrets_loads_and_status_redacts_secrets() {
        let root = test_root();
        std::fs::create_dir_all(&root).unwrap();
        let legacy_json = r#"{"tokens":{"plugin:channels":{"access_token":"tok123","token_type":"Bearer","metadata":{"email":"a@b.com"}}}}"#;
        std::fs::write(root.join("oauth_tokens.json"), legacy_json).unwrap();

        let mgr = OAuthManager::new(&root);
        let loaded = mgr.get_token(&OAuthOwner::Plugin("channels".into())).unwrap();
        assert_eq!(loaded.access_token, "tok123");
        assert!(loaded.secrets.is_empty());

        let spec: OAuthSpec = serde_json::from_str(r#"{
            "kind": "credentials",
            "provider_label": "Xuexitong",
            "fields": [{ "key": "password", "label": "Password", "type": "secret", "required": true }]
        }"#).unwrap();
        let rec = OAuthTokenRecord {
            access_token: String::new(),
            refresh_token: None,
            id_token: None,
            token_type: "Bearer".into(),
            expires_at: None,
            granted_scopes: Vec::new(),
            metadata: BTreeMap::from([("account_hint".into(), "Alice · CSUST".into())]),
            secrets: BTreeMap::from([("password".into(), "super-secret-pw".into())]),
            profile_id: None,
            is_default: false,
        };
        mgr.store_token(&OAuthOwner::Plugin("xuexitong".into()), rec.clone()).unwrap();
        let status = mgr.status(&OAuthOwner::Plugin("xuexitong".into()), &spec);
        assert!(status.connected);
        assert_eq!(status.auth_kind, "credentials");
        assert_eq!(status.flow, OAuthFlowKind::Credentials);
        assert_eq!(status.account_hint.as_deref(), Some("Alice · CSUST"));
        let serialized = serde_json::to_string(&status).unwrap();
        assert!(!serialized.contains("super-secret-pw"));
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn ensure_fresh_token_returns_stored_credentials_without_http_refresh() {
        let root = test_root();
        let mgr = OAuthManager::new(&root);
        let owner = OAuthOwner::Plugin("xuexitong".into());
        let spec: OAuthSpec = serde_json::from_str(r#"{"kind":"credentials","provider_label":"Xuexitong"}"#).unwrap();
        let rec = OAuthTokenRecord {
            access_token: String::new(),
            refresh_token: None,
            id_token: None,
            token_type: "Bearer".into(),
            expires_at: Some(1), // already past
            granted_scopes: Vec::new(),
            metadata: BTreeMap::new(),
            secrets: BTreeMap::from([("phone".into(), "13800000000".into())]),
            profile_id: None,
            is_default: false,
        };
        mgr.store_token(&owner, rec.clone()).unwrap();
        let out = mgr
            .ensure_fresh_token(&owner, &spec, &OAuthResolvedCredentials::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(out.secrets.get("phone").map(String::as_str), Some("13800000000"));
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn verify_credentials_command_succeeds_and_returns_record() {
        let root = test_root();
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("auth_helper.py"),
            r#"import json, sys
payload = json.load(sys.stdin)
fields = payload["fields"]
print(json.dumps({
    "ok": True,
    "account_hint": "Bob · CSUST",
    "access_token": "",
    "secrets": {
        "phone": fields["phone"],
        "password": fields["password"],
        "cookies_json": "[{\"name\":\"UID\",\"value\":\"u1\"}]",
    },
    "metadata": {"name": "Bob", "school": "CSUST"},
}, ensure_ascii=False))
"#,
        )
        .unwrap();
        let fields = BTreeMap::from([
            ("phone".to_string(), "138".to_string()),
            ("password".to_string(), "pw".to_string()),
        ]);
        let rec = verify_credentials_command(
            &root,
            &["python3".into(), "auth_helper.py".into()],
            &fields,
        )
        .await
        .unwrap();
        assert_eq!(rec.account_hint().as_deref(), Some("Bob · CSUST"));
        assert_eq!(rec.metadata.get("name").map(String::as_str), Some("Bob"));
        assert_eq!(
            rec.metadata.get("school").map(String::as_str),
            Some("CSUST")
        );
        assert_eq!(rec.access_token, "");
        assert_eq!(rec.secrets.get("phone").map(String::as_str), Some("138"));
        assert_eq!(rec.secrets.get("password").map(String::as_str), Some("pw"));
        assert_eq!(
            rec.secrets.get("cookies_json").map(String::as_str),
            Some("[{\"name\":\"UID\",\"value\":\"u1\"}]")
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn verify_credentials_command_rejects_failure_and_redacts_secrets() {
        let root = test_root();
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("auth_helper.py"),
            r#"import json, sys
payload = json.load(sys.stdin)
pw = payload["fields"]["password"]
sys.stderr.write("stderr leaked " + pw + "\n")
print(json.dumps({"ok": False, "error": "bad credentials: " + pw}))
sys.exit(1)
"#,
        )
        .unwrap();
        let secret = "s3cr3t-pass-9!";
        let fields = BTreeMap::from([
            ("phone".to_string(), "138".to_string()),
            ("password".to_string(), secret.to_string()),
        ]);
        let err = verify_credentials_command(
            &root,
            &["python3".into(), "auth_helper.py".into()],
            &fields,
        )
        .await
        .unwrap_err();
        assert!(err.contains("bad credentials"), "unexpected error: {err}");
        assert!(!err.contains(secret), "secret leaked in error: {err}");
        assert!(!err.contains("s3cr3t"), "secret leaked in error: {err}");
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn verify_credentials_command_enforces_timeout_and_output_cap() {
        let root = test_root();
        fs::create_dir_all(&root).unwrap();
        let fields = BTreeMap::from([("password".to_string(), "pw".to_string())]);

        fs::write(root.join("hang.py"), "import time\ntime.sleep(5)\n").unwrap();
        let started = Instant::now();
        let err = verify_credentials_command_with_timeout(
            &root,
            &["python3".into(), "hang.py".into()],
            &fields,
            Duration::from_millis(200),
        )
        .await
        .unwrap_err();
        assert!(err.contains("timed out"), "unexpected error: {err}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timeout was not enforced"
        );

        fs::write(
            root.join("huge.py"),
            "import sys\nsys.stdout.write('x' * (300 * 1024))\n",
        )
        .unwrap();
        let err = verify_credentials_command(&root, &["python3".into(), "huge.py".into()], &fields)
            .await
            .unwrap_err();
        assert!(err.contains("too large"), "unexpected error: {err}");
        assert!(!err.contains("xxxxx"), "oversized body leaked into error");

        fs::write(root.join("bad_json.py"), "print('not json')\n").unwrap();
        let err =
            verify_credentials_command(&root, &["python3".into(), "bad_json.py".into()], &fields)
                .await
                .unwrap_err();
        assert!(err.contains("invalid JSON"), "unexpected error: {err}");
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn verify_credentials_command_rejects_endless_oversized_output_promptly() {
        let root = test_root();
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("spam.py"),
            "import sys, time\nsys.stdout.write('x' * (300 * 1024))\nsys.stdout.flush()\ntime.sleep(5)\n",
        )
        .unwrap();
        let fields = BTreeMap::from([("password".to_string(), "pw".to_string())]);
        let started = Instant::now();
        let err = verify_credentials_command_with_timeout(
            &root,
            &["python3".into(), "spam.py".into()],
            &fields,
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert!(err.contains("too large"), "unexpected error: {err}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "oversized output should fail before timeout/child exit"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn multi_account_plugin_storage_defaults_promotion_and_snapshot() {
        let root = test_root();
        let mgr = OAuthManager::new(&root);

        let owner_a = OAuthOwner::PluginAccount {
            plugin_id: "mail".into(),
            account_id: "qq".into(),
        };
        let owner_b = OAuthOwner::PluginAccount {
            plugin_id: "mail".into(),
            account_id: "work".into(),
        };
        let serialized_owner = serde_json::to_value(&owner_a).unwrap();
        assert_eq!(serialized_owner["kind"], "plugin_account");
        assert_eq!(serialized_owner["plugin_id"], "mail");
        assert_eq!(serialized_owner["account_id"], "qq");
        assert_eq!(
            serde_json::from_value::<OAuthOwner>(serialized_owner).unwrap(),
            owner_a
        );
        // Backwards compatible single-account owner serde
        let legacy: OAuthOwner =
            serde_json::from_str(r#"{"kind":"plugin","id":"xuexitong"}"#).unwrap();
        assert_eq!(legacy, OAuthOwner::Plugin("xuexitong".into()));

        let rec_a = OAuthTokenRecord {
            access_token: String::new(),
            refresh_token: None,
            id_token: None,
            token_type: "Bearer".into(),
            expires_at: None,
            granted_scopes: Vec::new(),
            metadata: BTreeMap::from([("account_hint".into(), "me@qq.com".into())]),
            secrets: BTreeMap::from([("password".into(), "secret-qq".into())]),
            profile_id: Some("imap_smtp".into()),
            is_default: false,
        };
        let rec_b = OAuthTokenRecord {
            access_token: String::new(),
            refresh_token: None,
            id_token: None,
            token_type: "Bearer".into(),
            expires_at: None,
            granted_scopes: Vec::new(),
            metadata: BTreeMap::from([("account_hint".into(), "me@lab.edu".into())]),
            secrets: BTreeMap::from([("password".into(), "secret-work".into())]),
            profile_id: Some("imap_smtp".into()),
            is_default: false,
        };
        mgr.store_token(&owner_a, rec_a).unwrap();
        mgr.store_token(&owner_b, rec_b).unwrap();

        let accounts = mgr.list_plugin_accounts("mail");
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[0].account_id, "qq");
        assert!(accounts[0].is_default);
        assert!(!serde_json::to_string(&accounts).unwrap().contains("secret-qq"));

        mgr.set_default_plugin_account("mail", "work").unwrap();
        let accounts2 = mgr.list_plugin_accounts("mail");
        assert_eq!(accounts2[0].account_id, "work");
        assert!(accounts2[0].is_default);

        // Removing default promotes remaining account
        mgr.disconnect(&owner_b).unwrap();
        let accounts3 = mgr.list_plugin_accounts("mail");
        assert_eq!(accounts3.len(), 1);
        assert_eq!(accounts3[0].account_id, "qq");
        assert!(accounts3[0].is_default);

        let spec: OAuthSpec = serde_json::from_str(
            r#"{"kind":"credentials","provider_label":"Mail","multi_account":true}"#,
        )
        .unwrap();
        let snap = mgr
            .sync_plugin_accounts_snapshot("mail", &spec, &serde_json::json!({}))
            .await
            .unwrap();
        let snap_raw = fs::read_to_string(&snap).unwrap();
        assert!(snap_raw.contains("secret-qq"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&snap).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn qr_spec_deserializes_commands_and_status_exposes_fields_and_help_url() {
        let spec: OAuthSpec = serde_json::from_value(serde_json::json!({
            "kind": "qr",
            "provider_label": "QQ",
            "flow": "qr",
            "login_command": ["python3", "login.py"],
            "logout_command": ["python3", "login.py", "logout"],
            "help_url": "https://github.com/LagrangeDev/SignApiGuide",
            "fields": [{"key": "uin", "label": "QQ 号", "type": "string", "required": true}]
        }))
        .unwrap();
        assert_eq!(spec.flow, OAuthFlowKind::Qr);
        assert_eq!(spec.login_command, vec!["python3", "login.py"]);
        let root = std::env::temp_dir().join(format!("animus-oauth-{}", Uuid::now_v7()));
        let mgr = OAuthManager::new(&root);
        let status = mgr.status(&OAuthOwner::Plugin("qq".into()), &spec);
        assert_eq!(status.fields.len(), 1);
        assert_eq!(
            status.help_url.as_deref(),
            Some("https://github.com/LagrangeDev/SignApiGuide")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    fn qr_test_spec(command: Vec<String>) -> OAuthSpec {
        serde_json::from_value(serde_json::json!({
            "kind": "qr",
            "provider_label": "QQ",
            "flow": "qr",
            "login_command": command,
            "fields": [
                {"key": "uin", "label": "QQ", "type": "string", "required": true},
                {"key": "sign_token", "label": "Sign", "type": "secret", "required": true}
            ]
        }))
        .unwrap()
    }

    fn write_qr_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        path
    }

    fn tcp_open(port: u16) -> bool {
        let addr = format!("127.0.0.1:{port}").parse().unwrap();
        std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok()
    }

    async fn wait_qr_port(path: &Path) -> u16 {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(raw) = fs::read_to_string(path)
                && let Ok(port) = raw.trim().parse()
            {
                return port;
            }
            assert!(Instant::now() < deadline, "timed out waiting for qr port file");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn wait_qr_status(
        mgr: &OAuthManager,
        flow_id: &str,
        mut predicate: impl FnMut(&OAuthFlowStatusView) -> bool,
    ) -> OAuthFlowStatusView {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(view) = mgr.flow_status(flow_id)
                && predicate(&view)
            {
                return view;
            }
            assert!(Instant::now() < deadline, "timed out waiting for QR flow status");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    const QR_RELEASE_SCRIPT: &str = r#"import json, os, pathlib, sys, threading, time
def watch():
    try:
        sys.stdin.read()
    except Exception:
        pass
    os._exit(0)
threading.Thread(target=watch, daemon=True).start()
release = pathlib.Path(sys.argv[1])
def emit(value):
    print(json.dumps(value), flush=True)
emit({"type":"stage","stage":"waiting_scan","message":"waiting"})
emit({"type":"qr","url":"https://example.test/qr"})
while not release.exists():
    time.sleep(0.02)
emit({"type":"done","access_token":"milky-token","metadata":{"endpoint":"http://127.0.0.1:3000","uin":"10001","account_hint":"10001"},"secrets":{"sign_token":"sign-token"}})
time.sleep(60)
"#;

    const QR_HOLD_SCRIPT: &str = r#"import json, os, pathlib, socket, sys, threading, time
def watch():
    try:
        sys.stdin.read()
    except Exception:
        pass
    os._exit(0)
threading.Thread(target=watch, daemon=True).start()
port_file = pathlib.Path(sys.argv[1])
s = socket.socket()
s.bind(("127.0.0.1", 0))
s.listen(1)
port_file.write_text(str(s.getsockname()[1]))
print(json.dumps({"type":"qr","url":"https://example.test/qr"}), flush=True)
while True:
    time.sleep(0.05)
"#;

    #[tokio::test]
    async fn qr_flow_emits_qr_and_stores_token_after_done() {
        let dir = test_root();
        fs::create_dir_all(&dir).unwrap();
        let release = dir.join("release");
        write_qr_script(&dir, "fake_login.py", QR_RELEASE_SCRIPT);
        let spec = qr_test_spec(vec![
            "python3".into(),
            "fake_login.py".into(),
            release.to_string_lossy().into_owned(),
        ]);
        let mgr = test_manager(&dir.join("root"));
        let owner = OAuthOwner::Plugin("qq".into());
        let started = mgr
            .start_qr_flow(
                owner.clone(),
                spec,
                BTreeMap::from([
                    ("uin".into(), "10001".into()),
                    ("sign_token".into(), "sign".into()),
                ]),
                dir.clone(),
                dir.join("plugin-data"),
                serde_json::json!({}),
            )
            .await
            .unwrap();
        let view = wait_qr_status(&mgr, &started.flow_id, |v| {
            v.qr_url.as_deref() == Some("https://example.test/qr")
        })
        .await;
        assert_eq!(view.stage.as_deref(), Some("waiting_scan"));
        fs::write(&release, "go").unwrap();
        wait_qr_status(&mgr, &started.flow_id, |v| {
            v.status == OAuthFlowStatusKind::Completed
        })
        .await;
        let rec = mgr.get_token(&owner).unwrap();
        assert_eq!(rec.access_token, "milky-token");
        assert_eq!(rec.metadata["endpoint"], "http://127.0.0.1:3000");
        assert_eq!(rec.secrets["sign_token"], "sign-token");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn qr_flow_cancel_stops_command() {
        let dir = test_root();
        fs::create_dir_all(&dir).unwrap();
        let port_file = dir.join("port");
        write_qr_script(&dir, "hold_login.py", QR_HOLD_SCRIPT);
        let spec = qr_test_spec(vec![
            "python3".into(),
            "hold_login.py".into(),
            port_file.to_string_lossy().into_owned(),
        ]);
        let mgr = test_manager(&dir.join("root"));
        let started = mgr
            .start_qr_flow(
                OAuthOwner::Plugin("qq".into()),
                spec,
                BTreeMap::from([
                    ("uin".into(), "10001".into()),
                    ("sign_token".into(), "sign".into()),
                ]),
                dir.clone(),
                dir.join("plugin-data"),
                serde_json::json!({}),
            )
            .await
            .unwrap();
        wait_qr_status(&mgr, &started.flow_id, |v| v.qr_url.is_some()).await;
        let port = wait_qr_port(&port_file).await;
        assert!(tcp_open(port));
        mgr.cancel_flow(&started.flow_id).unwrap();
        let view = wait_qr_status(&mgr, &started.flow_id, |v| {
            v.status == OAuthFlowStatusKind::Failed
        })
        .await;
        assert!(view.error.as_deref().unwrap_or_default().contains("cancelled"));
        let deadline = Instant::now() + Duration::from_secs(3);
        while tcp_open(port) {
            assert!(Instant::now() < deadline, "login command listener still open");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn qr_flow_ttl_expires_and_stops_command() {
        let dir = test_root();
        fs::create_dir_all(&dir).unwrap();
        let port_file = dir.join("port");
        write_qr_script(&dir, "hold_login.py", QR_HOLD_SCRIPT);
        let spec = qr_test_spec(vec![
            "python3".into(),
            "hold_login.py".into(),
            port_file.to_string_lossy().into_owned(),
        ]);
        let mgr = test_manager(&dir.join("root"));
        let started = mgr
            .start_qr_flow_with_ttl(
                OAuthOwner::Plugin("qq".into()),
                spec,
                BTreeMap::from([
                    ("uin".into(), "10001".into()),
                    ("sign_token".into(), "sign".into()),
                ]),
                dir.clone(),
                dir.join("plugin-data"),
                serde_json::json!({}),
                Duration::from_millis(250),
                FlowBinding::default(),
            )
            .await
            .unwrap();
        wait_qr_status(&mgr, &started.flow_id, |v| v.qr_url.is_some()).await;
        let port = wait_qr_port(&port_file).await;
        assert!(tcp_open(port));
        wait_qr_status(&mgr, &started.flow_id, |v| {
            v.status == OAuthFlowStatusKind::Expired
        })
        .await;
        let deadline = Instant::now() + Duration::from_secs(3);
        while tcp_open(port) {
            assert!(Instant::now() < deadline, "expired login command listener still open");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn starting_second_qr_flow_supersedes_first() {
        let dir = test_root();
        fs::create_dir_all(&dir).unwrap();
        let first_port_file = dir.join("first-port");
        let release = dir.join("release");
        write_qr_script(&dir, "first_login.py", QR_HOLD_SCRIPT);
        write_qr_script(&dir, "second_login.py", QR_RELEASE_SCRIPT);
        let mgr = test_manager(&dir.join("root"));
        let owner = OAuthOwner::Plugin("qq".into());
        let first = mgr
            .start_qr_flow(
                owner.clone(),
                qr_test_spec(vec![
                    "python3".into(),
                    "first_login.py".into(),
                    first_port_file.to_string_lossy().into_owned(),
                ]),
                BTreeMap::from([
                    ("uin".into(), "10001".into()),
                    ("sign_token".into(), "sign".into()),
                ]),
                dir.clone(),
                dir.join("plugin-data"),
                serde_json::json!({}),
            )
            .await
            .unwrap();
        wait_qr_status(&mgr, &first.flow_id, |v| v.qr_url.is_some()).await;
        let port = wait_qr_port(&first_port_file).await;
        let second = mgr
            .start_qr_flow(
                owner,
                qr_test_spec(vec![
                    "python3".into(),
                    "second_login.py".into(),
                    release.to_string_lossy().into_owned(),
                ]),
                BTreeMap::from([
                    ("uin".into(), "10001".into()),
                    ("sign_token".into(), "sign".into()),
                ]),
                dir.clone(),
                dir.join("plugin-data"),
                serde_json::json!({}),
            )
            .await
            .unwrap();
        let first_view = wait_qr_status(&mgr, &first.flow_id, |v| {
            v.status == OAuthFlowStatusKind::Failed
        })
        .await;
        assert!(first_view.error.as_deref().unwrap_or_default().contains("Superseded"));
        let deadline = Instant::now() + Duration::from_secs(3);
        while tcp_open(port) {
            assert!(Instant::now() < deadline, "superseded login command listener still open");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        mgr.cancel_flow(&second.flow_id).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
