# Generic Plugin Webhook Triggers, Multi-Account Auth, and Multi-Account Mail Plugin Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build a node-wide generic plugin webhook trigger engine unified with `WakeRule`, upgrade the Auth subsystem to support multiple accounts and auth profiles per plugin, implement a zero-dependency Python stdlib multi-account `plugins/mail/` plugin, and expose universal Multi-Account and Webhook Trigger panels in the Desktop Plugin Center.

**Architecture:** Inbound plugin HTTP webhooks (`POST/GET /api/v1/plugins/{plugin_id}/webhook[/{channel}]`) pass raw requests to `{plugin_id}.handle_webhook` for provider-specific signature verification and parsing into standard `PluginWebhookEvent` items; the Rust node deduplicates, rate-limits, logs deliveries, and dispatches matches against character `WakeTriggerKind::PluginEvent` rules via `spawn_external_wake`. Multi-account credentials are stored under `OAuthOwner::PluginAccount` and projected to `0600` runtime snapshot files (`${auth.accounts_file}`) refreshed on demand before MCP calls, powering a pure-stdlib `plugins/mail/` router across IMAP/SMTP, Gmail OAuth, Outlook OAuth, and Webhook-only accounts.

**Tech Stack:** Rust (`axum`, `tokio`, `serde`, `uuid`, `reqwest`), Python 3 stdlib (`imaplib`, `smtplib`, `email`, `ssl`, `urllib`, `hmac`, `hashlib`, `base64`, `json`), TypeScript / React / Vite (`desktop/`).

**Spec:** `docs/superpowers/specs/2026-12-15-plugin-webhook-triggers-and-mail-design.md`

## Global Constraints

- Zero third-party Python dependencies in `plugins/mail/` (Python 3 standard library only).
- Zero polling against Cloudflare Workers/D1; all webhook delivery logs, dedup state, and auth credentials stay on the local node.
- Public webhook endpoints (`public_router()`) must fail closed (`401`) when no applicable secret is configured; `is_test: true` may only be set by the local-API-guarded `/webhooks/test` route.
- Plugin `character_scope` is a strict isolation boundary across `handle_webhook` invocation, rule CRUD, `wake.create`, and event dispatch.
- `oauth_tokens.json`, `runtime_auth/{plugin_id}_accounts.json`, and `webhook_only` local cache files must enforce Unix `0600` permissions and atomic temp-file writes; no secrets/tokens may ever appear in API status responses, delivery logs, or error strings.
- Full backward compatibility with existing single-account `OAuthOwner::Plugin(String)`, existing `oauth_tokens.json`, existing plugins (`xuexitong`, `channels`, `search`), and raw `/api/v1/webhooks/{character_id}/{rule_id}`.

## Review Focus

- **Non-UTF-8 raw RFC822 MIME payloads** (e.g. GBK/GB18030 or ISO-8859-1 Chinese email bodies posted to `/webhook`): `raw_body_base64` must decode cleanly via `email.message_from_bytes` without raising `UnicodeDecodeError` (pinned in Task 4).
- **Cross-character subscription leak on scoped plugins**: a plugin with `character_scope = Some("char_a")` must reject `POST /webhooks/rules` and `wake.create` for `"char_b"` and never wake `"char_b"` on inbound events (pinned in Task 1 & Task 2).
- **Oversized webhook body (> 2 MiB) and path-traversal `channel` segments** (e.g. `../` or invalid chars): public webhook route must reject with `413` / `400` before invoking the plugin (pinned in Task 2).
- **Stale OAuth access token in long-lived MCP process**: refreshing an expiring Gmail/Outlook account token must atomically rewrite `runtime_auth/{plugin_id}_accounts.json`, and `router.py` must reload when file mtime/inode changes (pinned in Task 3 & Task 4).
- **Attachment filename path traversal and missing secret fail-closed**: `download_attachment` must reject `../../etc/passwd` or absolute filenames, and `webhook_parsers.py` must reject unsigned public requests when both account `signing_secret` and global `webhook_secret` are empty (pinned in Task 4 & Task 5).

---

### Task 1: Core `WakeTriggerKind::PluginEvent` and `wake.create` Support

**Files:**
- Modify: `node/src/core/event.rs:380-425`
- Modify: `node/src/core/event.rs:840-875`
- Modify: `node/src/runtime/tools/wake.rs:160-360`
- Modify: `node/src/network/state.rs:935-955`

**Interfaces:**
- Consumes: existing `WakeRule`, `EventPayload::WakeRuleUpserted`, `CoreState::fold`, `PluginManager`.
- Produces:
  - `WakeTriggerKind::PluginEvent { plugin_id: String, event_type: Option<String>, source: Option<String>, channel: Option<String>, filters: BTreeMap<String, String> }` in `node/src/core/event.rs`
  - `wake.create` support for `kind: "plugin_event"` with `plugin_id`, `event_type?`, `source?`, `channel?`, `filters?` and `character_scope` enforcement.

- [ ] **Step 1: Write failing unit tests in `node/src/core/event.rs` and `node/src/runtime/tools/wake.rs`**

Add tests asserting:
1. `WakeTriggerKind::PluginEvent` round-trips through `serde_json` with `"type": "plugin_event"` and omits empty optional fields.
2. `EventPayload::WakeRuleUpserted` validation rejects `PluginEvent` with empty `plugin_id`.
3. `wake.create` creates a `PluginEvent` rule when `kind: "plugin_event"` and `plugin_id: "mail"` are passed, and returns an error when subscribing to a plugin scoped to a different character (`character_scope == Some("other_char")`).

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test --manifest-path node/Cargo.toml plugin_event`
Expected: FAIL (missing `PluginEvent` variant).

- [ ] **Step 3: Implement `WakeTriggerKind::PluginEvent` and `wake.create` handling**

1. In `node/src/core/event.rs`, add `PluginEvent` variant to `WakeTriggerKind` with fields `plugin_id: String`, `event_type: Option<String>`, `source: Option<String>`, `channel: Option<String>`, `filters: BTreeMap<String, String>` (all optional/map fields with `#[serde(default, skip_serializing_if = ...)]`).
2. In `EventEnvelope::validate` (`node/src/core/event.rs`), validate `WakeTriggerKind::PluginEvent` requires non-empty trimmed `plugin_id` (alphanumeric/`_`/`-`/`.`) and at most 16 filter entries.
3. In `node/src/network/state.rs` wake scheduler tick loop, skip `WakeTriggerKind::PluginEvent { .. } => continue` (event-driven, not timer-polled).
4. In `node/src/runtime/tools/wake.rs`, update `WakeCreateTool` spec signature and handler to parse `kind: "plugin_event"`, verify against optional plugin-scope checker callback in `WakeToolContext` (rejecting cross-character subscriptions), and upsert `WakeRule`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test --manifest-path node/Cargo.toml plugin_event`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add node/src/core/event.rs node/src/runtime/tools/wake.rs node/src/network/state.rs
git commit -m "feat(core,wake): add WakeTriggerKind::PluginEvent and wake.create support"
```

---

### Task 2: Generic Plugin Webhook Trigger Engine, Audit Log, and Management API

**Files:**
- Create: `node/src/network/plugin_webhooks.rs`
- Modify: `node/src/network/mod.rs:1-80`
- Modify: `node/src/network/state.rs:70-150`
- Modify: `node/src/network/routes_plugins.rs:15-80`
- Modify: `node/src/runtime/plugin_loader/mod.rs:130-190` & `990-1060`

**Interfaces:**
- Consumes: `WakeTriggerKind::PluginEvent` (Task 1), `ApiState::spawn_external_wake`, `ApiState::try_acquire_wake_cooldown`, `PluginManager`, `PluginRegistry`.
- Produces:
  - `PluginManifest::webhook_auth_mode: Option<String>` (`"node"` default | `"plugin"`)
  - `PluginManager::character_scope_for(&self, plugin_id: &str) -> Option<String>`
  - `PluginManager::webhook_auth_mode_for(&self, plugin_id: &str) -> String`
  - `PluginWebhookStore` in `node/src/network/plugin_webhooks.rs` (24h dedup cache up to 5000 entries in `data_root/plugin_webhook_state.json`, 200-entry ring buffer delivery log in `data_root/plugin_webhook_deliveries.json`)
  - Public routes: `POST|GET /api/v1/plugins/{plugin_id}/webhook` and `/api/v1/plugins/{plugin_id}/webhook/{channel}`
  - Guarded routes: `GET|POST /api/v1/plugins/{plugin_id}/webhooks/rules`, `PATCH|DELETE /api/v1/plugins/{plugin_id}/webhooks/rules/{character_id}/{rule_id}`, `GET /api/v1/plugins/{plugin_id}/webhooks/deliveries`, `POST /api/v1/plugins/{plugin_id}/webhooks/test`
  - Pure matching helper `match_plugin_event(rule: &WakeRule, plugin_id: &str, channel: Option<&str>, event: &PluginWebhookEvent) -> bool`

- [ ] **Step 1: Write failing unit & HTTP integration tests in `node/src/network/plugin_webhooks.rs`**

Add tests asserting:
1. `match_plugin_event` matches `plugin_id`, glob `event_type` (`mail.*`), `source`, `channel`, and dot-path `filters` against nested strings/arrays/numbers (case-insensitive substring and `*`/`?` glob).
2. `PluginWebhookStore` deduplicates `(character_id, rule_id, dedup_key)` within TTL, persists/reloads, and redacts `authorization`, `x-animus-webhook-secret`, `svix-signature`, `cookie` headers in delivery records.
3. Public webhook route:
   - returns `413` when body > 2 MiB and `400` on invalid `channel` (`../bad`);
   - fails closed (`401`) when `webhook_auth_mode` is default and `webhook_secret` is unset;
   - forwards `is_test: false`, `raw_body_base64`, `headers`, `query` to `{plugin_id}.handle_webhook` using plugin's `character_scope`;
   - returns custom `http_status` / `http_body` on challenge handshake (`events: []`);
   - dispatches matching `PluginEvent` rules, enforces `character_scope` and `target_device` isolation, applies dedup & cooldown, and logs delivery status.
4. Guarded `/webhooks/test` sets `is_test: true`, supports `dry_run: true` without waking, and `POST /webhooks/rules` rejects cross-character subscription when plugin has `character_scope`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test --manifest-path node/Cargo.toml plugin_webhooks`
Expected: FAIL (module not defined).

- [ ] **Step 3: Implement `plugin_webhooks.rs` and wire into `PluginManager`, `ApiState`, and routers**

1. Add `webhook_auth_mode: Option<String>` to `PluginManifest` and helper methods `character_scope_for` / `webhook_auth_mode_for` on `PluginManager`.
2. Create `node/src/network/plugin_webhooks.rs` with:
   - `PluginWebhookEvent`, `PluginWebhookResult`, `WebhookDeliveryRecord`, `PluginWebhookStore` (atomic `0600` persistence);
   - `match_plugin_event` using dot-path lookup and case-insensitive glob/substring matching;
   - `public_router()` handling `POST`/`GET` `/api/v1/plugins/{plugin_id}/webhook` and `.../webhook/{channel}` (2 MiB cap, channel regex validation, fail-closed node secret check unless `webhook_auth_mode == "plugin"`, MCP tool invocation with plugin's `character_scope`, response parsing, async rule dispatch);
   - `guarded_router()` implementing rules CRUD (persisting `EventPayload::WakeRuleUpserted` / `WakeRuleDeleted` directly to character store + `coordinator.notify_priority_change()`), deliveries listing, and `/webhooks/test`.
3. Attach `plugin_webhooks: Arc<PluginWebhookStore>` to `ApiState`, replace the old minimal `plugin_webhook` handler in `routes_plugins.rs` with `plugin_webhooks::public_router()`, and mount `plugin_webhooks::guarded_router()` in `routes_plugins::router()`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test --manifest-path node/Cargo.toml plugin_webhooks`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add node/src/network/plugin_webhooks.rs node/src/network/mod.rs node/src/network/state.rs node/src/network/routes_plugins.rs node/src/runtime/plugin_loader/mod.rs
git commit -m "feat(webhooks): add generic plugin webhook trigger engine, audit log, and rules API"
```

---

### Task 3: Multi-Account and Multi-Profile Auth Infrastructure

**Files:**
- Modify: `node/src/runtime/oauth.rs:34-260`, `325-420`, `780-900`
- Modify: `node/src/network/routes_oauth.rs:1-310`
- Modify: `node/src/runtime/plugin_loader/mod.rs:130-190`, `760-830`
- Modify: `node/src/runtime/plugin_loader/mcp_driver.rs:370-480`

**Interfaces:**
- Consumes: existing `OAuthManager`, `OAuthSpec`, `OAuthTokenRecord`, `PluginManager`.
- Produces:
  - `OAuthOwner::PluginAccount { plugin_id: String, account_id: String }` (storage key `plugin:{plugin_id}:account:{account_id}`)
  - `AuthProfileSpec` and `OAuthSpec::{multi_account, profiles}`
  - `OAuthTokenRecord::{profile_id, is_default}`
  - `OAuthManager::list_plugin_accounts(&self, plugin_id: &str) -> Vec<PluginAccountSummary>`
  - `OAuthManager::set_default_plugin_account(&self, plugin_id: &str, account_id: &str) -> Result<(), String>`
  - `OAuthManager::sync_plugin_accounts_snapshot(&self, plugin_id: &str, spec: &OAuthSpec, settings: &Value) -> Result<PathBuf, String>` (writes `0600` `data_root/runtime_auth/{plugin_id}_accounts.json`, refreshing expiring OAuth tokens first)
  - `${auth.accounts_file}` template interpolation in `mcp_driver.rs`
  - HTTP API: `GET /api/v1/oauth/accounts/{plugin_id}`, `PATCH /api/v1/oauth/accounts/{plugin_id}/{account_id}/default`, plus `profile_id` support on `/api/v1/oauth/start` & `/api/v1/oauth/credentials`

- [ ] **Step 1: Write failing unit tests in `node/src/runtime/oauth.rs` and `node/src/runtime/plugin_loader/mcp_driver.rs`**

Add tests asserting:
1. `OAuthOwner::PluginAccount` serializes with `{"kind":"plugin_account","plugin_id":"mail","account_id":"qq"}` and existing `OAuthOwner::Plugin("xuexitong")` deserialization remains unchanged.
2. Storing multiple accounts under `"mail"` sets the first as `is_default = true`, `set_default_plugin_account` switches default atomically, and disconnecting the default promotes the next remaining account.
3. `list_plugin_accounts` returns sanitized `PluginAccountSummary` without `access_token`, `refresh_token`, or `secrets`.
4. `sync_plugin_accounts_snapshot` writes valid JSON with Unix `0600` permissions to `runtime_auth/mail_accounts.json`, and `interpolate_template("${auth.accounts_file}", ...)` resolves to that path.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test --manifest-path node/Cargo.toml multi_account`
Expected: FAIL (`PluginAccount` / `multi_account` not defined).

- [ ] **Step 3: Implement multi-account Auth, profile resolution, snapshot file, and routes**

1. In `node/src/runtime/oauth.rs`:
   - Add `OAuthOwner::PluginAccount { plugin_id: String, account_id: String }` with `validate_account_id` (`[a-zA-Z0-9._-]`, 1..=64).
   - Add `AuthProfileSpec` (`id`, `label`, `kind`, `flow`, `authorize_url`, `token_url`, `scopes`, `scope_by_permission`, `client_id_field`, `client_secret_field`, `pkce`, `extra_auth_params`, `fields`, `verify_command`) and add `multi_account: bool` + `profiles: Vec<AuthProfileSpec>` to `OAuthSpec`, with helper `OAuthSpec::resolve_profile(&self, profile_id: Option<&str>) -> Result<OAuthSpec, String>`.
   - Add `profile_id: Option<String>` and `is_default: bool` to `OAuthTokenRecord`.
   - Implement `list_plugin_accounts`, `set_default_plugin_account`, auto-default promotion on `disconnect`, and `sync_plugin_accounts_snapshot` (refreshing OAuth accounts via `ensure_fresh_token` before writing `0600` temp-file-replaced snapshot).
2. In `node/src/runtime/plugin_loader/mcp_driver.rs` and `mod.rs`:
   - Pass optional `accounts_file: Option<&Path>` into `build_mcp_capabilities` / `interpolate_template` to expand `${auth.accounts_file}`.
   - Hook `McpPluginCapability::invoke` (or a pre-invoke refresh callback) to refresh expiring OAuth accounts and atomically update `{plugin_id}_accounts.json` before invoking the MCP tool when `multi_account` is true.
3. In `node/src/network/routes_oauth.rs`:
   - Accept `profile_id: Option<String>` on `start_oauth` and `submit_credentials`; resolve `OAuthSpec` for `OAuthOwner::PluginAccount` via manifest + profile.
   - Add `GET /api/v1/oauth/accounts/{plugin_id}` and `PATCH /api/v1/oauth/accounts/{plugin_id}/{account_id}/default`; reload plugin / refresh snapshot on mutations.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test --manifest-path node/Cargo.toml multi_account` and `cargo test --manifest-path node/Cargo.toml oauth`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add node/src/runtime/oauth.rs node/src/network/routes_oauth.rs node/src/runtime/plugin_loader/mod.rs node/src/runtime/plugin_loader/mcp_driver.rs
git commit -m "feat(auth): support multi-account plugins, auth profiles, and 0600 accounts snapshot"
```

---

### Task 4: `plugins/mail/` Manifest, Multi-Account Router, Auth Helper, Webhook Parsers, and `webhook_only` Driver

**Files:**
- Create: `plugins/mail/manifest.json`
- Create: `plugins/mail/router.py`
- Create: `plugins/mail/auth_helper.py`
- Create: `plugins/mail/webhook_parsers.py`
- Create: `plugins/mail/drivers/__init__.py`
- Create: `plugins/mail/drivers/webhook_only.py`
- Create: `plugins/mail/test_mail.py`
- Modify: `node/src/runtime/plugin_loader/mod.rs` (add manifest parse & permission gate unit test for `plugins/mail/manifest.json`)

**Interfaces:**
- Consumes: `${auth.accounts_file}` JSON format (Task 3), `handle_webhook` payload contract & `PluginWebhookResult` return contract (Task 2).
- Produces:
  - `plugins/mail/manifest.json` (4 auth profiles, 6 permission gates: `read`, `draft`, `send`, `manage`, `download`, `webhook`, `webhook_auth_mode: "plugin"`)
  - `MailRouter` in `plugins/mail/router.py` (`list_accounts()`, `resolve_account(account: str | None)`, automatic reload on `accounts_file` mtime/size change)
  - `parse_and_verify_webhook(payload: dict, accounts: list[dict], global_secret: str) -> dict` in `plugins/mail/webhook_parsers.py`
  - `WebhookOnlyDriver` in `plugins/mail/drivers/webhook_only.py` (`record_inbound(msg: dict)`, `list_folders()`, `list_messages(...)`, `get_message(...)`, `search_messages(...)`)

- [ ] **Step 1: Write failing tests in `plugins/mail/test_mail.py` and Rust manifest test**

Add Python `unittest` tests covering:
1. `webhook_parsers.parse_and_verify_webhook`:
   - Resend Svix valid HMAC-SHA256 passes; tampered signature or expired timestamp (> 5 min) returns `accepted: False, http_status: 401`.
   - Mailgun valid HMAC-SHA256 passes; bad signature fails with `401`.
   - Postmark JSON parsing with `X-Animus-Webhook-Secret`.
   - Cloudflare Email Routing / generic raw RFC822 MIME (`raw_body_base64` containing GBK-encoded Chinese headers & body + attachment metadata) parses cleanly into `event_type == "mail.received"` with `Message-ID` as `dedup_key`.
   - Fail-closed: when both account `signing_secret` and `global_secret` are empty and `is_test` is `False`, returns `accepted: False, http_status: 401`.
   - Fallback: `/webhook/{imap_account}` with no per-account `signing_secret` uses `global_secret`.
   - `is_test: True` without signature headers succeeds and returns parsed event; `is_test: True` with an invalid signature header still rejects.
2. `MailRouter`: loads accounts, resolves by alias, email address, or default, and reloads automatically when `accounts_file` is atomically replaced.
3. `WebhookOnlyDriver`: persists inbound messages into a `0600` 200-entry ring buffer, supports `list_messages`/`get_message`/`search_messages`, and raises a clear unsupported error on `send_email`.
4. Rust test in `node/src/runtime/plugin_loader/mod.rs`: parses `plugins/mail/manifest.json`, verifies `multi_account == true`, 4 profiles, 6 permissions, and `tool_permissions` mapping.

- [ ] **Step 2: Run tests to verify failure**

Run: `python3 -m unittest plugins/mail/test_mail.py`
Expected: FAIL (files not created yet).

- [ ] **Step 3: Implement `manifest.json`, `router.py`, `auth_helper.py`, `webhook_parsers.py`, and `drivers/webhook_only.py`**

1. Create `plugins/mail/manifest.json` per Spec Section 5.2 & 5.3 with `ANIMUS_MAIL_ACCOUNTS_FILE: "${auth.accounts_file}"`, `ANIMUS_MAIL_WEBHOOK_SECRET: "${settings.webhook_secret}"`, `ANIMUS_MAIL_DOWNLOAD_DIR: "${settings.download_dir}"`, and `ANIMUS_MAIL_DATA_DIR` fallback.
2. Create `plugins/mail/router.py` with `IMAP_PRESETS` (`qq`, `163`, `126`, `gmail_app`, `outlook_app`, `icloud`, `fastmail`), mtime-tracked snapshot reload, and driver dispatch.
3. Create `plugins/mail/auth_helper.py` validating `imap_smtp` via real TLS IMAP login + SMTP auth (15s timeout, never echoing password) and `webhook_only` fields.
4. Create `plugins/mail/webhook_parsers.py` implementing constant-time verification for Resend (Svix), Mailgun, Postmark, Cloudflare/Generic (`X-Animus-Webhook-Secret` / `X-Hub-Signature-256`), and RFC822 MIME decoding via `email.message_from_bytes(..., policy=email.policy.default)`.
5. Create `plugins/mail/drivers/webhook_only.py` with atomic `0600` 200-message ring buffer (64 KiB body cap per message) supporting read/search and rejecting write/send/manage/download cleanly.

- [ ] **Step 4: Run tests to verify pass**

Run: `python3 -m unittest plugins/mail/test_mail.py -v` and `cargo test --manifest-path node/Cargo.toml mail_manifest`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add plugins/mail/manifest.json plugins/mail/router.py plugins/mail/auth_helper.py plugins/mail/webhook_parsers.py plugins/mail/drivers/__init__.py plugins/mail/drivers/webhook_only.py plugins/mail/test_mail.py node/src/runtime/plugin_loader/mod.rs
git commit -m "feat(mail): add multi-account manifest, router, auth helper, webhook parsers, and webhook_only driver"
```

---

### Task 5: `plugins/mail/` Drivers (`imap_smtp`, `gmail_oauth`, `outlook_oauth`) and MCP Server

**Files:**
- Create: `plugins/mail/drivers/imap_smtp.py`
- Create: `plugins/mail/drivers/gmail_oauth.py`
- Create: `plugins/mail/drivers/outlook_oauth.py`
- Create: `plugins/mail/server.py`
- Modify: `plugins/mail/test_mail.py`

**Interfaces:**
- Consumes: `MailRouter`, `parse_and_verify_webhook`, `WebhookOnlyDriver` (Task 4).
- Produces:
  - Complete MCP stdio server in `plugins/mail/server.py` exposing all 18 tools (`list_accounts`, `list_folders`, `list_messages`, `get_message`, `search_messages`, `create_draft`, `update_draft`, `send_email`, `reply_email`, `forward_email`, `mark_read`, `mark_unread`, `flag_message`, `move_message`, `archive_message`, `delete_message`, `download_attachment`, `handle_webhook`).
  - Safe attachment path helper `safe_attachment_path(download_dir: Path, filename: str) -> Path` blocking traversal.

- [ ] **Step 1: Write failing tests in `plugins/mail/test_mail.py`**

Add tests covering:
1. `safe_attachment_path` rejects `../../etc/passwd`, `/etc/passwd`, and null bytes, while sanitizing valid filenames inside `download_dir`.
2. `ImapSmtpDriver`, `GmailOAuthDriver`, and `OutlookOAuthDriver` unit tests with mocked `imaplib`/`smtplib`/`urllib.request` covering `list_messages`, `get_message`, `send_email`, `reply_email` (sets `In-Reply-To` & `References`), `create_draft`, and `mark_read` / `move_message`.
3. MCP stdio end-to-end test spawning `python3 plugins/mail/server.py` with a temporary `accounts_file`: `initialize` → `tools/list` (asserts all 18 tools present) → `tools/call` for `list_accounts` and `handle_webhook` (persisting to `webhook_only` cache) → `tools/call` for `get_message`.

- [ ] **Step 2: Run tests to verify failure**

Run: `python3 -m unittest plugins/mail/test_mail.py -v`
Expected: FAIL (drivers / `server.py` not created yet).

- [ ] **Step 3: Implement the three drivers and `plugins/mail/server.py`**

1. `plugins/mail/drivers/imap_smtp.py`: TLS IMAP4_SSL & SMTP_SSL/STARTTLS driver implementing all read, draft (`APPEND` to Drafts), send/reply/forward (`EmailMessage` with proper `In-Reply-To`/`References`), manage (`STORE` flags, `COPY`/`MOVE`/`EXPUNGE`), and attachment download with `safe_attachment_path`.
2. `plugins/mail/drivers/gmail_oauth.py`: HTTPS-only (no-redirect) Gmail REST API v1 driver (`users/me/labels`, `messages`, `drafts`, `messages/send`, `modify`, `trash`, `attachments`) with base64url MIME encoding/decoding.
3. `plugins/mail/drivers/outlook_oauth.py`: HTTPS-only Microsoft Graph Mail API `/v1.0/me/mailFolders` & `/v1.0/me/messages` driver covering read, search, drafts, send/reply/forward, flag/read/move/delete, and attachment download.
4. `plugins/mail/server.py`: pure-stdlib JSON-RPC 2.0 MCP stdio server (same pattern as `plugins/xuexitong/server.py`), routing all 18 tools through `MailRouter`, invoking `WebhookOnlyDriver.record_inbound` when `handle_webhook` parses a message for a `webhook_only` account, and never echoing credentials in errors.

- [ ] **Step 4: Run tests to verify pass**

Run: `python3 -m unittest plugins/mail/test_mail.py -v`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add plugins/mail/drivers/imap_smtp.py plugins/mail/drivers/gmail_oauth.py plugins/mail/drivers/outlook_oauth.py plugins/mail/server.py plugins/mail/test_mail.py
git commit -m "feat(mail): implement IMAP/SMTP, Gmail OAuth, Outlook OAuth drivers and MCP server"
```

---

### Task 6: Desktop Plugin Center UI — Multi-Account Panel and Generic Webhook Trigger Panel

**Files:**
- Create: `desktop/src/components/PluginAccountsPanel.tsx`
- Create: `desktop/src/components/PluginWebhookPanel.tsx`
- Modify: `desktop/src/components/PluginManagerModal.tsx`

**Interfaces:**
- Consumes:
  - `GET /api/v1/oauth/accounts/{plugin_id}`, `PATCH /api/v1/oauth/accounts/{plugin_id}/{account_id}/default`, `POST /api/v1/oauth/start`, `POST /api/v1/oauth/credentials`, `POST /api/v1/oauth/disconnect` (Task 3)
  - `GET|POST /api/v1/plugins/{plugin_id}/webhooks/rules`, `PATCH|DELETE /api/v1/plugins/{plugin_id}/webhooks/rules/{character_id}/{rule_id}`, `GET /api/v1/plugins/{plugin_id}/webhooks/deliveries`, `POST /api/v1/plugins/{plugin_id}/webhooks/test` (Task 2)
- Produces:
  - `PluginAccountsPanel` rendered in `PluginManagerModal` whenever `rec.auth?.multi_account === true`
  - `PluginWebhookPanel` rendered in `PluginManagerModal` whenever `rec.permission_schema` includes key `"webhook"`

- [ ] **Step 1: Define TypeScript interfaces and implement `PluginAccountsPanel.tsx`**

1. Render connected accounts list (alias `account_id`, `account_hint`, profile badge, default star/button, remove button).
2. Add "Add Account" drawer/form letting the user pick a profile (`imap_smtp`, `gmail_oauth`, `outlook_oauth`, `webhook_only`):
   - For `imap_smtp`, changing the `preset` select auto-fills default `imap_host`/`imap_port`/`smtp_host`/`smtp_port`/`smtp_security` while keeping fields editable.
   - For `credentials` profiles, submit to `POST /api/v1/oauth/credentials` with `owner: { kind: "plugin_account", plugin_id, account_id }` and `profile_id`, displaying live verification result.
   - For `oauth2` profiles, reuse the PKCE authorize + manual callback paste flow with `owner: { kind: "plugin_account", plugin_id, account_id }` and `profile_id`.

- [ ] **Step 2: Implement `PluginWebhookPanel.tsx` (universal for all webhook-capable plugins)**

1. Display copyable webhook endpoint URL (`{apiBase}/api/v1/plugins/{pluginId}/webhook`, plus per-account `/webhook/{account_id}` chips if accounts exist) and warning banner if `webhook` permission is currently disabled.
2. Trigger Rules section: list rules across characters (`character_name`, `name`, `event_type`, `source`, `filters`, `cooldown_secs`, enable/disable toggle, delete) and inline "New Trigger Rule" form (character selector, rule name, event type, source/account, key=value filters, cooldown, wake prompt).
3. Recent Deliveries & Test section: show recent delivery rows with status badge (`dispatched` / `deduped` / `cooled_down` / `rejected` / `ignored` / `error`), timestamp, matched rule count, expandable details; plus a "Send Test Event" panel with JSON payload editor, optional channel, `dry_run` toggle, and live preview of parsed events & matched rules.

- [ ] **Step 3: Integrate both panels into `PluginManagerModal.tsx`**

Pass `apiBase`, `characters`, and `plugin` record props into `PluginAccountsPanel` (when `auth?.multi_account`) and `PluginWebhookPanel` (when `permission_schema` contains `webhook`).

- [ ] **Step 4: Run Desktop TypeScript & Vite build verification**

Run: `cd desktop && npm run build`
Expected: PASS with zero TypeScript or bundler errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/PluginAccountsPanel.tsx desktop/src/components/PluginWebhookPanel.tsx desktop/src/components/PluginManagerModal.tsx
git commit -m "feat(desktop): add multi-account auth and generic webhook trigger panels to Plugin Center"
```

---

### Task 7: End-to-End Integration Verification

**Files:**
- Modify: `node/src/network/plugin_webhooks.rs` (add end-to-end test invoking real `plugins/mail/server.py` through `PluginManager` + public webhook route + `PluginEvent` rule dispatch)

- [ ] **Step 1: Add end-to-end integration test**

Write an async integration test in `node/src/network/plugin_webhooks.rs` that:
1. Boots an isolated `ApiState` with a temp data dir containing a test character with a `WakeTriggerKind::PluginEvent { plugin_id: "mail", event_type: Some("mail.received"), filters: { "subject": "*DFT*" } }` rule, and loads `plugins/mail/` with `webhook` permission enabled and a `webhook_only` account configured.
2. Sends a signed Cloudflare/generic RFC822 MIME POST to `/api/v1/plugins/mail/webhook/lab`.
3. Verifies `202 Accepted`, a `dispatched` entry in `/api/v1/plugins/mail/webhooks/deliveries` with `matched_rules == 1`, and that a duplicate POST with the same `Message-ID` is recorded as `deduped`.

- [ ] **Step 2: Run full test suites across Rust, Python, and Desktop**

Run:
- `cargo test --manifest-path node/Cargo.toml`
- `python3 -m unittest plugins/mail/test_mail.py -v`
- `cd desktop && npm run build`

Expected: All suites PASS with zero errors.

- [ ] **Step 3: Commit**

```bash
git add node/src/network/plugin_webhooks.rs
git commit -m "test(webhooks,mail): add end-to-end mail webhook trigger integration test"
```
