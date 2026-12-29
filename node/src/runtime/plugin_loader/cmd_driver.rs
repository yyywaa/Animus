use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::runtime::plugin::{BoxFuture, CapabilitySpec, HostCapability};
use crate::runtime::tools::guardrails::{SecurityGuardrails, build_guarded_shell_command};

const DEFAULT_CMD_TIMEOUT: Duration = Duration::from_secs(30);

/// Local script/CLI plugin capability using JSON stdin/stdout protocol,
/// wrapped in Animus's OS-level `SecurityGuardrails` and cleaned environment.
pub struct CommandPluginCapability {
    spec: CapabilitySpec,
    plugin_dir: PathBuf,
    command: Vec<String>,
    settings: Value,
    guardrails: SecurityGuardrails,
    timeout: Duration,
}

impl CommandPluginCapability {
    pub fn new(
        spec: CapabilitySpec,
        plugin_dir: PathBuf,
        command: Vec<String>,
        settings: Value,
        guardrails: SecurityGuardrails,
        timeout_ms: Option<u64>,
    ) -> Result<Self, String> {
        if command.is_empty() {
            return Err("command plugin must specify a non-empty `command` array".to_string());
        }
        Ok(Self {
            spec,
            plugin_dir,
            command,
            settings,
            guardrails,
            timeout: timeout_ms
                .map(Duration::from_millis)
                .unwrap_or(DEFAULT_CMD_TIMEOUT),
        })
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
        let plugin_dir = self.plugin_dir.clone();
        let command_line = self
            .command
            .iter()
            .map(|a| shell_escape(a))
            .collect::<Vec<_>>()
            .join(" ");
        let payload = json!({
            "tool": self.spec.name,
            "args": args,
            "settings": self.settings,
        })
        .to_string();
        let guardrails = self.guardrails.clone();
        let timeout = self.timeout;
        let tool_name = self.spec.name.clone();

        Box::pin(async move {
            let mut cmd = build_guarded_shell_command(&command_line, &guardrails);
            cmd.current_dir(&plugin_dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let mut child = cmd
                .spawn()
                .map_err(|e| format!("failed to spawn command plugin `{tool_name}`: {e}"))?;

            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(payload.as_bytes())
                    .await
                    .map_err(|e| format!("failed to write stdin for `{tool_name}`: {e}"))?;
                let _ = stdin.shutdown().await;
            }

            let output = tokio::time::timeout(timeout, child.wait_with_output())
                .await
                .map_err(|_| format!("command plugin `{tool_name}` timed out after {timeout:?}"))?
                .map_err(|e| format!("command plugin `{tool_name}` wait error: {e}"))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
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

            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if stdout.is_empty() {
                return Ok(Value::Null);
            }
            serde_json::from_str::<Value>(&stdout)
                .or_else(|_| Ok(json!({ "output": stdout })))
        })
    }
}

pub fn build_command_capabilities(
    plugin_dir: &PathBuf,
    command: &[String],
    specs: &[CapabilitySpec],
    settings: &Value,
    guardrails: &SecurityGuardrails,
    timeout_ms: Option<u64>,
) -> Result<Vec<Arc<dyn HostCapability>>, String> {
    let mut caps: Vec<Arc<dyn HostCapability>> = Vec::with_capacity(specs.len());
    for spec in specs {
        caps.push(Arc::new(CommandPluginCapability::new(
            spec.clone(),
            plugin_dir.clone(),
            command.to_vec(),
            settings.clone(),
            guardrails.clone(),
            timeout_ms,
        )?));
    }
    Ok(caps)
}
