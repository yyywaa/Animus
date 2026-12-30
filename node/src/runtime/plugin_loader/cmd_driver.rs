use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::runtime::oauth::{OAuthManager, OAuthOwner};
use crate::runtime::plugin::{BoxFuture, CapabilitySpec, HostCapability};
use crate::runtime::tools::guardrails::{SecurityGuardrails, build_guarded_shell_command};

const DEFAULT_CMD_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct PluginRuntimeAccess {
    pub inject_url: String,
    pub token: String,
}

/// Local script/CLI plugin capability using JSON stdin/stdout protocol,
/// wrapped in Animus's OS-level `SecurityGuardrails` and cleaned environment.
pub struct CommandPluginCapability {
    spec: CapabilitySpec,
    plugin_dir: PathBuf,
    data_dir: PathBuf,
    command: Vec<String>,
    settings: Value,
    auth: Option<(OAuthManager, OAuthOwner)>,
    runtime: Option<PluginRuntimeAccess>,
    guardrails: SecurityGuardrails,
    timeout: Duration,
}

impl CommandPluginCapability {
    pub fn new(
        spec: CapabilitySpec,
        plugin_dir: PathBuf,
        data_dir: PathBuf,
        command: Vec<String>,
        settings: Value,
        auth: Option<(OAuthManager, OAuthOwner)>,
        guardrails: SecurityGuardrails,
        timeout_ms: Option<u64>,
    ) -> Result<Self, String> {
        if command.is_empty() {
            return Err("command plugin must specify a non-empty `command` array".to_string());
        }
        Ok(Self {
            spec,
            plugin_dir,
            data_dir,
            command,
            settings,
            auth,
            runtime: None,
            guardrails,
            timeout: timeout_ms
                .map(Duration::from_millis)
                .unwrap_or(DEFAULT_CMD_TIMEOUT),
        })
    }

    pub fn with_runtime(mut self, runtime: PluginRuntimeAccess) -> Self {
        self.runtime = Some(runtime);
        self
    }
}

fn redact_secret(text: &str, secret: Option<&str>) -> String {
    match secret {
        Some(secret) if !secret.is_empty() => text.replace(secret, "[redacted]"),
        _ => text.to_string(),
    }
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

impl HostCapability for CommandPluginCapability {
    fn allows_owner_memory(&self) -> bool {
        self.settings.get("private_memory").and_then(Value::as_bool) == Some(true)
    }

    fn spec(&self) -> CapabilitySpec {
        self.spec.clone()
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_checked(args, &|| true)
    }

    fn invoke_checked<'a>(
        &'a self,
        args: Value,
        current: &'a (dyn Fn() -> bool + Sync),
    ) -> BoxFuture<'a, Result<Value, String>> {
        let plugin_dir = self.plugin_dir.clone();
        let data_dir = self.data_dir.clone();
        let command_line = self
            .command
            .iter()
            .map(|a| shell_escape(a))
            .collect::<Vec<_>>()
            .join(" ");
        let auth = self
            .auth
            .as_ref()
            .and_then(|(oauth, owner)| oauth.get_token(owner))
            .map(|record| {
                json!({
                    "access_token": record.access_token,
                    "token_type": record.token_type,
                    "metadata": record.metadata,
                })
            });
        let mut payload = json!({
            "tool": self.spec.name,
            "args": args,
            "settings": self.settings,
        });
        if let Some(auth) = auth {
            payload["auth"] = auth;
        }
        if let Some(runtime) = &self.runtime {
            payload["runtime"] = json!({
                "inject_url": runtime.inject_url,
                "token": runtime.token,
            });
        }
        let payload = payload.to_string();
        let runtime_token = self.runtime.as_ref().map(|runtime| runtime.token.clone());
        let guardrails = self.guardrails.clone();
        let timeout = self.timeout;
        let tool_name = self.spec.name.clone();

        Box::pin(async move {
            // The dedicated systemd unit is shared across roles and reloads.
            // Fail fast before spawning, including for concurrent JS promises.
            static QQ_SLOT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
            let qq = tool_name.starts_with("qq.") && !tool_name.ends_with(".handle_webhook");
            let _slot = if qq {
                Some(
                    QQ_SLOT
                        .try_lock()
                        .map_err(|_| "QQ busy. Wait for the previous call to finish.")?,
                )
            } else {
                None
            };
            let mut cmd = build_guarded_shell_command(&command_line, &guardrails);
            cmd.current_dir(&plugin_dir)
                .env("ANIMUS_PLUGIN_DATA_DIR", &data_dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let mut child = cmd
                .spawn()
                .map_err(|e| format!("failed to spawn command plugin `{tool_name}`: {e}"))?;

            let output = tokio::time::timeout(timeout, async {
                let mut stdin = child.stdin.take().ok_or("Missing command stdin")?;
                stdin.write_all(payload.as_bytes()).await.map_err(|e| e.to_string())?;
                if qq {
                    // Leave stdin open while the service logs in. Cancellation drops
                    // the pipe, so the worker sees EOF instead of permission to send.
                    stdin.write_all(b"\n").await.map_err(|e| e.to_string())?;
                    let stdout = child.stdout.as_mut().ok_or("Missing QQ stdout")?;
                    match stdout.read_u8().await {
                        Ok(b'?') if current() => {
                            stdin.write_all(b"Y").await.map_err(|e| e.to_string())?;
                        }
                        Ok(b'?') => {} // Closing stdin denies the request.
                        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {}
                        _ => return Err("Invalid QQ readiness response".to_string()),
                    }
                }
                drop(stdin);
                child.wait_with_output().await.map_err(|e| format!("command plugin `{tool_name}` wait error: {e}"))
            }).await.map_err(|_| format!("command plugin `{tool_name}` timed out after {timeout:?}. Verify delivery before retrying."))??;

            if !output.status.success() {
                let stderr = redact_secret(
                    String::from_utf8_lossy(&output.stderr).trim(),
                    runtime_token.as_deref(),
                );
                return Err(format!(
                    "command plugin `{tool_name}` exited with {}: {}",
                    output.status,
                    if stderr.is_empty() {
                        "(no stderr)".to_string()
                    } else {
                        stderr
                    }
                ));
            }

            let stdout = redact_secret(
                String::from_utf8_lossy(&output.stdout).trim(),
                runtime_token.as_deref(),
            );
            if stdout.is_empty() {
                return Ok(Value::Null);
            }
            serde_json::from_str::<Value>(&stdout).or_else(|_| Ok(json!({ "output": stdout })))
        })
    }
}

pub fn build_command_capabilities(
    plugin_dir: &PathBuf,
    data_dir: &Path,
    command: &[String],
    specs: &[CapabilitySpec],
    settings: &Value,
    auth: Option<(OAuthManager, OAuthOwner)>,
    runtime: Option<PluginRuntimeAccess>,
    guardrails: &SecurityGuardrails,
    timeout_ms: Option<u64>,
) -> Result<Vec<Arc<dyn HostCapability>>, String> {
    let mut caps: Vec<Arc<dyn HostCapability>> = Vec::with_capacity(specs.len());
    for spec in specs {
        let mut cap = CommandPluginCapability::new(
            spec.clone(),
            plugin_dir.clone(),
            data_dir.to_path_buf(),
            command.to_vec(),
            settings.clone(),
            auth.clone(),
            guardrails.clone(),
            timeout_ms,
        )?;
        if let Some(runtime) = runtime.clone() {
            cap = cap.with_runtime(runtime);
        }
        caps.push(Arc::new(cap));
    }
    Ok(caps)
}
