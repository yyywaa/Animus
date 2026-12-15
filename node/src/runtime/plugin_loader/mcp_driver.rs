use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::Mutex;

use crate::runtime::oauth::OAuthTokenRecord;
use crate::runtime::plugin::{BoxFuture, CapabilitySpec, HostCapability};
use crate::runtime::tools::guardrails::{SecurityGuardrails, build_guarded_shell_command};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const DEFAULT_MCP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransportKind {
    Stdio,
    Http,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConfig {
    pub transport: McpTransportKind,
    /// Command argv for `stdio` transport (e.g. `["python3", "server.py"]`).
    #[serde(default)]
    pub command: Vec<String>,
    /// Endpoint URL for `http` (Streamable HTTP JSON-RPC) transport.
    #[serde(default)]
    pub url: Option<String>,
    /// Optional HTTP headers (e.g. Authorization) or stdio extra env vars.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

struct StdioSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Drop for StdioSession {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

enum McpTransport {
    Stdio(Mutex<StdioSession>),
    Http {
        client: reqwest::Client,
        url: String,
        headers: BTreeMap<String, String>,
    },
}

/// Shared MCP JSON-RPC 2.0 client owned by all `McpPluginCapability` instances
/// belonging to one MCP plugin. Dropping the last capability cleanly kills any
/// spawned stdio server process (Cordis lifecycle cleanup).
pub struct McpClient {
    plugin_id: String,
    transport: McpTransport,
    next_id: AtomicU64,
    timeout: Duration,
}

impl McpClient {
    pub async fn connect(
        plugin_id: String,
        plugin_dir: PathBuf,
        cfg: &McpConfig,
        settings: &Value,
        auth_token: Option<&OAuthTokenRecord>,
        accounts_file: Option<&std::path::Path>,
        guardrails: &SecurityGuardrails,
        timeout_ms: Option<u64>,
    ) -> Result<Arc<Self>, String> {
        let timeout = timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(DEFAULT_MCP_TIMEOUT);

        let transport = match cfg.transport {
            McpTransportKind::Stdio => {
                if cfg.command.is_empty() {
                    return Err("MCP stdio plugin requires non-empty `command`".to_string());
                }
                let cmd_line = cfg
                    .command
                    .iter()
                    .map(|a| {
                        shell_escape(&interpolate_template_with_accounts(
                            a,
                            settings,
                            auth_token,
                            accounts_file,
                        ))
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut cmd = build_guarded_shell_command(&cmd_line, guardrails);
                cmd.current_dir(&plugin_dir)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());
                for (k, v) in &cfg.env {
                    cmd.env(
                        k,
                        interpolate_template_with_accounts(v, settings, auth_token, accounts_file),
                    );
                }
                let mut child = cmd
                    .spawn()
                    .map_err(|e| format!("failed to spawn MCP stdio server `{plugin_id}`: {e}"))?;
                let stdin = child
                    .stdin
                    .take()
                    .ok_or_else(|| "MCP stdio server missing stdin".to_string())?;
                let stdout = child
                    .stdout
                    .take()
                    .ok_or_else(|| "MCP stdio server missing stdout".to_string())?;
                McpTransport::Stdio(Mutex::new(StdioSession {
                    child,
                    stdin,
                    stdout: BufReader::new(stdout),
                }))
            }
            McpTransportKind::Http => {
                let raw_url = cfg
                    .url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "MCP http plugin requires `url`".to_string())?;
                let url =
                    interpolate_template_with_accounts(raw_url, settings, auth_token, accounts_file);
                let headers: BTreeMap<String, String> = cfg
                    .headers
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            interpolate_template_with_accounts(
                                v,
                                settings,
                                auth_token,
                                accounts_file,
                            ),
                        )
                    })
                    .collect();
                let client = reqwest::Client::builder()
                    .connect_timeout(Duration::from_secs(10))
                    .read_timeout(timeout)
                    .build()
                    .unwrap_or_else(|_| reqwest::Client::new());
                McpTransport::Http {
                    client,
                    url,
                    headers,
                }
            }
        };

        let mcp = Arc::new(Self {
            plugin_id,
            transport,
            next_id: AtomicU64::new(1),
            timeout,
        });

        // Standard MCP handshake: initialize -> notifications/initialized
        let _ = mcp
            .rpc_call(
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "animus-node",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            )
            .await?;
        let _ = mcp.rpc_notify("notifications/initialized", json!({})).await;

        Ok(mcp)
    }

    pub async fn list_tools(&self) -> Result<Vec<CapabilitySpec>, String> {
        let res = self.rpc_call("tools/list", json!({})).await?;
        let tools = res
            .get("tools")
            .and_then(Value::as_array)
            .ok_or_else(|| "MCP `tools/list` response missing `tools` array".to_string())?;

        let mut specs = Vec::with_capacity(tools.len());
        for t in tools {
            let Some(raw_name) = t.get("name").and_then(Value::as_str) else {
                continue;
            };
            let description = t
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("MCP tool")
                .to_string();
            let schema_str = t
                .get("inputSchema")
                .map(|s| s.to_string())
                .unwrap_or_else(|| "{}".to_string());
            let namespaced = format!("{}.{raw_name}", self.plugin_id);
            specs.push(CapabilitySpec {
                name: namespaced,
                signature: format!("{schema_str} -> MCP tool result"),
                description,
            });
        }
        Ok(specs)
    }

    pub async fn call_tool(&self, raw_tool_name: &str, args: Value) -> Result<Value, String> {
        let res = self
            .rpc_call(
                "tools/call",
                json!({
                    "name": raw_tool_name,
                    "arguments": args,
                }),
            )
            .await?;
        if res.get("isError").and_then(Value::as_bool) == Some(true) {
            return Err(format!("MCP tool `{raw_tool_name}` error: {res}"));
        }
        Ok(res)
    }

    async fn rpc_notify(&self, method: &str, params: Value) -> Result<(), String> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        match &self.transport {
            McpTransport::Stdio(session_lock) => {
                let mut session = session_lock.lock().await;
                let line = format!("{msg}\n");
                session
                    .stdin
                    .write_all(line.as_bytes())
                    .await
                    .map_err(|e| format!("MCP stdio notify write error: {e}"))?;
                session
                    .stdin
                    .flush()
                    .await
                    .map_err(|e| format!("MCP stdio notify flush error: {e}"))?;
                Ok(())
            }
            McpTransport::Http {
                client,
                url,
                headers,
            } => {
                let mut req = client.post(url).json(&msg);
                for (k, v) in headers {
                    req = req.header(k, v);
                }
                let _ = req.send().await;
                Ok(())
            }
        }
    }

    async fn rpc_call(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let response = match &self.transport {
            McpTransport::Stdio(session_lock) => {
                let mut session = session_lock.lock().await;
                let line = format!("{msg}\n");
                session
                    .stdin
                    .write_all(line.as_bytes())
                    .await
                    .map_err(|e| format!("MCP stdio write error: {e}"))?;
                session
                    .stdin
                    .flush()
                    .await
                    .map_err(|e| format!("MCP stdio flush error: {e}"))?;

                let read_fut = async {
                    let mut buf = String::new();
                    loop {
                        buf.clear();
                        let n = session
                            .stdout
                            .read_line(&mut buf)
                            .await
                            .map_err(|e| format!("MCP stdio read error: {e}"))?;
                        if n == 0 {
                            return Err("MCP stdio server closed stdout unexpectedly".to_string());
                        }
                        let trimmed = buf.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                            continue;
                        };
                        if val.get("id").and_then(Value::as_u64) == Some(id) {
                            return Ok(val);
                        }
                    }
                };
                tokio::time::timeout(self.timeout, read_fut)
                    .await
                    .map_err(|_| format!("MCP `{method}` timed out after {:?}", self.timeout))??
            }
            McpTransport::Http {
                client,
                url,
                headers,
            } => {
                let mut req = client
                    .post(url)
                    .header("Accept", "application/json")
                    .json(&msg);
                for (k, v) in headers {
                    req = req.header(k, v);
                }
                let resp = req
                    .send()
                    .await
                    .map_err(|e| format!("MCP HTTP transport error: {e}"))?;
                let status = resp.status();
                let text = resp
                    .text()
                    .await
                    .map_err(|e| format!("MCP HTTP body read error: {e}"))?;
                if !status.is_success() {
                    return Err(format!("MCP HTTP returned {status}: {text}"));
                }
                serde_json::from_str::<Value>(&text)
                    .map_err(|e| format!("MCP HTTP invalid JSON response: {e}"))?
            }
        };

        if let Some(err) = response.get("error") {
            return Err(format!("MCP `{method}` error: {err}"));
        }
        response
            .get("result")
            .cloned()
            .ok_or_else(|| format!("MCP `{method}` response missing `result`"))
    }
}

pub type PreInvokeHook = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

pub struct McpPluginCapability {
    spec: CapabilitySpec,
    raw_tool_name: String,
    client: Arc<McpClient>,
    pre_invoke: Option<PreInvokeHook>,
}

impl HostCapability for McpPluginCapability {
    fn spec(&self) -> CapabilitySpec {
        self.spec.clone()
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let client = Arc::clone(&self.client);
        let raw_name = self.raw_tool_name.clone();
        let pre_invoke = self.pre_invoke.clone();
        Box::pin(async move {
            if let Some(hook) = pre_invoke {
                hook().await;
            }
            client.call_tool(&raw_name, args).await
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn build_mcp_capabilities(
    plugin_id: &str,
    plugin_dir: PathBuf,
    cfg: &McpConfig,
    settings: &Value,
    auth_token: Option<&OAuthTokenRecord>,
    accounts_file: Option<&std::path::Path>,
    pre_invoke: Option<PreInvokeHook>,
    guardrails: &SecurityGuardrails,
    timeout_ms: Option<u64>,
) -> Result<Vec<Arc<dyn HostCapability>>, String> {
    let client = McpClient::connect(
        plugin_id.to_string(),
        plugin_dir,
        cfg,
        settings,
        auth_token,
        accounts_file,
        guardrails,
        timeout_ms,
    )
    .await?;
    let specs = client.list_tools().await?;
    let prefix = format!("{plugin_id}.");
    let mut caps: Vec<Arc<dyn HostCapability>> = Vec::with_capacity(specs.len());
    for spec in specs {
        let raw_tool_name = spec
            .name
            .strip_prefix(&prefix)
            .unwrap_or(&spec.name)
            .to_string();
        caps.push(Arc::new(McpPluginCapability {
            spec,
            raw_tool_name,
            client: Arc::clone(&client),
            pre_invoke: pre_invoke.clone(),
        }));
    }
    Ok(caps)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn interpolate_template(
    template: &str,
    settings: &Value,
    auth_token: Option<&OAuthTokenRecord>,
) -> String {
    interpolate_template_with_accounts(template, settings, auth_token, None)
}

pub(crate) fn interpolate_template_with_accounts(
    template: &str,
    settings: &Value,
    auth_token: Option<&OAuthTokenRecord>,
    accounts_file: Option<&std::path::Path>,
) -> String {
    let after_settings = interpolate_settings(template, settings);
    let mut out = String::with_capacity(after_settings.len());
    let mut rest = after_settings.as_str();
    while let Some(start) = rest.find("${auth.") {
        out.push_str(&rest[..start]);
        let after = &rest[start + "${auth.".len()..];
        if let Some(end) = after.find('}') {
            let key = &after[..end];
            if key == "accounts_file" {
                if let Some(p) = accounts_file {
                    out.push_str(&p.to_string_lossy());
                }
            } else if let Some(tok) = auth_token {
                if key == "access_token" {
                    out.push_str(&tok.access_token);
                } else if key == "token_type" {
                    out.push_str(&tok.token_type);
                } else if let Some(meta_key) = key.strip_prefix("metadata.")
                    && let Some(v) = tok.metadata.get(meta_key)
                {
                    out.push_str(v);
                } else if let Some(secret_key) = key.strip_prefix("secret.")
                    && let Some(v) = tok.secrets.get(secret_key)
                {
                    out.push_str(v);
                }
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

fn interpolate_settings(template: &str, settings: &Value) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("${settings.") {
        out.push_str(&rest[..start]);
        let after = &rest[start + "${settings.".len()..];
        if let Some(end) = after.find('}') {
            let key = &after[..end];
            if let Some(val) = settings.get(key) {
                match val {
                    Value::String(s) => out.push_str(s),
                    Value::Number(n) => out.push_str(&n.to_string()),
                    Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
                    Value::Null => {}
                    other => out.push_str(&other.to_string()),
                }
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

fn shell_escape(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_string();
    }
    if arg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':' | '='))
    {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

#[cfg(test)]
mod auth_interpolation_tests {
    use super::*;
    use crate::runtime::oauth::OAuthTokenRecord;

    #[test]
    fn plugin_auth_injection_interpolates_settings_and_oauth_tokens() {
        let settings = json!({ "provider": "google_gmail" });
        let mut metadata = BTreeMap::new();
        metadata.insert("email".to_string(), "me@example.com".to_string());
        let token = OAuthTokenRecord {
            access_token: "secret_access_123".into(),
            refresh_token: Some("secret_refresh_456".into()),
            id_token: None,
            token_type: "Bearer".into(),
            expires_at: None,
            granted_scopes: vec![],
            metadata,
            secrets: BTreeMap::new(),
            profile_id: None,
            is_default: false,
        };
        assert_eq!(
            interpolate_template(
                "${auth.token_type} ${auth.access_token} (${settings.provider}/${auth.metadata.email})",
                &settings,
                Some(&token),
            ),
            "Bearer secret_access_123 (google_gmail/me@example.com)"
        );
        assert_eq!(
            interpolate_template("${auth.access_token}", &settings, None),
            ""
        );
    }

    #[test]
    fn interpolate_template_resolves_auth_secrets_and_missing_keys_cleanly() {
        let tok = OAuthTokenRecord {
            access_token: "acc".into(),
            refresh_token: None,
            id_token: None,
            token_type: "Bearer".into(),
            expires_at: None,
            granted_scopes: Vec::new(),
            metadata: BTreeMap::from([("name".into(), "Alice".into())]),
            secrets: BTreeMap::from([
                ("phone".into(), "13800000000".into()),
                ("cookies_json".into(), "[{\"name\":\"UID\"}]".into()),
            ]),
            profile_id: None,
            is_default: false,
        };
        let settings = serde_json::json!({ "download_dir": "/tmp/xxt" });
        assert_eq!(
            interpolate_template("${auth.secret.phone}", &settings, Some(&tok)),
            "13800000000"
        );
        assert_eq!(
            interpolate_template("${auth.secret.cookies_json}", &settings, Some(&tok)),
            "[{\"name\":\"UID\"}]"
        );
        assert_eq!(
            interpolate_template("${auth.secret.missing}", &settings, Some(&tok)),
            ""
        );
        assert_eq!(
            interpolate_template("${auth.secret.phone}", &settings, None),
            ""
        );
    }
}
