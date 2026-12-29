# QQ @ 消息注入与插件运行时注入 API Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a generic plugin-runtime message injection API and use it from the QQ OneBot 11 webhook so group `@`, `@全体成员`, and private messages inject phone-style context into authorized characters' active owner Direct Experience.

**Architecture:** The node exposes `POST /api/v1/plugins/{plugin_id}/inject` authenticated by an ephemeral per-plugin runtime token. Command plugins receive `runtime: { inject_url, token }` in their stdin payload. The QQ plugin verifies NapCat, parses OneBot events, formats a reminder, and calls that endpoint; the runtime resolves target characters from plugin account grants, deduplicates, and invokes the existing phone owner-push path (`dispatch_owner_push`).

**Tech Stack:** Rust (Axum, Tokio, existing PluginManager/CommandPluginCapability), Python 3.10+ standard library (QQ plugin), NapCat OneBot 11 HTTP Client.

**Spec:** [2026-12-30-qq-at-injection-design.md](../specs/2026-12-30-qq-at-injection-design.md)

## Global Constraints

- Plugin runtime token is per-plugin, process-local, never persisted, never the node API token, and never written to settings, logs, tool results, prompts, or model context.
- Target characters require all of: plugin enabled and loaded, plugin `read` permission true, plugin `character_scope` (if any) allowing the character, and a `read` grant on the matched enabled account binding (or device grant when the plugin has no account bindings).
- Injection must use the phone path: `dispatch_owner_push` (mid-turn enqueue or proactive turn in active owner Direct Experience with `InputOrigin::ExternalTrigger`).
- Do not use `POST /api/v1/characters/{id}/messages` from plugins; it injects owner `UserClient` input and needs the node API token.
- QQ real event delivery calls the injection API and returns no generic `events`, so existing `plugin_event` wake rules do not fire for QQ.
- `is_test == true` must parse and return events for dry-run preview but must never call the injection API.
- Never include media URLs, cookies, OneBot tokens, runtime tokens, or the node API token in injected text, stdout, stderr, or test assertions that print output.
- Tests must not send real QQ messages or trigger real QQ writes.
- QQ `webhook` permission defaults to `false`; live enablement is an explicit deployment step.

## Review Focus

- NapCat signs with `SHA1(token || raw_body)`, not a re-serialized JSON body; wrong byte handling silently rejects every event. Pinned by Python webhook tests in Task 3.
- Runtime/OneBot/node tokens must not leak through plugin stdout/stderr, errors, logs, or injected text. Pinned in Task 1 and Task 3.
- `is_test`/dry-run must not inject a real turn. Pinned by the plugin `is_test` test and the host dry-run test in Task 3.
- Characters without `read` grant, on the wrong account, in a disabled binding, or outside `character_scope` must not receive injection. Pinned by pure target-selection tests in Task 2.
- Retried/duplicate webhook deliveries must not create a second turn for the same message and character. Pinned by the dedup integration test in Task 2.

---

### Task 1: Command plugin runtime injection access

**Files:**
- Modify: `node/src/runtime/plugin_loader/cmd_driver.rs`
- Modify: `node/src/runtime/plugin_loader/mod.rs`
- Modify: `node/src/main.rs`
- Test: `node/tests/plugin_ecosystem.rs`

**Interfaces:**
- Produces: `pub struct PluginRuntimeAccess { pub inject_url: String, pub token: String }`
- Produces: `impl CommandPluginCapability { pub fn with_runtime(self, runtime: PluginRuntimeAccess) -> Self }`
- Produces: `build_command_capabilities(..., runtime: Option<PluginRuntimeAccess>)`
- Produces: `PluginManager::{set_runtime_url, runtime_url, runtime_token, verify_runtime_token}`
- Payload sent to command plugins gains `runtime: { "inject_url": String, "token": String }`.

- [ ] **Step 1: Write the failing runtime-access test**

Add this test to `node/tests/plugin_ecosystem.rs` (reuse the `TempDir`, `PluginRegistry`, `PluginManager`, `SecurityGuardrails`, `fs`, and `json` imports already used by the file):

```rust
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
```

- [ ] **Step 2: Run the test and confirm it fails**

Run: `cargo test --manifest-path node/Cargo.toml --test plugin_ecosystem command_plugins_receive_scoped_runtime_injection_access`

Expected: compile failure for missing `set_runtime_url` / `verify_runtime_token` / runtime payload (or the assertion fails because `runtime` is null).

- [ ] **Step 3: Implement the runtime access plumbing**

`cmd_driver.rs`:
- Add the public `PluginRuntimeAccess` struct.
- Add `runtime: Option<PluginRuntimeAccess>` to `CommandPluginCapability`; initialize to `None` in `new`.
- Add `with_runtime`.
- In `invoke_checked`, after the existing `auth` insertion, serialize runtime into `payload["runtime"]` with exactly `inject_url` and `token`.
- Add `runtime: Option<PluginRuntimeAccess>` as the last parameter of `build_command_capabilities` and pass it to each capability with `.with_runtime(runtime.clone())` when present.

`plugin_loader/mod.rs`:
- Add `Mutex` to the std sync imports and add two `Arc<Mutex<...>>` fields to `PluginManager`: runtime URL (`Option<String>`) and runtime tokens (`BTreeMap<String, String>`).
- Implement `set_runtime_url`, `runtime_url` (stored value, else `http://127.0.0.1:8787`), `runtime_token` (get or generate `Uuid::new_v4().simple()` twice, stable per plugin for the process), and `verify_runtime_token` with constant-time comparison against the stored token.
- In `build_command_from_manifest`, create `PluginRuntimeAccess` with `inject_url = format!("{}/api/v1/plugins/{}/inject", self.runtime_url().trim_end_matches('/'), manifest.id)` and `token = self.runtime_token(&manifest.id)`, then pass it to `build_command_capabilities`.

`main.rs`:
- Immediately after `ApiState::new`, before the later `reload_all`, call `state.plugin_manager.set_runtime_url(format!("http://{bound_addr}"))`.

- [ ] **Step 4: Run tests**

Run:
```bash
cargo test --manifest-path node/Cargo.toml --test plugin_ecosystem command_plugins_receive_scoped_runtime_injection_access
cargo test --manifest-path node/Cargo.toml --test plugin_ecosystem command_plugin_receives_current_auth_and_plugin_data_dir
```

Expected: both PASS.

- [ ] **Step 5: Commit**

```bash
git add node/src/runtime/plugin_loader/cmd_driver.rs node/src/runtime/plugin_loader/mod.rs node/src/main.rs node/tests/plugin_ecosystem.rs
git commit -m "feat(plugins): pass scoped runtime injection access to command plugins"
```

---

### Task 2: Owner-push generalization and plugin injection API

**Files:**
- Modify: `node/src/network/state.rs`
- Create: `node/src/network/plugin_runtime.rs`
- Modify: `node/src/network/mod.rs`
- Test: `node/src/network/plugin_runtime.rs` (`#[cfg(test)] mod tests`)
- Test: `node/tests/plugin_runtime_injection.rs` (create)

**Interfaces:**
- Produces: `pub async fn ApiState::dispatch_owner_push(&self, character_id: &str, prompt: String) -> Result<(), String>` (rename of `dispatch_phone_push`; update the phone worker call).
- Produces: `pub fn ApiState::spawn_owner_push(&self, character_id: String, prompt: String)`.
- Produces: `pub fn public_router() -> Router<ApiState>` mounted at `POST /api/v1/plugins/{plugin_id}/inject`.
- Produces: `pub(crate) fn injection_targets(access: Option<&Access>, character_scope: Option<&str>, read_permission: bool, account: Option<&str>, characters: &[CharacterConfig]) -> Vec<String>`.
- Consumes Task 1’s `PluginManager::{runtime_token, verify_runtime_token}`.

- [ ] **Step 1: Write the failing host tests**

Add unit tests to `node/src/network/plugin_runtime.rs` (register `pub mod plugin_runtime;` in `network/mod.rs` as part of this test step). Use `Access`, `CharacterConfig`, `uuid::Uuid`, and `serde_json::json`.

Test `injection_targets_filters_account_read_grant_and_scope` must assert:
- account `"10001"` with Alice grants `["read", "send"]`, Bob `["send"]`, Carol `["read"]` selects exactly `["alice", "carol"]` for account `"10001"` when characters are in order alice, bob, carol;
- `read_permission = false` returns empty;
- wrong account `"99999"` returns empty;
- `character_scope = Some("alice")` returns only `["alice"]`;
- `character_scope = Some("bob")` returns empty for the same grants.

Test `injection_targets_supports_device_grants_without_accounts` must assert that an `Access` with no account bindings and device grant `read` to Alice selects `["alice"]` when `account = None`.

Add `node/tests/plugin_runtime_injection.rs` with `plugin_injection_api_dispatches_to_authorized_character_and_dedups`:
- Build a temp `DataPaths`/`SqliteStore`/`StoreHandle`/`NodeConfig` and `ApiState::new`, following the `CountingWakeLlm` and `ApiState::new` setup in `node/tests/wake_triggers.rs`; use a fake LLM that returns one `ModelOutputItem::Message { text: "[NO_REPLY]".into() }` and `.with_llm_override`.
- Save a `CharacterConfig` (id `"cloudra"`, a fresh UUID) and ensure its vault DEK, as in `wake_triggers.rs`.
- `state.plugin_manager.reload_all().await`; patch `qq` with enabled true, settings `{"managed": false, "protocol": "onebot11", "bound_uin": "10001", "endpoint": "http://127.0.0.1:3000", "token": "t"}`, permissions `{"read": true}`, and an `access` account with id/local id `"10001"` granting the character UUID `["read"]`.
- Get `let token = state.plugin_manager.runtime_token("qq")`.
- Start `build_api_router(state.clone())` on `127.0.0.1:0`, with `reqwest::Client::builder().no_proxy()`.
- POST `/api/v1/plugins/qq/inject` with `Authorization: Bearer {token}` and body `{"event_type":"qq.message.at","text":"[QQ消息提醒] hello","account":"10001","dedup_key":"10001:55"}`; assert `200`, `accepted == true`, `injected == 1`, `deduped == 0`.
- Poll for up to 3 seconds: load the character core state, find its active owner Direct experience, load that experience stream, and assert an `EventPayload::InputRecorded { origin: InputOrigin::ExternalTrigger, content, .. }` whose content contains `"[QQ消息提醒] hello"`.
- Repeat the same POST; assert `injected == 0`, `deduped == 1`, and no second matching `ExternalTrigger` appears.
- POST with a wrong token and assert `401`.

- [ ] **Step 2: Run the tests and confirm they fail**

Run:
```bash
cargo test --manifest-path node/Cargo.toml --lib plugin_runtime
cargo test --manifest-path node/Cargo.toml --test plugin_runtime_injection
```

Expected: failure because the route and helpers do not exist / compile errors for missing items.

- [ ] **Step 3: Implement the injection API**

`state.rs`:
- Rename `dispatch_phone_push` to `pub async fn dispatch_owner_push`; update the phone worker call.
- Add `pub fn spawn_owner_push(&self, character_id: String, prompt: String)` that spawns a task calling `dispatch_owner_push` and ignores the result.

`plugin_runtime.rs`:
- Implement `injection_targets` and the two tests’ semantics exactly.
- Public router:
  ```rust
  pub fn public_router() -> Router<ApiState> {
      Router::new().route("/api/v1/plugins/{plugin_id}/inject", post(inject_message))
  }
  ```
- `inject_message`:
  - find the record via `state.plugin_manager.list_plugins()`; unknown, disabled, or not `PluginStatus::Loaded` -> 404 JSON;
  - extract `Authorization: Bearer`, compare via `state.plugin_manager.verify_runtime_token(&plugin_id, token)`; missing/wrong token -> 401 JSON;
  - parse/validate `event_type` (1..=128 bytes), `text` (non-empty, <=12000 bytes), optional `account`/`dedup_key` (<=128/256 bytes after trim; empty optional values become `None`);
  - call `injection_targets(record.access.as_ref(), record.character_scope.as_deref(), record.permissions.get("read") == Some(&true), account.as_deref(), &characters)`;
  - for each target: if `dedup_key` is `Some`, construct the dedup key as `"{account}:{dedup_key}"` when account exists else `dedup_key`, derive the synthetic rule id with `Uuid::new_v5(&Uuid::NAMESPACE_URL, format!("plugin-runtime-inject:{plugin_id}:{event_type}").as_bytes())`, and call `state.plugin_webhooks.check_and_record_dedup`; deduped outcomes increment `deduped` and skip injection;
  - otherwise call `state.spawn_owner_push(character_id, text.clone())` and increment `injected`;
  - return `{ "accepted": true, "injected": injected, "deduped": deduped }`.

`network/mod.rs`:
- `pub mod plugin_runtime;`
- merge `plugin_runtime::public_router()` into `build_api_router` alongside the other public plugin webhook router.

- [ ] **Step 4: Run the tests**

Run:
```bash
cargo test --manifest-path node/Cargo.toml --lib plugin_runtime
cargo test --manifest-path node/Cargo.toml --test plugin_runtime_injection
cargo test --manifest-path node/Cargo.toml --lib qq_
```

Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add node/src/network/state.rs node/src/network/plugin_runtime.rs node/src/network/mod.rs node/tests/plugin_runtime_injection.rs
git commit -m "feat(plugins): add runtime message injection API"
```

---

### Task 3: QQ OneBot webhook parsing and runtime injection call

**Files:**
- Modify: `plugins/qq/manifest.json`
- Modify: `plugins/qq/server.py`
- Modify: `plugins/qq/test_qq.py`
- Modify: `node/src/runtime/plugin.rs`
- Modify: `node/src/runtime/plugin_loader/cmd_driver.rs`
- Modify: `plugins/qq/README.md`
- Modify: `plugins/qq/skills/qq-setup/SKILL.md`
- Modify: `docs/qq-protocols.md`
- Test: `node/tests/plugin_runtime_injection.rs` (add full webhook path test)

**Interfaces:**
- Produces: capability `qq.handle_webhook` with `"handle_webhook": "webhook"` tool permission.
- Consumes Task 1’s stdin `runtime: { inject_url, token }`.
- Consumes Task 2’s `POST /api/v1/plugins/qq/inject`.
- QQ real webhook response is `{ accepted: true, events: [] }` after a successful injection; `is_test` returns normalized events without injecting.

- [ ] **Step 1: Write the failing QQ plugin tests**

Extend `TestQQ.run_tool` to accept an optional top-level `runtime` and pass it in the subprocess request; assert that neither `test-token` nor `runtime["token"]` appears in `stdout + stderr`.

Add tests using a local fake runtime inject server (a small `HTTPServer` that records `(Authorization header, JSON body)` and returns the configured status):

- `test_onebot_webhook_rejects_bad_signature`: bad `x-signature` -> `accepted == false`, `http_status == 401`, inject server not called.
- `test_onebot_webhook_accepts_signature_and_bearer_variants`: one call signed `sha1=SHA1("test-token" + raw_body)`, one signed `sha1=HMAC-SHA1("test-token", raw_body)`, one with `Authorization: Bearer test-token`; all accepted and each reaches the inject API.
- `test_onebot_webhook_injects_group_at_all_and_private`:
  - group direct `@` event with `self_id=10001`, group `42` named `"Test Group"`, sender `7` named `"Ada"`, `message_id=55`, message segments `[at qq=10001, text " hello", image summary "pic", image url "sensitive"]` -> inject body `account == "10001"`, `event_type == "qq.message.at"`, `dedup_key == "10001:55"`, `text` contains `[QQ消息提醒]`, `群聊「Test Group」`, `Ada`, `hello`, `qq.reply`, `[NO_REPLY]`, and does **not** contain `sensitive`;
  - group `@all` (`at qq=all`) -> `event_type == "qq.message.at_all"` and prompt contains `@ 了全体成员`;
  - private message -> `event_type == "qq.message.private"` and prompt contains `私聊`;
  - assert the inject request has `Authorization: Bearer runtime-token`.
- `test_onebot_webhook_ignores_self_non_at_and_wrong_account`: self message, non-@ group message, event with `self_id=99999`, and non-message event produce `accepted == true`, `events == []`, and zero inject calls.
- `test_onebot_webhook_is_test_does_not_inject`: `is_test=true` returns a parsed event with `event_type` and zero inject calls.
- `test_onebot_webhook_injection_failure_is_reported`: fake inject server returns 500; webhook response is `accepted == false`, `http_status == 502`.
- `test_onebot_webhook_does_not_echo_runtime_token`: the shared `run_tool` assertion must pass with a runtime token.

- [ ] **Step 2: Run the QQ tests and confirm they fail**

Run: `python3 -m unittest plugins.qq.test_qq`

Expected: failures because `qq.handle_webhook` / manifest capability / runtime injection do not exist.

- [ ] **Step 3: Implement the QQ plugin webhook**

`manifest.json`:
- Add top-level `"webhook_auth_mode": "plugin"`.
- Add permission `webhook` with `"default": false` and label/description for receiving OneBot events.
- Add capability `qq.handle_webhook` and tool permission `"handle_webhook": "webhook"`.

`server.py`:
- Add module global `runtime = None`; set it from `req.get("runtime")` in `configure`.
- In `invoke`, handle `name == "handle_webhook"` before schema validation and return `handle_webhook(args)`.
- Implement signature verification on `raw_body_base64` with `SHA1(token || body)`, `HMAC-SHA1(token, body)`, and `Bearer token`; fail closed with `accepted: false, http_status: 401`.
- Implement OneBot event parsing for group direct `@`, group `@all`, and private messages; ignore self, non-message, non-`bound_uin`, and non-@ group events; render content via the existing safe `_onebot_content` path; build the reminder text from the spec.
- For real events, POST `{event_type, text, account: bound_uin, dedup_key}` to `runtime.inject_url` with `Authorization: Bearer runtime.token`, `5s` timeout, no proxy/redirects; require 2xx and `accepted == true`; on failure return `accepted: false, reject_reason, http_status: 502`.
- Return `{accepted: true, events: []}` after successful injection; for `is_test` return normalized events and skip injection.
- Do not call `authorize()` and do not echo any token.

`node/src/runtime/plugin.rs`:
- In the early QQ owner-private gate, allow `self.webhook_delivery && tool_name.ends_with(".handle_webhook")`; keep every other `qq.*` call owner-private.

`node/src/runtime/plugin_loader/cmd_driver.rs`:
- Treat `qq.handle_webhook` as not needing the QQ global slot or the `?`/`Y` readiness handshake: use `let qq = tool_name.starts_with("qq.") && !tool_name.ends_with(".handle_webhook");` for both. Other QQ tools keep the original mutex and handshake.

`docs`:
- Update README, `qq-setup` skill, and `docs/qq-protocols.md` with the NapCat HTTP Client URL/token, `webhook` permission, @ / @all / private behavior, and the untrusted-content boundary.

- [ ] **Step 4: Add the full host integration test**

In `node/tests/plugin_runtime_injection.rs`, add `qq_webhook_event_injects_via_plugin_and_runtime_api`:
- Setup a node/character/QQ plugin as in Task 2, but bind the listener first, call `state.plugin_manager.set_runtime_url(format!("http://{addr}"))` before reload/patch, and use QQ settings token `"test-token"`, permissions `read` and `webhook`, and `access` granting the character `read` on account `"10001"`.
- Start the router, POST a group `@` OneBot event to `/api/v1/plugins/qq/webhook` with `Authorization: Bearer test-token`.
- Assert the webhook returns 200 and the character’s active owner Direct Experience eventually contains an `ExternalTrigger` with `[QQ消息提醒]` and the message text.
- This test also proves the plugin callback can reach the injection route while the webhook handler is awaiting the plugin.

Run the Python tests, the new Rust test, and `cargo test --manifest-path node/Cargo.toml --lib qq_`.

- [ ] **Step 5: Commit**

```bash
git add plugins/qq/manifest.json plugins/qq/server.py plugins/qq/test_qq.py plugins/qq/README.md plugins/qq/skills/qq-setup/SKILL.md docs/qq-protocols.md node/src/runtime/plugin.rs node/src/runtime/plugin_loader/cmd_driver.rs node/tests/plugin_runtime_injection.rs
git commit -m "feat(qq): inject @ reminders through plugin runtime API"
```

---

### Task 4: Deploy and configure the live NapCat path

**Files:**
- Config only: `~/.local/share/napcat-docker/config/onebot11.json`
- Live node data: QQ plugin `webhook` permission

- [ ] **Step 1: Refresh both nodes before configuring NapCat**

Use the `animus-refresh` skill to build and deploy the new Mac app and the `animus` Linux node, then verify both `/health` endpoints. Do not skip the Mac app replacement; the plugin runtime injection endpoint and token payload must be live.

- [ ] **Step 2: Enable the QQ webhook permission on the Mac node**

Read the local API token from `~/.local/share/animus/api.token` and use the local API without printing the token:
- `GET /api/v1/plugins` to obtain the current QQ `revision`;
- `PATCH /api/v1/plugins/qq` with `{"expected_revision": <revision>, "permissions": {"webhook": true}}`.

Then confirm the QQ record shows `webhook: true` and the `qq.handle_webhook` capability.

- [ ] **Step 3: Add the NapCat HTTP Client**

Back up `~/.local/share/napcat-docker/config/onebot11.json`, then add to `network.httpClients`:

```json
{
  "name": "animus-webhook",
  "enable": true,
  "url": "http://host.docker.internal:8787/api/v1/plugins/qq/webhook",
  "messagePostFormat": "array",
  "reportSelfMessage": false,
  "token": "<same token as network.httpServers[0].token>",
  "debug": false
}
```

Restart the NapCat container and confirm it is running. From inside the container, POST an intentionally invalid signature to the webhook URL and confirm a 401 response, proving the container can reach the route.

- [ ] **Step 4: Verify parsing without injecting**

Use the local API test route `POST /api/v1/plugins/qq/webhooks/test` with `dry_run: true`, a valid fake OneBot group `@` event, and `Authorization: Bearer <OneBot token>`. Assert the response contains the parsed `qq.message.at` event and that no real turn/QQ message was produced.

- [ ] **Step 5: Final checks**

Recheck both `/health` endpoints and the Mac/listener process. Report the deployed commit, both binary health results, the enabled permission, NapCat container status, and that a real group `@` test still requires an actual QQ message from the owner or a group member.

---

## Self-Review

- Spec coverage: Tasks 1–2 implement the generic injection API, token payload, account-grant target selection, dedup, phone-style push, and route auth; Task 3 implements NapCat signature verification, event parsing, prompt text, callback, `is_test`, and docs; Task 4 covers live permission/NapCat configuration. No spec section is left without a task.
- Type consistency: `PluginRuntimeAccess` uses `inject_url`/`token` in Task 1, the plugin payload in Task 1, and the QQ handler in Task 3. `dispatch_owner_push` / `spawn_owner_push` names are used consistently in Task 2. `plugin_runtime::injection_targets` signature is fixed in Task 2 and used only there.
- Step scan: every implementation step names exact files, signatures, values, or test assertions; no placeholder tasks remain.
- Review Focus tests are assigned to Tasks 1–3 as listed above.
