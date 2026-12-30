# QQ 扫码登录与跨平台 Yogurt 运行时 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 复用现有插件 auth flow，新增可由插件登录 command 驱动的 QR 登录，并让 QQ 插件在桌面端完成 Yogurt 自动安装、配置、扫码、登录状态保存与按需启停。

**Architecture:** 节点 `OAuthManager` 扩展出 `qr` flow：启动插件登录 command，解析 QR/stage/done/error 事件，保存 `OAuthTokenRecord`。QQ 插件用共享 Python helper 管理 Yogurt 二进制、配置、进程、锁与二维码；桌面端在现有 `PluginOAuthPanel` 上增加二维码展示和 QQ 内置/外部模式包装。

**Tech Stack:** Rust（Axum、Tokio、现有 OAuthManager/PluginManager/CommandPluginCapability）、Python 3 标准库（QQ 插件运行时 helper）、TypeScript/React/Electron（`qrcode.react`、Playwright）。

**Spec:** `docs/superpowers/specs/2026-12-29-qq-qr-login-design.md`

## Global Constraints

- 复用现有插件 auth/OAuth 体系，不新建独立 setup 框架。
- 支持平台：Windows x64、macOS arm64、Linux x64、Linux arm64；其他平台明确报错并允许外部 Milky。
- 默认值：`sign_api_url = https://sign.lagrangecore.org/`、`protocol_os = Linux`、`protocol_version = 46494`、`milky.http.host = 127.0.0.1`、`preloadContacts = false`、`autoRenewSession = true`。
- 固定 Yogurt 版本 `0.2.0-dev.304`，下载必须校验 npm 包摘要后才能执行。
- 数据目录 0700；`config.json`、`session-store.json` 0600；写入采用原子 rename。
- QQ 数据放在节点交付的 `plugin-data/qq/`（通过 `ANIMUS_PLUGIN_DATA_DIR` 传入），不覆盖旧 `~/.local/share/animus-qq`。
- 签名 Token 不出现在 flow 状态、错误消息、前端日志、模型上下文或命令行参数中。
- QR flow TTL 为 300 秒；同一插件同时只允许一个进行中的 flow。
- 登录、退出和 `qq.*` 工具调用通过共享运行时锁串行化；并发时给出明确的 busy 错误。
- 保留 `managed = false` 的外部 Milky 模式；移除 systemd 管理路径。
- Python 3.10+ 是 QQ 插件既有前提，本次不解决 Python 安装问题。
- 不修改 Worker、Android 或无关插件。

## File Map

- `node/src/runtime/oauth.rs`：OAuthSpec/Status/Flow 类型、QR flow 生命周期、取消、退出命令。
- `node/src/runtime/oauth/qr.rs`：QR 事件解析、字段解析、done 到 token record 的转换。
- `node/src/network/routes_oauth.rs`：start fields、cancel 路由、完成时插件 reload、disconnect 清理 hook。
- `node/src/runtime/plugin_loader/mod.rs`、`cmd_driver.rs`：插件数据目录、命令插件动态 auth 注入、命令载荷/环境。
- `client/src/types.ts`、`client/src/client.ts`：OAuth QR 类型、start fields、cancel 方法。
- `plugins/qq/milky_runtime.py`：平台/下载/配置/锁/进程/Milky HTTP 请求 helper。
- `plugins/qq/login.py`：QR 登录 command 与 logout command。
- `plugins/qq/server.py`：工具调用时按需启停内置 Yogurt，并读取节点注入的 auth。
- `plugins/qq/manifest.json`、`plugins/qq/README.md`、`node/src/runtime/plugin_loader/catalog.rs`：配置 schema、auth 声明、打包文件与文档。
- `desktop/src/components/PluginOAuthPanel.tsx`、`desktop/src/components/QqConnectionPanel.tsx`、`desktop/src/oauthFlow.ts`、`desktop/src/components/PluginManagerModal.tsx`：前端二维码登录和内置/外部模式。
- `node/tests/qq_onboarding_e2e.rs`、`desktop/tests/qq-login.e2e.cjs`、`plugins/qq/test_qq.py`：自动化与端到端测试。

## Review Focus

- 用户提交空/非数字 QQ 号或缺少签名 Token：必须在启动进程前给出可读错误，不能写入半成品配置。
- 用户取消、折叠面板或 flow TTL 到期时：登录 command 及其拉起的 Yogurt 必须结束，锁必须释放。
- 下载失败、摘要不匹配或不支持平台：不能留下可执行文件或部分配置，并返回可重试错误。
- 已连接时重新扫码和退出登录：重新扫码复用已保存值；退出清理 session/config 但保留二进制缓存。
- 登录 flow 与 `qq.*` 工具并发：只能有一个操作持有运行时锁，另一个返回明确 busy，不出现两个 Yogurt 实例。
- 任何 flow/status/error/UI 响应中出现 `sign_token`、Milky access token 或原始 stdout/stderr 都视为失败。

---

### Task 1: Extend OAuth model and client types

**Files:**
- Modify: `node/src/runtime/oauth.rs`
- Modify: `client/src/types.ts`
- Test: `node/src/runtime/oauth.rs` (existing `mod tests`)

**Interfaces:**
- Produces: `OAuthFlowKind::Qr` (serde `"qr"`), `OAuthSpec.login_command: Vec<String>`, `OAuthSpec.logout_command: Vec<String>`, `OAuthSpec.help_url: Option<String>`, `OAuthStatus.help_url: Option<String>`, `OAuthFlowStatusView.qr_url/stage/message: Option<String>`.
- Produces TS: `OAuthFlowKind` includes `"qr"`; `OAuthStatus.help_url?: string`; `OAuthFlowStatusView` adds optional `qr_url`, `stage`, `message`.

- [ ] **Step 1: Write the failing test**

In `node/src/runtime/oauth.rs` tests add:

```rust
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
    })).unwrap();
    assert_eq!(spec.flow, OAuthFlowKind::Qr);
    assert_eq!(spec.login_command, vec!["python3", "login.py"]);
    let root = std::env::temp_dir().join(format!("animus-oauth-{}", Uuid::now_v7()));
    let mgr = OAuthManager::new(&root);
    let status = mgr.status(&OAuthOwner::Plugin("qq".into()), &spec);
    assert_eq!(status.fields.len(), 1);
    assert_eq!(status.help_url.as_deref(), Some("https://github.com/LagrangeDev/SignApiGuide"));
    let _ = std::fs::remove_dir_all(root);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd node && cargo test --offline --locked qr_spec_deserializes_commands_and_status_exposes_fields_and_help_url`
Expected: compile/serde failure because `Qr` and new fields do not exist.

- [ ] **Step 3: Implement the type additions**

Add `Qr` to `OAuthFlowKind`; add the three fields to `OAuthSpec` with `#[serde(default)]` (and `skip_serializing_if` for `help_url`). Update `AuthProfileSpec::to_oauth_spec` and the existing 7 `OAuthSpec` literals to supply empty defaults. Add `help_url` to `OAuthStatus` and fill it from `spec.help_url` in every `status()` branch. Add `qr_url`, `stage`, `message` to `PendingFlow` and `OAuthFlowStatusView`; the existing `start_flow` constructors set them to `None`, and `flow_status()` copies them. In `status()`, populate `fields` for `OAuthFlowKind::Qr` as well as credentials. In `start_flow`, add `OAuthFlowKind::Qr => Err("QR auth uses start_qr_flow".into())`. Update the TS types identically (`OAuthFlowKind`, `OAuthStatus.help_url`, `OAuthStatus.auth_kind` accepting `"qr"`).

- [ ] **Step 4: Run test and typecheck**

Run: `cd node && cargo test --offline --locked qr_spec_deserializes_commands_and_status_exposes_fields_and_help_url`  
Run: `pnpm --dir client typecheck`  
Expected: PASS / exit 0.

- [ ] **Step 5: Commit**

```bash
git add node/src/runtime/oauth.rs client/src/types.ts
git commit -m "feat(auth): add QR flow model and fields"
```

---

### Task 2: Add QR event and field helpers

**Files:**
- Create: `node/src/runtime/oauth/qr.rs`
- Modify: `node/src/runtime/oauth.rs` (declare `pub mod qr;`)
- Test: `node/src/runtime/oauth/qr.rs` `mod tests`

**Interfaces:**
- Produces in `qr.rs` (visible to parent):
  - `enum QrEvent { Stage { stage: String, message: Option<String> }, Qr { url: String, expires_in: Option<u64> }, Done { access_token: String, metadata: BTreeMap<String, String>, secrets: BTreeMap<String, String> }, Error { error: String } }`
  - `fn parse_qr_event(line: &str) -> Result<Option<QrEvent>, String>`
  - `fn resolve_qr_fields(spec: &OAuthSpec, provided: &BTreeMap<String, String>, existing: Option<&OAuthTokenRecord>) -> Result<BTreeMap<String, String>, String>`
  - `fn token_record_from_done(spec: &OAuthSpec, event: QrEvent) -> Result<OAuthTokenRecord, String>`

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn parses_supported_events_and_ignores_unknown_types() {
    assert!(matches!(parse_qr_event(r#"{"type":"stage","stage":"waiting_scan"}"#).unwrap(),
        Some(QrEvent::Stage { stage, .. }) if stage == "waiting_scan"));
    assert!(matches!(parse_qr_event(r#"{"type":"qr","url":"https://example.test/qr"}"#).unwrap(),
        Some(QrEvent::Qr { url, .. }) if url == "https://example.test/qr"));
    assert!(parse_qr_event(r#"{"type":"unknown"}"#).unwrap().is_none());
    assert!(parse_qr_event("not json").is_err());
}

#[test]
fn resolves_fields_with_saved_values_and_overrides() {
    let spec: OAuthSpec = serde_json::from_value(serde_json::json!({
        "kind": "qr", "provider_label": "QQ", "flow": "qr",
        "fields": [
            {"key": "uin", "label": "QQ 号", "type": "string", "required": true},
            {"key": "sign_token", "label": "签名 Token", "type": "secret", "required": true}
        ]
    })).unwrap();
    let existing = OAuthTokenRecord {
        metadata: [("uin".into(), "10001".into())].into(),
        secrets: [("sign_token".into(), "old".into())].into(),
        ..empty_token_record()
    };
    let resolved = resolve_qr_fields(&spec, &BTreeMap::new(), Some(&existing)).unwrap();
    assert_eq!(resolved["uin"], "10001");
    assert_eq!(resolved["sign_token"], "old");
    let overridden = resolve_qr_fields(&spec, &BTreeMap::from([("sign_token".into(), "new".into())]), Some(&existing)).unwrap();
    assert_eq!(overridden["sign_token"], "new");
    assert!(resolve_qr_fields(&spec, &BTreeMap::new(), None).unwrap_err().contains("uin"));
}

#[test]
fn builds_record_from_done_and_rejects_incomplete_events() {
    let spec: OAuthSpec = serde_json::from_value(serde_json::json!({
        "kind": "qr", "provider_label": "QQ", "flow": "qr", "fields": []
    })).unwrap();
    let record = token_record_from_done(&spec, QrEvent::Done {
        access_token: "milky".into(),
        metadata: [("endpoint".into(), "http://127.0.0.1:3000".into()), ("uin".into(), "10001".into())].into(),
        secrets: [("sign_token".into(), "sign".into())].into(),
    }).unwrap();
    assert_eq!(record.access_token, "milky");
    assert_eq!(record.metadata["account_hint"], "10001");
    assert!(token_record_from_done(&spec, QrEvent::Done { access_token: String::new(), metadata: BTreeMap::new(), secrets: BTreeMap::new() }).is_err());
}
```

`empty_token_record()` is a local test helper returning an `OAuthTokenRecord` with empty/default fields.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd node && cargo test --offline --locked oauth::qr::tests`
Expected: compile failure (module/functions missing).

- [ ] **Step 3: Implement the helpers**

Parse a non-empty line as JSON; return `Ok(None)` for unknown `type` values, `Err("Invalid QQ login event")` for malformed JSON, and enforce a 64 KiB line limit. `resolve_qr_fields` uses provided non-empty values first, then `existing.secrets[key]`, then `existing.metadata[key]`; validate every `required` field and return trimmed non-empty values. `token_record_from_done` requires non-empty `access_token` and `metadata.endpoint`, inserts `account_hint = uin` when absent, and sets `token_type = "Bearer"`, `profile_id = spec.profile_id`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd node && cargo test --offline --locked oauth::qr::tests`  
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add node/src/runtime/oauth.rs node/src/runtime/oauth/qr.rs
git commit -m "feat(auth): parse QR login events and fields"
```

---

### Task 3: Implement QR flow lifecycle in OAuthManager

**Files:**
- Modify: `node/src/runtime/oauth.rs`
- Modify: `node/src/runtime/oauth/qr.rs` (use helpers)
- Test: `node/src/runtime/oauth.rs` `mod tests`

**Interfaces:**
- Produces:
  - `pub async fn start_qr_flow(&self, owner: OAuthOwner, spec: OAuthSpec, fields: BTreeMap<String, String>, plugin_dir: PathBuf, data_dir: PathBuf, settings: Value) -> Result<OAuthStartResult, String>`
  - `pub fn cancel_flow(&self, flow_id: &str) -> Result<(), String>`
  - private `async fn start_qr_flow_with_ttl(..., ttl: Duration)` for tests
  - private `async fn terminate_process_tree(child: &mut tokio::process::Child)`

- [ ] **Step 1: Write the failing lifecycle tests**

Add tests that spawn reusable Python scripts in a temp dir:

```rust
// fake_release_login.py: prints stage + qr, waits for release file, prints done.
#[tokio::test]
async fn qr_flow_emits_qr_and_stores_token_after_done() {
    let dir = temp_dir();
    let release = dir.path().join("release");
    write_script(&dir, "fake_login.py", RELEASE_LOGIN_SCRIPT);
    let spec = qr_spec(vec!["python3".into(), "fake_login.py".into(), release.to_string_lossy().into_owned()]);
    let mgr = OAuthManager::new(&dir.path().join("root"));
    let owner = OAuthOwner::Plugin("qq".into());
    let started = mgr.start_qr_flow(owner.clone(), spec,
        BTreeMap::from([("uin".into(), "10001".into()), ("sign_token".into(), "sign".into())]),
        dir.path().to_path_buf(), dir.path().join("plugin-data"), json!({})).await.unwrap();
    let qr = wait_for_qr(&mgr, &started.flow_id).await;
    assert_eq!(qr, "https://example.test/qr");
    std::fs::write(&release, "go").unwrap();
    wait_for_completed(&mgr, &started.flow_id).await;
    let rec = mgr.get_token(&owner).unwrap();
    assert_eq!(rec.access_token, "milky-token");
    assert_eq!(rec.metadata["endpoint"], "http://127.0.0.1:3000");
    assert_eq!(rec.secrets["sign_token"], "sign-token");
}
```

`RELEASE_LOGIN_SCRIPT` emits `stage`, `qr`, waits for `release`, then emits `done` with `access_token="milky-token"`, `metadata={endpoint,uin,account_hint}`, `secrets={sign_token}` [`milky_runtime`-independent fixture]. Add `qr_flow_cancel_stops_command` with a script that binds a loopback TCP listener, writes the port to a file, emits `qr`, and sleeps; assert the listener is reachable before `cancel_flow`, `flow_status` is `Failed` with a cancel error afterward, and connecting to the port is refused. Add `qr_flow_ttl_expires_and_stops_command` using `start_qr_flow_with_ttl(..., Duration::from_millis(250))`, asserting `Expired` and listener refusal. Add `starting_second_qr_flow_supersedes_first` asserting the first flow becomes `Failed` and its process stops.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd node && cargo test --offline --locked qr_flow_ -- --nocapture`
Expected: compile failure / missing `start_qr_flow`.

- [ ] **Step 3: Implement lifecycle**

Add `qr_cancels: Arc<RwLock<HashMap<String, tokio::sync::oneshot::Sender<()>>>>` to `OAuthManager` and initialize in all constructors. `start_qr_flow` validates `spec.login_command` and resolves fields via `resolve_qr_fields`, cancels/awaits any pending flow for the same owner, inserts a `PendingFlow` with `ttl = 300s`, writes `{fields, settings}` to command stdin, and spawns the login command in `spec.login_command` (cwd `plugin_dir`, `env_clear` plus standard env allowlist and `ANIMUS_PLUGIN_DATA_DIR=data_dir`). Keep stdin open; read stdout with a 64 KiB line cap and drain stderr into a capped discarded buffer. Select between a cancel receiver, TTL deadline, and stdout lines. On `Stage`/`Qr`, update flow fields; on `Done`, call `token_record_from_done` then `store_token` and mark completed; on `Error`, mark failed with a truncated user-safe message; on EOF before done, fail generically. On cancel/TTL/error/done/exit, drop stdin, wait briefly, then kill the process tree (Unix process group; Windows `taskkill /PID <pid> /T /F` fallback `kill`); remove the cancel entry. `cancel_flow` marks pending flows `Failed` with `"Login cancelled"` and signals the task; finished/unknown flows return `Ok(())`/404 error as appropriate. `start_qr_flow_with_ttl` is the private shared implementation.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd node && cargo test --offline --locked qr_flow_ -- --nocapture`  
Expected: PASS; verify no listener remains after cancel/TTL.

- [ ] **Step 5: Commit**

```bash
git add node/src/runtime/oauth.rs node/src/runtime/oauth/qr.rs
git commit -m "feat(auth): run and cancel plugin QR login flows"
```

---

### Task 4: Command plugin auth injection and plugin data directory

**Files:**
- Modify: `node/src/runtime/plugin_loader/mod.rs`
- Modify: `node/src/runtime/plugin_loader/cmd_driver.rs`
- Test: `node/tests/plugin_ecosystem.rs`

**Interfaces:**
- Produces `PluginManager::plugin_data_dir(&self, id: &str) -> PathBuf`, `PluginManager::ensure_plugin_data_dir(&self, id: &str) -> Result<PathBuf, String>`.
- Changes `CommandPluginCapability::new(spec: CapabilitySpec, plugin_dir: PathBuf, data_dir: PathBuf, command: Vec<String>, settings: Value, auth: Option<(OAuthManager, OAuthOwner)>, guardrails: SecurityGuardrails, timeout_ms: Option<u64>) -> Result<Self, String>` and `build_command_capabilities(plugin_dir: &PathBuf, data_dir: &Path, command: &[String], specs: &[CapabilitySpec], settings: &Value, auth: Option<(OAuthManager, OAuthOwner)>, guardrails: &SecurityGuardrails, timeout_ms: Option<u64>)` to pass data dir and auth source.
- Payload adds optional `auth` object with `access_token`, `token_type`, `metadata` (never `secrets`); child env gets `ANIMUS_PLUGIN_DATA_DIR`.

- [ ] **Step 1: Write the failing test**

In `node/tests/plugin_ecosystem.rs` add a command plugin `demo.auth` whose `run.py` prints `{"auth": req.get("auth"), "data_dir": os.environ.get("ANIMUS_PLUGIN_DATA_DIR")}`. Use `OAuthManager::new(&dir.path)` and `PluginManager::with_oauth(...)`; store a token for `OAuthOwner::Plugin("demo.auth".into())` with `access_token="tok-1"`, `metadata.endpoint="http://127.0.0.1:3000"`, `secrets.sign_token="hidden"`; reload and invoke `demo.auth.check` through the registry. Assert output contains `tok-1`, endpoint, no `hidden`, and `data_dir` equals `plugin_data_dir("demo.auth")`. Then store `tok-2` and invoke again without reload; assert `tok-2`. Disconnect and invoke; assert auth is null/missing.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd node && cargo test --offline --locked command_plugin_receives_current_auth_and_plugin_data_dir`
Expected: compile failure due to missing parameters/methods.

- [ ] **Step 3: Implement**

Store `data_root` in `PluginManager`; implement `plugin_data_dir` and `ensure_plugin_data_dir` (create with `0o700` on Unix). In `build_command_from_manifest`, ensure the data dir and pass `Some((self.oauth.clone(), OAuthOwner::Plugin(manifest.id.clone())))` when `manifest.auth.is_some()`. In `CommandPluginCapability::invoke_checked`, resolve `auth.get_token(owner)` at each invocation and insert the non-secret auth fields into the JSON payload; add `.env("ANIMUS_PLUGIN_DATA_DIR", ...)` after `build_guarded_shell_command`. Update the direct constructor call in `qq_cold_start_rechecks_registration_before_dispatch` with `data_dir` and `auth: None`.

- [ ] **Step 4: Run test**

Run: `cd node && cargo test --offline --locked command_plugin_receives_current_auth_and_plugin_data_dir`  
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add node/src/runtime/plugin_loader/mod.rs node/src/runtime/plugin_loader/cmd_driver.rs node/tests/plugin_ecosystem.rs
git commit -m "feat(plugins): inject dynamic auth and data dir into command plugins"
```

---

### Task 5: OAuth QR routes, client API, and logout cleanup

**Files:**
- Modify: `node/src/network/routes_oauth.rs`
- Modify: `node/src/runtime/oauth.rs` (logout command helper)
- Modify: `client/src/client.ts`
- Test: `node/tests/oauth_qr_api.rs`

**Interfaces:**
- `StartOAuthRequest.fields: BTreeMap<String, String>` (serde default).
- `OAuthManager::run_logout_command(plugin_dir, data_dir, command, settings) -> Result<(), String>`; bounded 15s, env allowlist + data dir, kills tree on timeout/exit.
- Client `startOAuth` extra accepts `fields?: Record<string,string>`; adds `cancelOAuthFlow(flowId)`.

- [ ] **Step 1: Write the failing API test**

Create `node/tests/oauth_qr_api.rs`: set up a temp `DataPaths`, `SqliteStore`, `ApiState::new`, and a plugin directory under `state.paths.root()/plugins/demo.auth` with a manifest declaring `auth` `flow: "qr"`, `login_command` using a fake Python script, `logout_command` writing a marker file, and one trivial command capability so `reload_all` succeeds. Start `build_api_router(state.clone())` on a localhost port. `POST /api/v1/oauth/start` with `{"owner":{"kind":"plugin","id":"demo.auth"},"fields":{"uin":"10001","sign_token":"sign"}}`; poll `GET /api/v1/oauth/flows/{flow_id}` until `qr_url` appears; create the release file; poll until `completed`; assert flow JSON never contains `sign_token` and `GET /api/v1/plugins` reports `auth_status.connected == true`. Then `POST /api/v1/oauth/disconnect` with the same owner; assert the marker file exists, token is gone, and `auth_status.connected == false`. Add a second test with a long-running login script for `POST /api/v1/oauth/flows/{flow_id}/cancel` -> status `failed` and process gone.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd node && cargo test --offline --locked --test oauth_qr_api`
Expected: fail (404 / compile errors).

- [ ] **Step 3: Implement**

In `routes_oauth.rs`, add `fields` to `StartOAuthRequest`. In `start_oauth`, resolve the plugin manifest/spec first; if `spec.flow == OAuthFlowKind::Qr`, require `OAuthOwner::Plugin`, compute plugin dir/data dir, fetch sanitized settings from `state.plugin_manager.list_plugins()`, and call `state.oauth.start_qr_flow(...)` **before** existing OAuth client_id/token_url checks. Add `POST /api/v1/oauth/flows/{flow_id}/cancel`. In `get_oauth_flow_status`, after a `Completed` plugin flow, call `state.plugin_manager.reload_all().await` so `auth_status` refreshes. In `disconnect_oauth`, before removing a plugin token, read the manifest spec; if `logout_command` is non-empty, compute dirs and run `OAuthManager::run_logout_command`; always remove the token afterwards and return the cleanup error if it failed. Add `cancelOAuthFlow` to `client.ts` and `fields` to the `startOAuth` extra type.

- [ ] **Step 4: Run tests**

Run: `cd node && cargo test --offline --locked --test oauth_qr_api`  
Run: `pnpm --dir client typecheck`  
Expected: PASS / exit 0.

- [ ] **Step 5: Commit**

```bash
git add node/src/network/routes_oauth.rs node/src/runtime/oauth.rs client/src/client.ts node/tests/oauth_qr_api.rs
git commit -m "feat(auth): expose QR login API and logout cleanup"
```

---

### Task 6: QQ runtime helper for platform, provisioning, config, and locks

**Files:**
- Create: `plugins/qq/milky_runtime.py`
- Test: `plugins/qq/test_qq.py`

**Interfaces:**
- Produces constants `YOGURT_VERSION = "0.2.0-dev.304"`, `NPM_REGISTRY = "https://registry.npmjs.org"`, `DEFAULT_SIGN_API_URL = "https://sign.lagrangecore.org/"`, `DEFAULT_PROTOCOL_VERSION = "46494"`.
- Produces `detect_platform(system=None, machine=None) -> str`, `runtime_dir() -> Path`, `binary_path(data_dir, platform=None) -> Path`, `ensure_yogurt(data_dir, registry=None) -> Path`, `read_config(data_dir) -> dict`, `write_config(path, config) -> None`, `ensure_config(data_dir, fields, settings) -> dict`, `runtime_lock(data_dir)`, `launch_yogurt(data_dir) -> Popen`, `stop_process(proc, timeout=4.0)`, `milky_request(endpoint, token, action, **args) -> dict`, `extract_qr_url(line) -> str | None`, `qr_stage(line) -> str | None`.

- [ ] **Step 1: Write failing tests**

In `plugins/qq/test_qq.py` add tests:

```python
def test_runtime_platform_mapping_and_unsupported(self):
    self.assertEqual(rt.detect_platform("Linux", "x86_64"), "linux-x64")
    self.assertEqual(rt.detect_platform("Darwin", "arm64"), "darwin-arm64")
    self.assertEqual(rt.detect_platform("Windows", "AMD64"), "win32-x64")
    with self.assertRaises(RuntimeError):
        rt.detect_platform("Darwin", "x86_64")

def test_runtime_config_defaults_merge_and_mode(self):
    with tempfile.TemporaryDirectory() as d:
        conf = rt.ensure_config(Path(d), {"uin": "10001", "sign_token": "sign"}, {})
        self.assertEqual(conf["milky"]["http"]["host"], "127.0.0.1")
        self.assertEqual(conf["protocol"]["os"], "Linux")
        self.assertEqual(conf["protocol"]["version"], "46494")
        self.assertEqual(conf["protocol"]["signApiUrl"], "https://sign.lagrangecore.org/")
        self.assertTrue(conf["protocol"]["autoRenewSession"])
        self.assertTrue((Path(d) / "config.json").exists())
        self.assertEqual((Path(d) / "config.json").stat().st_mode & 0o777, 0o600)
        with self.assertRaises(RuntimeError):
            rt.ensure_config(Path(d), {"uin": "abc", "sign_token": "sign"}, {})
```

Also add `test_runtime_downloads_and_verifies_package` using a local `HTTPServer` fake npm metadata/tarball (valid sha512 SRI), asserting `ensure_yogurt` creates an executable at `binary_path` and a bad integrity leaves no binary; and `test_runtime_lock_rejects_second_holder` using two threads acquiring `runtime_lock` in the same temp dir.

- [ ] **Step 2: Run tests to verify they fail**

Run: `python3 -m unittest plugins/qq/test_qq.py -k runtime`
Expected: module/function missing failures.

- [ ] **Step 3: Implement helper**

Use only Python stdlib. Platform mapping: Linux x86_64/amd64 -> `linux-x64`, Linux aarch64/arm64 -> `linux-arm64`, Darwin arm64 -> `darwin-arm64`, Windows AMD64/x86_64 -> `win32-x64`; all others raise `RuntimeError("Unsupported platform for built-in Yogurt")`. `runtime_dir()` reads `ANIMUS_PLUGIN_DATA_DIR` and creates it 0700. `binary_path` is `<data>/yogurt/<version>/<platform>/yogurt[.exe]` (`.exe` on win32). `ensure_yogurt` returns a cached executable, else fetches `<registry>/@acidify/yogurt-<platform>/<version>` metadata, validates `dist.integrity` (`sha512-...`), downloads `dist.tarball` with a size cap, extracts only the `yogurt.kexe`/`yogurt.exe` member into a temp file, chmod 755, atomically renames; failure removes temp files. `ensure_config` reads existing JSON if present, merges protocol/milky defaults, parses/validates `uin` as positive int, requires non-empty `sign_token`, keeps existing `milky.http.port`/`accessToken` if present else picks a free loopback port and `secrets.token_hex(32)`, sets `configVersion=3`, `logging.ansiLevel="NONE"`, writes 0600 atomically. `runtime_lock` uses `fcntl.flock(LOCK_EX|LOCK_NB)` on POSIX and `msvcrt.locking` on Windows, raising `RuntimeError("QQ busy...")` when held. `launch_yogurt` spawns the cached binary in the data dir with stdout/stderr pipes; on POSIX start a new session, on Windows `CREATE_NEW_PROCESS_GROUP`; `stop_process` kills the process group/tree and waits 4s. `milky_request` validates loopback HTTP or HTTPS, no redirects, Bearer token, 2 MiB response cap, same error semantics as `server.py` `milky()`. `extract_qr_url` matches a stripped line that is a single `http(s)://...` URL; `qr_stage` maps `二维码状态: WAITING_FOR_SCAN/WAITING_FOR_CONFIRMATION/EXPIRED/CONFIRMED` to `waiting_scan`/`scanned`/`waiting_scan`/`confirming`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `python3 -m unittest plugins/qq/test_qq.py -k runtime`  
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add plugins/qq/milky_runtime.py plugins/qq/test_qq.py
git commit -m "feat(qq): add cross-platform Yogurt runtime helper"
```

---

### Task 7: QQ login and logout command

**Files:**
- Create: `plugins/qq/login.py`
- Modify: `plugins/qq/milky_runtime.py` if helper additions are needed
- Test: `plugins/qq/test_qq.py`

**Interfaces:**
- `login.py` reads one JSON line `{fields, settings}` from stdin; uses `ANIMUS_PLUGIN_DATA_DIR`; outputs NDJSON events to stdout; exits after `done`/`error`. `login.py logout` removes `config.json`, `session-store.json`, `qrcode.png`.
- Event types: `stage`, `qr`, `done`, `error` per spec; `done` includes `access_token`, `metadata {endpoint, uin, account_hint}`, `secrets {sign_token, sign_api_url, protocol_version}`.

- [ ] **Step 1: Write the failing test**

Add `test_login_command_emits_qr_and_done_and_logout_cleans` to `plugins/qq/test_qq.py`. In a temp `ANIMUS_PLUGIN_DATA_DIR`, create a fake Yogurt executable at `rt.binary_path(data_dir)` (a small Python script that reads `config.json`, prints `"https://example.test/qr"` on stdout, serves `/api/get_login_info` on the configured port with the config's Bearer token, and writes `session-store.json`). Launch `login.py` via `Popen` with stdin=PIPE, write `{"fields":{"uin":"10001","sign_token":"sign"},"settings":{}}`, keep stdin open, read stdout until process exits; assert events include `qr` then `done`, `metadata.account_hint == "10001"`, config files exist. Then run `login.py logout` with the same env; assert config/session/qrcode are removed and the cached binary remains.

- [ ] **Step 2: Run test to verify it fails**

Run: `python3 -m unittest plugins/qq/test_qq.py -k login_command`
Expected: file missing/import error.

- [ ] **Step 3: Implement**

`login.py`: for `logout` acquire the runtime lock, remove config/session/qrcode, exit 0. Otherwise read the request JSON, acquire lock, emit `stage/preparing`, call `ensure_yogurt`, `ensure_config`, emit `stage/waiting_scan`; start a daemon stdin watcher that sets a cancel event on EOF; launch Yogurt; start a reader thread that captures stdout lines, emits `qr` for `extract_qr_url`, and `stage` for `qr_stage` matches; poll `milky_request(endpoint, token, "get_login_info")` every 0.5s until it returns a `uin` or a 300s deadline/cancel/process-exit occurs; emit `done` with the config endpoint/token, metadata, and secrets; always stop Yogurt and flush events on exit. On known failure emit `error` with a sanitized message and exit 1; never print config/sign token or raw stderr.

- [ ] **Step 4: Run test**

Run: `python3 -m unittest plugins/qq/test_qq.py -k login_command`  
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add plugins/qq/login.py plugins/qq/milky_runtime.py plugins/qq/test_qq.py
git commit -m "feat(qq): add QR login and logout commands"
```

---

### Task 8: QQ tool runtime, manifest, catalog, and docs

**Files:**
- Modify: `plugins/qq/server.py`
- Modify: `plugins/qq/manifest.json`
- Modify: `plugins/qq/README.md`
- Delete: `plugins/qq/animus-qq.service`
- Modify: `node/src/runtime/plugin_loader/catalog.rs`
- Test: `plugins/qq/test_qq.py`

**Interfaces:**
- `server.py` payload may contain `auth` with `access_token` and `metadata.endpoint`; built-in mode (`managed` true) requires it and starts Yogurt via `milky_runtime`; external mode (`managed` false) retains `settings.endpoint`/`settings.token`.
- Manifest `auth` block from spec; config schema: `managed` default true, `endpoint`, `token` (external), `sign_api_url` default `https://sign.lagrangecore.org/`, `protocol_version` default `46494`, `private_memory`.

- [ ] **Step 1: Write/extend failing tests**

In `plugins/qq/test_qq.py`:
- Update `test_stop_failure_preserves_receipt` and `test_managed_shutdown_on_failure` to patch `qq.milky_runtime` (`runtime_lock` returning a no-op context manager, `launch_yogurt` returning a dummy process, `stop_process` raising `subprocess.TimeoutExpired` or recording calls) instead of patching systemd `subprocess.run`.
- Add `test_builtin_mode_requires_auth` running `server.py` with `settings={"managed": true}` and no `auth`, asserting exit failure without starting anything and without printing `test-token`.
- Add `test_builtin_mode_reads_auth_and_uses_runtime` with fake runtime helpers/settings auth and a fake `milky` response for `qq.contacts`, asserting auth endpoint/token are used and stop happens in `finally`.
- Wait, `test_qq.py` existing `run_tool` starts `server.py`; keep external-mode tests operating with `managed=False`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `python3 -m unittest plugins/qq/test_qq.py -k 'builtin or managed or stop_failure'`
Expected: fail (new auth requirement / old systemd semantics).

- [ ] **Step 3: Implement**

In `server.py`: in `__main__`, if `managed` is true, validate `req.get("auth")` (`access_token` non-empty and `metadata.endpoint`), set `settings["endpoint"]`/`settings["token"]` from it; else require existing external token. Replace `managed_call` systemd calls with `milky_runtime.runtime_lock` + `launch_yogurt`; wait up to 20s for `milky("get_login_info")`, dispatch, and call `stop_process` in `finally`; preserve result and add stop-failure warning. Keep `authorize()`/owner gate and existing error semantics. Update `manifest.json`: add the `auth` block with `kind:"qr"`, `flow:"qr"`, fields `uin`/`sign_token`, `login_command: ["python3","login.py"]`, `logout_command: ["python3","login.py","logout"]`, `help_url`; set `managed` label/description for built-in runtime; keep external `endpoint` and make `token` not required (it is only required in external mode), and add advanced `sign_api_url`/`protocol_version` fields. Add `login.py` and `milky_runtime.py` to the `qq` entry in `catalog.rs`. Update README to remove manual config/systemd instructions, describe one-click login, external mode, and platform support. Delete `plugins/qq/animus-qq.service`.

- [ ] **Step 4: Run tests**

Run: `python3 -m unittest plugins/qq/test_qq.py`  
Run: `cd node && cargo test --offline --locked --test plugin_ecosystem`
Expected: PASS (existing plugin load test verifies bundled QQ still loads).

- [ ] **Step 5: Commit**

```bash
git add plugins/qq/server.py plugins/qq/manifest.json plugins/qq/README.md node/src/runtime/plugin_loader/catalog.rs plugins/qq/test_qq.py
git rm plugins/qq/animus-qq.service
git commit -m "feat(qq): run built-in Milky on demand via plugin runtime"
```

---

### Task 9: Extract `PluginOAuthPanel` and add QR UI

**Files:**
- Create: `desktop/src/components/PluginOAuthPanel.tsx` (move existing component)
- Create: `desktop/src/oauthFlow.ts`
- Create: `desktop/tests/oauthFlow.test.ts`
- Modify: `desktop/src/components/PluginManagerModal.tsx`

**Interfaces:**
- `qrFlowView(flow: OAuthFlowStatusView | null): { qrUrl: string | null; stage: string | null; message: string | null; status: OAuthFlowStatusView["status"] | null; error: string | null }`
- `PluginOAuthPanel` adds `locale: Locale`, recognizes `flow === "qr"`, renders fields, help link, QR, stage, cancel, re-scan, and reconnect/disconnect.

- [ ] **Step 1: Write the failing UI logic test**

`desktop/tests/oauthFlow.test.ts`:

```ts
import assert from "node:assert/strict";
import test from "node:test";
import { qrFlowView } from "../src/oauthFlow.ts";

test("qrFlowView maps pending, qr refresh, completion and failure", () => {
  assert.deepEqual(qrFlowView(null), { qrUrl: null, stage: null, message: null, status: null, error: null });
  assert.deepEqual(qrFlowView({ flow_id: "f", owner: { kind: "plugin", id: "qq" }, status: "pending", qr_url: "https://qr", stage: "waiting_scan" }), {
    qrUrl: "https://qr", stage: "waiting_scan", message: null, status: "pending", error: null,
  });
  assert.equal(qrFlowView({ flow_id: "f", owner: { kind: "plugin", id: "qq" }, status: "failed", error: "sign rejected" }).error, "sign rejected");
  assert.equal(qrFlowView({ flow_id: "f", owner: { kind: "plugin", id: "qq" }, status: "completed" }).status, "completed");
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `node --test desktop/tests/oauthFlow.test.ts`
Expected: module missing.

- [ ] **Step 3: Implement**

Move `PluginOAuthPanel` out of `PluginManagerModal.tsx` and export it. Add `qrFlowView`. Extend the polling effect to retain the full `OAuthFlowStatusView`; on completion refresh and clear active flow, on failure/expiry show `error`; use `QRCodeSVG` with `flowStatus.qr_url` and a stage caption. For `isQr`: show fields form when not connected and call `client.startOAuth(..., { fields })`; show help link from `status.help_url` using the existing `openInBrowser` path; offer cancel calling `client.cancelOAuthFlow`; when connected show `重新扫码` (calls start without fields) and `退出登录`. Add cancel-on-unmount for a still-pending flow. Add zh/en/ja labels for new copy.

- [ ] **Step 4: Run tests and typecheck**

Run: `node --test desktop/tests/oauthFlow.test.ts`  
Run: `pnpm --dir desktop typecheck`  
Expected: PASS / exit 0.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/PluginOAuthPanel.tsx desktop/src/oauthFlow.ts desktop/tests/oauthFlow.test.ts desktop/src/components/PluginManagerModal.tsx
git commit -m "feat(desktop): render QR auth flows in plugin panel"
```

---

### Task 10: QQ built-in/external connection wrapper

**Files:**
- Create: `desktop/src/components/QqConnectionPanel.tsx`
- Modify: `desktop/src/components/PluginManagerModal.tsx`
- Test: Typecheck plus the Playwright e2e in Task 12

**Interfaces:**
- `QqConnectionPanel` props: `{ client: AnimusClient; record: PluginRecord; locale: Locale; onRefresh: () => Promise<void>; onPatchPlugin: (id: string, patch: PluginPatch) => Promise<void> }`.
- Reads `record.settings.managed !== false` as built-in mode; built-in renders `PluginOAuthPanel` + advanced details for `sign_api_url`/`protocol_version` + "使用外部 Milky" toggle; external renders endpoint/token fields + "改回内置" toggle, no QR panel.
- Generic `PluginSettingsForm` for QQ excludes keys `managed`, `endpoint`, `token`, `sign_api_url`, `protocol_version` (keeps `private_memory`).

- [ ] **Step 1: Write the failing typecheck/test**

Add a minimal `QqConnectionPanel` import/usage in `PluginManagerModal` and render it for `rec.id === "qq"`; run `pnpm --dir desktop typecheck` expecting missing component/prop errors. (The visible behavior is covered by the Playwright e2e in Task 12.)

- [ ] **Step 2: Implement**

Create `QqConnectionPanel.tsx` with localized labels (zh/en/ja). Read manifest config defaults from `record.config_schema` by key for endpoint/token/sign_api_url/protocol_version. Save advanced fields through `onPatchPlugin("qq", { settings: { sign_api_url, protocol_version } })`; toggle `managed` via `onPatchPlugin`; when saving external mode send endpoint and only non-empty token. In `PluginManagerModal`, render `QqConnectionPanel` for QQ instead of the generic `PluginOAuthPanel`/settings fields, pass locale to other `PluginOAuthPanel` calls, and filter the QQ schema keys listed above from the generic settings form.

- [ ] **Step 3: Run typecheck**

Run: `pnpm --dir desktop typecheck`  
Expected: exit 0.

- [ ] **Step 4: Commit**

```bash
git add desktop/src/components/QqConnectionPanel.tsx desktop/src/components/PluginManagerModal.tsx
git commit -m "feat(desktop): switch QQ between built-in and external Milky"
```

---

### Task 11: Node end-to-end tests for real QQ plugin and fake Yogurt

**Files:**
- Create: `node/tests/qq_onboarding_e2e.rs`
- Test: same

**Interfaces:**
- Test fixture: temp data root, `ApiState::new`, bundled QQ plugin reloaded, fake Yogurt seeded at `milky_runtime.binary_path(plugin_data_dir)` (compute path by importing `milky_runtime` via `python3` or supported platform mapping), fake script serving Milky HTTP on the configured port.

- [ ] **Step 1: Write the e2e tests**

Two tests:
1. `qq_login_api_and_logout_work_with_real_plugin_and_fake_yogurt`: start real API router; `POST /api/v1/oauth/start` with QQ fields; poll flow status until `qr_url` appears; create fake Yogurt release file; poll until `completed`; assert `GET /api/v1/plugins` has QQ `auth_status.connected == true` and account hint; assert flow JSON lacks credentials; `POST /api/v1/oauth/disconnect`; assert QQ `config.json`/`session-store.json` removed and binary retained.
2. `qq_tool_call_uses_injected_auth_and_stops_fake_yogurt`: seed fake Yogurt + token record (or run the login helper once); build `CommandPluginCapability` for `qq.contacts` via the plugin command path with shared `OAuthManager`/owner and data dir; invoke and assert friend result; assert endpoint no longer accepts connections afterward; run two concurrent invocations and assert one returns `QQ busy`; disconnect token and assert another invocation fails with the QQ not-connected error.

- [ ] **Step 2: Run tests to verify they fail before integration gaps are fixed**

Run: `cd node && cargo test --offline --locked --test qq_onboarding_e2e -- --nocapture`  
Expected: FAIL if earlier integration left gaps; fix only those gaps and never weaken assertions, then rerun until PASS.

- [ ] **Step 3: Make the fixture/support code deterministic**

Have fake Yogurt read `config.json`, print a QR URL line, listen only after a release file exists, return `get_login_info`/`get_friend_list`, write `session-store.json`, and exit on termination; make test polling bounded with clear failure messages. Skip (with a printed reason) only when the host platform is outside Yogurt’s official matrix.

- [ ] **Step 4: Run tests**

Run: `cd node && ANIMUS_VAULT_KEY_HEX="$(openssl rand -hex 32)" cargo test --offline --locked --test qq_onboarding_e2e -- --nocapture`  
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add node/tests/qq_onboarding_e2e.rs
git commit -m "test(qq): add end-to-end login and tool invocation tests"
```

---

### Task 12: Desktop Playwright end-to-end test

**Files:**
- Create: `desktop/tests/qq-login.e2e.cjs`
- Create: `desktop/tests/qq-app.cjs` (test Electron entry mirroring `sharing-app.cjs`)
- Modify: `desktop/package.json` (add `test:qq` script)
- Test: same

**Interfaces:**
- Stub node HTTP server implements the startup reads used by the desktop app (`/health`, `/api/v1/config`, `/api/v1/characters`, `/api/v1/network/identity`, `/api/v1/network/peers`, `/api/v1/sync/status`, `/api/v1/identity`, `/api/v1/users`) plus plugin/OAuth endpoints (`GET /api/v1/plugins`, `POST /api/v1/oauth/start`, `GET /api/v1/oauth/flows/:id`, `POST /api/v1/oauth/flows/:id/cancel`, `POST /api/v1/oauth/disconnect`, `PATCH /api/v1/plugins/qq`) with valid payload shapes from `client/src/types.ts`.

- [ ] **Step 1: Write the failing e2e script**

Launch Electron with the small test entry `desktop/tests/qq-app.cjs` (mirroring `desktop/tests/sharing-app.cjs`), pointing at the stub server via `ANIMUS_URL`/`ANIMUS_ADDR`/`ANIMUS_API_TOKEN`. Open Settings → services, expand QQ, fill QQ 号 and 签名 Token, click 登录 QQ; have the stub return `pending` with `qr_url`, then `pending` with a different `qr_url` and `stage`, then `completed`. Assert a `QRCodeSVG` renders both URLs, the stage text updates, and connected state shows `已连接 · 10001`. Click 重新扫码 and verify start is called without fields; click 退出登录 and verify disconnected state. Open advanced area, switch to external Milky, verify the auth panel disappears and endpoint/token inputs appear. Also click 取消登录 while pending and assert the stub received a cancel request.

- [ ] **Step 2: Run test to verify it fails**

Run: `pnpm --dir desktop test:qq` (graphical session; build runs first)  
Expected: fail before the UI/stub behavior is complete.

- [ ] **Step 3: Implement test support and finish UI gaps**

Add the stub server and test entry, update `desktop/package.json` with `"test:qq": "pnpm build && node tests/qq-login.e2e.cjs"`, and fix only UI/test issues until the script passes. Keep QR content and flow polling assertions deterministic.

- [ ] **Step 4: Run test**

Run: `pnpm --dir desktop test:qq` (requires a graphical session)  
Expected: PASS and print a clear success line; if the environment cannot launch Electron, report that separately without claiming success.

- [ ] **Step 5: Commit**

```bash
git add desktop/tests/qq-login.e2e.cjs desktop/package.json
git commit -m "test(desktop): add QQ QR login end-to-end UI test"
```

---

### Task 13: Final verification and manual acceptance

**Files:** none (verification only unless a failure needs a fix)

- [ ] **Step 1: Run the full automated suite**

Run:
```bash
cd node && ANIMUS_VAULT_KEY_HEX="$(openssl rand -hex 32)" cargo test --offline --locked --no-fail-fast
cd .. && pnpm --dir client typecheck && pnpm --dir desktop typecheck
node --test desktop/tests/*.test.ts
python3 -m unittest plugins/qq/test_qq.py
```
Expected: all pass.

- [ ] **Step 2: Run desktop e2e if a graphical session is available**

Run: `pnpm --dir desktop test:qq`  
Expected: PASS. If Electron cannot launch in the environment, report the exact failure and leave it as a manual verification item.

- [ ] **Step 3: Check manual acceptance against the spec**

Record whether a real QQ account + real SignApiGuide Token on a supported platform completes: first login, QR refresh/expiry, cancel, reconnect, logout, a read-only `qq.*` tool call, and external Milky mode. Do not mark this automated; it requires user credentials and a real scan.

- [ ] **Step 4: Commit any fixes from verification**

If fixes were needed, commit only the touched files with a message describing the verification fix; otherwise report the verification results and remaining manual check.

## Execution Handoff

Plan complete and saved to `docs/superpowers/plans/2026-12-29-qq-qr-login.md`. Review the plan before implementation.
