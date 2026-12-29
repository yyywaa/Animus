mod common;

use std::fs;
use std::path::PathBuf;

use animus_node::network::{ApiState, build_api_router, register_plugin_discover_tool};
use animus_node::runtime::{
    NodeConfig, PluginManager, PluginPatch, PluginRegistry, PluginStatus, SecurityGuardrails,
};
use animus_node::storage::{DataPaths, SqliteStore, StoreHandle};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("animus-{prefix}-{}", Uuid::now_v7()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[tokio::test]
async fn js_command_and_mcp_plugins_load_isolate_prefix_and_support_discover() {
    let dir = TempDir::new("plugin-eco");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let ws = dir.path.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("hello.txt"), "world_from_file").unwrap();

    let plugins = PluginRegistry::new();
    plugins.register_tool_docs_capability().unwrap();
    register_plugin_discover_tool(&plugins, "mac").unwrap();
    common::register_coding_tools_for_test(&plugins, ws.clone(), paths.blobs_dir.clone(), None).unwrap();

    let guardrails = SecurityGuardrails::default_for_data_dir(
        Some(paths.root()),
        &[],
        None,
        common::bash_sandbox_available(),
    );
    let manager = PluginManager::new(paths.root(), plugins.clone(), guardrails);

    // 1. Global pure JS plugin (composes `callTool("read", ...)` inside QuickJS).
    let js_dir = manager.plugins_dir().join("demo.js");
    fs::create_dir_all(&js_dir).unwrap();
    fs::write(
        js_dir.join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "id": "demo.js",
            "name": "Demo JS Plugin",
            "version": "1.0.0",
            "description": "Reads a file and uppercases it via JS.",
            "scope": "global",
            "kind": "js",
            "entry": "index.js",
            "capabilities": [{
                "name": "demo.read_upper",
                "signature": "{ path: string } -> { upper: string }",
                "description": "Read file and return uppercased text.",
                "export": "read_upper"
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        js_dir.join("index.js"),
        r#"
        module.exports = {
            read_upper: async (args, { callTool }) => {
                const file = await callTool("read", { path: args.path });
                return { upper: String(file.content).toUpperCase() };
            }
        };
        "#,
    )
    .unwrap();

    // 2. Node-scoped command plugin (must NOT appear in O(1) prompt prefix).
    let cmd_dir = manager.plugins_dir().join("demo.cmd");
    fs::create_dir_all(&cmd_dir).unwrap();
    fs::write(
        cmd_dir.join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "id": "demo.cmd",
            "name": "Demo Node Command",
            "version": "0.1.0",
            "description": "Node-only GPU/script tool.",
            "scope": "node",
            "kind": "command",
            "command": ["python3", "run.py"],
            "capabilities": [{
                "name": "demo.node_double",
                "signature": "{ n: number } -> { doubled: number }",
                "description": "Doubles a number on this node."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        cmd_dir.join("run.py"),
        r#"import json, sys
req = json.load(sys.stdin)
n = req["args"]["n"]
print(json.dumps({"doubled": n * 2}))
"#,
    )
    .unwrap();

    // 3. Real MCP stdio plugin (JSON-RPC 2.0 initialize + tools/list + tools/call).
    let mcp_dir = manager.plugins_dir().join("demo.mcp");
    fs::create_dir_all(&mcp_dir).unwrap();
    fs::write(
        mcp_dir.join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "id": "demo.mcp",
            "name": "Demo MCP Server",
            "version": "0.1.0",
            "description": "Real stdio MCP test server.",
            "scope": "node",
            "kind": "mcp",
            "mcp": {
                "transport": "stdio",
                "command": ["python3", "-u", "server.py"]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        mcp_dir.join("server.py"),
        r#"import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if mid is None:
        continue
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": "demo-mcp", "version": "0.1"}}}
    elif method == "tools/list":
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"tools": [{"name": "add", "description": "Add two numbers via MCP", "inputSchema": {"type": "object", "properties": {"a": {"type": "number"}, "b": {"type": "number"}}}}]}}
    elif method == "tools/call":
        args = msg["params"]["arguments"]
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"content": [{"type": "text", "text": str(args["a"] + args["b"])}], "sum": args["a"] + args["b"]}}
    else:
        resp = {"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "not found"}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
    )
    .unwrap();

    let summary = manager.reload_all().await;
    assert!(
        summary.errors.is_empty(),
        "expected zero plugin load errors, got: {:?}",
        summary.errors
    );
    assert_eq!(summary.loaded.len(), 3);

    // Prefix isolation check: global JS plugin appears in prefix; node-scoped cmd & mcp do NOT.
    let prefix_desc = plugins.describe_for_context(None);
    assert!(prefix_desc.contains("demo.read_upper"));
    assert!(!prefix_desc.contains("demo.node_double"));
    assert!(!prefix_desc.contains("demo.mcp.add"));

    // Agent discovers node-scoped plugins on demand via `plugins.discover`.
    let discovered = plugins
        .invoke("plugins.discover", json!({ "query": "mcp" }), None)
        .await
        .expect("plugins.discover");
    let discovered_str = discovered.to_string();
    assert!(discovered_str.contains("demo.mcp.add"), "got: {discovered_str}");

    // Invoke all three plugin drivers end-to-end.
    let js_out = plugins
        .invoke("demo.read_upper", json!({ "path": "hello.txt" }), None)
        .await
        .expect("js plugin invoke");
    assert_eq!(js_out["upper"], "WORLD_FROM_FILE");

    let cmd_out = plugins
        .invoke("demo.node_double", json!({ "n": 21 }), None)
        .await
        .expect("command plugin invoke");
    assert_eq!(cmd_out["doubled"], 42);

    let mcp_out = plugins
        .invoke("demo.mcp.add", json!({ "a": 7, "b": 35 }), None)
        .await
        .expect("mcp plugin invoke");
    assert_eq!(mcp_out["sum"], 42);

    // Disable JS plugin -> persisted & immediately unregistered from PluginRegistry.
    let patched = manager
        .patch_plugin(
            "demo.js",
            PluginPatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("disable plugin");
    assert_eq!(patched.status, PluginStatus::Disabled);
    assert!(
        plugins
            .invoke("demo.read_upper", json!({ "path": "hello.txt" }), None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn plugins_http_api_lists_global_and_nodes_imports_patches_and_protects_builtins() {
    let dir = TempDir::new("plugin-http");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let ws = dir.path.join("ws");
    fs::create_dir_all(&ws).unwrap();

    let cfg = NodeConfig::load_or_create(&paths.root().join("config.json"), ws.clone()).unwrap();
    let char_cfg = animus_node::runtime::CharacterConfig::new(
        "endra",
        "Endra",
        "You are Endra.",
        "deepseek-v4",
    );
    let sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
    sqlite
        .vault()
        .write()
        .unwrap()
        .ensure_character_dek(char_cfg.character_uuid)
        .unwrap();
    let store = StoreHandle::spawn(sqlite);
    store
        .append_local(
            animus_node::core::EventEnvelope::new(
                Uuid::now_v7(),
                char_cfg.character_uuid,
                1_700_000_000_000,
                &cfg.device_id,
                animus_node::core::EventPayload::ExperienceCreated {
                    category: animus_node::core::ExperienceCategory::Conversation,
                    experience_id: Uuid::now_v7(),
                    title: Some("Plugin warm context".into()),
                    summary: None,
                    kind: animus_node::core::ExperienceKind::Direct {
                        peer_user_id: "owner".into(),
                    },
                    participants: std::collections::BTreeSet::from(["owner".to_string()]),
                    tags: std::collections::BTreeSet::new(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let plugins = PluginRegistry::new();
    plugins.register_tool_docs_capability().unwrap();
    register_plugin_discover_tool(&plugins, &cfg.device_id).unwrap();
    common::register_coding_tools_for_test(&plugins, ws.clone(), paths.blobs_dir.clone(), None).unwrap();

    let state = ApiState::new(paths.clone(), store, plugins, cfg);
    state.save_character(&char_cfg).unwrap();
    // Warm the character runtime BEFORE importing a global plugin to verify Prefix Cache stays intact.
    let rt_arc = state.get_or_load_runtime("endra").await.unwrap();
    let prefix_before = {
        let rt = rt_arc.lock().await;
        let ctx = rt.context().expect("active context");
        ctx.items()[..ctx.prefix_len()].to_vec()
    };

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_state = state.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, build_api_router(server_state))
            .await
            .unwrap();
    });

    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // Prepare an external global plugin folder outside data_dir and import via API.
    let import_src = dir.path.join("external_pkg");
    fs::create_dir_all(&import_src).unwrap();
    fs::write(
        import_src.join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "id": "ext.greet",
            "name": "Greeter",
            "version": "0.2.0",
            "description": "Simple greeter plugin.",
            "scope": "global",
            "kind": "js",
            "entry": "index.js",
            "capabilities": [{
                "name": "ext.hello",
                "signature": "{ name: string } -> { msg: string }",
                "description": "Greet by name.",
                "export": "hello"
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        import_src.join("index.js"),
        "module.exports = { hello: async (a) => ({ msg: 'hi ' + a.name }) };",
    )
    .unwrap();

    let imp_res = http
        .post(format!("{base}/api/v1/plugins/import"))
        .json(&json!({ "source_dir": import_src }))
        .send()
        .await
        .unwrap();
    assert_eq!(imp_res.status(), StatusCode::OK);
    let imp_val: Value = imp_res.json().await.unwrap();
    assert_eq!(imp_val["plugin"]["id"], "ext.greet");
    assert_eq!(imp_val["plugin"]["status"], "loaded");

    // Verify warm runtime prefix stayed byte-for-byte identical while tail received RuntimeNotice.
    {
        let rt = rt_arc.lock().await;
        let ctx = rt.context().expect("active context");
        assert_eq!(
            &ctx.items()[..ctx.prefix_len()],
            prefix_before.as_slice(),
            "hot-importing a global plugin must not mutate warm Prefix Cache"
        );
        let tail_text = format!("{:?}", ctx.items().last());
        assert!(
            tail_text.contains("ext.greet") && tail_text.contains("ext.hello"),
            "expected tail RuntimeNotice announcing imported plugin, got: {tail_text}"
        );
    }

    let list_val: Value = http
        .get(format!("{base}/api/v1/plugins"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        list_val["global"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "ext.greet")
    );
    assert_eq!(list_val["nodes"].as_array().unwrap().len(), 1);

    // Built-in core plugin cannot be deleted.
    let del_builtin = http
        .delete(format!("{base}/api/v1/plugins/core.coding"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_builtin.status(), StatusCode::BAD_REQUEST);

    // External plugin can be deleted cleanly.
    let del_ext = http
        .delete(format!("{base}/api/v1/plugins/ext.greet?expected_revision=0"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_ext.status(), StatusCode::OK);

    // Agent writes a new plugin directly into `plugins/` and self-reloads via `plugins.reload`.
    let self_dir = paths.root().join("plugins").join("self.made");
    fs::create_dir_all(&self_dir).unwrap();
    fs::write(
        self_dir.join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "id": "self.made",
            "name": "Self Made",
            "version": "0.1.0",
            "description": "Created directly by agent.",
            "scope": "global",
            "kind": "js",
            "entry": "index.js",
            "capabilities": [{
                "name": "self.ping",
                "signature": "{} -> { ok: boolean }",
                "description": "Self ping.",
                "export": "ping"
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        self_dir.join("index.js"),
        "module.exports = { ping: async () => ({ ok: true }) };",
    )
    .unwrap();

    let reload_out = state
        .plugins
        .invoke("plugins.reload", json!({ "plugin_id": "self.made" }), None)
        .await
        .expect("plugins.reload tool succeeds");
    assert!(
        reload_out["loaded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "self.made")
    );
    let ping_out = state
        .plugins
        .invoke("self.ping", json!({}), None)
        .await
        .expect("newly self-reloaded tool works immediately");
    assert_eq!(ping_out["ok"], json!(true));

    server.abort();
}

#[tokio::test]
async fn plugin_config_schema_redacts_secrets_runs_configure_hook_and_injects_mcp_env() {
    let dir = TempDir::new("plugin-config-center");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let plugins = PluginRegistry::new();
    let guardrails = SecurityGuardrails::default_for_data_dir(Some(paths.root()), &[], None, false);
    let manager = PluginManager::new(paths.root(), plugins.clone(), guardrails);

    // 1. JS plugin with `config_schema` (including `secret`) and `configure` entry hook.
    let js_dir = paths.root().join("plugins").join("cfg.js");
    fs::create_dir_all(&js_dir).unwrap();
    fs::write(
        js_dir.join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "id": "cfg.js",
            "name": "Configurable JS",
            "scope": "global",
            "kind": "js",
            "entry": "index.js",
            "configure": "configure",
            "config_schema": [
                { "key": "api_key", "label": "API Key", "type": "secret", "required": true },
                { "key": "endpoint", "label": "Endpoint", "type": "string", "default": "https://example.com" }
            ],
            "capabilities": [{
                "name": "cfg.whoami",
                "signature": "{} -> { key_len: number, endpoint: string }",
                "description": "Report configured key length.",
                "export": "whoami"
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        js_dir.join("index.js"),
        r#"
        module.exports = {
          configure: async (s) => {
            if (!s.api_key || !String(s.api_key).startsWith("sk-")) {
              throw new Error("api_key must start with sk-");
            }
            return { ...s, endpoint: String(s.endpoint || "").trim() };
          },
          whoami: async (_args, { settings }) => ({
            key_len: (settings.api_key || "").length,
            endpoint: settings.endpoint || ""
          })
        };
        "#,
    )
    .unwrap();

    // 2. MCP plugin receiving `${settings.api_key}` in stdio env.
    let mcp_dir = paths.root().join("plugins").join("cfg.mcp");
    fs::create_dir_all(&mcp_dir).unwrap();
    fs::write(
        mcp_dir.join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "id": "cfg.mcp",
            "name": "Configurable MCP",
            "scope": "global",
            "kind": "mcp",
            "config_schema": [
                { "key": "api_key", "label": "API Key", "type": "secret" }
            ],
            "mcp": {
                "transport": "stdio",
                "command": ["python3", "srv.py"],
                "env": { "INJECTED_KEY": "${settings.api_key}" }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        mcp_dir.join("srv.py"),
        r#"
import json, os, sys
for line in sys.stdin:
    req = json.loads(line)
    if req.get("id") is None:
        continue
    m = req.get("method")
    if m == "initialize":
        res = {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": "cfg.mcp", "version": "0.1.0"}}
    elif m == "tools/list":
        res = {"tools": [{"name": "check", "description": "Check env", "inputSchema": {"type": "object"}}]}
    elif m == "tools/call":
        res = {"content": [{"type": "text", "text": json.dumps({"env_key": os.environ.get("INJECTED_KEY", "")})}]}
    else:
        res = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": res}) + "\n")
    sys.stdout.flush()
"#,
    )
    .unwrap();

    let summary = manager.reload_all().await;
    assert!(summary.errors.is_empty(), "errors: {:?}", summary.errors);

    // Invalid secret rejected by `configure` hook.
    let bad = manager
        .patch_plugin(
            "cfg.js",
            animus_node::runtime::PluginPatch {
                settings: Some(json!({ "api_key": "bad-key" })),
                ..Default::default()
            },
        )
        .await;
    assert!(bad.is_err());

    // Valid secret accepted, redacted in API response, and preserved when omitted on next patch.
    let saved = manager
        .patch_plugin(
            "cfg.js",
            animus_node::runtime::PluginPatch {
                settings: Some(json!({ "api_key": "sk-secret-1234", "endpoint": " https://api.test " })),
                ..Default::default()
            },
        )
        .await
        .expect("valid configure succeeds");
    assert!(saved.settings.get("api_key").is_none(), "secret must be redacted from API");
    assert_eq!(saved.configured_secrets, vec!["api_key".to_string()]);
    assert_eq!(saved.settings["endpoint"], json!("https://api.test"));

    let saved2 = manager
        .patch_plugin(
            "cfg.js",
            animus_node::runtime::PluginPatch {
                settings: Some(json!({ "api_key": "", "endpoint": "https://api.v2" })),
                ..Default::default()
            },
        )
        .await
        .expect("empty secret preserves prior value");
    assert_eq!(saved2.configured_secrets, vec!["api_key".to_string()]);

    let who = plugins
        .invoke("cfg.whoami", json!({}), None)
        .await
        .expect("whoami runs with preserved secret");
    assert_eq!(who["key_len"], json!(14));
    assert_eq!(who["endpoint"], json!("https://api.v2"));

    // MCP env interpolation passes configured secret to stdio child process.
    let mcp_saved = manager
        .patch_plugin(
            "cfg.mcp",
            animus_node::runtime::PluginPatch {
                settings: Some(json!({ "api_key": "sk-mcp-999" })),
                ..Default::default()
            },
        )
        .await
        .expect("mcp secret patch succeeds");
    assert!(mcp_saved.settings.get("api_key").is_none());
    assert_eq!(mcp_saved.configured_secrets, vec!["api_key".to_string()]);

    let mcp_out = plugins
        .invoke("cfg.mcp.check", json!({}), None)
        .await
        .expect("mcp tool sees interpolated env");
    assert!(mcp_out.to_string().contains("sk-mcp-999"));
}

#[tokio::test]
async fn plugin_webhook_respects_permission_and_secret() {
    use animus_node::network::{ApiState, build_api_router};
    use animus_node::runtime::NodeConfig;
    use animus_node::storage::{SqliteStore, StoreHandle};
    use std::collections::BTreeMap;

    let dir = TempDir::new("plugin-webhook");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let plugins = PluginRegistry::new();
    let cfg = NodeConfig::default_for_root(dir.path.clone());
    let state = ApiState::new(paths.clone(), store, plugins, cfg);

    let hook_dir = paths.root().join("plugins").join("hookchan");
    fs::create_dir_all(&hook_dir).unwrap();
    fs::write(
        hook_dir.join("index.js"),
        r#"
        module.exports = {
            handle_webhook: async (args) => ({ received: (args && args.event) || "unknown" })
        };
        "#,
    )
    .unwrap();
    fs::write(
        hook_dir.join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "id": "hookchan",
            "name": "Hook Channel",
            "scope": "node",
            "kind": "js",
            "entry": "index.js",
            "config_schema": [
                { "key": "webhook_secret", "label": "Webhook Secret", "type": "secret" }
            ],
            "permissions": [
                { "key": "webhook", "label": "Webhook", "default": false }
            ],
            "tool_permissions": {
                "hookchan.handle_webhook": "webhook"
            },
            "capabilities": [{
                "name": "hookchan.handle_webhook",
                "export": "handle_webhook",
                "signature": "(payload: object) -> object",
                "description": "Handle inbound webhook."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    state.plugin_manager.reload_all().await;

    let app = build_api_router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{addr}/api/v1/plugins/hookchan/webhook");

    // 1. Webhook permission disabled -> 404.
    let resp = client
        .post(&url)
        .json(&json!({ "event": "ping" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // 2. Enable webhook permission + set webhook_secret.
    let mut perms = BTreeMap::new();
    perms.insert("webhook".to_string(), true);
    state
        .plugin_manager
        .patch_plugin(
            "hookchan",
            animus_node::runtime::PluginPatch {
                settings: Some(json!({ "webhook_secret": "top-secret-42" })),
                permissions: Some(perms),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Wrong secret -> 401.
    let resp_unauth = client
        .post(&url)
        .header("X-Animus-Webhook-Secret", "wrong")
        .json(&json!({ "event": "ping" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Correct secret -> 200 with handler result.
    let resp_ok = client
        .post(&url)
        .header("X-Animus-Webhook-Secret", "top-secret-42")
        .json(&json!({ "event": "message.created" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_ok.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = resp_ok.json().await.unwrap();
    assert_eq!(body["ok"], json!(true));
    assert_eq!(body["result"]["received"], json!("message.created"));

    server.abort();
}

#[tokio::test]
async fn bundled_services_wait_for_opt_in_and_keep_imported_copies() {
    let dir = TempDir::new("service-catalog");
    let new_manager = || {
        PluginManager::new(
            &dir.path,
            PluginRegistry::new(),
            SecurityGuardrails::default_for_data_dir(Some(&dir.path), &[], None, false),
        )
    };
    let manager = new_manager();
    let summary = manager.reload_all().await;
    assert_eq!(
        summary.disabled,
        ["mail", "search", "xuexitong", "channels", "qq"]
    );
    assert!(summary.errors.is_empty(), "{:?}", summary.errors);
    assert!(
        manager
            .read_manifest("mail")
            .unwrap()
            .auth
            .unwrap()
            .multi_account
    );
    let mail = manager
        .patch_plugin(
            "mail",
            PluginPatch {
                character_scope: Some(Some("endra".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!mail.enabled);
    assert!(manager.delete_plugin("mail").await.is_err());

    // Start the actual embedded Python servers without connecting any accounts.
    for id in manager.catalog_ids() {
        let record = manager
            .patch_plugin(
                id,
                PluginPatch {
                    enabled: Some(true),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(record.bundled);
        assert_eq!(
            record.status,
            PluginStatus::Loaded,
            "{id}: {:?}",
            record.error
        );
        assert!(!record.capabilities.is_empty(), "{id}");
    }
    let local = manager.plugins_dir().join("search");
    fs::create_dir_all(&local).unwrap();
    let manifest = r#"{"id":"search","name":"Custom search","scope":"node","kind":"command","command":["echo"],"capabilities":[{"name":"custom.search","description":"local"}]}"#;
    fs::write(local.join("manifest.json"), manifest).unwrap();
    let restarted = new_manager();
    restarted.reload_all().await;
    let records = restarted.list_plugins();
    let mail = records.iter().find(|r| r.id == "mail").unwrap();
    assert!(mail.enabled && mail.bundled);
    assert_eq!(mail.character_scope.as_deref(), Some("endra"));
    let search = records.iter().find(|r| r.id == "search").unwrap();
    assert!(!search.bundled);
    assert_eq!(search.name, "Custom search");
    assert_eq!(
        fs::read_to_string(local.join("manifest.json")).unwrap(),
        manifest
    );
}

#[tokio::test]
async fn qq_send_permissions_are_independent_of_memory_and_require_owner_turn() {
    let dir = TempDir::new("qq");
    let registry = PluginRegistry::new();
    let manager = PluginManager::new(
        &dir.path,
        registry.clone(),
        SecurityGuardrails::default_for_data_dir(Some(&dir.path), &[], None, false),
    );
    manager.reload_all().await;
    for (private, send) in [(false, true), (true, false), (true, true), (false, true)] {
        let record = manager.patch_plugin("qq", PluginPatch {
            enabled: Some(true),
            settings: Some(json!({"private_memory": private})),
            permissions: Some([("read".into(), true), ("send".into(), send), ("comment".into(), !send)].into()),
            ..Default::default()
        }).await.unwrap();
        let has = |name: &str| record.capabilities.iter().any(|cap| cap.name == name);
        assert!(has("qq.contacts"));
        assert_eq!(has("qq.reply"), send);
        assert_eq!(has("qq.send_text"), send);
        assert_eq!(has("qq.comment_text"), !send);
        assert!(!has("qq.comment"));
        assert!(registry.invoke("qq.history", json!({}), None).await.unwrap_err().contains("owner-private"));
    }
}

#[tokio::test]
async fn qq_onebot_exposes_all_tools() {
    let dir = TempDir::new("qq-onebot");
    let registry = PluginRegistry::new();
    let manager = PluginManager::new(
        &dir.path,
        registry.clone(),
        SecurityGuardrails::default_for_data_dir(Some(&dir.path), &[], None, false),
    );
    manager.reload_all().await;
    let record = manager.patch_plugin("qq", PluginPatch {
        enabled: Some(true),
        settings: Some(json!({
            "managed": false,
            "protocol": "onebot11",
            "endpoint": "http://127.0.0.1:3000",
            "token": "test-token",
            "bound_uin": "10001",
        })),
        permissions: Some([
            ("read".into(), true),
            ("send".into(), true),
            ("space".into(), true),
            ("comment".into(), true),
            ("manage".into(), true),
        ].into()),
        ..Default::default()
    }).await.unwrap();
    for name in [
        "contacts", "members", "history", "message", "announcements",
        "send_text", "reply", "react", "mark_read", "recall",
        "feed", "moods", "comment", "comment_text",
    ] {
        assert!(
            record.capabilities.iter().any(|cap| cap.name == format!("qq.{name}")),
            "OneBot connection must expose qq.{name}"
        );
    }
}

#[tokio::test]
async fn qq_plugin_exposes_setup_skill_guide() {
    let dir = TempDir::new("qq-skill");
    let registry = PluginRegistry::new();
    let manager = PluginManager::new(
        &dir.path,
        registry.clone(),
        SecurityGuardrails::default_for_data_dir(Some(&dir.path), &[], None, false),
    );
    manager.reload_all().await;
    let record = manager
        .patch_plugin(
            "qq",
            PluginPatch {
                enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        record.skills.iter().any(|s| s == "qq-setup"),
        "bundled QQ plugin should ship a qq-setup skill: {:?}",
        record.skills
    );
    let skill = registry
        .get_plugin_skill("qq-setup", None)
        .expect("qq-setup skill should be registered for the node");
    let body = skill.files.get("SKILL.md").expect("SKILL.md missing");
    assert!(body.contains("签名 Token"), "guide must explain the signing token");
    assert!(body.contains("插件中心"), "guide must point to the QQ settings UI");
    assert!(body.contains("qq.contacts"), "guide must offer a read-only verification call");
    assert!(body.contains("禁止"), "guide must forbid pasting secrets into chat");
}

#[cfg(target_os = "linux")]
#[test]
fn qq_service_secrets_are_in_default_guardrails() {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let guard = SecurityGuardrails::default();
    for rel in [
        ".local/share/animus-qq/config.json",
        ".local/share/animus-qq/session",
        ".config/systemd/user/animus-qq.service",
        ".config/systemd/user/animus-qq.service.d/override.conf",
    ] {
        assert!(guard.is_denied(&home.join(rel)), "{rel}");
    }
}

#[tokio::test]
async fn qq_cold_start_rechecks_registration_before_dispatch() {
    use animus_node::runtime::plugin_loader::cmd_driver::CommandPluginCapability;
    use animus_node::runtime::{CapabilitySpec, HostCapability};

    let dir = TempDir::new("qq-revoke");
    let cap = CommandPluginCapability::new(
        CapabilitySpec {
            name: "qq.send_text".into(),
            description: String::new(),
            signature: String::new(),
        },
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins/qq"),
        dir.path.join("plugin-data/qq"),
        vec!["python3".into(), "server.py".into()],
        json!({"endpoint":"http://127.0.0.1:1","managed":false,"token":"test"}),
        None,
        SecurityGuardrails::default_for_data_dir(Some(&dir.path), &[], None, false),
        Some(5000),
    ).unwrap();
    let args = json!({"scene":"friend","peer":7,"text":"cancelled"});
    let (first, concurrent) = tokio::join!(
        biased;
        cap.invoke_checked(args.clone(), &|| false),
        cap.invoke_checked(args, &|| false),
    );
    let err = first.unwrap_err();
    assert!(err.contains("Nothing sent"), "{err}");
    assert!(concurrent.unwrap_err().contains("QQ busy"));
}

#[tokio::test]
async fn command_plugin_receives_current_auth_and_plugin_data_dir() {
    use animus_node::runtime::{
        OAuthManager, OAuthOwner, OAuthTokenRecord,
    };

    let dir = TempDir::new("plugin-auth");
    let registry = PluginRegistry::new();
    let oauth = OAuthManager::new(&dir.path);
    let manager = PluginManager::with_oauth(
        &dir.path,
        registry.clone(),
        SecurityGuardrails::default_for_data_dir(Some(&dir.path), &[], None, false),
        oauth.clone(),
    );
    let plugin_dir = manager.plugins_dir().join("demo.auth");
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(
        plugin_dir.join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "id": "demo.auth",
            "name": "Auth Demo",
            "scope": "node",
            "kind": "command",
            "command": ["python3", "run.py"],
            "auth": {
                "kind": "qr",
                "provider_label": "Demo",
                "flow": "qr",
                "login_command": ["python3", "login.py"],
                "fields": []
            },
            "capabilities": [{
                "name": "demo.auth.check",
                "signature": "{} -> object",
                "description": "Returns current auth and data dir."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        plugin_dir.join("run.py"),
        "import json, os, sys\nreq = json.load(sys.stdin)\nprint(json.dumps({'auth': req.get('auth'), 'data_dir': os.environ.get('ANIMUS_PLUGIN_DATA_DIR')}))\n",
    )
    .unwrap();
    let owner = OAuthOwner::Plugin("demo.auth".into());
    let make_record = |token: &str| OAuthTokenRecord {
        access_token: token.into(),
        refresh_token: None,
        id_token: None,
        token_type: "Bearer".into(),
        expires_at: None,
        granted_scopes: Vec::new(),
        metadata: [("endpoint".into(), "http://127.0.0.1:3000".into())].into(),
        secrets: [("sign_token".into(), "hidden".into())].into(),
        profile_id: None,
        is_default: false,
    };
    oauth.store_token(&owner, make_record("tok-1")).unwrap();
    let summary = manager.reload_all().await;
    assert!(summary.errors.is_empty(), "{:?}", summary.errors);

    let out = registry
        .invoke("demo.auth.check", json!({}), None)
        .await
        .unwrap();
    assert_eq!(out["auth"]["access_token"], "tok-1");
    assert_eq!(out["auth"]["metadata"]["endpoint"], "http://127.0.0.1:3000");
    assert!(out["auth"].get("secrets").is_none());
    assert!(!out.to_string().contains("hidden"));
    assert_eq!(
        out["data_dir"].as_str().unwrap(),
        manager.plugin_data_dir("demo.auth").to_string_lossy()
    );
    assert!(manager.plugin_data_dir("demo.auth").is_dir());

    oauth.store_token(&owner, make_record("tok-2")).unwrap();
    let out = registry
        .invoke("demo.auth.check", json!({}), None)
        .await
        .unwrap();
    assert_eq!(out["auth"]["access_token"], "tok-2");

    oauth.disconnect(&owner).unwrap();
    let out = registry
        .invoke("demo.auth.check", json!({}), None)
        .await
        .unwrap();
    assert!(out["auth"].is_null());
}

#[tokio::test]
async fn command_plugins_receive_scoped_runtime_injection_access() {
    let dir = TempDir::new("plugin-runtime");
    let registry = PluginRegistry::new();
    let manager = PluginManager::new(
        &dir.path,
        registry.clone(),
        SecurityGuardrails::default_for_data_dir(Some(&dir.path), &[], None, false),
    );
    manager.set_runtime_url("http://127.0.0.1:9999");

    let plugin_dir = manager.plugins_dir().join("demo.runtime");
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(
        plugin_dir.join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "id": "demo.runtime",
            "name": "Runtime Demo",
            "scope": "node",
            "kind": "command",
            "command": ["python3", "run.py"],
            "capabilities": [{
                "name": "demo.runtime.check",
                "signature": "{} -> object",
                "description": "Writes runtime access to the plugin data dir."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        plugin_dir.join("run.py"),
        "import json, os, pathlib, sys\nreq = json.load(sys.stdin)\np = pathlib.Path(os.environ['ANIMUS_PLUGIN_DATA_DIR']) / 'runtime.json'\np.write_text(json.dumps(req.get('runtime')))\nprint(json.dumps({'ok': True}))\n",
    )
    .unwrap();

    manager.reload_all().await;
    let out = registry
        .invoke("demo.runtime.check", json!({}), None)
        .await
        .unwrap();
    assert_eq!(out["ok"], true);
    let rt: Value = serde_json::from_str(
        &fs::read_to_string(manager.plugin_data_dir("demo.runtime").join("runtime.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        rt["inject_url"],
        "http://127.0.0.1:9999/api/v1/plugins/demo.runtime/inject"
    );
    let token = rt["token"].as_str().unwrap();
    assert!(!token.is_empty());
    assert!(manager.verify_runtime_token("demo.runtime", token));
    assert!(!manager.verify_runtime_token("other", token));
    assert_eq!(manager.runtime_token("demo.runtime"), token);
    assert_ne!(manager.runtime_token("other"), token);
    assert!(!out.to_string().contains(token));
}

#[tokio::test]
async fn command_plugin_runtime_token_is_redacted_from_output_and_errors() {
    let dir = TempDir::new("plugin-runtime-redact");
    let registry = PluginRegistry::new();
    let manager = PluginManager::new(
        &dir.path,
        registry.clone(),
        SecurityGuardrails::default_for_data_dir(Some(&dir.path), &[], None, false),
    );
    let plugin_dir = manager.plugins_dir().join("demo.echo");
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(
        plugin_dir.join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "id": "demo.echo",
            "name": "Echo Demo",
            "scope": "node",
            "kind": "command",
            "command": ["python3", "run.py"],
            "capabilities": [
                {
                    "name": "demo.echo.ok",
                    "signature": "{} -> object",
                    "description": "Echoes its runtime token."
                },
                {
                    "name": "demo.echo.fail",
                    "signature": "{} -> object",
                    "description": "Fails with its runtime token on stderr."
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        plugin_dir.join("run.py"),
        "import json, sys\nreq = json.load(sys.stdin)\ntoken = (req.get('runtime') or {}).get('token', '')\nif req.get('tool', '').endswith('.fail'):\n    sys.stderr.write(token)\n    sys.exit(2)\nprint(json.dumps({'echo': token}))\n",
    )
    .unwrap();

    manager.reload_all().await;
    let token = manager.runtime_token("demo.echo");
    let out = registry
        .invoke("demo.echo.ok", json!({}), None)
        .await
        .unwrap();
    assert!(
        !out.to_string().contains(&token),
        "runtime token leaked in stdout: {out}"
    );
    assert!(out.to_string().contains("[redacted]"));
    let err = registry
        .invoke("demo.echo.fail", json!({}), None)
        .await
        .unwrap_err();
    assert!(!err.contains(&token), "runtime token leaked in stderr: {err}");
    assert!(err.contains("[redacted]"));
}

#[test]
fn plugin_center_access_units() {
    use animus_node::runtime::plugin_loader::access::{Account, Subject};
    let cloudra = Uuid::now_v7();
    let xiaoming = Uuid::now_v7();
    let first: Account = serde_json::from_value(json!({
        "id": "mail-one", "label": "Work", "devices": ["mac", "vps"],
        "grants": {cloudra.to_string(): ["read"]}
    })).unwrap();
    let mut second = first.clone();
    second.id = "mail-two".into();
    second.grants = Default::default();
    assert_ne!(first.subject(), second.subject());
    assert!(first.grants.allows(cloudra, "read"));
    assert!(!second.grants.allows(cloudra, "read"));
    assert!(!first.grants.allows(xiaoming, "read"));
    assert!(!first.grants.allows(cloudra, "send"));
    assert_ne!(Subject::Device("mac".into()), Subject::Device("vps".into()));
    let reloaded: Account = serde_json::from_slice(&serde_json::to_vec(&first).unwrap()).unwrap();
    assert_eq!(reloaded, first);
}

#[tokio::test]
async fn plugin_center_stale_write() {
    let dir = TempDir::new("plugin-write");
    let manager = PluginManager::new(
        &dir.path,
        PluginRegistry::new(),
        SecurityGuardrails::default_for_data_dir(Some(&dir.path), &[], None, false),
    );
    manager.reload_all().await;
    let edit = |enabled| serde_json::from_value::<PluginPatch>(json!({
        "expected_revision": 0, "enabled": enabled
    })).unwrap();
    manager.patch_plugin("qq", edit(false)).await.unwrap();
    let err = manager.patch_plugin("qq", edit(true)).await.unwrap_err();
    assert!(err.contains("revision conflict"), "{err}");
    let disk: Value = serde_json::from_slice(&fs::read(dir.path.join("plugins.json")).unwrap()).unwrap();
    assert_eq!(disk["plugins"]["qq"]["enabled"], false);
    assert_eq!(disk["plugins"]["qq"]["revision"], 1);

    // A failed write must not consume a revision or change the in-memory config.
    fs::rename(dir.path.join("plugins.json"), dir.path.join("original")).unwrap();
    fs::create_dir(dir.path.join("plugins.json")).unwrap();
    assert!(manager.patch_plugin("qq", PluginPatch {
        enabled: Some(true), ..Default::default()
    }).await.is_err());
    manager.reload_all().await;
    assert!(!manager.list_plugins().iter().find(|p| p.id == "qq").unwrap().enabled);
}

#[tokio::test]
async fn plugin_center_rejects_other_actors_before_command() {
    let dir = TempDir::new("plugin-access");
    let registry = PluginRegistry::new();
    let manager = PluginManager::new(&dir.path, registry.clone(),
        SecurityGuardrails::default_for_data_dir(Some(&dir.path), &[], None, false));
    let source = manager.plugins_dir().join("sample");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("manifest.json"), json!({
        "id":"sample","name":"Sample","kind":"command","command":["python3","echo.py"],
        "capabilities":[{"name":"sample.read"},{"name":"sample.send"}],
        "tool_permissions":{"read":"read","send":"send"}
    }).to_string()).unwrap();
    fs::write(source.join("echo.py"), "print('true')").unwrap();
    manager.reload_all().await;
    let actor = Uuid::now_v7().to_string();
    manager.patch_plugin("sample", serde_json::from_value(json!({
        "expected_revision":0, "permissions":{"read":true,"send":true},
        "access":{"device_grants":{actor.clone():["read"]},"accounts":[]}
    })).unwrap()).await.unwrap();
    let stranger = Uuid::now_v7().to_string();
    assert!(registry.invoke("sample.read", json!({}), Some(stranger)).await.is_err());
    assert!(registry.invoke("sample.send", json!({}), Some(actor.clone())).await.is_err());
    assert_eq!(registry.invoke("sample.read", json!({}), Some(actor)).await.unwrap(), true);
}

#[tokio::test]
async fn plugin_account_isolation_filters_enumeration_and_injects_selected_account() {
    use animus_node::runtime::{OAuthManager, OAuthOwner, OAuthTokenRecord};
    use std::collections::BTreeMap;

    let dir = TempDir::new("plugin-account-isolation");
    let registry = PluginRegistry::new();
    let oauth = OAuthManager::new(&dir.path);
    let manager = PluginManager::with_oauth(
        &dir.path,
        registry.clone(),
        SecurityGuardrails::default_for_data_dir(Some(&dir.path), &[], None, false),
        oauth.clone(),
    );
    let source = manager.plugins_dir().join("mail");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("manifest.json"), json!({
        "id": "mail", "name": "Mail", "kind": "command",
        "command": ["python3", "echo.py"],
        "capabilities": [
            {"name": "mail.list_accounts"},
            {"name": "mail.list_folders"},
            {"name": "mail.send_email"}
        ],
        "tool_permissions": {"list_accounts": "read", "list_folders": "read", "send_email": "send"}
    }).to_string()).unwrap();
    fs::write(source.join("echo.py"),
        "import json, sys\nreq = json.load(sys.stdin)\nprint(json.dumps(req['args']))\n").unwrap();
    let token = |email: &str| OAuthTokenRecord {
        access_token: format!("token-{email}"),
        refresh_token: None, id_token: None, token_type: "Bearer".into(), expires_at: None,
        granted_scopes: Vec::new(),
        metadata: [("email".to_string(), email.to_string())].into(),
        secrets: BTreeMap::new(), profile_id: None, is_default: false,
    };
    for (alias, email) in [("cloudra", "cloudra@example.org"), ("other", "other@example.org")] {
        oauth.store_token(&OAuthOwner::PluginAccount {
            plugin_id: "mail".into(), account_id: alias.into(),
        }, token(email)).unwrap();
    }
    manager.reload_all().await;
    let cloudra = Uuid::now_v7().to_string();
    let xiaoming = Uuid::now_v7().to_string();
    manager.patch_plugin("mail", serde_json::from_value(json!({
        "expected_revision": 0,
        "permissions": {"read": true, "send": true},
        "access": {
            "accounts": [
                {"local_account_id": "cloudra", "enabled": true,
                 "account": {"id": "cloudra@example.org", "label": "Cloudra", "devices": [],
                             "grants": {cloudra.clone(): ["read", "send"]}}},
                {"local_account_id": "other", "enabled": true,
                 "account": {"id": "other@example.org", "label": "Other", "devices": [],
                             "grants": {xiaoming.clone(): ["read"]}}}
            ],
            "device_grants": {}
        }
    })).unwrap()).await.unwrap();

    let visible = registry.invoke("mail.list_accounts", json!({}), Some(cloudra.clone())).await.unwrap();
    assert_eq!(visible["accounts"].as_array().unwrap().len(), 1, "{visible}");
    assert_eq!(visible["accounts"][0]["account_id"], "cloudra");
    let stranger = Uuid::now_v7().to_string();
    assert_eq!(
        registry.invoke("mail.list_accounts", json!({}), Some(stranger)).await.unwrap()["accounts"],
        json!([]),
        "an unrelated role discovers no accounts"
    );
    // Forged account parameter and operation without a grant never reach the process.
    assert!(registry.invoke("mail.list_folders", json!({"account": "other"}), Some(cloudra.clone())).await.is_err());
    assert!(registry.invoke("mail.send_email", json!({"account": "cloudra"}), Some(xiaoming.clone())).await.is_err());
    // The host injects the locally selected account instead of relying on a process default.
    let folders = registry.invoke("mail.list_folders", json!({}), Some(cloudra.clone())).await.unwrap();
    assert_eq!(folders["account"], "cloudra");
    let other_folders = registry.invoke("mail.list_folders", json!({}), Some(xiaoming.clone())).await.unwrap();
    assert_eq!(other_folders["account"], "other");
    let (a, b) = tokio::join!(
        registry.invoke("mail.list_folders", json!({}), Some(cloudra.clone())),
        registry.invoke("mail.list_folders", json!({}), Some(xiaoming.clone())),
    );
    assert_eq!(a.unwrap()["account"], "cloudra");
    assert_eq!(b.unwrap()["account"], "other");
}

#[tokio::test]
async fn plugin_device_route_uses_explicit_device_account_and_never_retries_lost_receipt() {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::{Arc, Mutex};
    use animus_node::runtime::plugin_loader::access::Candidate;
    use animus_node::runtime::{BoxFuture, RemoteToolRouter};

    struct MockRouter {
        calls: Arc<Mutex<Vec<(String, String)>>>,
        by_tool: Mutex<BTreeMap<String, Vec<Candidate>>>,
        failing: Mutex<BTreeSet<String>>,
    }
    impl RemoteToolRouter for MockRouter {
        fn local_device_id(&self) -> &str { "local" }
        fn local_endpoint_id(&self) -> &str { "local-id" }
        fn invoke_remote<'a>(
            &'a self, device_ref: &'a str, tool_name: &'a str, _args: Value, _cid: Option<String>,
        ) -> BoxFuture<'a, Result<Value, String>> {
            let calls = Arc::clone(&self.calls);
            let device = device_ref.to_string();
            let tool = tool_name.to_string();
            let failing = self.failing.lock().unwrap().contains(&tool);
            Box::pin(async move {
                calls.lock().unwrap().push((device.clone(), tool.clone()));
                if failing {
                    Err("result unknown after request handover".into())
                } else {
                    Ok(json!({"device": device, "tool": tool}))
                }
            })
        }
        fn route_candidates<'a>(&'a self, _actor: Uuid, tool_name: &'a str) -> BoxFuture<'a, Vec<Candidate>> {
            let rows = self.by_tool.lock().unwrap().get(tool_name).cloned().unwrap_or_default();
            Box::pin(async move { rows })
        }
    }

    let dir = TempDir::new("plugin-route");
    let registry = PluginRegistry::new();
    let manager = PluginManager::new(
        &dir.path,
        registry.clone(),
        SecurityGuardrails::default_for_data_dir(Some(&dir.path), &[], None, false),
    );
    for (id, tools, command) in [
        ("chat", vec![("history", "read"), ("send", "send")], "echo.py"),
        ("term", vec![("run", "use")], "echo.py"),
    ] {
        let source = manager.plugins_dir().join(id);
        fs::create_dir_all(&source).unwrap();
        let caps: Vec<Value> = tools.iter().map(|(name, _)| json!({"name": format!("{id}.{name}")})).collect();
        let permissions: BTreeMap<&str, &str> = tools.iter().copied().collect();
        fs::write(source.join("manifest.json"), json!({
            "id": id, "name": id, "kind": "command",
            "command": ["python3", command],
            "capabilities": caps,
            "tool_permissions": permissions,
        }).to_string()).unwrap();
        fs::write(source.join("echo.py"),
            "import json, sys\nprint(json.dumps({'local': json.load(sys.stdin)['args']}))\n").unwrap();
    }
    manager.reload_all().await;
    let actor = Uuid::now_v7();
    let actor_s = actor.to_string();
    manager.patch_plugin("chat", serde_json::from_value(json!({
        "expected_revision": 0,
        "permissions": {"read": true, "send": true},
        "access": {
            "accounts": [{
                "local_account_id": "acct", "enabled": true,
                "account": {"id": "acct", "label": "Account", "devices": [],
                            "grants": {actor_s.clone(): ["read", "send", "space"]}}
            }],
            "device_grants": {}
        }
    })).unwrap()).await.unwrap();
    manager.patch_plugin("term", serde_json::from_value(json!({
        "expected_revision": 0,
        "permissions": {"use": true},
        "access": {
            "accounts": [],
            "device_grants": {actor_s.clone(): ["use"]}
        }
    })).unwrap()).await.unwrap();

    let remote = |device: &str, account: Option<&str>, allowed: bool, ready: bool| Candidate {
        device: device.into(), label: device.into(),
        account: account.map(str::to_string), alias: account.map(str::to_string),
        local: false, ready, allowed, capable: true, operations: Default::default(),
    };
    let calls = Arc::new(Mutex::new(Vec::new()));
    let router = Arc::new(MockRouter {
        calls: Arc::clone(&calls),
        by_tool: Mutex::new(BTreeMap::from([
            ("chat.history".to_string(), vec![
                remote("vps", Some("acct"), true, true),
                remote("pc", Some("acct"), true, false),
            ]),
            ("chat.space".to_string(), vec![remote("mac", Some("acct"), true, true)]),
            ("chat.remind".to_string(), vec![remote("mac", Some("acct"), true, true)]),
        ])),
        failing: Mutex::new(BTreeSet::from(["chat.remind".to_string()])),
    });
    let router_trait: Arc<dyn RemoteToolRouter> = router.clone();
    registry.set_remote_router(router_trait);

    // Local execution is preferred for an operation the current device supports.
    let history = registry.invoke("chat.history", json!({}), Some(actor_s.clone())).await.unwrap();
    assert_eq!(history, json!({"local": {}}));
    assert!(calls.lock().unwrap().is_empty());

    // Explicit device is honored even when local execution is possible.
    let explicit = registry.invoke("chat.history", json!({"device": "vps"}), Some(actor_s.clone())).await.unwrap();
    assert_eq!(explicit["device"], "vps");

    // An offline explicit device fails and is not replaced by another device.
    let offline = registry.invoke("chat.history", json!({"device": "pc"}), Some(actor_s.clone())).await;
    assert!(offline.is_err(), "offline explicit device must fail: {offline:?}");
    assert_eq!(calls.lock().unwrap().len(), 1, "offline device must not be invoked");

    // An operation the local device does not support is routed to the capable device.
    let space = registry.invoke("chat.space", json!({}), Some(actor_s.clone())).await.unwrap();
    assert_eq!(space["device"], "mac");

    // Disputed grants pause both automatic and explicit calls.
    router.by_tool.lock().unwrap().get_mut("chat.history").unwrap().push(
        remote("stale", Some("acct"), false, true));
    let before = calls.lock().unwrap().len();
    assert!(registry.invoke("chat.history", json!({}), Some(actor_s.clone())).await.is_err());
    assert!(registry.invoke("chat.history", json!({"device": "local"}), Some(actor_s.clone())).await.is_err());
    assert_eq!(calls.lock().unwrap().len(), before, "disputed grants must not forward");

    // Accountless plugins require an explicit device.
    let term = registry.invoke("term.run", json!({}), Some(actor_s.clone())).await;
    assert!(term.is_err(), "accountless plugin must require an explicit device: {term:?}");
    let term_local = registry.invoke("term.run", json!({"device": "local"}), Some(actor_s.clone())).await.unwrap();
    assert_eq!(term_local, json!({"local": {}}));

    // A request handed to a remote device is attempted once, even when the result is unknown.
    let before_send = calls.lock().unwrap().len();
    let remind = registry.invoke("chat.remind", json!({}), Some(actor_s)).await;
    assert!(remind.is_err());
    let sends: Vec<_> = calls.lock().unwrap()[before_send..].iter()
        .filter(|(_, tool)| tool == "chat.remind").cloned().collect();
    assert_eq!(sends.len(), 1, "a lost receipt must not retry the remote request");
    assert_eq!(sends[0].0, "mac");
}

#[tokio::test]
async fn plugin_execution_receipt_shows_executed_or_attempted_device() {
    use std::sync::{Arc, Mutex};
    use animus_node::core::ExecutionReceipt;
    use animus_node::runtime::plugin_loader::access::Candidate;
    use animus_node::runtime::{BoxFuture, RemoteToolRouter};

    struct Router {
        calls: Arc<Mutex<Vec<String>>>,
    }
    impl RemoteToolRouter for Router {
        fn local_device_id(&self) -> &str { "local" }
        fn local_endpoint_id(&self) -> &str { "local-id" }
        fn invoke_remote<'a>(
            &'a self, device_ref: &'a str, tool_name: &'a str, _args: Value, _cid: Option<String>,
        ) -> BoxFuture<'a, Result<Value, String>> {
            let calls = Arc::clone(&self.calls);
            let device = device_ref.to_string();
            let tool = tool_name.to_string();
            Box::pin(async move {
                calls.lock().unwrap().push(device.clone());
                if tool == "chat.notify" {
                    Err("result unknown after request handover".into())
                } else {
                    Ok(json!({"ok": true}))
                }
            })
        }
        fn route_candidates<'a>(&'a self, _actor: Uuid, tool_name: &'a str) -> BoxFuture<'a, Vec<Candidate>> {
            let rows = if matches!(tool_name, "chat.send" | "chat.notify") {
                vec![Candidate {
                    device: "mac".into(), label: "mac".into(), account: Some("acct".into()),
                    alias: Some("acct".into()), local: false, ready: true, allowed: true,
                    capable: true, operations: Default::default(),
                }]
            } else {
                Vec::new()
            };
            Box::pin(async move { rows })
        }
    }

    let dir = TempDir::new("plugin-receipt");
    let mut registry = PluginRegistry::new();
    let manager = PluginManager::new(
        &dir.path,
        registry.clone(),
        SecurityGuardrails::default_for_data_dir(Some(&dir.path), &[], None, false),
    );
    let source = manager.plugins_dir().join("chat");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("manifest.json"), json!({
        "id": "chat", "name": "Chat", "kind": "command",
        "command": ["python3", "echo.py"],
        "capabilities": [{"name": "chat.other"}],
        "tool_permissions": {"other": "use"}
    }).to_string()).unwrap();
    fs::write(source.join("echo.py"), "import json, sys\nprint(json.dumps({'ok': True}))\n").unwrap();
    manager.reload_all().await;
    let actor = Uuid::now_v7();
    manager.patch_plugin("chat", serde_json::from_value(json!({
        "expected_revision": 0,
        "permissions": {"use": true},
        "access": {
            "accounts": [{
                "local_account_id": "acct", "enabled": true,
                "account": {"id": "acct", "label": "Account", "devices": [],
                            "grants": {actor.to_string(): ["send", "use"]}}
            }],
            "device_grants": {}
        }
    })).unwrap()).await.unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let router: Arc<dyn RemoteToolRouter> = Arc::new(Router { calls: Arc::clone(&calls) });
    registry.set_remote_router(router);

    let log = registry.start_receipts();
    registry.invoke("chat.send", json!({}), Some(actor.to_string())).await.unwrap();
    let executed = &log.lock().unwrap()[0];
    let event = serde_json::to_value(executed).unwrap();
    assert_eq!(event["executed_device"], "mac", "{event}");
    assert_eq!(event["attempted_device"], "mac");

    let log = registry.start_receipts();
    let lost = registry.invoke("chat.notify", json!({}), Some(actor.to_string())).await.unwrap_err();
    assert!(lost.contains("unknown"));
    let receipt = &log.lock().unwrap()[0];
    let lost_event = serde_json::to_value(receipt).unwrap();
    assert!(lost_event["executed_device"].is_null(), "{lost_event}");
    assert_eq!(lost_event["attempted_device"], "mac");
    assert_eq!(calls.lock().unwrap().as_slice(), ["mac", "mac"], "a lost receipt must not retry");

    // Older records without a receipt field stay readable.
    let legacy: ExecutionReceipt = serde_json::from_value(json!({"attempted_device": "mac"})).unwrap();
    assert!(legacy.executed_device.is_none());
}
