# Auto-Compact & Per-Experience Layered Dreaming Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable automatic `ContextLimit` compaction driven by real API `usage.input_tokens` (with local estimation fallback) and rebuild Dreaming into a daily, per-experience, full-context, three-layer independent judgment pipeline.

**Architecture:** `LlmProvider` exposes backward-compatible `*_with_usage` methods returning `ModelCompletion { items, usage }`, while `LocalContext::estimate_tokens()` handles pre-request checks and usage-less fallbacks. `CharacterRuntime::run_step_loop` automatically invokes `compact_now(CompactTrigger::ContextLimit, vec![])` when threshold is reached. `DreamingEngine` iterates over experiences that have undigested `Stream` events in chronological order, feeds each experience's full current context (latest `CompactCheckpoint` summary + uncovered stream, or full stream, marking newly added events) into three separate layer judgment passes (`UserRecent`, `UserLongTerm`, `Soul`), and commits per experience. `CoreState` tracks `last_dreamed_at` so the background loop checks every 15 minutes and runs once every 24 hours.

**Tech Stack:** Rust (`tokio`, `serde`, `serde_json`, `reqwest`, `uuid`, `sqlx`).

**Spec:** `docs/superpowers/specs/2026-12-08-auto-compact-and-dreaming-design.md`

## Global Constraints
- Default `CharacterConfig::auto_compact_threshold_tokens` is `100_000`; `0` disables automatic compaction.
- Dreaming schedule interval is `DREAMING_INTERVAL_MS = 24 * 60 * 60 * 1000` (86,400,000 ms), checked every 15 minutes against `CoreState::last_dreamed_at`.
- Manual Dreaming (`POST /api/v1/characters/{id}/dream` and P2P `trigger_dream`) bypasses the 24h cooldown but respects the cloud exclusive lease `dream:<character_id>`.
- Preserve backward compatibility for existing `LlmProvider` test mocks and existing serialized `CharacterConfig` JSON files.

## Review Focus
- Base64 image data URLs in `FunctionCallOutputContent::Parts` must not inflate `estimate_tokens()` into false-positive auto-compaction.
- Auto-compact must never enter an infinite loop if `compact_now` returns `SkippedNoUncoveredEvents` or if post-compact context is still above a very small threshold.
- A previously digested Experience receiving new events must pass its prior context (or latest `CompactCheckpoint` summary + subsequent events) to Dreaming, not only the bare delta events.
- When the model judges `should_update: false` for `UserLongTerm` or `Soul`, that layer's `revision` and content must remain untouched while `digested_event_ids` still advances.
- Lease cancellation mid-Dreaming must stop cleanly between experiences without losing already-committed earlier experiences.

---

### Task 1: Token Usage Extraction, Context Estimator & Character Threshold Config

**Files:**
- Modify: `node/src/runtime/llm.rs`
- Modify: `node/src/core/context.rs`
- Modify: `node/src/runtime/character.rs`
- Modify: `node/src/runtime/mod.rs`
- Test: `node/tests/core_fold_and_context.rs`

**Interfaces:**
- Produces:
  - `pub struct TokenUsage { pub input_tokens: u64, pub output_tokens: u64 }`
  - `pub struct ModelCompletion { pub items: Vec<ModelOutputItem>, pub usage: Option<TokenUsage> }`
  - `LlmProvider::complete_with_usage(&self, request: ModelRequest<'_>) -> BoxFuture<'_, Result<ModelCompletion, String>>`
  - `LlmProvider::complete_stream_with_usage(&self, request: ModelRequest<'_>, delta_tx: mpsc::Sender<StreamDelta>) -> BoxFuture<'_, Result<ModelCompletion, String>>`
  - `LocalContext::estimate_tokens(&self) -> u64`
  - `CharacterConfig::auto_compact_threshold_tokens: u64` (default `100_000`)

- [ ] **Step 1: Add `estimate_tokens` tests in `node/tests/core_fold_and_context.rs`** (covering plain text scaling and verifying large base64 `InputImage` URLs use fixed budget instead of raw string length).
- [ ] **Step 2: Implement `LocalContext::estimate_tokens(&self) -> u64` in `node/src/core/context.rs`**.
- [ ] **Step 3: Add `TokenUsage`, `ModelCompletion`, `complete_with_usage`, `complete_stream_with_usage` in `node/src/runtime/llm.rs` and parse `usage` from both non-streaming JSON and SSE `response.completed`**. Re-export in `node/src/runtime/mod.rs`.
- [ ] **Step 4: Add `auto_compact_threshold_tokens` with serde default `100_000` in `node/src/runtime/character.rs`**.
- [ ] **Step 5: Run `cargo test --test core_fold_and_context` and verify PASS**.

---

### Task 2: Automatic `ContextLimit` Compaction in `CharacterRuntime`

**Files:**
- Modify: `node/src/runtime/engine.rs`
- Test: `node/tests/compact_tools_and_device_scope.rs`

**Interfaces:**
- Consumes: `LlmProvider::complete_with_usage`, `LlmProvider::complete_stream_with_usage`, `LocalContext::estimate_tokens`, `CharacterConfig::auto_compact_threshold_tokens`
- Produces:
  - `RuntimeStreamEvent::Compacted { experience_id: Uuid, checkpoint_event_id: Uuid, covered_count: usize, trigger: CompactTrigger }`
  - Automatic compaction inside `CharacterRuntime::run_step_loop` (pre-request estimate check + post-step usage/estimate check, with single-pass guard to prevent loops).

- [ ] **Step 1: Write failing integration tests in `node/tests/compact_tools_and_device_scope.rs`** testing:
  - `auto_compact_triggers_on_reported_input_tokens_during_tool_loop` (mock LLM returns `usage.input_tokens >= threshold` on tool call step -> triggers `CompactTrigger::ContextLimit`, commits `CompactCheckpoint`, continues next step with compacted context).
  - `auto_compact_falls_back_to_estimate_and_respects_zero_disable` (usage `None` triggers via `estimate_tokens()`, and `auto_compact_threshold_tokens = 0` skips auto-compact).
- [ ] **Step 2: Implement `RuntimeStreamEvent::Compacted` and auto-compact hooks in `node/src/runtime/engine.rs`**.
- [ ] **Step 3: Run `cargo test --test compact_tools_and_device_scope` and verify PASS**.

---

### Task 3: `CoreState::last_dreamed_at` & Per-Experience Three-Layer Dreaming Engine

**Files:**
- Modify: `node/src/core/state.rs`
- Modify: `node/src/runtime/dreaming.rs`
- Test: `node/tests/memory_and_dreaming.rs`

**Interfaces:**
- Produces:
  - `CoreState::last_dreamed_at: Option<i64>` (updated when `MemoryUpdated` with `source == MemoryUpdateSource::Dreaming` applies).
  - `DreamOutcome::Updated { digested_count: usize, experiences_processed: usize, updated_layers: Vec<MemoryLayer> }`.
  - `DreamingEngine::run_once_with_cancel(...)` (and `DreamingEngine::run_once(...)` delegating with no cancel signal) that iterates over experiences with undigested `Stream` events in chronological order, builds full current context per experience (latest `CompactCheckpoint` summary + uncovered events, or full stream, marking newly added events), runs 3 independent layer judgment passes (`UserRecent`, `UserLongTerm`, `Soul`) returning `{"should_update": bool, "content": string | null}`, and commits per experience.

- [ ] **Step 1: Add `last_dreamed_at` to `CoreState` in `node/src/core/state.rs`**.
- [ ] **Step 2: Rewrite `DreamingEngine` in `node/src/runtime/dreaming.rs`** to iterate per changed experience with full current context and three independent layer judgment calls.
- [ ] **Step 3: Update and expand `node/tests/memory_and_dreaming.rs`** to test:
  - Multi-experience chronological processing with per-layer selective updates (`should_update: false` leaves `UserLongTerm` and `Soul` untouched).
  - Previously digested experience receiving new events passes prior context (and uses latest `CompactCheckpoint` summary when compacted) so Dreaming sees full continuity.
  - `CoreState::last_dreamed_at` tracks the latest Dreaming timestamp.
- [ ] **Step 4: Run `cargo test --test memory_and_dreaming` and verify PASS**.

---

### Task 4: Daily Dreaming Schedule, P2P Lease Guard & Sync Test Updates

**Files:**
- Modify: `node/src/network/state.rs`
- Modify: `node/src/network/routes_characters.rs`
- Test: `node/tests/cloud_sync_and_fix.rs`

**Interfaces:**
- Consumes: `CoreState::last_dreamed_at`, `DreamingEngine::run_once_with_cancel`
- Produces:
  - `DREAMING_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000`
  - `ApiState::run_scheduled_dreaming_once()` checks both undigested stream events and 24h elapsed since `last_dreamed_at`.
  - Loop 3 checks every 15 minutes.
  - P2P `trigger_dream` acquires `dream:<character_id>` lease when cloud sync is configured.

- [ ] **Step 1: Update `node/src/network/state.rs`** (24h eligibility check in `run_scheduled_dreaming_once`, 15-min check interval in Loop 3, cooperative cancel passing to `DreamingEngine::run_once_with_cancel`, and cloud lease guard in P2P `trigger_dream`).
- [ ] **Step 2: Update `node/tests/cloud_sync_and_fix.rs`** to match the new 3-step per-experience Dreaming JSON format and add a test verifying 24h cooldown skips scheduled Dreaming until 24h has elapsed while manual trigger still runs.
- [ ] **Step 3: Run `cargo test --test cloud_sync_and_fix` and verify PASS**.

---

### Task 5: Full Regression Verification

- [ ] **Step 1: Run `cargo test` across `node/` workspace** (`cargo test --manifest-path node/Cargo.toml`) and fix any remaining compilation or test issues.
- [ ] **Step 2: Check `git status` and `git diff --stat`** to ensure clean, minimal, spec-aligned changes.
