use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use animus_node::network::{ApiState, build_api_router};
use animus_node::runtime::plugin_loader::cmd_driver::CommandPluginCapability;
use animus_node::runtime::{
    CapabilitySpec, HostCapability, NodeConfig, OAuthOwner, PluginRegistry, SecurityGuardrails,
};
use animus_node::storage::{DataPaths, SqliteStore, StoreHandle};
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

const FAKE_YOGURT_SCRIPT: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, threading, time
from http.server import BaseHTTPRequestHandler, HTTPServer

config = json.loads(pathlib.Path("config.json").read_text())
ready = pathlib.Path(os.environ["ANIMUS_PLUGIN_DATA_DIR"]) / "login-ready"
port = config["milky"]["http"]["port"]
token = config["milky"]["http"]["accessToken"]
uin = config["protocol"]["uin"]

class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if self.headers.get("Authorization") != "Bearer " + token:
            self.send_error(401)
            return
        if not ready.exists():
            self.send_error(503)
            return
        if self.path == "/api/get_login_info":
            pathlib.Path("session-store.json").write_text("{}")
            data = {"uin": uin}
        elif self.path == "/api/get_friend_list":
            time.sleep(1.0)
            data = {"friends": [{"user_id": 7, "nickname": "Alice"}]}
        else:
            self.send_error(404)
            return
        body = json.dumps({"status": "ok", "retcode": 0, "data": data}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

server = HTTPServer(("127.0.0.1", port), Handler)
threading.Thread(target=server.serve_forever, daemon=True).start()
print("二维码状态: WAITING_FOR_SCAN", flush=True)
print("https://example.test/qq-qr", flush=True)
while True:
    time.sleep(0.1)
"#;

struct Fixture {
    _dir: TempDir,
    state: ApiState,
    plugin_dir: PathBuf,
    data_dir: PathBuf,
    binary: PathBuf,
}

fn seed_fake_yogurt(plugin_dir: &Path, data_dir: &Path) -> Result<PathBuf, String> {
    let output = std::process::Command::new("python3")
        .arg("-c")
        .arg("import sys, pathlib; sys.path.insert(0, sys.argv[1]); import milky_runtime as m; print(m.binary_path(pathlib.Path(sys.argv[2])))")
        .arg(plugin_dir)
        .arg(data_dir)
        .output()
        .map_err(|e| format!("python3 unavailable: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    let binary = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    fs::create_dir_all(binary.parent().unwrap()).map_err(|e| e.to_string())?;
    fs::write(&binary, FAKE_YOGURT_SCRIPT).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    Ok(binary)
}

async fn setup_state() -> Result<Fixture, String> {
    let dir = TempDir::new("qq-e2e");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().map_err(|e| e.to_string())?;
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).map_err(|e| e.to_string())?);
    let cfg = NodeConfig::default_for_root(dir.path.clone());
    let state = ApiState::new(paths, store, PluginRegistry::new(), cfg);
    let summary = state.plugin_manager.reload_all().await;
    if !summary.errors.is_empty() {
        return Err(format!("plugin reload errors: {:?}", summary.errors));
    }
    let plugin_dir = state.plugin_manager.plugin_dir("qq");
    let data_dir = state
        .plugin_manager
        .ensure_plugin_data_dir("qq")
        .map_err(|e| e.to_string())?;
    let binary = seed_fake_yogurt(&plugin_dir, &data_dir)?;
    Ok(Fixture {
        _dir: dir,
        state,
        plugin_dir,
        data_dir,
        binary,
    })
}

fn tcp_open(port: u16) -> bool {
    let addr = format!("127.0.0.1:{port}").parse().unwrap();
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok()
}

fn endpoint_port(endpoint: &str) -> u16 {
    endpoint.rsplit(':').next().unwrap().trim_end_matches('/').parse().unwrap()
}

async fn wait_port_closed(port: u16) {
    let deadline = Instant::now() + Duration::from_secs(4);
    while tcp_open(port) {
        assert!(Instant::now() < deadline, "QQ endpoint still open on port {port}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_http_flow(
    client: &reqwest::Client,
    base: &str,
    flow_id: &str,
    mut predicate: impl FnMut(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let view: Value = client
            .get(format!("{base}/api/v1/oauth/flows/{flow_id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if predicate(&view) {
            return view;
        }
        assert!(Instant::now() < deadline, "timed out waiting for QQ flow: {view}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_oauth_flow(
    state: &ApiState,
    flow_id: &str,
    mut predicate: impl FnMut(&animus_node::runtime::OAuthFlowStatusView) -> bool,
) -> animus_node::runtime::OAuthFlowStatusView {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(view) = state.oauth.flow_status(flow_id)
            && predicate(&view)
        {
            return view;
        }
        assert!(Instant::now() < deadline, "timed out waiting for QQ flow");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn qq_login_api_and_logout_work_with_real_plugin_and_fake_yogurt() {
    let fx = match setup_state().await {
        Ok(fx) => fx,
        Err(err) if err.contains("Unsupported platform") => {
            eprintln!("skipping QQ e2e on unsupported platform: {err}");
            return;
        }
        Err(err) => panic!("QQ e2e setup failed: {err}"),
    };
    let app = build_api_router(fx.state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let resp = client
        .post(format!("{base}/api/v1/oauth/start"))
        .json(&json!({
            "owner": {"kind": "plugin", "id": "qq"},
            "fields": {"uin": "10001", "sign_token": "super-secret-sign"}
        }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.text().await.unwrap());
    let started: Value = resp.json().await.unwrap();
    let flow_id = started["flow_id"].as_str().unwrap().to_string();
    let first = wait_http_flow(&client, &base, &flow_id, |v| v["qr_url"].is_string()).await;
    assert_eq!(first["qr_url"], "https://example.test/qq-qr");
    assert!(!first.to_string().contains("super-secret-sign"));
    fs::write(fx.data_dir.join("login-ready"), "go").unwrap();
    wait_http_flow(&client, &base, &flow_id, |v| v["status"] == "completed").await;

    let owner = OAuthOwner::Plugin("qq".into());
    let record = fx.state.oauth.get_token(&owner).unwrap();
    assert!(!record.access_token.is_empty());
    assert_eq!(record.metadata["account_hint"], "10001");
    let plugins: Value = client
        .get(format!("{base}/api/v1/plugins"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let plugin = plugins["nodes"][0]["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "qq")
        .unwrap();
    assert_eq!(plugin["auth_status"]["connected"], true);
    assert_eq!(plugin["auth_status"]["account_hint"], "10001");

    let resp = client
        .post(format!("{base}/api/v1/oauth/disconnect"))
        .json(&json!({"owner": {"kind": "plugin", "id": "qq"}}))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.text().await.unwrap());
    assert!(!fx.data_dir.join("config.json").exists());
    assert!(!fx.data_dir.join("session-store.json").exists());
    assert!(fx.binary.exists());
    server.abort();
}

#[tokio::test]
async fn qq_tool_call_uses_injected_auth_and_stops_fake_yogurt() {
    let fx = match setup_state().await {
        Ok(fx) => fx,
        Err(err) if err.contains("Unsupported platform") => {
            eprintln!("skipping QQ e2e on unsupported platform: {err}");
            return;
        }
        Err(err) => panic!("QQ e2e setup failed: {err}"),
    };
    let owner = OAuthOwner::Plugin("qq".into());
    let manifest = fx.state.plugin_manager.read_manifest("qq").unwrap();
    let spec = manifest.auth.clone().unwrap();
    let started = fx
        .state
        .oauth
        .start_qr_flow(
            owner.clone(),
            spec,
            BTreeMap::from([
                ("uin".into(), "10001".into()),
                ("sign_token".into(), "super-secret-sign".into()),
            ]),
            fx.plugin_dir.clone(),
            fx.data_dir.clone(),
            json!({}),
        )
        .await
        .unwrap();
    wait_oauth_flow(&fx.state, &started.flow_id, |v| v.qr_url.is_some()).await;
    fs::write(fx.data_dir.join("login-ready"), "go").unwrap();
    wait_oauth_flow(&fx.state, &started.flow_id, |v| {
        v.status == animus_node::runtime::OAuthFlowStatusKind::Completed
    })
    .await;
    let record = fx.state.oauth.get_token(&owner).unwrap();
    let endpoint = record.metadata["endpoint"].clone();
    let port = endpoint_port(&endpoint);

    let cap = CommandPluginCapability::new(
        CapabilitySpec {
            name: "qq.contacts".into(),
            description: String::new(),
            signature: String::new(),
        },
        fx.plugin_dir.clone(),
        fx.data_dir.clone(),
        vec!["python3".into(), "server.py".into()],
        json!({"managed": true}),
        Some((fx.state.oauth.clone(), owner.clone())),
        SecurityGuardrails::default_for_data_dir(Some(&fx.state.paths.root()), &[], None, false),
        Some(20_000),
    )
    .unwrap();
    let args = json!({"scene": "friend"});
    let out = cap.invoke(args.clone()).await.unwrap();
    assert_eq!(out["items"][0]["nickname"], "Alice");
    wait_port_closed(port).await;

    let (first, second) = tokio::join!(cap.invoke(args.clone()), cap.invoke(args));
    let mut outcomes = [first, second];
    assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
    let busy = outcomes
        .iter_mut()
        .find_map(|result| result.as_ref().err())
        .unwrap();
    assert!(busy.contains("QQ busy"), "{busy}");
    wait_port_closed(port).await;

    fx.state.oauth.disconnect(&owner).unwrap();
    let err = cap.invoke(json!({"scene": "friend"})).await.unwrap_err();
    assert!(err.to_lowercase().contains("not connected"), "{err}");
    assert!(!tcp_open(port));
}
