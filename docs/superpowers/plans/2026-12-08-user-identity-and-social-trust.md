# Animus User Identity, PQC Encrypted Ledger, Privacy-Split Memory & Territory Trust Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Refactor Animus end-to-end (Node, Cloud, Desktop, Android) from a single-user plaintext device model to a decentralized hybrid post-quantum user identity, end-to-end encrypted ledger, privacy-orthogonal memory architecture, and bilateral role-scoped device permission model.

**Architecture:** Extract a shared pure-Rust crate `crates/animus-crypto` (Ed25519 + ML-DSA-65 hybrid signatures, standardized X-Wing KEM, XChaCha20-Poly1305 AEAD, 3-message PQ-AKE handshake, and verifiable plaintext `CharacterAuthClaim`s) shared by `node` and `android/rust-bridge`. Rebase `node/src/core/` onto immutable `character_uuid`, privacy-orthogonal `MemorySlot` (`Soul` / non-private `Relationship` / 1:1-only `PrivateLongTerm` & `PrivateRecent`), and `ExperienceKind` (`Direct` / `Group`), then upgrade SQLCipher + AAD-bound storage, Cloudflare D1/Worker per-character auth, `animus/rpc/2` P2P, Desktop, and Android.

**Tech Stack:** Rust (edition 2024, `iroh` 1.6, `rusqlite` bundled-sqlcipher, `ed25519-dalek`, `ml-dsa` / FIPS 204, `x-wing` / `ml-kem` FIPS 203, `chacha20poly1305`, `blake3`, `argon2`, `hkdf`, `axum`), TypeScript (Cloudflare Workers + D1, Electron/React), Kotlin + Jetpack Compose + Android Keystore / SQLCipher for Android.

**Spec:** `docs/superpowers/specs/2026-12-08-user-identity-and-social-trust-design.md`

## Global Constraints

- Animus has no "local" privilege concept: never write `if is_local_device { allow }` branches in authorization paths; single-user defaults are provisioned via explicit migration/init rules.
- Hybrid signatures require **both** Ed25519 and ML-DSA-65 to verify; `user_id` format is `"u1:" + hex(BLAKE3(canonical(ed25519_pk || mldsa65_pk)))` (32 bytes / 64 hex chars).
- All sender-controlled routing and optimistic-lock header fields (`event_id`, `character_uuid`, `channel`, `event_type`, `experience_id`, `slot_key`, `base_revision`, `resolves_conflict_id`, `occurred_at`, `source_device_id`, `dek_version`) must be bound in AEAD AAD.
- Group contexts must **physically never** load any participant's `PrivateLongTerm` or `PrivateRecent` (except read-only owner private memory when `share_owner_private_memory_externally == true`); Compact must **never** receive the system prefix.
- No plaintext conversation or memory payload may be written to Cloudflare D1, local SQLite, or Android `ChatCache`.
- Hard cutover to ALPN `animus/rpc/2` across `node` and `android/rust-bridge` with no unauthenticated `animus/rpc/1` fallback.
- Friend/work tool nodes never receive `CharacterDek` and never sync ledgers; they authorize `InvokeTool` using `CharacterAuthClaim` + local landlord policy intersection.
- **Vault unlock & zero legacy compatibility:** Desktop nodes unlock the local key vault / SQLCipher DB via OS Keychain automatically; headless VPS nodes unlock via a `0600` local key file or environment variable. Do **not** build legacy plaintext-DB / `MemoryLayer` / `peers.json` compatibility or migration shims—start clean on the new schema and provide only standard multi-device identity/key-bundle export & import for pairing secondary owned devices.
- **`CharacterAuthClaim` expiry:** Default validity is 7 days, automatically renewed by full nodes carrying `user.key` before expiry.
- **Cloudflare Worker PQC verification:** Compile `crates/animus-crypto` to a lightweight `wasm32-unknown-unknown` module consumed by `cloud/` so Node, Android, and Cloudflare share the exact same canonical serialization and hybrid signature verification code.

## Review Focus

- **Tampered header replay across experiences:** Modifying `experience_id` or `slot_key` in D1 while reusing valid `payload_enc` must fail AEAD decryption via AAD mismatch (covered in Task 1 & Task 3).
- **Group context privacy leak from 1:1 private chat:** Alice's 1:1 private memory must never appear in an Alice+Bob `Group` context or in a `Group` Compact checkpoint (covered in Task 2 & Task 4).
- **Stale offline `CharacterPolicyUpdated` vs. DEK rotation:** Offline node re-encrypting pending chat events after a `dek_version` bump must succeed for chat events while never re-signing or mutating a `CharacterPolicyUpdated` / `CharacterAuthClaim` (covered in Task 3).
- **StandardDevice privilege escalation:** A phone holding only a `StandardDevice` `DeviceDelegation` (no `user.key`) attempting `patch_character` / member mutation / `participants` change must be rejected with `forbidden` even when `caller.user_id == owner_user_id` (covered in Task 5 & Task 8).
- **Multi-device identity bundle sync:** Importing an exported owned-device bundle on a secondary node (VPS) must preserve the exact `user_id`, `character_uuid`, and `CharacterDek` from the primary node (Mac) without generating duplicate root identities (covered in Task 3).

---

### Task 1: Shared Hybrid PQC Crypto & Auth Claims Crate (`crates/animus-crypto`)

**Files:**
- Create: `crates/animus-crypto/Cargo.toml`
- Create: `crates/animus-crypto/src/lib.rs`
- Create: `crates/animus-crypto/src/hybrid_sig.rs`
- Create: `crates/animus-crypto/src/xwing_wrap.rs`
- Create: `crates/animus-crypto/src/envelope.rs`
- Create: `crates/animus-crypto/src/claims.rs`
- Create: `crates/animus-crypto/src/handshake.rs`
- Test: `crates/animus-crypto/tests/pqc_vectors.rs`

**Interfaces:**
- Consumes: none (foundational crate).
- Produces:
  - `HybridSigningKey`, `HybridVerifyKey`, `HybridSignature`, `compute_user_id(&HybridVerifyKey) -> String` (`"u1:"` + 64 hex chars).
  - `XWingSecretKey`, `XWingPublicKey`, `WrappedDek`, `wrap_dek(&XWingPublicKey, &[u8; 32], uuid::Uuid, &str, u32) -> Result<WrappedDek, CryptoError>`, `unwrap_dek(&XWingSecretKey, &WrappedDek, uuid::Uuid, &str, u32) -> Result<[u8; 32], CryptoError>`.
  - `EventHeader`, `encrypt_payload(&[u8; 32], &EventHeader, &[u8]) -> Result<Vec<u8>, CryptoError>`, `decrypt_payload(&[u8; 32], &EventHeader, &[u8]) -> Result<Vec<u8>, CryptoError>`.
  - `DeviceTrustTier`, `DeviceDelegation` (`sign` / `verify`), `CharacterAuthClaim` (`sign` / `verify`).
  - `PqAkeClient` / `PqAkeServer` 3-message (1.5-RTT) handshake yielding `SessionCipher` (`encrypt_frame` / `decrypt_frame`).

- [ ] **Step 1: Scaffold `crates/animus-crypto/Cargo.toml` and write failing crypto tests**

Create `crates/animus-crypto/Cargo.toml` (edition 2024, pure-Rust PQC + AEAD + BLAKE3 + HKDF + Argon2 + serde + uuid). Write `crates/animus-crypto/tests/pqc_vectors.rs` asserting:
1. `compute_user_id` returns `"u1:"` + 64 lowercase hex chars and is deterministic.
2. Hybrid signature fails if either Ed25519 or ML-DSA-65 signature bytes are flipped.
3. `wrap_dek` / `unwrap_dek` succeeds for matching `(character_uuid, device_id, dek_version)` and fails if any AAD parameter is altered.
4. `encrypt_payload` / `decrypt_payload` fails when any `EventHeader` field (`experience_id`, `slot_key`, `base_revision`, `channel`, `source_device_id`, `dek_version`) is tampered after encryption.
5. `DeviceDelegation` and `CharacterAuthClaim` sign/verify round-trip and reject expired or modified claims.
6. 3-message `PqAkeClient` / `PqAkeServer` handshake completes, rejects tampered transcript or mismatched `remote_device_id`, verifies key-confirmation MAC, and encrypts/decrypts bidirectional frames.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test --manifest-path crates/animus-crypto/Cargo.toml`
Expected: FAIL (modules unimplemented).

- [ ] **Step 3: Implement `hybrid_sig.rs`, `xwing_wrap.rs`, `envelope.rs`, `claims.rs`, and `handshake.rs`**

Implement deterministic canonical byte serialization (length-prefixed fields, domain separation prefixes `"animus-device-delegation-v2:"`, `"animus-character-auth-claim-v2:"`, `"animus-dek-wrap-v2"`, `"animus-pq-ake-v2:"`), standardized X-Wing KEM, full `EventHeader` AAD binding, and the 3-message PQ-AKE state machine (`ClientHello` -> `ServerHello` -> `ClientFinish` with `mac_c` key confirmation).

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test --manifest-path crates/animus-crypto/Cargo.toml`
Expected: PASS (all 6 test suites green).

- [ ] **Step 5: Commit**

```bash
git add crates/animus-crypto
git commit -m "feat(crypto): add shared hybrid PQC, X-Wing DEK wrap, AAD envelope, and 3-msg PQ-AKE crate"
```

---

### Task 2: Unified Privacy-Split Memory & Experience Core (`node/src/core/`)

**Files:**
- Modify: `node/Cargo.toml` (add `animus-crypto = { path = "../crates/animus-crypto" }`)
- Modify: `node/src/core/event.rs`
- Modify: `node/src/core/state.rs`
- Modify: `node/src/core/context.rs`
- Modify: `node/src/core/mod.rs`
- Test: `node/src/core/tests.rs` (or existing inline/integration core tests)

**Interfaces:**
- Consumes: `animus_crypto::{CharacterAuthClaim, HybridSignature, HybridVerifyKey}`
- Produces:
  - `MemorySlot::{Soul, Relationship { user_id }, PrivateLongTerm { user_id }, PrivateRecent { user_id }}` with `MemorySlot::slot_key(&self) -> String` (`"soul"`, `"rel:<uid>"`, `"priv_lt:<uid>"`, `"priv_rc:<uid>"`).
  - `ExperienceKind::{Direct { peer_user_id: String }, Group}`, `GroupAccessRole::{Chat, Observe}`.
  - `CharacterPolicy { owner_user_id, direct_chat_users, group_members, share_owner_private_memory_externally, sync_device_ids, territory_grants, revoked_device_ids, active_dek_version }`.
  - Updated `EventEnvelope` (using `character_uuid: Uuid`) and `EventPayload` variants (`MemoryUpdated { slot }`, `ConflictRecorded { slot }`, `ExperienceCreated { kind, participants }`, `ExperienceUpdated { participants }`, `InputRecorded { speaker_user_id: Option<String> }`, `CharacterPolicyUpdated`, `DreamCheckpointRecorded`, `OwnerKeyRotated`).
  - `LocalContext::build_for_experience(state, base_instructions, experience_id, viewer_policy, max_experiences, stream) -> LocalContext` enforcing physical privacy isolation.

- [ ] **Step 1: Write failing core unit tests**

Add tests covering:
1. `MemorySlot::slot_key` round-trip and independent optimistic locking per slot.
2. `ExperienceSummary::is_visible_to` for `Direct` and `Group`, plus invariant rejecting `Direct -> Group` transitions in `EventEnvelope::validate` / `CoreState::apply`.
3. `LocalContext::build_for_experience` for `Group { Alice, Bob }`: includes `Soul`, `Relationship(Alice)`, `Relationship(Bob)`, and **strictly excludes** `PrivateLongTerm(Alice)`, `PrivateRecent(Alice)`, `PrivateLongTerm(Bob)`, and `Direct(Alice)` from directory.
4. `LocalContext::build_for_experience` for `Direct { owner }`: includes `Soul`, `Relationship(owner)`, `Private*(owner)`, non-private `Relationship` summaries of social circle, and full experience directory.
5. `LocalContext::build_for_experience` for `Direct { Alice }` with `share_owner_private_memory_externally = false` vs `true`.
6. `DreamCheckpointRecorded` advances `digested_event_ids` and `last_dreamed_at` without bumping any `MemorySlot` revision.
7. `OwnerKeyRotated` updates `CoreState.policy.owner_user_id` while preserving `character_uuid`.

- [ ] **Step 2: Run core tests to verify failure**

Run: `cargo test --manifest-path node/Cargo.toml core::`
Expected: FAIL (old `MemoryLayer` / missing new types).

- [ ] **Step 3: Refactor `event.rs`, `state.rs`, `context.rs`, and `mod.rs`**

Replace `MemoryLayer` with `MemorySlot`, add `ExperienceKind` and `participants`, add `speaker_user_id: Option<String>` (validating non-empty for newly constructed `UserClient` inputs while permitting `None` on legacy deserialization), update `CoreState::apply_in_place`, and replace `LocalContext::build_initial` with `build_for_experience`.

- [ ] **Step 4: Run core tests to verify pass**

Run: `cargo test --manifest-path node/Cargo.toml core::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add node/Cargo.toml node/src/core/
git commit -m "feat(core): refactor to character_uuid, privacy-split MemorySlot, and Direct/Group experiences"
```

---

### Task 3: Encrypted Local Storage, Key Vault & Owned-Device Bundle Export (`node/src/storage/`)

**Files:**
- Modify: `node/Cargo.toml` (switch `rusqlite` to `bundled-sqlcipher`, add `argon2`, OS Keychain crate)
- Create: `node/src/storage/vault.rs`
- Modify: `node/src/storage/sqlite.rs`
- Modify: `node/src/storage/sync.rs`
- Modify: `node/src/storage/mod.rs`
- Test: `node/tests/encrypted_storage_and_vault.rs`

**Interfaces:**
- Consumes: `animus_crypto::{EventHeader, encrypt_payload, decrypt_payload, wrap_dek, unwrap_dek, HybridSigningKey, XWingSecretKey}` and Task 2 `core` types.
- Produces:
  - `LocalVault` (`unlock_or_init` via OS Keychain on Desktop or `0600` key file / env var on headless VPS, `user_signing_key`, `device_sig_key`, `device_kem_key`, `get_dek(character_uuid, dek_version)`, `put_dek`, `export_owned_device_bundle`, `import_owned_device_bundle`).
  - `SqliteStore::open_encrypted(path, db_key, vault)` storing `EventHeader` columns + `payload_enc BLOB` with SQLCipher `PRAGMA key` (clean new schema, no legacy plaintext compatibility shim).
  - `SqliteStore::reencrypt_pending_after_dek_rotation(character_uuid, new_dek_version)` (re-encrypts normal pending events only; skips/flags `CharacterPolicyUpdated` so owner signatures are never invalidated).

- [ ] **Step 1: Write failing integration tests in `node/tests/encrypted_storage_and_vault.rs`**

Assert:
1. Opening the SQLCipher database file without the key fails; inspecting raw file bytes finds zero plaintext message strings.
2. Tampering `experience_id` or `slot_key` directly in SQLite causes `load_events` decryption to fail with AAD mismatch error.
3. `reencrypt_pending_after_dek_rotation` re-encrypts pending `InputRecorded` under `dek_version = 2` and refuses to mutate/re-sign a pending `CharacterPolicyUpdated`.
4. `export_owned_device_bundle` / `import_owned_device_bundle` transfers `user_id`, `character_uuid`, and `CharacterDek` cleanly to a secondary owned node (VPS) with `0600` key-file unlock.

- [ ] **Step 2: Run storage tests to verify failure**

Run: `cargo test --manifest-path node/Cargo.toml --test encrypted_storage_and_vault`
Expected: FAIL.

- [ ] **Step 3: Implement `vault.rs`, encrypted `sqlite.rs`, and `sync.rs` updates**

Wire SQLCipher `PRAGMA key`, OS Keychain / `0600` key-file / env-var KEK unlock, full `EventHeader` AAD encryption on write / decryption on read, offline pending event re-encryption guard, and owned-device bundle export/import.

- [ ] **Step 4: Run storage tests to verify pass**

Run: `cargo test --manifest-path node/Cargo.toml --test encrypted_storage_and_vault`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add node/Cargo.toml node/src/storage/ node/tests/encrypted_storage_and_vault.rs
git commit -m "feat(storage): add SQLCipher encryption, full-AAD event cipher, key vault, and owned-device bundle sync"
```

---

### Task 4: Runtime Privacy Guards, Pure-Stream Compact & Privacy-Split Dreaming (`node/src/runtime/`)

**Files:**
- Modify: `node/src/runtime/character.rs`
- Modify: `node/src/runtime/tools/memory.rs` (or tool registration module in `node/src/runtime/tools/`)
- Modify: `node/src/runtime/compact.rs`
- Modify: `node/src/runtime/dreaming.rs`
- Modify: `node/src/runtime/fix.rs`
- Modify: `node/src/runtime/engine.rs`
- Test: `node/tests/privacy_dreaming_and_compact.rs`

**Interfaces:**
- Consumes: Task 2 `MemorySlot` / `ExperienceKind` / `LocalContext`, Task 3 encrypted `StoreHandle`.
- Produces:
  - `CharacterConfig` keyed by `character_uuid: Uuid`.
  - Built-in tools: `memory.update_soul`, `memory.update_relationship`, `memory.update_private` (hard-guarded to 1:1 `Direct` context for matching `peer_user_id` only).
  - `experience.list` / `experience.open` / `experience.expand_compact` guarded by mutual visibility across `experience.participants`.
  - `run_compact` strictly consuming only the experience's stream + prior checkpoint (never system prefix).
  - `run_dreaming_for_character` branching on `ExperienceKind::Direct` (updates `PrivateRecent` -> `PrivateLongTerm` -> `Relationship` -> `Soul`) vs `ExperienceKind::Group` (updates only `Relationship(uid)` per `active_speakers` -> `Soul`, never touching any `Private*` slot) and emitting `DreamCheckpointRecorded` when all slots return `should_update: false`.

- [ ] **Step 1: Write failing runtime tests in `node/tests/privacy_dreaming_and_compact.rs`**

Assert:
1. In a `Group { Alice, Bob }` turn, calling `memory.update_private` is hard-rejected; calling `experience.open` on `Direct(Alice)` is hard-rejected; `memory.update_relationship` succeeds.
2. In `Direct(Alice)` with `share_owner_private_memory_externally = true`, owner private memory is read-only: calling `memory.update_private` targeting `owner_user_id` is hard-rejected.
3. Auto-compact on `Group { Alice, Bob }` passes **zero** system-prefix text (`Soul`, `PrivateMemory`) to the mock LLM `complete` call—only the group's own stream messages.
4. Dreaming on a `Group { Alice, Bob }` experience never invokes or updates `PrivateRecent` or `PrivateLongTerm` for any user; Dreaming on `Direct(Alice)` updates `PrivateRecent(Alice)` / `PrivateLongTerm(Alice)` / `Relationship(Alice)` / `Soul` independently; when all return `should_update: false`, emits `DreamCheckpointRecorded` without bumping any memory slot revision.

- [ ] **Step 2: Run runtime tests to verify failure**

Run: `cargo test --manifest-path node/Cargo.toml --test privacy_dreaming_and_compact`
Expected: FAIL.

- [ ] **Step 3: Implement runtime updates across `character.rs`, `tools/`, `compact.rs`, `dreaming.rs`, `fix.rs`, and `engine.rs`**

Update `CharacterRuntime` context map to key on `(character_uuid, experience_id)`, wire tool visibility guards, update `fix.rs` to resolve `MemorySlot` conflicts, and implement `Direct`/`Group` Dreaming dispatch.

- [ ] **Step 4: Run runtime tests to verify pass**

Run: `cargo test --manifest-path node/Cargo.toml --test privacy_dreaming_and_compact`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add node/src/runtime/ node/tests/privacy_dreaming_and_compact.rs
git commit -m "feat(runtime): enforce privacy-split tools, prefix-free compact, and Direct/Group dreaming"
```

---

### Task 5: `animus/rpc/2` 3-Message PQ-AKE & Bilateral Device Trust (`node/src/network/p2p/`)

**Files:**
- Create: `node/src/network/p2p/users.rs` (`users.json` trusted user book with `verified_at`)
- Create: `node/src/network/p2p/territory.rs` (`territory_policy.json` addressing + bilateral rules)
- Modify: `node/src/network/p2p/protocol.rs` (ALPN `animus/rpc/2`, `character_uuid`, `experience_id`, `CharacterAuthClaim` attachment on `InvokeTool`)
- Modify: `node/src/network/p2p/node.rs` (3-message PQ-AKE + `SessionCipher` framing, bilateral intersection, `StandardDevice` vs root-signed policy enforcement)
- Modify: `node/src/network/p2p/mod.rs`
- Remove: legacy `node/src/network/p2p/peers.rs` (replaced by `users.rs` + `territory.rs`)
- Test: `node/tests/p2p_iroh.rs`

**Interfaces:**
- Consumes: `animus_crypto::{PqAkeClient, PqAkeServer, SessionCipher, DeviceDelegation, DeviceTrustTier, CharacterAuthClaim}`
- Produces:
  - `ANIMUS_RPC_ALPN = b"animus/rpc/2"`
  - `TrustedUserStore`, `TerritoryPolicyStore` (`check_bilateral_tool_auth(claim, remote_device_id, scope)`)
  - `CallerIdentity { user_id, device_id, tier: DeviceTrustTier }` passed to `ClientRpcHandler`.

- [ ] **Step 1: Update `node/tests/p2p_iroh.rs` with failing `animus/rpc/2` integration tests**

Assert over real local Iroh QUIC connections:
1. Unverified/untrusted user fails 3-message PQ-AKE handshake (`unauthorized`).
2. Verified peer completes 3-message PQ-AKE and exchanges encrypted RPC frames.
3. Friend's work node (holding **no** `CharacterDek` and no ledger) verifies `CharacterAuthClaim` + local landlord policy intersection to allow `rpc_tool`, rejects `rpc_shell` when either side withholds it, and rejects expired or tampered `CharacterAuthClaim`.
4. A `StandardDevice` peer with `caller.user_id == owner_user_id` can chat via `ClientChatStream` but is rejected (`forbidden`) on `patch_character` / `put_memory` / policy updates.
5. `Observe` group member can pull group stream but is rejected (`forbidden`) on `ClientChatStream`; stranger does not see the character in `list_characters`.

- [ ] **Step 2: Run P2P integration tests to verify failure**

Run: `cargo test --manifest-path node/Cargo.toml --test p2p_iroh`
Expected: FAIL.

- [ ] **Step 3: Implement `users.rs`, `territory.rs`, `protocol.rs`, and `node.rs`**

Wire the 3-message PQ-AKE handshake and `SessionCipher` frame transport, enforce bilateral intersection uniformly with zero `if is_local_device` shortcuts, and enforce `StandardDevice` vs root-signed admin boundaries.

- [ ] **Step 4: Run P2P integration tests to verify pass**

Run: `cargo test --manifest-path node/Cargo.toml --test p2p_iroh`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add node/src/network/p2p/ node/tests/p2p_iroh.rs
git commit -m "feat(p2p): cut over to animus/rpc/2 with 3-msg PQ-AKE and bilateral CharacterAuthClaim trust"
```

---

### Task 6: Cloudflare Worker & D1 Encrypted Ledger + Per-Character Auth (`cloud/`)

**Files:**
- Create: `cloud/migrations/0002_pqc_encrypted_ghost_ledger.sql`
- Create: `cloud/src/auth.ts` (loads `crates/animus-crypto` compiled `wasm32-unknown-unknown` verifier for `CharacterAuthClaim` and device request auth headers, with timestamp window + idempotency checks)
- Modify: `cloud/src/types.ts`
- Modify: `cloud/src/ledger.ts`
- Modify: `cloud/src/index.ts`
- Test: `cloud/tests/ledger.test.ts` (and new `cloud/tests/auth.test.ts`)

**Interfaces:**
- Consumes: `EventHeader` + `payload_enc` + `CharacterAuthClaim` wire format from Task 1.
- Produces:
  - D1 schema with `character_uuid`, `payload_enc`, `dek_version`, `slot_key`, `character_policy_revisions`, `character_auth_claims`.
  - Authenticated `/sync` and `/lease` endpoints verifying device hybrid signatures against `character_auth_claims.sync_device_ids` (no shared `SYNC_TOKEN`).

- [ ] **Step 1: Write failing Worker auth & encrypted ledger tests in `cloud/tests/auth.test.ts` and `cloud/tests/ledger.test.ts`**

Assert:
1. Unauthenticated or non-whitelisted device calling `/sync` or `/lease` for `character_uuid` receives `403`.
2. Valid `CharacterPolicyUpdated` with owner-signed `CharacterAuthClaim` verifies without decrypting `payload_enc`, advances `character_policy_revisions`, and updates `sync_device_ids` and `active_dek_version`.
3. Tampered `CharacterAuthClaim` or stale `policy_revision` is rejected.
4. `memory_updated` locks atomically on `(character_uuid, slot_key)` across `"soul"`, `"rel:<uid>"`, `"priv_lt:<uid>"`, `"priv_rc:<uid>"`; `dream_checkpoint_recorded` commits on `priority` channel without touching `memory_revisions`.
5. Repeated `/sync` with same `event_id` and repeated `/lease` from same holder within window are idempotent; expired timestamp window is rejected.

- [ ] **Step 2: Run cloud tests to verify failure**

Run: `pnpm --dir cloud test`
Expected: FAIL.

- [ ] **Step 3: Implement `0002_pqc_encrypted_ghost_ledger.sql`, `auth.ts`, `types.ts`, `ledger.ts`, and `index.ts`**

Add D1 migration, wire hybrid signature verifier for `CharacterAuthClaim` and request headers, replace `SYNC_TOKEN` check with per-`character_uuid` device authorization, and update optimistic locking to `(character_uuid, slot_key)`.

- [ ] **Step 4: Run cloud tests and typecheck**

Run: `pnpm --dir cloud typecheck && pnpm --dir cloud test`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add cloud/
git commit -m "feat(cloud): add encrypted D1 schema, plaintext CharacterAuthClaim verification, and per-character auth"
```

---

### Task 7: Node HTTP API & Desktop Electron UI (`node/src/network/`, `client/`, `desktop/`)

**Files:**
- Modify: `node/src/network/state.rs`
- Modify: `node/src/network/routes_characters.rs`
- Modify: `node/src/network/routes_p2p.rs`
- Modify: `node/src/network/routes_sync.rs`
- Modify: `client/src/types.ts`
- Modify: `desktop/src/components/ActivitySpaceModal.tsx` (and character/memory panels)
- Modify: `desktop/src/i18n.ts`
- Test: `node/tests/api_and_streaming.rs`

**Interfaces:**
- Consumes: Task 3 `LocalVault`, Task 4 `CharacterRuntime`, Task 5 `TrustedUserStore` / `TerritoryPolicyStore`.
- Produces:
  - HTTP endpoints for trusted users (`/api/v1/users`), offline `DeviceDelegation` signing (`/api/v1/identity/delegate-device`), `CharacterPolicy` & `CharacterAuthClaim` updates (`/api/v1/characters/:uuid/policy`), `Direct`/`Group` experience management, and `MemorySlot` CRUD.
  - Updated Desktop UI for public-key card exchange & fingerprint verification, role-scoped device grants, `Direct`/`Group` member controls, `share_owner_private_memory_externally` toggle, and privacy-split memory editor.

- [ ] **Step 1: Update `node/tests/api_and_streaming.rs` with failing API tests**

Assert HTTP routes enforce `character_uuid`, `MemorySlot` read/write, trusted user CRUD, offline `DeviceDelegation` generation, and bilateral device-grant checks.

- [ ] **Step 2: Run API tests to verify failure**

Run: `cargo test --manifest-path node/Cargo.toml --test api_and_streaming`
Expected: FAIL.

- [ ] **Step 3: Implement HTTP routes, `client/src/types.ts`, and Desktop UI + `i18n.ts`**

Wire new routes to `LocalVault`, `TrustedUserStore`, `TerritoryPolicyStore`, and `CharacterRuntime`; update Desktop components and zh/en/ja i18n strings.

- [ ] **Step 4: Run Rust tests and Desktop typecheck/build**

Run: `cargo test --manifest-path node/Cargo.toml && pnpm --dir desktop build`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add node/src/network/ node/tests/api_and_streaming.rs client/ desktop/
git commit -m "feat(desktop): add user trust book, bilateral role grants, Direct/Group controls, and privacy-split memory UI"
```

---

### Task 8: Android `rust-bridge` PQC & `animus/rpc/2` Refactor (`android/rust-bridge/`)

**Files:**
- Modify: `android/rust-bridge/Cargo.toml` (add `animus-crypto = { path = "../../crates/animus-crypto" }`)
- Modify: `android/rust-bridge/src/lib.rs`
- Modify: `android/app/src/main/java/dev/animus/android/IrohBridge.kt`
- Test: `android/rust-bridge/tests/bridge_pqc.rs`

**Interfaces:**
- Consumes: `crates/animus-crypto` (3-message PQ-AKE, `DeviceDelegation`, `HybridSigningKey`, `XWingSecretKey`).
- Produces:
  - JNI functions: `getDeviceIdentityJson`, `importDeviceDelegationJson`, `importUserKeyJson`, `upsertTrustedUserJson`, `clientCallV2(host, characterUuid, action, payloadJson)`, `clientChatStreamV2(host, characterUuid, experienceIdOpt, content, requestId, callback)`.

- [ ] **Step 1: Write failing Rust tests in `android/rust-bridge/tests/bridge_pqc.rs`**

Assert:
1. Device identity initialization generates and persists `device.key`, `device_sig.key`, and `device_kem.key`.
2. Importing a `StandardDevice` `DeviceDelegation` verifies signature and binds to local `device_id` (rejecting mismatched `device_id`).
3. Bridge connects over `animus/rpc/2` with 3-message PQ-AKE and streams chat events carrying `character_uuid`, `experience_id`, and `speaker_user_id`.

- [ ] **Step 2: Run bridge tests to verify failure**

Run: `cargo test --manifest-path android/rust-bridge/Cargo.toml`
Expected: FAIL.

- [ ] **Step 3: Refactor `android/rust-bridge/src/lib.rs` and `IrohBridge.kt`**

Cut over to `animus/rpc/2` + `PqAkeClient` + `SessionCipher`, add device delegation and trusted-user JNI bindings, and pass `character_uuid` / `experience_id`.

- [ ] **Step 4: Run bridge tests and verify Android target compilation**

Run: `cargo test --manifest-path android/rust-bridge/Cargo.toml`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add android/rust-bridge/ android/app/src/main/java/dev/animus/android/IrohBridge.kt
git commit -m "feat(android-bridge): upgrade rust-bridge to shared PQC crypto and animus/rpc/2"
```

---

### Task 9: Android App Encrypted Cache, Models, Worker, Compose UI & `AGENTS.md` Sync (`android/app/`, `AGENTS.md`)

**Files:**
- Modify: `android/app/build.gradle.kts` (add SQLCipher for Android + AndroidX Security Crypto / Keystore support)
- Modify: `android/app/src/main/java/dev/animus/android/ChatCache.kt`
- Modify: `android/app/src/main/java/dev/animus/android/AnimusModels.kt`
- Modify: `android/app/src/main/java/dev/animus/android/AnimusViewModel.kt`
- Modify: `android/app/src/main/java/dev/animus/android/ChatDeliveryWorker.kt`
- Modify: `android/app/src/main/java/dev/animus/android/MainActivity.kt`
- Modify: `AGENTS.md` (sync §§4–6 with encrypted ledger, privacy-split memory, and bilateral territory permissions)
- Test: `android/app/src/test/java/dev/animus/android/AnimusModelsAndCacheTest.kt`

**Interfaces:**
- Consumes: Task 8 `IrohBridge.kt` v2 JNI API.
- Produces:
  - Hardware-Keystore-encrypted `ChatCache` keyed by `(character_uuid, experience_id)`.
  - Updated Compose UI supporting identity/fingerprint verification, `Direct`/`Group` experience switching, speaker badges (including legacy unknown speaker), read-only `Observe` mode, and privacy-split memory views (owner-only controls gated on root key availability).

- [ ] **Step 1: Write failing Kotlin unit tests in `AnimusModelsAndCacheTest.kt`**

Assert:
1. Model deserialization handles `character_uuid`, `ExperienceKind` (`Direct` / `Group`), `speaker_user_id = null` (renders "历史身份未知"), and `Observe` role disabling send capability.
2. Cache keys strictly separate `(character_uuid, exp_a)` and `(character_uuid, exp_b)` and never store plaintext payloads on disk.

- [ ] **Step 2: Run Android unit tests to verify failure**

Run: `cd android && ./gradlew testDebugUnitTest`
Expected: FAIL.

- [ ] **Step 3: Refactor `ChatCache.kt`, `AnimusModels.kt`, `AnimusViewModel.kt`, `ChatDeliveryWorker.kt`, `MainActivity.kt`, and update `AGENTS.md`**

Migrate `ChatCache.kt` to Android Keystore-backed encrypted storage, update `ChatDeliveryWorker` to deliver with `(character_uuid, experience_id)`, rebuild Compose screens for identity verification, `Direct`/`Group` switching, and `Observe` read-only mode, and sync `AGENTS.md` §§4–6.

- [ ] **Step 4: Run Android unit tests and full repo verification**

Run: `cd android && ./gradlew testDebugUnitTest && cd .. && cargo test --manifest-path crates/animus-crypto/Cargo.toml && cargo test --manifest-path node/Cargo.toml && pnpm --dir cloud test`
Expected: PASS across all suites.

- [ ] **Step 5: Commit**

```bash
git add android/ AGENTS.md
git commit -m "feat(android): add hardware-encrypted ChatCache, Direct/Group UI, PQC identity, and sync AGENTS.md"
```
