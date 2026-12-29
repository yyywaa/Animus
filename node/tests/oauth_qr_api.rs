use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use animus_node::network::{ApiState, build_api_router};
use animus_node::runtime::{NodeConfig, OAuthOwner, PluginRegistry};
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

const LOGIN_SCRIPT: &str = r#"import json, os, pathlib, socket, sys, threading, time
def watch():
    try:
        sys.stdin.read()
    except Exception:
        pass
    os._exit(0)
threading.Thread(target=watch, daemon=True).start()
release = pathlib.Path(sys.argv[1])
port_file = pathlib.Path(sys.argv[2])
s = socket.socket()
s.bind(("127.0.0.1", 0))
s.listen(1)
port_file.write_text(str(s.getsockname()[1]))
def emit(value):
    print(json.dumps(value), flush=True)
emit({"type":"stage","stage":"waiting_scan"})
emit({"type":"qr","url":"https://example.test/qr"})
while not release.exists():
    time.sleep(0.02)
emit({"type":"done","access_token":"milky-token","metadata":{"endpoint":"http://127.0.0.1:3000","uin":"10001","account_hint":"10001"},"secrets":{"sign_token":"super-secret-sign"}})
time.sleep(60)
"#;

const LOGOUT_SCRIPT: &str = r#"import json, pathlib, sys
try:
    json.load(sys.stdin)
except Exception:
    pass
pathlib.Path(sys.argv[1]).write_text("logout")
"#;

const RUN_SCRIPT: &str = "import json, sys\njson.load(sys.stdin)\nprint(json.dumps({'ok': True}))\n";

struct Fixture {
    _dir: TempDir,
    state: ApiState,
    base: String,
    client: reqwest::Client,
    release: PathBuf,
    port_file: PathBuf,
    logout_marker: PathBuf,
    server: tokio::task::JoinHandle<()>,
}

async fn fixture() -> Fixture {
    let dir = TempDir::new("oauth-qr-api");
    let paths = DataPaths::from_root(&dir.path);
    paths.ensure_dirs().unwrap();
    let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
    let registry = PluginRegistry::new();
    let cfg = NodeConfig::default_for_root(dir.path.clone());
    let state = ApiState::new(paths.clone(), store, registry, cfg);
    let plugin_dir = state.paths.root().join("plugins").join("demo.auth");
    fs::create_dir_all(&plugin_dir).unwrap();
    let release = dir.path.join("release");
    let port_file = dir.path.join("login-port");
    let logout_marker = dir.path.join("logout-marker");
    fs::write(plugin_dir.join("run.py"), RUN_SCRIPT).unwrap();
    fs::write(plugin_dir.join("login.py"), LOGIN_SCRIPT).unwrap();
    fs::write(plugin_dir.join("logout.py"), LOGOUT_SCRIPT).unwrap();
    fs::write(
        plugin_dir.join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "id": "demo.auth",
            "name": "Demo Auth",
            "scope": "node",
            "kind": "command",
            "command": ["python3", "run.py"],
            "auth": {
                "kind": "qr",
                "provider_label": "Demo",
                "flow": "qr",
                "login_command": [
                    "python3", "login.py",
                    release.to_string_lossy().into_owned(),
                    port_file.to_string_lossy().into_owned()
                ],
                "logout_command": [
                    "python3", "logout.py",
                    logout_marker.to_string_lossy().into_owned()
                ],
                "fields": [
                    {"key": "uin", "label": "QQ", "type": "string", "required": true},
                    {"key": "sign_token", "label": "Sign", "type": "secret", "required": true}
                ]
            },
            "capabilities": [{
                "name": "demo.auth.ping",
                "signature": "{} -> object",
                "description": "No-op capability."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let summary = state.plugin_manager.reload_all().await;
    assert!(summary.errors.is_empty(), "{:?}", summary.errors);

    let app = build_api_router(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    Fixture {
        _dir: dir,
        state,
        base,
        client,
        release,
        port_file,
        logout_marker,
        server,
    }
}

async fn wait_flow(
    client: &reqwest::Client,
    base: &str,
    flow_id: &str,
    mut predicate: impl FnMut(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(8);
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
        assert!(Instant::now() < deadline, "timed out waiting for flow: {view}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn start_demo_login(fx: &Fixture) -> String {
    let resp = fx
        .client
        .post(format!("{}/api/v1/oauth/start", fx.base))
        .json(&json!({
            "owner": {"kind": "plugin", "id": "demo.auth"},
            "fields": {"uin": "10001", "sign_token": "super-secret-sign"}
        }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    body["flow_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn qr_login_api_completes_and_logout_cleans() {
    let fx = fixture().await;
    let flow_id = start_demo_login(&fx).await;
    let first = wait_flow(&fx.client, &fx.base, &flow_id, |v| v["qr_url"].is_string()).await;
    assert_eq!(first["qr_url"], "https://example.test/qr");
    assert!(!first.to_string().contains("super-secret-sign"));
    assert!(!first.to_string().contains("milky-token"));

    fs::write(&fx.release, "go").unwrap();
    let completed = wait_flow(&fx.client, &fx.base, &flow_id, |v| v["status"] == "completed").await;
    assert!(!completed.to_string().contains("milky-token"));

    let owner = OAuthOwner::Plugin("demo.auth".into());
    assert_eq!(
        fx.state.oauth.get_token(&owner).unwrap().access_token,
        "milky-token"
    );
    let plugins: Value = fx
        .client
        .get(format!("{}/api/v1/plugins", fx.base))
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
        .find(|p| p["id"] == "demo.auth")
        .unwrap();
    assert_eq!(plugin["auth_status"]["connected"], true);

    let resp = fx
        .client
        .post(format!("{}/api/v1/oauth/disconnect", fx.base))
        .json(&json!({"owner": {"kind": "plugin", "id": "demo.auth"}}))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.text().await.unwrap());
    assert!(fx.logout_marker.exists());
    assert!(fx.state.oauth.get_token(&owner).is_none());
    let plugins: Value = fx
        .client
        .get(format!("{}/api/v1/plugins", fx.base))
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
        .find(|p| p["id"] == "demo.auth")
        .unwrap();
    assert_eq!(plugin["auth_status"]["connected"], false);
    fx.server.abort();
}

fn tcp_open(port: u16) -> bool {
    let addr = format!("127.0.0.1:{port}").parse().unwrap();
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok()
}

#[tokio::test]
async fn qr_login_api_cancel_stops_command() {
    let fx = fixture().await;
    let flow_id = start_demo_login(&fx).await;
    wait_flow(&fx.client, &fx.base, &flow_id, |v| v["qr_url"].is_string()).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    let port: u16 = loop {
        if let Ok(raw) = fs::read_to_string(&fx.port_file)
            && let Ok(port) = raw.trim().parse()
        {
            break port;
        }
        assert!(Instant::now() < deadline, "timed out waiting for login port");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(tcp_open(port));
    let resp = fx
        .client
        .post(format!("{}/api/v1/oauth/flows/{flow_id}/cancel", fx.base))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.text().await.unwrap());
    let view = wait_flow(&fx.client, &fx.base, &flow_id, |v| v["status"] == "failed").await;
    assert!(view["error"].as_str().unwrap_or_default().contains("cancelled"));
    let deadline = Instant::now() + Duration::from_secs(3);
    while tcp_open(port) {
        assert!(Instant::now() < deadline, "cancelled login process still listening");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    fx.server.abort();
}
