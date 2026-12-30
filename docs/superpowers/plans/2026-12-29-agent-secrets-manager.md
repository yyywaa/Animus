# Agent Secrets Manager (角色密钥管家) — Draft Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.
>
> **Status:** forward-looking draft. The **Design & Requirements** section below is the draft spec; freeze it and re-check this plan before implementation.

**Goal:** Let an Animus character generate, store, rotate, and use keys and secrets (GPG key, signing token, API token, password, OAuth credential) on the owner's behalf, while secret values never enter the model context. Users who prefer to manage secrets themselves keep the existing manual settings path.

**Architecture:** Add a local `SecretsStore` in the node and a small set of agent tools that expose only labels and opaque references — never values. Secrets are injected into the downstream tool/process server-side, the same way the QQ plugin already injects its Milky token into the child process. Inline conversation components (`form` / `action` / `qr`) are the entry point when the owner must enter a secret, scan a code, or confirm; their submission goes straight to the node, so the value never passes through the chat or the model.

**Tech Stack:** Rust/Axum node (`node/src/runtime`, `node/src/network`), TypeScript client (`client/src`), Electron/React desktop (`desktop/src`), existing `OAuthManager` / plugin auth flow and `PluginOAuthPanel` QR rendering.

**Spec:** inline below. Before execution, promote the frozen design to `docs/superpowers/specs/YYYY-MM-DD-agent-secrets-manager-design.md` and point this plan at it.

---

## Design & Requirements (draft spec)

### Purpose

The character is the owner's secretary for secrets: it can obtain, keep, and hand a secret to the right tool, so the owner does not have to copy tokens around or read GitHub guides. Convenience is the priority. Strict privacy remains available by simply not using this feature and configuring secrets manually.

### Posture (convenience-first)

- Once a secret is bound to a tool, that tool uses it silently; the character does not re-ask every time.
- The owner can always override or delete a stored secret, or keep managing a given service entirely by hand.
- The inline component is the convenience path **and** the privacy path for users who want it: typing into a rendered component keeps the value out of chat regardless of how careful the user is.

### Secrets store

- Keyed by opaque `secret_id`; each entry has `label`, `kind` (e.g. `gpg_private_key`, `sign_token`, `api_token`, `password`, `oauth_token`), `metadata`, and an encrypted value.
- Persistence reuses the node's existing key protection (system keychain on desktop, `0600` key file on headless). No new heavy vault, no external key-management service.
- The bot sees only `{ secret_id, label, kind, metadata }`. The value is read only by the handler/tool that actually consumes it.

### Agent tools (bot-visible)

- `secrets.list` → labels and references only.
- `secrets.generate { kind: "gpg" }` → generates a key pair, stores the private key, returns `{ secret_id, public_key }`.
- `secrets.set { label, kind }` → issues an inline `form`/`action` component; the value arrives via the node submit route, never via chat.
- `secrets.bind { secret_id, target }` → attach a secret to a tool/plugin (e.g. bind a `sign_token` to `qq`), so later tool calls use it automatically.
- `secrets.delete { secret_id }` / `secrets.rotate { secret_id }`.

### Inline components

Three kinds, delivered as a stream event, rendered by the desktop:

```jsonc
{
  "interaction_id": "uuid",          // one-time
  "kind": "form" | "action" | "qr",
  "title": "Connect QQ",
  "fields": [{"key":"sign_token","label":"签名 Token","type":"secret","required":true}],
  "submit": {"label":"登录"},
  "cancel": {"label":"取消"},
  "expires_at_ms": 0,
  "handler": "oauth.plugin.qq"
}
```

`qr` carries `qr_url`/`stage`; `action` carries a `url` for `openExternal`. Submission posts to the node and dispatches to a registered `InteractionHandler`; only the handler sees the value.

### First milestone

Ship two handlers that solve the immediate pain:

1. `oauth.plugin.qq` — the existing QQ sign-token + QR flow, driven inline.
2. `gpg.generate` — a GPG key pair the bot creates and keeps, returning the public key for GitHub/SignApiGuide use.

---

## Open Questions (defaults already chosen; adjust only if they are wrong)

1. First secret kinds: **QQ sign token + one GPG key** (extend to API token/password/OAuth later).
2. Can the bot generate keys itself? **Yes** (GPG key pair, private key kept in the store).
3. Authorization: **bind once, then silent**; delete/rotate still require an explicit owner action.

---

## Global Constraints

- A secret value is never serialized into the Experience Stream, Context, Memory, or any model-visible tool result.
- Reuse the existing plugin auth flow and process secret injection; do not fork a second auth system.
- Follow the append-only event ledger; secret values belong in the store, not in events.
- Manual settings paths remain and are not removed.

## Review Focus

- **Value never in stream:** a secret submitted through a component appears nowhere in the stream or model-visible result. Test asserts the persisted/streamed bytes do not contain it.
- **Double submit:** a second submit on the same `interaction_id` is rejected and the outcome is emitted once.
- **Expiry:** a submit after `expires_at_ms` is rejected and the component disappears.
- **Manual override still works:** a user who never touches the inline component can still configure QQ exactly as today.
- **Bind-then-use:** after `secrets.bind`, a downstream tool call succeeds without the bot ever receiving the value.

---

## Tasks

### Task 1: Secrets store and bot tools

**Files:**
- Create: `node/src/runtime/secrets.rs` (store + `SecretsTool` capability)
- Modify: `node/src/runtime/mod.rs` to register the tools

**Interfaces:**
- Produces: `SecretsStore { list, put, get_by_id, delete }`; tool specs `secrets.list`, `secrets.set`, `secrets.bind`, `secrets.delete`, `secrets.generate`.

- [ ] **Step 1: Write the failing test** — `secrets.list` returns labels/references with no values; `put` then `get_by_id` round-trips; a bound secret is retrievable by a downstream caller but never appears in the tool's model-visible output.
- [ ] **Step 2: Run to verify RED.**
- [ ] **Step 3: Implement the store and tools.**
- [ ] **Step 4: Run to GREEN.**
- [ ] **Step 5: Commit.**

### Task 2: GPG key generation tool

**Files:**
- Modify: `node/src/runtime/secrets.rs` (or a sibling `gpg.rs`)

**Interfaces:**
- Produces: `secrets.generate { kind: "gpg" } -> { secret_id, public_key }`; the private key is written only into the store.

- [ ] **Step 1: Write the failing test** — generate a key, assert `public_key` is returned and the private key is present in the store but absent from the tool result.
- [ ] **Step 2: Run to verify RED.**
- [ ] **Step 3: Implement via the bundled `gpg` CLI (or a Rust OpenPGP crate), storing the private key in the store.
- [ ] **Step 4: Run to GREEN.**
- [ ] **Step 5: Commit.**

### Task 3: Inline component event, client, and desktop renderer

**Files:**
- Modify: `client/src/types.ts`, `client/src/client.ts` (add `InteractionRequest`, `submitInteraction`, `cancelInteraction`)
- Modify: node stream event enum for `interaction`
- Create: `desktop/src/components/InlineInteraction.tsx`
- Modify: `desktop/src/components/ChatPane.tsx` to render `interaction` events

**Interfaces:**
- Consumes: the `InteractionRequest` shape from Design.
- Produces: `<InlineInteraction request={...} client={...} />`; `client.submitInteraction(id, payload)` / `client.cancelInteraction(id)`.

- [ ] **Step 1: Write the failing test** — a rendered `form` fills one secret field and calls `submitInteraction` with the value, never exposing it to a parent context.
- [ ] **Step 2: Run to verify RED.**
- [ ] **Step 3: Implement the three kinds reusing `PluginOAuthPanel` styling.**
- [ ] **Step 4: Run to GREEN.**
- [ ] **Step 5: Commit.**

### Task 4: Interaction routes and first handler (`oauth.plugin.qq`)

**Files:**
- Create: `node/src/runtime/interaction.rs` (registry, `InteractionHandler` trait, issue/submit/cancel)
- Modify: `node/src/network/routes_*.rs` to add `/api/v1/interactions`
- Modify: `node/src/runtime/oauth.rs` to expose an `InteractionHandler` backed by `start_qr_flow`/`cancel_flow`

**Interfaces:**
- Produces: `InteractionRegistry::issue(...)`, `POST /api/v1/interactions/{id}/submit|cancel`, handler id `oauth.plugin.qq`.

- [ ] **Step 1: Write the failing e2e test** — a character turn issues an inline QQ QR interaction; a fake Yogurt resolves it; the tool result carries `account_hint` and no sign token.
- [ ] **Step 2: Run to verify RED.**
- [ ] **Step 3: Implement the registry, routes, and QQ handler.**
- [ ] **Step 4: Run to GREEN.**
- [ ] **Step 5: Commit.**

### Task 5: End-to-end tests and docs

**Files:**
- Create: `node/tests/secrets_manager_e2e.rs`, `desktop/tests/secrets-login.e2e.cjs`
- Modify: plugin/docs READMEs

- [ ] **Step 1: Add node e2e** covering the Review Focus matrix (no value in stream, double submit, expiry, manual override, bind-then-use).
- [ ] **Step 2: Add desktop Playwright e2e** covering form fill → secret not in stream → connected state.
- [ ] **Step 3: Run the full suite and typechecks.**
- [ ] **Step 4: Commit.**

---

## Execution Handoff

Draft plan for future work. Freeze the Open Questions into a written spec, re-check this plan against it, then choose an execution method (subagent-driven or native).
