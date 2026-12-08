use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rquickjs::function::Async;
use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, Function, Promise};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::runtime::plugin::{BoxFuture, CapabilitySpec, HostCapability, PluginRegistry};

const JS_PLUGIN_MEMORY_BYTES: usize = 32 * 1024 * 1024;
const DEFAULT_JS_PLUGIN_TIMEOUT: Duration = Duration::from_secs(30);

/// Pure JS plugin capability: executes an exported function from the plugin's
/// entry JS file inside a capability-restricted QuickJS runtime. The function
/// receives `(args, { settings, callTool })` and may compose other registered
/// capabilities via `await callTool(name, args)`.
pub struct JsPluginCapability {
    spec: CapabilitySpec,
    export_key: String,
    source_code: String,
    settings: Value,
    registry: PluginRegistry,
    timeout: Duration,
}

impl JsPluginCapability {
    pub fn from_entry_file(
        entry_path: &Path,
        spec: CapabilitySpec,
        export_key: String,
        settings: Value,
        registry: PluginRegistry,
        timeout_ms: Option<u64>,
    ) -> Result<Self, String> {
        let source_code = std::fs::read_to_string(entry_path)
            .map_err(|e| format!("failed to read JS plugin entry `{}`: {e}", entry_path.display()))?;
        let timeout = timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(DEFAULT_JS_PLUGIN_TIMEOUT);
        Ok(Self {
            spec,
            export_key,
            source_code,
            settings,
            registry,
            timeout,
        })
    }
}

impl HostCapability for JsPluginCapability {
    fn spec(&self) -> CapabilitySpec {
        self.spec.clone()
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_scope(args, None)
    }

    fn invoke_with_scope(
        &self,
        args: Value,
        character_id: Option<&str>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(args, character_id, None)
    }

    fn invoke_with_context(
        &self,
        args: Value,
        character_id: Option<&str>,
        experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let source_code = self.source_code.clone();
        let export_key = self.export_key.clone();
        let tool_name = self.spec.name.clone();
        let settings_json = self.settings.to_string();
        let args_json = args.to_string();
        let registry = self.registry.clone();
        let cid = character_id.map(String::from);
        let timeout = self.timeout;

        Box::pin(async move {
            let runtime =
                AsyncRuntime::new().map_err(|e| format!("failed to init QuickJS: {e}"))?;
            runtime.set_memory_limit(JS_PLUGIN_MEMORY_BYTES).await;

            let deadline = Instant::now() + timeout;
            runtime
                .set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)))
                .await;

            let context = AsyncContext::full(&runtime)
                .await
                .map_err(|e| format!("failed to create QuickJS context: {e}"))?;

            let run_future = context.async_with(async |ctx| {
                let globals = ctx.globals();
                let reg_for_js = registry.clone();
                let cid_for_js = cid.clone();
                let exp_for_js = experience_id;
                let call_fn = Function::new(
                    ctx.clone(),
                    Async(move |name: String, call_args_json: String| {
                        let reg = reg_for_js.clone();
                        let cid = cid_for_js.clone();
                        let exp_id = exp_for_js;
                        async move {
                            let outcome = match serde_json::from_str::<Value>(&call_args_json) {
                                Ok(parsed) => {
                                    match reg.invoke_in_experience(&name, parsed, cid, exp_id).await
                                    {
                                        Ok(val) => json!({ "ok": true, "value": val }),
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
                    globalThis.callTool = async (name, args = {}) => {
                        const raw = await __host_call_tool(String(name), JSON.stringify(args));
                        const env = JSON.parse(raw);
                        if (!env.ok) throw new Error(env.error || "tool call failed");
                        return env.value;
                    };
                    globalThis.console = { log: () => {}, warn: () => {}, error: () => {} };
                "#;
                ctx.eval::<(), _>(prelude)
                    .catch(&ctx)
                    .map_err(|e| format!("JS plugin prelude error: {e}"))?;

                let export_key_lit = serde_json::to_string(&export_key).unwrap();
                let tool_name_lit = serde_json::to_string(&tool_name).unwrap();
                let args_lit = serde_json::to_string(&args_json).unwrap();
                let settings_lit = serde_json::to_string(&settings_json).unwrap();

                let runner = format!(
                    r#"(async () => {{
                        const module = {{ exports: {{}} }};
                        const exports = module.exports;
                        {source_code}
                        const mod = module.exports;
                        const fn = (mod && typeof mod[{export_key_lit}] === "function")
                            ? mod[{export_key_lit}]
                            : (mod && typeof mod[{tool_name_lit}] === "function")
                                ? mod[{tool_name_lit}]
                                : (typeof mod === "function" ? mod : null);
                        if (!fn) {{
                            throw new Error("JS plugin does not export function " + {export_key_lit});
                        }}
                        const args = JSON.parse({args_lit});
                        const settings = JSON.parse({settings_lit});
                        const out = await fn(args, {{ settings, callTool: globalThis.callTool }});
                        return JSON.stringify(out === undefined ? null : out);
                    }})()"#
                );

                let promise: Promise = ctx
                    .eval(runner)
                    .catch(&ctx)
                    .map_err(|e| format!("JS plugin syntax/eval error: {e}"))?;

                let out_json: String = promise
                    .into_future()
                    .await
                    .catch(&ctx)
                    .map_err(|e| format!("JS plugin runtime error: {e}"))?;

                Ok::<String, String>(out_json)
            });

            let out_json = tokio::time::timeout(timeout, run_future)
                .await
                .map_err(|_| format!("JS plugin `{tool_name}` timed out after {timeout:?}"))?
                .map_err(|e| format!("QuickJS job error: {e}"))??;

            serde_json::from_str::<Value>(&out_json)
                .map_err(|e| format!("JS plugin `{tool_name}` returned invalid JSON: {e}"))
        })
    }
}

pub fn build_js_capabilities(
    plugin_dir: &Path,
    entry: &str,
    specs: &[(CapabilitySpec, String)],
    settings: &Value,
    registry: &PluginRegistry,
    timeout_ms: Option<u64>,
) -> Result<Vec<Arc<dyn HostCapability>>, String> {
    let entry_path = plugin_dir.join(entry);
    if !entry_path.is_file() {
        return Err(format!(
            "JS plugin entry `{}` not found",
            entry_path.display()
        ));
    }
    let mut caps: Vec<Arc<dyn HostCapability>> = Vec::with_capacity(specs.len());
    for (spec, export_key) in specs {
        let cap = JsPluginCapability::from_entry_file(
            &entry_path,
            spec.clone(),
            export_key.clone(),
            settings.clone(),
            registry.clone(),
            timeout_ms,
        )?;
        caps.push(Arc::new(cap));
    }
    Ok(caps)
}

/// Runs an optional plugin `configure(nextSettings)` export to validate or
/// normalize user-provided plugin settings before persisting them.
pub async fn invoke_js_configure(
    plugin_dir: &Path,
    entry: &str,
    export_name: &str,
    next_settings: Value,
    registry: &PluginRegistry,
    timeout_ms: Option<u64>,
) -> Result<Value, String> {
    let entry_path = plugin_dir.join(entry);
    let cap = JsPluginCapability::from_entry_file(
        &entry_path,
        CapabilitySpec {
            name: export_name.to_string(),
            signature: "{ ...settings } -> object".into(),
            description: "Plugin configuration validator".into(),
        },
        export_name.to_string(),
        next_settings.clone(),
        registry.clone(),
        timeout_ms,
    )?;
    let out = cap.invoke(next_settings.clone()).await?;
    if out.is_object() {
        Ok(out)
    } else {
        Ok(next_settings)
    }
}
