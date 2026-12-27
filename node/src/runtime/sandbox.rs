use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::function::Async;
use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, Function, Promise};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::core::{MediaAttachment, MediaKind};

use super::plugin::PluginRegistry;
use super::tools::fs::ANIMUS_MEDIA_FIELD;

pub const MAX_ATTACHMENTS_PER_EXEC: usize = 8;
pub const MAX_ATTACHMENT_BYTES_PER_EXEC: u64 = 20 * 1024 * 1024; // 20 MiB

#[derive(Debug, Clone)]
pub struct SandboxConfig {
    pub memory_limit_bytes: usize,
    /// Default soft execution timeout for `run_js` when caller does not specify one.
    pub default_timeout: Duration,
    /// Optional hard upper bound for caller-requested `timeout_ms` (`None` = no hard cap).
    pub max_timeout: Option<Duration>,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            memory_limit_bytes: 32 * 1024 * 1024, // 32 MiB
            default_timeout: Duration::from_secs(60),
            max_timeout: Some(Duration::from_secs(600)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxOutput {
    pub value_json: String,
    pub logs: Vec<String>,
    pub attachments: Vec<MediaAttachment>,
}

/// Capability-restricted QuickJS sandbox executor for Code Mode.
/// No filesystem/network access by default; only explicitly registered
/// host capabilities are reachable via `await callTool(name, args)`.
#[derive(Debug, Clone)]
pub struct JsSandbox {
    config: SandboxConfig,
}

impl JsSandbox {
    pub fn new(config: SandboxConfig) -> Self {
        Self { config }
    }

    pub async fn execute(
        &self,
        code: &str,
        plugins: PluginRegistry,
        cid_from_runtime: Option<String>,
    ) -> Result<SandboxOutput, String> {
        self.execute_with_timeout(code, plugins, None, cid_from_runtime)
            .await
    }

    pub async fn execute_with_timeout(
        &self,
        code: &str,
        plugins: PluginRegistry,
        timeout_override: Option<Duration>,
        cid_from_runtime: Option<String>,
    ) -> Result<SandboxOutput, String> {
        self.execute_in_experience(code, plugins, timeout_override, cid_from_runtime, None)
            .await
    }

    pub async fn execute_in_experience(
        &self,
        code: &str,
        plugins: PluginRegistry,
        timeout_override: Option<Duration>,
        cid_from_runtime: Option<String>,
        experience_id: Option<Uuid>,
    ) -> Result<SandboxOutput, String> {
        let mut effective_timeout = timeout_override.unwrap_or(self.config.default_timeout);
        if let Some(cap) = self.config.max_timeout {
            effective_timeout = effective_timeout.min(cap);
        }

        let runtime = AsyncRuntime::new().map_err(|e| format!("failed to init QuickJS: {e}"))?;
        runtime.set_memory_limit(self.config.memory_limit_bytes).await;

        let deadline = Instant::now() + effective_timeout;
        runtime
            .set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)))
            .await;

        let context = AsyncContext::full(&runtime)
            .await
            .map_err(|e| format!("failed to create QuickJS context: {e}"))?;

        let logs: Arc<Mutex<(Vec<String>, usize)>> = Arc::new(Mutex::new((Vec::new(), 0)));
        let logs_for_js = Arc::clone(&logs);
        let attachments: Arc<Mutex<(Vec<MediaAttachment>, u64)>> =
            Arc::new(Mutex::new((Vec::new(), 0)));
        let attachments_for_js = Arc::clone(&attachments);
        let code_owned = code.to_string();

        let run_future = context.async_with(async |ctx| {
            let globals = ctx.globals();

            let log_fn = Function::new(ctx.clone(), move |msg: String| {
                const MAX_LOG_LINES: usize = 256;
                const MAX_LOG_BYTES: usize = 64 * 1024;
                if let Ok(mut guard) = logs_for_js.lock()
                    && guard.0.len() < MAX_LOG_LINES
                    && guard.1 < MAX_LOG_BYTES
                {
                    let remaining = MAX_LOG_BYTES - guard.1;
                    let capped = if msg.len() > remaining {
                        let mut end = remaining;
                        while end > 0 && !msg.is_char_boundary(end) {
                            end -= 1;
                        }
                        msg[..end].to_string()
                    } else {
                        msg
                    };
                    guard.1 += capped.len();
                    guard.0.push(capped);
                }
            })
            .map_err(|e| format!("failed to bind __host_log: {e}"))?;
            globals
                .set("__host_log", log_fn)
                .map_err(|e| format!("failed to expose __host_log: {e}"))?;

            let plugins_for_js = plugins.clone();
            let cid_for_js = cid_from_runtime.clone();
            let exp_for_js = experience_id;
            let attachments_for_call = Arc::clone(&attachments_for_js);
            let call_fn = Function::new(
                ctx.clone(),
                Async(move |name: String, args_json: String| {
                    let reg = plugins_for_js.clone();
                    let cid = cid_for_js.clone();
                    let exp_id = exp_for_js;
                    let att_sink = Arc::clone(&attachments_for_call);
                    async move {
                        let outcome = match serde_json::from_str::<Value>(&args_json) {
                            Ok(parsed) => {
                                let requested_device = parsed
                                    .get("device")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(String::from);
                                match reg.invoke_in_experience(&name, parsed, cid, exp_id).await {
                                    Ok(mut val) => match extract_sideband_media(
                                        &mut val,
                                        requested_device,
                                        &att_sink,
                                    ) {
                                        Ok(()) => json!({ "ok": true, "value": val }),
                                        Err(err) => json!({ "ok": false, "error": err }),
                                    },
                                    Err(err) => json!({ "ok": false, "error": err }),
                                }
                            }
                            Err(e) => json!({
                                "ok": false,
                                "error": format!("invalid JSON args for `{name}`: {e}")
                            }),
                        };
                        outcome.to_string()
                    }
                }),
            )
            .map_err(|e| format!("failed to bind __host_call_tool: {e}"))?;
            globals
                .set("__host_call_tool", call_fn)
                .map_err(|e| format!("failed to expose __host_call_tool: {e}"))?;

            let prelude = r#"
                globalThis.console = {
                    log: (...args) => {
                        const text = args.map(a =>
                            typeof a === "string" ? a : JSON.stringify(a)
                        ).join(" ");
                        __host_log(text);
                    }
                };
                globalThis.callTool = async (name, args = {}) => {
                    const raw = await __host_call_tool(String(name), JSON.stringify(args));
                    const envelope = JSON.parse(raw);
                    if (!envelope.ok) {
                        throw new Error(envelope.error || "tool call failed");
                    }
                    return envelope.value;
                };
            "#;
            ctx.eval::<(), _>(prelude)
                .catch(&ctx)
                .map_err(|e| format!("sandbox prelude error: {e}"))?;

            let wrapped = format!(
                "(async () => {{\nconst __res = await (async () => {{\n{code_owned}\n}})();\nreturn JSON.stringify(__res === undefined ? null : __res);\n}})()"
            );

            let promise: Promise = ctx
                .eval(wrapped)
                .catch(&ctx)
                .map_err(|e| format!("JS syntax/eval error: {e}"))?;

            let value_json: String = promise
                .into_future()
                .await
                .catch(&ctx)
                .map_err(|e| format!("JS runtime error: {e}"))?;

            Ok::<String, String>(value_json)
        });

        let value_json = tokio::time::timeout(effective_timeout, run_future)
            .await
            .map_err(|_| format!("JS execution timed out after {effective_timeout:?}"))?
            .map_err(|e| format!("QuickJS job error: {e}"))??;

        let captured_logs = logs.lock().map(|g| g.0.clone()).unwrap_or_default();
        let captured_attachments = attachments
            .lock()
            .map(|g| g.0.clone())
            .unwrap_or_default();
        Ok(SandboxOutput {
            value_json,
            logs: captured_logs,
            attachments: captured_attachments,
        })
    }
}

fn extract_sideband_media(
    val: &mut Value,
    requested_device: Option<String>,
    sink: &Arc<Mutex<(Vec<MediaAttachment>, u64)>>,
) -> Result<(), String> {
    let Some(obj) = val.as_object_mut() else {
        return Ok(());
    };
    let Some(media) = obj.remove(ANIMUS_MEDIA_FIELD) else {
        return Ok(());
    };
    let items: Vec<Value> = match media {
        Value::Array(arr) => arr,
        other => vec![other],
    };
    let mut phone_images = obj
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(|msg| msg.get_mut("attachments")?.as_array_mut())
        .flatten()
        .filter(|att| att["attached"] == true);
    for media in items {
        let phone_image = phone_images.next();
        let kind_str = media
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("image");
        let kind = match kind_str {
            "image" => MediaKind::Image,
            other => return Err(format!("unsupported media attachment kind `{other}`")),
        };
        let mime_type = media
            .get("mime_type")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing `mime_type` in media attachment".to_string())?
            .to_string();
        let bytes = media
            .get("bytes")
            .and_then(Value::as_u64)
            .ok_or_else(|| "missing `bytes` in media attachment".to_string())?;
        let source_path = media
            .get("source_path")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing `source_path` in media attachment".to_string())?
            .to_string();
        let data_url = media
            .get("data_url")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing `data_url` in media attachment".to_string())?
            .to_string();

        let mut guard = sink
            .lock()
            .map_err(|_| "media attachment lock poisoned".to_string())?;
        let next_bytes = guard.1.saturating_add(bytes);
        let fits =
            guard.0.len() < MAX_ATTACHMENTS_PER_EXEC && next_bytes <= MAX_ATTACHMENT_BYTES_PER_EXEC;
        if let Some(image) = phone_image {
            if !fits {
                image["attached"] = json!(false);
                continue;
            }
            image["image_index"] = json!(guard.0.len() + 1);
        } else if !fits {
            return Err("Image attachment limit reached. Read separately.".into());
        }
        guard.1 = next_bytes;
        guard.0.push(MediaAttachment {
            kind,
            mime_type,
            bytes,
            source_path,
            source_device_id: requested_device.clone(),
            inline_data_url: Some(data_url),
        });
    }
    Ok(())
}
