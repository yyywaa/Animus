# Dreaming Experience Redesign — Superpowers Execution Plan

2026-12-24 · 待实施 · [设计规范](../specs/2026-12-24-dreaming-experience-redesign.md)

> **For the Implementing Agent:** Execute strictly in order (Task 1 → Task 7). Every Task is one self-contained commit. Run `cd node && ANIMUS_VAULT_KEY_HEX="$(openssl rand -hex 32)" cargo test --offline ...` and `pnpm --dir desktop typecheck` (for frontend tasks) plus `git diff --check` before every commit. Stage ONLY touched files (`git add <paths>`, never `git add -A`).

**Locked Decisions (from design interview):**
1. **Changed-experiences input:** Hybrid manifest — always list all changed experiences in the scope (`id`, `title`, time range, new-event count, `checkpoint_id`); when total new events in the scope `<= 20`, inline the new messages below the manifest to save a round-trip; otherwise let the model call `experience_open` / `experience_expand_compact`.
2. **Memory write semantics:** Live tool writes (identical to daytime chat) — every `memory_update_*` tool call immediately runs `commit_memory` with revision & lock checks and returns conflicts to the model; on clean completion, mark the Dream experience `Completed` and write `DreamCheckpointRecorded` covering all digested source events; on cancellation/lease loss, do NOT mark source events digested.
3. **Dream trace eviction:** No fixed `K` cap — reuse the 450 MB automatic ledger compaction (prioritizing completed `Dream` streams ahead of `Conversation` streams) plus manual selection cleanup of old `Dream` experiences.
4. **Desktop UI:** Keep 「经历目录」 clean (`Conversation` only by default). Provide a dedicated **「最近做梦」** entry (and clickable top dreaming banner) that opens the latest `category == Dream` experience with live streaming while running, plus switching/selecting older dreams for cleanup.

---

## Task 1: First-Class `ExperienceCategory` (`Conversation` / `Dream`)

**Files:**
- Modify: `node/src/core/event.rs`
- Modify: `node/src/core/state.rs`
- Modify: `node/src/core/context.rs`
- Modify: `node/src/core/mod.rs`
- Modify: `node/src/network/routes_characters.rs`
- Modify: `client/src/types.ts`

**Goal:** Introduce backward-compatible `ExperienceCategory` on `ExperienceCreated` & `ExperienceSummary` so system invariants (active chat resolution, daytime timeline, anti-recursion, directory quotas) rely on types rather than tags.

**Do NOT:**
- Do NOT break deserialization of existing `ExperienceCreated` events lacking `category` (must default to `ExperienceCategory::Conversation`).
- Do NOT bump `CORE_STATE_SNAPSHOT_VERSION` unnecessarily if `#[serde(default)]` preserves backward compatibility; if snapshot format changes, handle cleanly.

**Steps:**
1. In `node/src/core/event.rs`, add:
   ```rust
   #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
   #[serde(rename_all = "snake_case")]
   pub enum ExperienceCategory {
       #[default]
       Conversation,
       Dream,
   }
   impl ExperienceCategory {
       pub fn is_default(&self) -> bool { matches!(self, Self::Conversation) }
   }
   ```
   Add `#[serde(default, skip_serializing_if = "ExperienceCategory::is_default")] pub category: ExperienceCategory` to `EventPayload::ExperienceCreated`.
2. In `node/src/core/state.rs`, add `#[serde(default)] pub category: ExperienceCategory` to `ExperienceSummary`, populate it in `apply_in_place`, and update `resolve_active_experience_for_device` to require `exp.category == ExperienceCategory::Conversation`.
3. In `node/src/core/context.rs` (`format_experience_directory`):
   - Separate `Conversation` experiences (existing `max_experiences` budget) from recent `Dream` experiences that have a non-empty `summary` (dedicated small cap, e.g. latest 3 visible dreams with summaries), so dreams never crowd out daytime conversations.
4. Expose `category` on `GET /api/v1/characters/{id}/experiences` (with optional query filter `?category=conversation|dream`) in `routes_characters.rs` and add `category?: "conversation" | "dream"` to `ExperienceSummary` in `client/src/types.ts`.
5. **Tests:** Old JSON without `category` deserializes as `Conversation`; `Dream` experience never hijacks `resolve_active_experience_for_device`; `LocalContext` directory allocates independent budgets to `Conversation` and `Dream` summaries.

**Verify & Commit:**
```sh
cd node && ANIMUS_VAULT_KEY_HEX="$(openssl rand -hex 32)" cargo test --offline \
  --test core_fold_and_context --test memory_and_dreaming --lib
```

---

## Task 2: Privacy-Scope Grouping & Hybrid Changed-Experiences Manifest

**Files:**
- Modify: `node/src/runtime/dreaming.rs` (or `node/src/runtime/dreaming/scope.rs`)
- Modify: `node/src/core/state.rs` (helper if pure)

**Goal:** Group all undigested `category == Conversation` stream events into disjoint `DreamPrivacyScope` units and build the compact hybrid changed-experiences manifest (`<= 20` new events inline; `> 20` directory manifest only).

**Do NOT:**
- Do NOT include `category == Dream` experiences in the undigested scan (prevents recursive dreaming by type).
- Do NOT mix `OwnerDirect`, `PeerDirect(peer)`, and `Group(participants)` into the same scope.

**Steps:**
1. Define `DreamPrivacyScope`:
   - `OwnerDirect { owner_user_id: String }` (strictly requires `state.policy.is_owner(peer_user_id)`)
   - `PeerDirect { peer_user_id: String }`
   - `Group { participants: BTreeSet<String> }`
2. Scan `all_events` (starting from `load_state_and_events` so snapshot watermarks are respected!):
   - Filter to `SyncChannel::Stream`, not in `already_digested`, not in `revoked_event_ids`, belonging to a `Conversation` experience with `kind_established == true` and complete `stream_tip`.
   - Group experiences by `DreamPrivacyScope`, preserving chronological order within each scope.
   - Keep orphan/unestablished stream events separate (fail-closed: never open exploration or tools; mark digested or skip conservatively).
3. Build `build_scope_manifest(state, scope_experiences, streams)`:
   - Always render a concise header listing each changed experience: `experience_id`, `title`, time range, `new_count`, `latest_checkpoint_id` (and covered time range if present).
   - Compute `total_new_events`. If `total_new_events <= 20`, append a compact section with those `[NEW]` messages inline; if `> 20`, instruct the agent to inspect details via `experience_open` / `experience_expand_compact` / `experience_search`.
4. **Tests:** Multi-experience grouping unit tests verifying: 3 owner Direct experiences collapse into 1 `OwnerDirect` unit; friend Direct and Group split into separate scopes; `Dream` experiences are never re-queued; `<= 20` events inline while `21` events emit manifest-only.

**Verify & Commit:**
```sh
cd node && ANIMUS_VAULT_KEY_HEX="$(openssl rand -hex 32)" cargo test --offline --lib runtime::dreaming
```

---

## Task 3: Scoped Dream Toolset (Read-Only History + Live Scoped Writes + `dream_leave_note`)

**Files:**
- Modify: `node/src/runtime/tools/memory.rs`
- Modify: `node/src/runtime/dreaming.rs`

**Goal:** Build the explicit, host-enforced tool schema and dispatcher for a Dream experience, reusing `read_experience_*` and `commit_memory` directly without `PluginRegistry` or `run_js`.

**Do NOT:**
- Do NOT expose `run_js`, `bash`, filesystem, messaging, `WakeRule`, or device routing tools.
- Do NOT let `Group` see or invoke any `memory_update_private` or skill tool.
- Do NOT let `PeerDirect` see owner private memory or invoke skill tools.
- Do NOT let skill tools touch any `is_habitat_notebook_slug` (normalized check!).

**Steps:**
1. Define provider-safe tool definitions per `DreamPrivacyScope`:
   - **Always included (read-only, `ExperienceVisibilityScope::Dream`):**
     `experience_list`, `experience_search`, `experience_open`, `experience_expand_compact` (note: in a Dream experience, `active` visibility uses the Dream experience's own `ExperienceKind` and `participants`!).
   - **Scoped writes (live `commit_memory` / `append_local`):**
     - `memory_update_soul`: updates `MemorySlot::Soul` (checks `locked`, uses latest revision via `commit_memory`, returns conflict error text cleanly to model on race).
     - `memory_update_relationship`:
       - `OwnerDirect` / `PeerDirect`: host pins `user_id` to the scope's peer (model cannot target other users).
       - `Group`: host validates `user_id` is in `active_new_speakers` for this group scope.
     - `memory_update_private` (**Direct scopes ONLY**): host pins `user_id` to the scope's peer, accepts `layer: "recent" | "long_term"` and `content`, checks `locked` & revision.
     - `skill_upsert_file` / `skill_delete_file` / `skill_delete` (**`OwnerDirect` ONLY**): validates `!is_habitat_notebook_slug(slug)` after `normalize_skill_slug`, appends `SkillChanged { actor: SkillActor::Agent, .. }`.
     - `dream_leave_note`: updates the current Dream experience's own `summary` via `ExperienceUpdated { experience_id: dream_exp_id, summary: Some(clean), .. }` after `normalize_experience_summary` validation (max 1000 chars; returns length error to model so it can shorten naturally in-context!).
2. Keep `state` synchronized in memory after each successful live tool write so subsequent reads/writes in the same Dream experience see the latest revisions.
3. **Tests:** Strict scope enforcement matrix verifying forbidden tool calls, locked-slot rejection, cross-user relationship rejection, habitat notebook slug bypass attempts, and `dream_leave_note` >1000 char error recovery.

**Verify & Commit:**
```sh
cd node && ANIMUS_VAULT_KEY_HEX="$(openssl rand -hex 32)" cargo test --offline \
  --test privacy_dreaming_and_compact --lib runtime::dreaming
```

---

## Task 4: Continuous Dream Experience Engine, Live SSE Streaming & Old Pipeline Removal

**Files:**
- Modify: `node/src/runtime/dreaming.rs`
- Modify: `node/src/runtime/dreaming_tests.rs`
- Modify: `node/src/network/state.rs`
- Modify: `node/src/network/routes_characters.rs`
- Modify: `node/src/storage/sqlite.rs` / `handle.rs` (remove dream-letter-specific commit branch if unused, keep clean `commit_memory` + `DreamCheckpointRecorded`)

**Goal:** Replace the old per-experience 6-round JSON pipeline with one continuous `category == Dream` experience per `DreamPrivacyScope`, persisting each `AgentStepCompleted` live to the ledger and broadcasting `ServerPushEvent::CharacterStream` + `DreamingStateChanged { character_id, running, dream_experience_id }` so the desktop can stream-watch the dream in real time.

**Do NOT:**
- Do NOT write `DreamCheckpointRecorded` if the dream is cancelled, loses its cloud lease, or hits a fatal LLM error.
- Do NOT leave dead code from the old 5-stage JSON pipeline (`reflect_layers`, `LayerDreamDecision`, `parse_layer_decision`, `draft_letter`, `reflect_skills_for_experience`).

**Steps:**
1. For each `DreamPrivacyScope` unit:
   - Create one `ExperienceCreated` event with `category: ExperienceCategory::Dream`, `kind` & `participants` matching the scope, title e.g. `"Dream"` / `"整理记忆"`, `summary: None`, `tags: {"dream"}`.
   - Broadcast `ServerPushEvent::DreamingStateChanged { character_id: scope_key, running: true, dream_experience_id: Some(dream_exp_id) }`.
   - Build stable append-only prefix: `build_identity_sections` + scope-allowed pre-dream memory snapshot + concise Dreaming prompt (explaining the continuous session, privacy rules for public vs private pages, and that leaving everything unchanged or leaving `dream_leave_note` uncalled is completely fine) + hybrid changed-experiences manifest.
   - Run the continuous tool-turn loop using `llm.start_tool_session(&tools)` (preserving ACP short-lived session isolation, cancellation racing, repeated-call wrap-up, and step cap e.g. `MAX_DREAM_STEPS = 16`):
     - After each model step + tool execution, persist `EventPayload::agent_step_completed(dream_exp_id, ...)` to `store`, update in-memory `state`, and emit `ServerPushEvent::CharacterStream` so open desktop clients stream-watch live!
   - On normal completion (not cancelled):
     - Commit `ExperienceUpdated { experience_id: dream_exp_id, status: Some(Completed), .. }` + `DreamCheckpointRecorded` events covering all source experiences' `digested_event_ids` in this scope.
   - On cancellation / lease loss / fatal error:
     - Mark `dream_exp_id` `Completed` (so it doesn't linger `Active`), do **NOT** write `DreamCheckpointRecorded`, preserve any earlier completed scopes, and propagate stop reason.
2. Delete all obsolete old-pipeline code (`reflect_layers`, `build_reflection_prompt`, `layer_rules`, `slot_prompt_parts`, `LayerDreamDecision`, `parse_layer_decision`, `escape_control_chars_in_json_strings`, `draft_letter`, `reflect_skills_for_experience`, and any unused letter-only commit helpers).
3. Update `ServerPushEvent::DreamingStateChanged` to include `dream_experience_id: Option<Uuid>`.
4. **Tests:** Update & expand `dreaming_tests.rs`, `memory_and_dreaming.rs`, `privacy_dreaming_and_compact.rs`, and `cloud_sync_and_fix.rs`:
   - 3 owner Direct experiences → 1 Dream experience, continuous tool loop, 0 redundant letter duplicates;
   - Simultaneous OwnerDirect + PeerDirect + Group → 3 strictly isolated Dream experiences;
   - Mid-dream cancellation preserves already-committed memory updates without marking source events digested;
   - Re-running immediately makes 0 LLM calls (no recursive dreaming on the Dream experience itself!).

**Verify & Commit:**
```sh
cd node && ANIMUS_VAULT_KEY_HEX="$(openssl rand -hex 32)" cargo test --offline \
  --test memory_and_dreaming --test privacy_dreaming_and_compact \
  --test cloud_sync_and_fix --test storage_sqlite --lib
```

---

## Task 5: Prioritize Old Dream Streams in 450 MB Compaction & Manual Selective Cleanup

**Files:**
- Modify: `node/src/storage/sqlite/ledger.rs`
- Modify: `node/src/network/routes_sync/ledger.rs`
- Modify: `client/src/client.ts`

**Goal:** Integrate `category == Dream` into the newly merged ledger maintenance subsystem (PR #58) so 450 MB automatic compaction evicts completed `Dream` streams ahead of `Conversation` streams, and users can manually select specific old `Dream` experiences to archive/evict their streams while keeping summaries.

**Steps:**
1. In `node/src/storage/sqlite/ledger.rs`:
   - When selecting eligible completed experiences for 450 MB automatic hot-ledger compaction, sort `ExperienceCategory::Dream` ahead of `ExperienceCategory::Conversation` (oldest first within each category).
   - Add support for an optional `experience_ids: Option<Vec<Uuid>>` filter in manual ledger compaction (validating every selected experience is `Completed` and not protected by active jobs/pending events) so users can selectively archive & evict specific old `Dream` stream traces while keeping their directory entry and `summary`.
2. Wire `experience_ids?: string[]` through `POST /api/v1/storage/compact-ledger` (`routes_sync/ledger.rs`) and `client/src/client.ts`.
3. **Tests:** Unit/integration tests in `node/src/storage/sqlite/ledger/tests.rs` verifying `Dream` streams are prioritized before `Conversation` streams at 450 MB, and selective manual eviction removes only selected Dream streams while keeping their `summary` searchable and intact.

**Verify & Commit:**
```sh
cd node && ANIMUS_VAULT_KEY_HEX="$(openssl rand -hex 32)" cargo test --offline \
  --lib storage::sqlite::ledger --test storage_sqlite
```

---

## Task 6: Desktop UI — Keep Experience Directory Clean & Add 「最近做梦」 Live View

**Files:**
- Modify: `client/src/types.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/components/ExperienceSearch.tsx`
- Modify: `desktop/src/components/RightInspector.tsx`
- Create: `desktop/src/components/DreamViewModal.tsx` (compact modal/drawer rendering one `category == Dream` experience with live streaming, switcher for older dreams, and checkbox selection for manual trace cleanup)

**Goal:** Keep 「经历目录」 clean (`Conversation` only by default), add a direct **「最近做梦」** entry + clickable top dreaming banner that opens the latest Dream experience with live streaming, and allow selecting older dreams to clean up their traces.

**Steps:**
1. In `ExperienceSearch.tsx`, filter listed directory entries to `category !== "dream"` so the daytime experience directory stays clean.
2. In `App.tsx`, track `latestDreamIdByChar` (updated from `dreaming_state_changed.dream_experience_id` and `listExperiences({ category: "dream" })`), keep main continuous chat timeline strictly filtered to `category !== "dream"`, and make the centered top dreaming banner clickable to open `DreamViewModal`.
3. Build `DreamViewModal.tsx`:
   - Opens directly on the active or most recent `category == Dream` experience as a readable step-by-step experience (showing scope badge, summary/note to waking self, tool calls, and live streaming deltas when running).
   - Includes a compact dropdown/list to switch to older dreams and a "Select & clean old dream traces" action wired to `POST /api/v1/storage/compact-ledger` with dry-run preview and confirmation warning.
4. Add a 「最近做梦」 button next to 「记忆整理」 in `RightInspector.tsx`.
5. **Verify:** `pnpm --dir desktop typecheck` and `pnpm --dir desktop build` pass with 0 errors.

**Verify & Commit:**
```sh
pnpm --dir desktop typecheck && pnpm --dir desktop build
```

---

## Task 7: End-to-End Acceptance & Full Regression Verification

**Files:**
- Modify: `node/tests/memory_and_dreaming.rs`

**Goal:** Verify the entire redesigned Dreaming lifecycle end-to-end across SQLCipher, ACP/HTTP tool sessions, live streaming, privacy boundaries, selective eviction, and restart recovery.

**Steps:**
1. Add E2E acceptance test:
   - Seed 2 owner Direct conversations (one with snow inside a `CompactCheckpoint`, one sync debugging) + 1 friend Direct + 1 Group conversation.
   - Run Dreaming: verify exactly 3 Dream experiences created (1 `OwnerDirect`, 1 `PeerDirect`, 1 `Group`), each strictly isolated; `OwnerDirect` expands compact, updates `PrivateRecent`, leaves a note in its own `summary`; `Group` never sees or writes private data.
   - Restart / reload state from SQLite: verify `resolve_active_experience_for_device` still picks the original conversation, `LocalContext` directory exposes the dream's `summary` separately from conversations, and re-running Dreaming makes 0 LLM calls.
   - Run selective cleanup on the completed Dream experience: verify its stream is archived & evicted while its `summary` remains readable.
2. Run full verification suite:
   ```sh
   cd node && ANIMUS_VAULT_KEY_HEX="$(openssl rand -hex 32)" cargo test --offline
   pnpm --dir desktop typecheck && pnpm --dir desktop build
   git diff --check
   ```
