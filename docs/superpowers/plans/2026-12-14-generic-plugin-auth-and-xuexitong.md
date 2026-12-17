# Generic Plugin Auth & Pure-Stdlib Xuexitong Plugin Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Extend Animus's node-level Auth module to support generic plugin-driven `credentials` authentication alongside the existing OAuth 2.0 compatibility layer, and ship a zero-dependency pure-Python-stdlib Chaoxing Xuexitong read-only MCP plugin (`plugins/xuexitong/`).

**Architecture:** Preserve all existing `kind: "oauth2"` manifest declarations and `/api/v1/oauth/*` routes unchanged as a compatibility layer. Add `kind: "credentials"` to `OAuthSpec`, a `secrets` map to `OAuthTokenRecord` (stored in `0600` `oauth_tokens.json`, never returned by public APIs), `POST /api/v1/oauth/credentials` executing a plugin-owned `verify_command` subprocess, `${auth.secret.<key>}` interpolation in `mcp_driver.rs`, and dynamic credential form rendering in `PluginManagerModal.tsx`. Implement `plugins/xuexitong/` using only Python 3.10+ standard library (`urllib.request`, `http.cookiejar`, custom ~90-line AES-128-CBC, stdio JSON-RPC 2.0 MCP server) with in-memory cookies, strict redirect-based session expiry detection, sandboxed download directory enforcement, and `read` / `download` permission gating.

**Tech Stack:** Rust (`tokio`, `axum`, `serde`, `serde_json`), TypeScript / React (`client`, `desktop`), Python 3.10+ stdlib only (`unittest`, `urllib`, `http.cookiejar`, `json`).

**Spec:** `docs/superpowers/specs/2026-12-14-generic-plugin-auth-and-xuexitong-design.md`

## Global Constraints

- Existing `kind: "oauth2"` manifests (including `plugins/channels/manifest.json`) and `/api/v1/oauth/*` routes MUST remain 100% backward compatible.
- `OAuthStatus` and every HTTP API response MUST NEVER leak `access_token`, `refresh_token`, or any entry from `OAuthTokenRecord.secrets` (including in error messages).
- `cmd_driver.rs` MUST NOT be modified in this plan; `${auth.secret.<key>}` interpolation applies only to `mcp_driver.rs`.
- `plugins/xuexitong/` MUST have **zero third-party Python dependencies** (stdlib only, Python >= 3.10).
- `plugins/xuexitong/` MUST NOT read `config.json`, write any plaintext cookie file to disk, expose a `login` MCP tool, or implement any write/sign-in/anti-spider-bypass functionality.
- Session expiry detection in `plugins/xuexitong/chaoxing.py` MUST inspect only HTTP redirect `Location` / final URL against `passport2.chaoxing.com/login` — NEVER substring-match response body text (such as `"用户登录"`).
- No Cloudflare Workers/D1 polling or schema changes.

## Review Focus

- **Malformed or oversized `verify_command` output / timeout:** What happens if a plugin's `verify_command` hangs beyond 20s, exits non-zero with password-bearing stderr, or emits >256 KiB / non-JSON stdout? Must fail cleanly with a bounded, secret-free error message and kill the child process. (Pinned in Task 2)
- **Legacy `oauth_tokens.json` deserialization:** Existing on-disk `oauth_tokens.json` files lack the new `secrets` field and existing `OAuthSpec` manifests omit `auth_kind`/`fields`/`verify_command`. Deserialization must succeed without migration. (Pinned in Task 1)
- **Credential secret redaction across reload:** After `POST /api/v1/oauth/credentials`, `GET /api/v1/plugins` returns `auth_status` with `connected: true` and `account_hint`, while neither `auth_status` nor `settings` contains the submitted password or cookies. (Pinned in Task 2)
- **Body text containing `"用户登录"` vs. actual 302 login redirect:** A 200 OK notice/homework HTML body mentioning `"用户登录"` must NOT trigger re-login; a 302 to `https://passport2.chaoxing.com/login?...` MUST trigger exactly one re-login and retry. (Pinned in Task 5)
- **Download path traversal & 9010 anti-spider response:** `download_material` / `export_schedule_ics` given `../escape.pdf` or an absolute path outside `ANIMUS_XXT_DOWNLOAD_DIR` must reject before creating any file; a 302 to `antispiderShowVerify.ac` must return a clear human-actionable error without attempting bypass. (Pinned in Task 5 & Task 6)

---

## File Structure

- Modify: `node/src/runtime/oauth.rs` — Add `AuthFieldDecl`, `OAuthFlowKind::Credentials`, optional `token_url`, `secrets` on `OAuthTokenRecord`, `auth_kind`/`fields` on `OAuthStatus`, `store_credentials_record()`, `verify_credentials_command()`, and `ensure_fresh_token()` short-circuit for `credentials`.
- Modify: `node/src/network/routes_oauth.rs` — Mount `POST /api/v1/oauth/credentials` handler, validate required fields, invoke `verify_command` (when configured) in the plugin directory, persist record, reload plugins, and return sanitized `OAuthStatus`.
- Modify: `node/src/runtime/plugin_loader/mod.rs` — Keep `OAuthSpec` compatible in `PluginManifest` and pass `auth_token` to MCP driver when `manifest.auth` is `credentials` (without requiring `client_id`).
- Modify: `node/src/runtime/plugin_loader/mcp_driver.rs` — Extend `interpolate_template` to support `${auth.secret.<key>}`.
- Modify: `client/src/types.ts` — Add `AuthFieldDecl`, extend `OAuthFlowKind` (`"credentials"`) and `OAuthStatus` (`auth_kind`, `fields`).
- Modify: `client/src/client.ts` — Add `submitAuthCredentials(owner, fields)`.
- Modify: `desktop/src/components/PluginManagerModal.tsx` — Upgrade `PluginOAuthPanel` to render credential login form when `status.auth_kind === "credentials"` and disconnected, and connected summary + disconnect button when connected.
- Create: `plugins/xuexitong/aes_cbc.py` — Pure-stdlib AES-128-CBC + PKCS7 encryption/decryption.
- Create: `plugins/xuexitong/chaoxing.py` — Pure-stdlib Chaoxing read-only HTTP client (`urllib.request` + in-memory `CookieJar`), pure HTML/JSON parsers, ICS builder, and sandboxed file download.
- Create: `plugins/xuexitong/auth_helper.py` — Stdin/stdout `verify_command` hook for Animus Auth.
- Create: `plugins/xuexitong/server.py` — Pure-stdlib stdio JSON-RPC 2.0 MCP Server exposing 15 tools (`13 read` + `2 download`, no `login` tool).
- Create: `plugins/xuexitong/manifest.json` — Plugin manifest declaring `credentials` auth, `read`/`download` permissions, `download_dir` config, and MCP stdio env bindings.
- Create: `plugins/xuexitong/test_xuexitong.py` — Pure `unittest` suite covering AES vectors, parsers, redirect-only session detection, path traversal guard, `auth_helper.py`, and MCP JSON-RPC protocol.

---

### Task 1: Extend Rust Auth Data Model & Storage for Generic Credentials

**Files:**
- Modify: `node/src/runtime/oauth.rs:44-320,705-745`
- Test: `node/src/runtime/oauth.rs` (inline `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: Existing `OAuthManager`, `OAuthOwner`, `OAuthTokensFile`, `save_tokens_file` in `node/src/runtime/oauth.rs`.
- Produces:
  - `pub struct AuthFieldDecl { pub key: String, pub label: String, #[serde(rename = "type", default = "default_auth_field_type")] pub field_type: String, #[serde(default)] pub required: bool, #[serde(default, skip_serializing_if = "Option::is_none")] pub placeholder: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] pub description: Option<String> }`
  - `OAuthFlowKind::Credentials`
  - `OAuthSpec` with `pub token_url: Option<String>`, `pub fields: Vec<AuthFieldDecl>`, `pub verify_command: Vec<String>`, `pub fn is_credentials(&self) -> bool`
  - `OAuthTokenRecord` with `#[serde(default)] pub access_token: String`, `#[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub secrets: BTreeMap<String, String>`
  - `OAuthStatus` with `pub auth_kind: String`, `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub fields: Vec<AuthFieldDecl>`
  - `OAuthManager::store_token(&self, owner: &OAuthOwner, record: OAuthTokenRecord) -> Result<(), String>`

- [ ] **Step 1: Write failing unit tests in `node/src/runtime/oauth.rs`**

Add tests in `#[cfg(test)] mod tests`:
```rust
#[test]
fn credentials_spec_and_legacy_oauth_spec_both_deserialize() {
    let legacy = r#"{
        "provider_label": "Google",
        "token_url": "https://oauth2.googleapis.com/token"
    }"#;
    let parsed_legacy: OAuthSpec = serde_json::from_str(legacy).unwrap();
    assert_eq!(parsed_legacy.kind, "oauth2");
    assert!(!parsed_legacy.is_credentials());
    assert_eq!(parsed_legacy.token_url.as_deref(), Some("https://oauth2.googleapis.com/token"));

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
    let dir = tempfile::tempdir().unwrap();
    let legacy_json = r#"{"tokens":{"plugin:channels":{"access_token":"tok123","token_type":"Bearer","metadata":{"email":"a@b.com"}}}}"#;
    std::fs::write(dir.path().join("oauth_tokens.json"), legacy_json).unwrap();

    let mgr = OAuthManager::new(dir.path());
    let loaded = mgr.get_token(&OAuthOwner::Plugin("channels".into())).unwrap();
    assert_eq!(loaded.access_token, "tok123");
    assert!(loaded.secrets.is_empty());

    let spec: OAuthSpec = serde_json::from_str(r#"{
        "kind": "credentials",
        "provider_label": "Xuexitong",
        "fields": [{ "key": "password", "label": "Password", "type": "secret", "required": true }]
    }"#).unwrap();
    let mut rec = OAuthTokenRecord {
        access_token: String::new(),
        refresh_token: None,
        id_token: None,
        token_type: "Bearer".into(),
        expires_at: None,
        granted_scopes: Vec::new(),
        metadata: BTreeMap::from([("account_hint".into(), "Alice · CSUST".into())]),
        secrets: BTreeMap::from([("password".into(), "super-secret-pw".into())]),
    };
    mgr.store_token(&OAuthOwner::Plugin("xuexitong".into()), rec.clone()).unwrap();
    let status = mgr.status(&OAuthOwner::Plugin("xuexitong".into()), &spec);
    assert!(status.connected);
    assert_eq!(status.auth_kind, "credentials");
    assert_eq!(status.flow, OAuthFlowKind::Credentials);
    assert_eq!(status.account_hint.as_deref(), Some("Alice · CSUST"));
    let serialized = serde_json::to_string(&status).unwrap();
    assert!(!serialized.contains("super-secret-pw"));
}

#[tokio::test]
async fn ensure_fresh_token_returns_stored_credentials_without_http_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = OAuthManager::new(dir.path());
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
    };
    mgr.store_token(&owner, rec.clone()).unwrap();
    let out = mgr
        .ensure_fresh_token(&owner, &spec, &OAuthResolvedCredentials::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out.secrets.get("phone").map(String::as_str), Some("13800000000"));
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --manifest-path node/Cargo.toml runtime::oauth::tests::credentials_spec`
Expected: FAIL to compile (`AuthFieldDecl` / `OAuthFlowKind::Credentials` / `secrets` / `store_token` not defined).

- [ ] **Step 3: Implement data model, storage, and short-circuit refresh in `node/src/runtime/oauth.rs`**

Update `node/src/runtime/oauth.rs`:
- Add `OAuthFlowKind::Credentials` and `AuthFieldDecl` (`field_type` defaults to `"string"`).
- Change `OAuthSpec.token_url` to `Option<String>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`), add `fields: Vec<AuthFieldDecl>` and `verify_command: Vec<String>`, and add `pub fn is_credentials(&self) -> bool { self.kind.eq_ignore_ascii_case("credentials") }`.
- Update all internal callers of `spec.token_url` in `oauth.rs` (e.g. `start_flow`, token exchange, refresh) to require `spec.token_url.as_deref()` with a clear `"OAuth2 spec missing token_url"` error.
- Add `#[serde(default)]` to `OAuthTokenRecord.access_token` and add `#[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub secrets: BTreeMap<String, String>`.
- In `OAuthTokenRecord::account_hint()`, prepend `"account_hint"` before `["email", "preferred_username", "name", "account_id", "sub"]`.
- Add `#[serde(default = "default_oauth_kind")] pub auth_kind: String` and `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub fields: Vec<AuthFieldDecl>` to `OAuthStatus`; update `OAuthManager::status()` to set `auth_kind: spec.kind.clone()`, `flow: if spec.is_credentials() { OAuthFlowKind::Credentials } else { spec.flow }`, and `fields: if spec.is_credentials() { spec.fields.clone() } else { Vec::new() }`.
- Add `pub fn store_token(&self, owner: &OAuthOwner, record: OAuthTokenRecord) -> Result<(), String>` which updates `self.tokens` and calls `save_tokens_file(&self.tokens_file, &guard)`.
- In `OAuthManager::ensure_fresh_token()`, immediately return `Ok(self.get_token(owner))` when `spec.is_credentials()`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test --manifest-path node/Cargo.toml runtime::oauth::tests`
Expected: PASS (all existing OAuth tests + 3 new tests).

- [ ] **Step 5: Commit**

```bash
git add node/src/runtime/oauth.rs
git commit -m "feat(auth): extend OAuthSpec and token store for generic credentials auth"
```

---

### Task 2: Add `verify_command` Subprocess Runner and `POST /api/v1/oauth/credentials` Route

**Files:**
- Modify: `node/src/runtime/oauth.rs` (add `verify_credentials_command`)
- Modify: `node/src/network/routes_oauth.rs` (add `POST /api/v1/oauth/credentials`)
- Modify: `node/src/runtime/plugin_loader/mod.rs:755-786` (skip `client_id` lookup when `spec.is_credentials()`)

**Interfaces:**
- Consumes: `OAuthManager::store_token`, `OAuthManager::status`, `OAuthSpec::is_credentials` (Task 1); `PluginManager::read_manifest`, `PluginManager::plugins_dir`, `validate_plugin_id`, `PluginManager::reload_all`.
- Produces:
  - `pub async fn verify_credentials_command(plugin_dir: &Path, command: &[String], fields: &BTreeMap<String, String>) -> Result<OAuthTokenRecord, String>` in `node/src/runtime/oauth.rs`.
  - HTTP route `POST /api/v1/oauth/credentials` accepting `{ "owner": OAuthOwner, "fields": { ... } }` and returning `{ "ok": true, "status": OAuthStatus }`.

- [ ] **Step 1: Write failing tests for `verify_credentials_command` and route behavior**

In `node/src/runtime/oauth.rs` tests, add:
- `verify_credentials_command_succeeds_and_returns_record`: writes a tiny Python helper in a tempdir that reads stdin JSON `{"fields": ...}` and prints `{"ok": true, "account_hint": "Bob · CSUST", "secrets": {"phone": "138", "password": "pw", "cookies_json": "[]"}, "metadata": {"name": "Bob"}}`; asserts returned `OAuthTokenRecord` has `account_hint() == Some("Bob · CSUST")` and expected `secrets`.
- `verify_credentials_command_rejects_failure_and_redacts_secrets`: helper exits non-zero or returns `{"ok": false, "error": "bad password"}` while writing secret to stderr; asserts `Err` message does not leak any submitted `fields` secret value.
- `verify_credentials_command_enforces_timeout_and_output_cap`: verifies oversized stdout (>256 KiB) or invalid JSON returns a clean `Err`.

In `node/src/network/routes_oauth.rs` (or existing route test module), add an Axum test calling `POST /api/v1/oauth/credentials` for a temp `credentials` plugin and verifying:
- HTTP 200 returns `status.connected == true`, `status.account_hint == Some(...)`, and serialized response body does NOT contain the submitted password.
- Missing required field returns HTTP 400.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --manifest-path node/Cargo.toml verify_credentials_command`
Expected: FAIL (`verify_credentials_command` not defined).

- [ ] **Step 3: Implement `verify_credentials_command` and `POST /api/v1/oauth/credentials`**

In `node/src/runtime/oauth.rs`:
- Implement `pub async fn verify_credentials_command(plugin_dir: &Path, command: &[String], fields: &BTreeMap<String, String>) -> Result<OAuthTokenRecord, String>`:
  - Reject empty `command`.
  - Spawn `tokio::process::Command::new(&command[0]).args(&command[1..]).current_dir(plugin_dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true)`.
  - Write `serde_json::to_vec(&json!({ "fields": fields }))` to stdin and close stdin.
  - Wrap `child.wait_with_output()` in `tokio::time::timeout(Duration::from_secs(20), ...)`.
  - Enforce `output.stdout.len() <= 256 * 1024`.
  - Parse the last non-empty UTF-8 line of stdout as `VerifyCommandResponse { ok: bool, error: Option<String>, account_hint: Option<String>, access_token: Option<String>, secrets: Option<BTreeMap<String, String>>, metadata: Option<BTreeMap<String, String>>, expires_at: Option<i64> }`.
  - If `!output.status.success()` or `!resp.ok`, return `Err(redact_secrets(resp.error.unwrap_or_else(|| "Credential verification failed".into()), fields))` (never echo raw `fields` values).
  - Build `OAuthTokenRecord`: merge `resp.metadata` (inserting `"account_hint"` if provided), set `secrets` to `resp.secrets.unwrap_or_else(|| fields.clone())`, `access_token` to `resp.access_token.unwrap_or_default()`.

In `node/src/network/routes_oauth.rs`:
- Mount `.route("/api/v1/oauth/credentials", post(submit_credentials))` in `router()` (inside `guard_local_api`).
- Implement `submit_credentials`:
  - Only accept `OAuthOwner::Plugin(plugin_id)` (for now; return 400 for unsupported owners).
  - Validate `plugin_id` via `validate_plugin_id`, load manifest via `state.plugin_manager.read_manifest(plugin_id)`, verify `spec.is_credentials()`.
  - Validate every `field` in `spec.fields` with `required == true` is present and non-empty after trimming.
  - If `spec.verify_command` is non-empty, call `verify_credentials_command(&state.plugin_manager.plugins_dir().join(plugin_id), &spec.verify_command, &req.fields).await`; else construct `OAuthTokenRecord` directly from `req.fields` (putting the first non-secret field into `metadata["account_hint"]`).
  - Call `state.oauth.store_token(&req.owner, record)`, trigger `state.plugin_manager.reload_all().await`, and return `Json(json!({ "ok": true, "status": state.oauth.status(&req.owner, &spec) }))`.

In `node/src/runtime/plugin_loader/mod.rs:755-786`:
- When `spec.is_credentials()`, fetch `self.oauth.get_token(&owner)` directly without attempting to resolve OAuth `client_id` / `client_secret` or calling refresh.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test --manifest-path node/Cargo.toml runtime::oauth::tests && cargo test --manifest-path node/Cargo.toml routes_oauth`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add node/src/runtime/oauth.rs node/src/network/routes_oauth.rs node/src/runtime/plugin_loader/mod.rs
git commit -m "feat(auth): add credentials login endpoint and plugin verify_command hook"
```

---

### Task 3: Support `${auth.secret.<key>}` Interpolation in MCP Driver

**Files:**
- Modify: `node/src/runtime/plugin_loader/mcp_driver.rs:407-445`
- Test: `node/src/runtime/plugin_loader/mcp_driver.rs` (inline `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `OAuthTokenRecord.secrets` (Task 1).
- Produces: `interpolate_template` resolving `${auth.secret.<key>}` in addition to `${auth.access_token}`, `${auth.token_type}`, `${auth.metadata.<key>}`.

- [ ] **Step 1: Write failing unit test in `node/src/runtime/plugin_loader/mcp_driver.rs`**

```rust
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
    };
    let settings = serde_json::json!({ "download_dir": "/tmp/xxt" });
    assert_eq!(interpolate_template("${auth.secret.phone}", &settings, Some(&tok)), "13800000000");
    assert_eq!(interpolate_template("${auth.secret.cookies_json}", &settings, Some(&tok)), "[{\"name\":\"UID\"}]");
    assert_eq!(interpolate_template("${auth.secret.missing}", &settings, Some(&tok)), "");
    assert_eq!(interpolate_template("${auth.secret.phone}", &settings, None), "");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --manifest-path node/Cargo.toml interpolate_template_resolves_auth_secrets`
Expected: FAIL (`${auth.secret.phone}` resolves to `""` instead of `"13800000000"`).

- [ ] **Step 3: Extend `interpolate_template` in `node/src/runtime/plugin_loader/mcp_driver.rs`**

Add branch:
```rust
} else if let Some(secret_key) = key.strip_prefix("secret.") {
    if let Some(val) = tok.secrets.get(secret_key) {
        out.push_str(val);
    }
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --manifest-path node/Cargo.toml plugin_loader::mcp_driver`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add node/src/runtime/plugin_loader/mcp_driver.rs
git commit -m "feat(plugins): interpolate auth.secret placeholders in MCP env"
```

---

### Task 4: Update TypeScript Client SDK and Desktop Plugin Center Auth UI

**Files:**
- Modify: `client/src/types.ts:445-475`
- Modify: `client/src/client.ts:218-245`
- Modify: `desktop/src/components/PluginManagerModal.tsx:281-490`

**Interfaces:**
- Consumes: `POST /api/v1/oauth/credentials` and `OAuthStatus` (`auth_kind`, `fields`) from Task 1–2.
- Produces:
  - `export interface AuthFieldDecl` and updated `OAuthFlowKind` / `OAuthStatus` in `client/src/types.ts`.
  - `AnimusClient.submitAuthCredentials(owner: OAuthOwner, fields: Record<string, string>): Promise<{ ok: boolean; status: OAuthStatus }>` in `client/src/client.ts`.
  - Credentials login form & connected status UI inside `PluginOAuthPanel` in `desktop/src/components/PluginManagerModal.tsx`.

- [ ] **Step 1: Update `client/src/types.ts` and `client/src/client.ts`**

- In `client/src/types.ts`:
  - Add `"credentials"` to `OAuthFlowKind`.
  - Add `AuthFieldDecl`: `{ key: string; label: string; type: "string" | "secret"; required?: boolean; placeholder?: string; description?: string }`.
  - Add `auth_kind?: "oauth2" | "credentials"` and `fields?: AuthFieldDecl[]` to `OAuthStatus`.
- In `client/src/client.ts`:
  - Add `async submitAuthCredentials(owner: OAuthOwner, fields: Record<string, string>): Promise<{ ok: boolean; status: OAuthStatus }>` calling `POST /api/v1/oauth/credentials`.

- [ ] **Step 2: Upgrade `PluginOAuthPanel` in `desktop/src/components/PluginManagerModal.tsx`**

- Detect `const isCredentials = status.auth_kind === "credentials" || status.flow === "credentials";`.
- When `isCredentials` and `!status.connected`:
  - Render a form iterating `status.fields ?? []`: `type === "secret"` uses `<input type="password" autoComplete="off" />`, otherwise `<input type="text" />`.
  - On submit, call `client.submitAuthCredentials({ kind: "plugin", id: record.id }, formValues)`, clear `formValues` from React state immediately on success, show `"Signed in and reloaded."`, and invoke `await onRefresh()`.
  - Display server error feedback inline on failure without clearing non-secret fields.
- When `isCredentials` and `status.connected`:
  - Hide the login form; display the green connected badge, `status.account_hint`, and the existing `Disconnect` button (`handleDisconnect`).
- When `!isCredentials`: keep existing OAuth browser / device-code / manual callback UI unchanged.

- [ ] **Step 3: Run TypeScript typecheck & build for `client` and `desktop`**

Run: `npm --prefix client run build && npm --prefix desktop run build`
Expected: PASS with zero TypeScript errors.

- [ ] **Step 4: Commit**

```bash
git add client/src/types.ts client/src/client.ts desktop/src/components/PluginManagerModal.tsx
git commit -m "feat(desktop): support credentials login form in plugin center auth panel"
```

---

### Task 5: Implement Pure-Stdlib AES-128-CBC and Chaoxing Read-Only Client

**Files:**
- Create: `plugins/xuexitong/aes_cbc.py`
- Create: `plugins/xuexitong/chaoxing.py`
- Create: `plugins/xuexitong/test_xuexitong.py`

**Interfaces:**
- Consumes: Python 3.10+ stdlib only (`base64`, `datetime`, `html`, `http.cookiejar`, `json`, `os`, `re`, `time`, `urllib.error`, `urllib.parse`, `urllib.request`).
- Produces:
  - `aes_cbc.py`: `aes_cbc_encrypt_b64(plaintext: str, key: bytes, iv: bytes) -> str`, `aes_cbc_decrypt_b64(b64_text: str, key: bytes, iv: bytes) -> str`.
  - `chaoxing.py`:
    - `ChaoxingError(RuntimeError)` and `AntispiderError(ChaoxingError)`
    - `sanitize_filename(name: str) -> str`
    - `resolve_safe_output_path(base_dir: str, filename: str, sub_dir: str = "") -> str`
    - Pure parsers: `parse_courses(html)`, `parse_materials(html)`, `parse_homework_list(html)`, `parse_homework_detail(html)`, `parse_exams(html)`, `parse_chapters(html)`, `build_schedule_ics(schedule_data) -> str`
    - `ChaoxingClient(phone: str, password: str, cookies_json: str = "", download_dir: str = "", timeout: float = 20.0)` with methods: `login() -> dict`, `export_cookies_json() -> str`, `fetch_profile() -> dict`, `fetch_schedule(week: int = 0) -> dict`, `fetch_courses() -> list[dict]`, `fetch_materials(course, folder_data_id=0, folder_enc="") -> list[dict]`, `find_materials(course, keyword, max_depth=2) -> list[dict]`, `download_material(course, data_id, filename="", sub_dir="") -> dict`, `export_schedule_ics(filename="课表.ics", sub_dir="") -> dict`, `fetch_homework(course) -> dict`, `fetch_homework_detail(course, index) -> dict`, `fetch_homework_deadlines(course="", horizon_days=90) -> list[dict]`, `fetch_exams() -> list[dict]`, `fetch_chapters(course) -> dict`, `fetch_progress_overview() -> list[dict]`, `fetch_notices(unread_only=False, limit=20, keyword="") -> list[dict]`, `fetch_pan_files(folder_id="") -> dict`.

**Chaoxing Protocol Reference (verified endpoints & constants):**
- Login AES-128-CBC key & IV: `b"u2oh6Vu^HWe4_AES"`
- `URL_LOGIN = "https://passport2.chaoxing.com/fanyalogin"` (POST form: `fid="-1"`, `uname=aes_cbc_encrypt_b64(phone)`, `password=aes_cbc_encrypt_b64(password)`, `refer="https%3A%2F%2Fi.chaoxing.com"`, `t="true"`, `forbidotherlogin="0"`, `validate=""`, `doubleFactorLogin="0"`, `independentId="0"`; JSON `{"status": true}`)
- `URL_BASE = "https://i.chaoxing.com/base"`
- `URL_SCHEDULE = "https://kb.chaoxing.com/pc/curriculum/getMyLessons"`
- `URL_COURSELIST = "https://mooc2-ans.chaoxing.com/mooc2-ans/visit/courselistdata"`
- `URL_STUMIDDLE = "https://mooc1.chaoxing.com/visit/stucoursemiddle"`
- `URL_DATALIST = "https://mooc2-ans.chaoxing.com/mooc2-ans/coursedata/stu-datalist"`
- `URL_DOWNLOAD = "https://mooc1.chaoxing.com/coursedata/downloadData"` (302 Location to CDN; fetch CDN with `Referer: https://pan-yz.chaoxing.com/`; Location containing `antispider` raises `AntispiderError`)
- `URL_WORKLIST = "https://mooc1.chaoxing.com/mooc2/work/list"`
- `URL_EXAMLIST = "https://mooc1-api.chaoxing.com/exam-ans/exam/test/examcode/examlist"`
- `URL_CHAPTER = "https://mooc2-ans.chaoxing.com/mooc2-ans/mycourse/studentcourse"`
- `URL_NOTICELIST = "https://notice.chaoxing.com/pc/notice/getNoticeList"`
- `URL_PAN_INDEX = "https://pan-yz.cldisk.com/pcuserpan/index"`
- `URL_PAN_LIST = "https://pan-yz.cldisk.com/opt/listres"`

- [ ] **Step 1: Write failing tests in `plugins/xuexitong/test_xuexitong.py`**

Write `unittest` test cases covering:
1. `test_aes_cbc_nist_vector_and_chaoxing_roundtrip`: validates AES-128-CBC against NIST SP 800-38A F.2.1 test vector (`key=2b7e151628aed2a6abf7158809cf4f3c`, `iv=000102030405060708090a0b0c0d0e0f`, `pt=6bc1bee22e409f96e93d7e117393172a`, expected first block `7649abac8119b246cee98e9b12e9197d`) and verifies `aes_cbc_decrypt_b64(aes_cbc_encrypt_b64("13800138000", key, iv), key, iv) == "13800138000"`.
2. `test_session_expiry_only_checks_redirect_not_body`: mocks a 200 OK response whose HTML body contains `"关于用户登录系统维护的通知"` and asserts `ChaoxingClient` does NOT trigger re-login; mocks a 302 with `Location: https://passport2.chaoxing.com/login?refer=...` and asserts `ChaoxingClient` calls `login()` once and retries.
3. `test_resolve_safe_output_path_blocks_traversal`: verifies `../evil.pdf`, `/etc/passwd`, and symlink escape raise `ValueError`, while `sub/report.pdf` resolves inside `base_dir`.
4. `test_download_antispider_raises_without_bypass`: mocks 302 `Location: https://mooc1.chaoxing.com/antispiderShowVerify.ac` and asserts `AntispiderError` is raised.
5. `test_parsers_and_ics_builder`: tests `parse_courses`, `parse_materials`, `build_schedule_ics` (checks `BEGIN:VCALENDAR` / `BEGIN:VEVENT` / `END:VCALENDAR`), and `ChaoxingClient` cookie serialization/deserialization roundtrip (`export_cookies_json` preserves `name`, `value`, `domain`, `path` without touching disk).

- [ ] **Step 2: Run tests to verify they fail**

Run: `python3 -m unittest plugins/xuexitong/test_xuexitong.py -v`
Expected: FAIL (`ModuleNotFoundError: No module named 'aes_cbc'`).

- [ ] **Step 3: Implement `plugins/xuexitong/aes_cbc.py` and `plugins/xuexitong/chaoxing.py`**

- `aes_cbc.py`: Clean pure-Python AES-128 block cipher (S-box, InvS-box, key expansion, CBC mode, PKCS7 pad/unpad, base64 helpers). Zero third-party imports.
- `chaoxing.py`:
  - Custom `NoRedirect` + controlled redirect follower (`MAX_REDIRECTS = 5`) on `urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self._jar), ...)` so we inspect every `Location` header explicitly.
  - Response size cap (`MAX_RESPONSE_BYTES = 8 * 1024 * 1024`) on normal API fetches and streaming 64 KiB chunks with size cap (`MAX_DOWNLOAD_BYTES = 200 * 1024 * 1024`) on `download_material`.
  - Strictly in-memory `http.cookiejar.CookieJar` initialized from `cookies_json` (`[{name, value, domain, path, secure, expires}]`); never reads `config.json` or writes cookie files to disk.
  - Implement all 15 read/download operations and pure parsers cleanly separated from HTTP I/O.

- [ ] **Step 4: Run tests to verify they pass**

Run: `python3 -m unittest plugins/xuexitong/test_xuexitong.py -v`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add plugins/xuexitong/aes_cbc.py plugins/xuexitong/chaoxing.py plugins/xuexitong/test_xuexitong.py
git commit -m "feat(xuexitong): implement zero-dependency stdlib AES and Chaoxing client"
```

---

### Task 6: Implement `auth_helper.py`, Pure-Stdlib MCP `server.py`, and `manifest.json`

**Files:**
- Create: `plugins/xuexitong/auth_helper.py`
- Create: `plugins/xuexitong/server.py`
- Create: `plugins/xuexitong/manifest.json`
- Modify: `plugins/xuexitong/test_xuexitong.py` (add `auth_helper` and MCP JSON-RPC tests)

**Interfaces:**
- Consumes: `ChaoxingClient` from `plugins/xuexitong/chaoxing.py` (Task 5); Animus `verify_command` stdin/stdout JSON contract (Task 2); Animus MCP stdio JSON-RPC 2.0 protocol (same pattern as `plugins/channels/server.py`).
- Produces:
  - `plugins/xuexitong/auth_helper.py`: reads `{"fields": {"phone": "...", "password": "..."}}` from stdin, runs `ChaoxingClient.login()` + `fetch_profile()`, emits `{"ok": true, "account_hint": "<name> · <school>", "access_token": "", "secrets": {"phone": ..., "password": ..., "cookies_json": ...}, "metadata": {"name": ..., "school": ..., "uid": ..., "fid": ...}}` (or `{"ok": false, "error": "..."}` with zero secret leakage).
  - `plugins/xuexitong/server.py`: stdio JSON-RPC 2.0 MCP server (`initialize`, `notifications/initialized`, `tools/list`, `tools/call`) exposing the 15 tools (`13 read` + `2 download`, NO `login` tool).
  - `plugins/xuexitong/manifest.json`: declares `id: "xuexitong"`, `kind: "mcp"`, `scope: "node"`, `auth` (`kind: "credentials"`, `fields: [phone, password]`, `verify_command: ["python3", "auth_helper.py"]`), `permissions` (`read` default `true`, `download` default `false`), `tool_permissions` mapping all 15 tools, `config_schema` (`download_dir` default `~/Downloads/animus-xuexitong`), and `mcp.env` binding `ANIMUS_XXT_PHONE`, `ANIMUS_XXT_PASSWORD`, `ANIMUS_XXT_COOKIES`, `ANIMUS_XXT_DOWNLOAD_DIR`.

- [ ] **Step 1: Add failing tests for `auth_helper.py`, `server.py`, and `manifest.json` to `plugins/xuexitong/test_xuexitong.py`**

Add tests:
1. `test_manifest_schema_and_tool_permissions_match_server`: loads `plugins/xuexitong/manifest.json`, asserts `auth.kind == "credentials"`, `verify_command == ["python3", "auth_helper.py"]`, `"login"` is NOT in `tool_permissions` or `server.TOOLS`, and every tool in `server.TOOLS` is mapped to `"read"` or `"download"` in `manifest.json`.
2. `test_auth_helper_handle_payload_success_and_error`: tests `auth_helper.handle_login_payload({"fields": {"phone": "138", "password": "pw"}})` with a stub client returning profile `{"name": "张三", "school": "长沙理工大学", "uid": "1", "fid": "2"}`, asserting `ok == True`, `account_hint == "张三 · 长沙理工大学"`, and `secrets` contains `cookies_json`; tests failure path asserts `ok == False` and error string does not contain `"pw"`.
3. `test_mcp_server_jsonrpc_handshake_and_tool_call`: tests `server.handle_request` for `initialize`, `tools/list` (15 tools, no `login`), and `tools/call` for `get_profile` (with stubbed client) and unauthenticated call returning a clear `"Not signed in. Sign in from Plugin Center first."` error.

- [ ] **Step 2: Run tests to verify they fail**

Run: `python3 -m unittest plugins/xuexitong/test_xuexitong.py -v`
Expected: FAIL (`auth_helper`, `server`, `manifest.json` not yet created).

- [ ] **Step 3: Implement `auth_helper.py`, `server.py`, and `manifest.json`**

- `auth_helper.py`: pure stdlib, clean `handle_login_payload(payload, client_factory=ChaoxingClient)` for testability + `main()` reading stdin JSON and printing single-line JSON to stdout.
- `server.py`: follow `plugins/channels/server.py` JSON-RPC 2.0 stdio pattern cleanly; construct `ChaoxingClient` from `ANIMUS_XXT_PHONE`, `ANIMUS_XXT_PASSWORD`, `ANIMUS_XXT_COOKIES`, `ANIMUS_XXT_DOWNLOAD_DIR`; fail fast with `"Not signed in. Open Plugin Center and sign in to Xuexitong first."` when credentials are empty; register exactly 15 tools (`get_profile`, `get_schedule`, `list_courses`, `list_materials`, `find_materials`, `list_homework`, `get_homework_detail`, `get_homework_deadlines`, `list_exams`, `list_chapters`, `get_progress_overview`, `list_notices`, `list_pan_files`, `download_material`, `export_schedule_ics`).
- `manifest.json`: valid schema v1 manifest matching Task 1–3 contracts.

- [ ] **Step 4: Run Python tests and verify `manifest.json` parses cleanly in Rust**

Run: `python3 -m unittest plugins/xuexitong/test_xuexitong.py -v`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add plugins/xuexitong/auth_helper.py plugins/xuexitong/server.py plugins/xuexitong/manifest.json plugins/xuexitong/test_xuexitong.py
git commit -m "feat(xuexitong): add auth helper, pure-stdlib MCP server, and manifest"
```

---

### Task 7: End-to-End Integration Verification

**Files:**
- Test: `node/src/runtime/plugin_loader/mod.rs` (add test loading real `plugins/xuexitong/manifest.json` via `PluginManifest` and verifying permission filtering `read` vs `download`)

**Interfaces:**
- Consumes: All artifacts from Tasks 1–6.
- Produces: Passing Rust, Python, and TypeScript test/build suites confirming full integration.

- [ ] **Step 1: Add Rust manifest integration test in `node/src/runtime/plugin_loader/mod.rs`**

Add a unit test that reads `../plugins/xuexitong/manifest.json`, parses it as `PluginManifest`, and verifies:
- `manifest.auth.as_ref().unwrap().is_credentials()` is `true`
- `manifest.permissions` has `read` (`default: true`) and `download` (`default: false`)
- `manifest.tool_permissions` has 15 entries and does NOT contain `"login"`.

- [ ] **Step 2: Run full verification suite**

Run:
1. `cargo test --manifest-path node/Cargo.toml runtime::oauth && cargo test --manifest-path node/Cargo.toml routes_oauth && cargo test --manifest-path node/Cargo.toml plugin_loader`
2. `python3 -m unittest plugins/xuexitong/test_xuexitong.py -v`
3. `npm --prefix client run build && npm --prefix desktop run build`

Expected: All tests PASS and both TS builds succeed with zero errors.

- [ ] **Step 3: Commit**

```bash
git add node/src/runtime/plugin_loader/mod.rs
git commit -m "test(xuexitong): verify plugin manifest parsing and permission gates"
```
