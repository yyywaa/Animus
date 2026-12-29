# Inline Interactive Components for Agent-Mediated Auth — Draft Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.
>
> **Status:** forward-looking draft. No spec file exists yet; the **Design & Requirements** section below is the draft spec. Freeze it (answer the Open Questions) and re-check this plan before any implementation.

**Goal:** Let an Animus character emit an interactive UI component (form, button, QR) into the conversation stream so the user can enter credentials / scan / authorize, and the node completes the auth on the agent's behalf without the secret ever entering the LLM context.

**Architecture:** Add a new Experience Stream event kind that carries an opaque `interaction_id` and a component spec. The desktop renderer recognizes it and renders a form/QR inline; submission posts directly to a node endpoint that dispatches to a registered interaction handler (the auth flow). The handler stores the secret in the existing secrets path and appends only a safe outcome event to the stream, which is what the agent actually reads.

**Tech Stack:** Rust/Axum node (`node/src/runtime`, `node/src/network`), TypeScript client (`client/src/client.ts` + `client/src/types.ts`), Electron/React desktop (`desktop/src`, `desktop/electron/preload.ts`), existing `OAuthManager` / plugin auth flow and `PluginOAuthPanel` QR rendering.

**Spec:** inline below (Design & Requirements). Before execution, promote the frozen design to `docs/superpowers/specs/YYYY-MM-DD-streamed-auth-components-design.md` and point this plan at it.

---

## Design & Requirements (draft spec)

### Problem

Today, completing a plugin auth (e.g. QQ sign token, external OAuth, username/password) happens in the Plugin Center settings panel. A character cannot ask the user to complete it inline, and — critically — any secret typed into chat would pass through the model. We want the character to be able to drive onboarding, while secrets bypass the context entirely.

### Goals

- A character can request an interaction from within a turn; the desktop renders it inline in the chat.
- Secrets (passwords, tokens, OAuth codes, MFA codes) are sent from the desktop directly to the node and are **never** written into the Experience Stream, the local Context, Memory, or any model input.
- The agent receives only an outcome: `{ status, account_hint?, reference? }`, where `reference` is an opaque handle it may use to identify the resulting connection, not the secret.
- The mechanism is generic enough to host the existing plugin OAuth/QR flow (QQ sign token, external OAuth) and later arbitrary "user must do X" steps.
- The interaction is one-time, TTL-bounded, cancellable, and revocable; late or duplicate submissions are rejected.

### Non-goals (first milestone)

- Not a generic form/renderer framework for arbitrary UI. Ship the minimal kinds needed by auth: `form` (text/secret fields), `action` (single button, e.g. open OAuth), and `qr`.
- Not a new secrets vault. Reuse `merge_settings_preserving_secrets` / plugin settings secret paths and the keychain/`0600` key file already used for node secrets.
- Not multi-device interaction routing yet (see Open Questions).

### Component model

A component spec, delivered as one event payload:

```jsonc
{
  "interaction_id": "uuid",           // opaque, one-time
  "kind": "form" | "action" | "qr",
  "title": "Connect QQ",
  "fields": [{"key":"uin","label":"QQ 号","type":"text","required":true},
             {"key":"sign_token","label":"签名 Token","type":"secret","required":true}],
  "submit": {"label":"登录"},
  "cancel": {"label":"取消"},
  "expires_at_ms": 1234567890,
  "handler": "oauth.plugin.qq"        // registered handler id, chosen by the requesting tool
}
```

`qr` kind carries `qr_url` and `stage` instead of `fields`. `action` carries `url` for `openExternal`.

### Interaction handler

A node-side trait parallel to `HostCapability`:

```rust
trait InteractionHandler: Send + Sync {
    fn id(&self) -> &'static str;
    fn schema(&self) -> InteractionSchema;
    async fn submit(&self, interaction_id: Uuid, payload: serde_json::Value) -> Result<InteractionOutcome, String>;
    async fn cancel(&self, interaction_id: Uuid) -> Result<(), String>;
}
```

`InteractionOutcome` is the only thing serialized back to the agent: `{ status: "ok" | "failed" | "cancelled", account_hint?, reference?, error? }`.

### Security invariants (copy verbatim into every task)

- Secrets never leave the handler boundary: no secret may be logged, stored in the Experience Stream, or returned in `InteractionOutcome`.
- The `submit` endpoint authenticates the desktop (existing API token / device auth) and validates the `interaction_id` was issued for the requesting character/turn.
- Each `interaction_id` accepts exactly one submission; TTL default 300s; the owner can cancel.
- Rendering a component is not a grant: the underlying permission gate (e.g. plugin `read`/`send` permissions, owner-only) still applies to the resulting connection, exactly as today.

---

## Open Questions (freeze before implementation)

1. Which handlers ship first? Recommended: the existing plugin OAuth/QR flow (`oauth.plugin.qq`) plus one generic plugin credential form. External OAuth `action` after that.
2. Where do generic credentials persist? Recommended: reuse plugin settings secret storage keyed by the plugin id, never a new vault.
3. Multi-device: if the character's turn runs on node A but the user watches on node B, where does the component render and submit? Recommended first milestone: render and submit on the same desktop that is talking to the node that owns the turn; note the gap explicitly.
4. Is `interaction` a first-class tool result or a new stream event type? Recommended: new stream event kind `interaction` plus a normal tool-call record that stays `pending` until resolved, so the agent sees the tool as "in progress" then receives the outcome as the tool result.

---

## Global Constraints

- Rust node is the only place that mutates secrets; desktop is a thin submitter.
- Follow the event ledger rules: append-only, no secret payload in any event, results are derived by `fold`.
- Reuse `OAuthManager`, `OAuthFlowKind`, plugin `auth` spec and `PluginOAuthPanel`; do not fork a second auth system.
- Desktop component styling matches existing `PluginOAuthPanel` / `QRCodeSVG` look.
- Tests must be meaningful (real handler + stub user input), not mocks of the renderer alone.

## Review Focus

- **Secret leakage through stream:** a password entered in a rendered `form` must appear nowhere in `Experience Stream`, `Context`, `Memory`, or the model-visible tool result. Test asserts the persisted/streamed bytes do not contain the secret.
- **Double submit / replay:** a second `POST /submit` with the same `interaction_id` is rejected, and the outcome is emitted only once. Test issues two submits and asserts one `ok` + one `409`.
- **Expiry:** a submit after `expires_at_ms` is rejected with a clear `expired` outcome, and the component is removed from the UI. Test with a short TTL.
- **Cancel/owner intent:** the owner can cancel before submitting; a late submit after cancel is rejected. Test cancel then submit.
- **Unauthorized submitter:** a submit from a non-owner (or wrong device token) is rejected and does not reach the handler. Test with a forged token.

---

## Tasks

### Task 1: Interaction stream event and client types

**Files:**
- Modify: `client/src/types.ts` (add `InteractionRequest`, `InteractionOutcome`, `RuntimeStreamEvent` variants)
- Modify: `client/src/client.ts` (add `submitInteraction(id, payload)` and `cancelInteraction(id)`)
- Modify: `node/src/runtime/...` stream event enum (whichever enum serializes `RuntimeStreamEvent`)

**Interfaces:**
- Produces: `InteractionRequest { interaction_id, kind, title, fields?, url?, qr_url?, stage?, submit, cancel, expires_at_ms }`; `InteractionOutcome { status, account_hint?, reference?, error? }`; `client.submitInteraction(id, payload): Promise<InteractionOutcome>`.

- [ ] **Step 1: Write the failing test** — a client-side type test that a `RuntimeStreamEvent` may carry an `interaction` payload and that `submitInteraction` posts to `/api/v1/interactions/{id}/submit` with the given body.
- [ ] **Step 2: Run it to verify it fails** (`pnpm --dir client typecheck` / `node --test client/...`).
- [ ] **Step 3: Implement the types and client methods.**
- [ ] **Step 4: Run to green.**
- [ ] **Step 5: Commit.**

### Task 2: Interaction handler registry, issue endpoint, and submit/cancel routes

**Files:**
- Create: `node/src/runtime/interaction.rs` (trait, registry, `InteractionOutcome`, issue/cancel bookkeeping)
- Modify: `node/src/network/routes_*.rs` (add `/api/v1/interactions` router); register the module in the router.

**Interfaces:**
- Consumes: `InteractionRequest` shape from Task 1.
- Produces:
  - `InteractionRegistry::register(handler: Arc<dyn InteractionHandler>)`
  - `InteractionRegistry::issue(owner, schema, ttl) -> InteractionRequest`
  - `POST /api/v1/interactions/{id}/submit` and `/cancel`
  - `InteractionHandler` trait as in Design.

- [ ] **Step 1: Write the failing test** — issue an interaction, submit once, assert outcome; submit twice, assert second rejected; submit after TTL, assert expired. Use a stub handler that echoes a safe value.
- [ ] **Step 2: Run to verify RED.**
- [ ] **Step 3: Implement registry + routes with one-time/TTL/cancel.**
- [ ] **Step 4: Run to GREEN.**
- [ ] **Step 5: Commit.**

### Task 3: Inline desktop renderer (form, action, qr)

**Files:**
- Create: `desktop/src/components/InlineInteraction.tsx`
- Modify: `desktop/src/components/ChatPane.tsx` (or wherever stream items render) to render `interaction` events.

**Interfaces:**
- Consumes: `InteractionRequest`, `client.submitInteraction`/`cancelInteraction`, existing `QRCodeSVG`.
- Produces: `<InlineInteraction request={...} client={...} />` that renders the three kinds and calls submit/cancel.

- [ ] **Step 1: Write the failing Playwright/unit test** — a rendered `form` component fills two fields (one secret) and calls `submitInteraction` with those values, never exposing them to any parent context.
- [ ] **Step 2: Run to verify RED.**
- [ ] **Step 3: Implement the renderer reusing PluginOAuthPanel styling.**
- [ ] **Step 4: Run to GREEN.**
- [ ] **Step 5: Commit.**

### Task 4: Wire the plugin OAuth/QR flow as the first handler

**Files:**
- Modify: `node/src/runtime/oauth.rs` / `node/src/network/routes_oauth.rs` to expose an `InteractionHandler` backed by the existing `start_qr_flow`/`cancel_flow`/`start_oauth` paths.
- Modify: `desktop/src/components/InlineInteraction.tsx` for `qr` stage polling.

**Interfaces:**
- Produces: handler id `oauth.plugin.qq`; a character tool/request path that issues the interaction instead of only exposing the settings panel.

- [ ] **Step 1: Write the failing e2e test** — a character turn issues an inline QQ QR interaction; a fake Yogurt resolves it; the agent's tool result contains `account_hint` and no sign token.
- [ ] **Step 2: Run to verify RED.**
- [ ] **Step 3: Implement the handler and inline QR polling.**
- [ ] **Step 4: Run to GREEN.**
- [ ] **Step 5: Commit.**

### Task 5: End-to-end tests and docs

**Files:**
- Create: `node/tests/interaction_auth_e2e.rs` and `desktop/tests/interaction-login.e2e.cjs`.
- Modify: `docs/` and plugin README for the new inline flow.

- [ ] **Step 1: Add node e2e** covering the Review Focus matrix (leak, replay, expiry, cancel, unauthorized).
- [ ] **Step 2: Add desktop Playwright e2e** covering form fill → secret not in stream → connected state.
- [ ] **Step 3: Run the full suite and typechecks.**
- [ ] **Step 4: Commit.**

---

## Execution Handoff

This is a draft plan for future work. Before implementing, freeze the Open Questions into a written spec, re-check this plan against it, then choose an execution method (subagent-driven or native).
