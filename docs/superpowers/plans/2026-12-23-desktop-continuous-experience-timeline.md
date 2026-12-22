# Desktop Continuous Experience Timeline Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Stitch a character's owner direct-chat `Experience`s into a single continuous timeline in the desktop chat pane using existing backend APIs, with subtle dividers, on-demand older history loading, and per-experience message revocation.

**Architecture:** Extract pure timeline filtering, event-to-item conversion, multi-experience concatenation, divider insertion, and revoke-target resolution into `desktop/src/timeline.ts` (unit-tested via `node --test`). Wire incremental multi-experience loading and cache preservation into `desktop/src/App.tsx`, and render dividers plus a top "Load older" trigger across `ChatPane` and built-in UI plugin shells without changing any Rust code or `onRevoke` prop signatures.

**Tech Stack:** TypeScript 5.8, React 19, Electron/Vite (`desktop/`), `@animus/client`, Node 26 built-in `node:test`.

**Spec:** `docs/superpowers/specs/2026-12-23-desktop-continuous-experience-timeline-design.md`

## Global Constraints

- Zero backend (`node/`) or Android (`android/`) code changes.
- Only reuse existing `AnimusClient` methods: `getActiveStream`, `listExperiences`, `getExperienceStream`, `listJobs`.
- Do not change the `onRevoke: (eventIds: string[]) => void` signature on `ChatPaneProps` or `UiPluginShellProps`.
- Exclude group experiences (`kind.kind === "group"`), scheduled-job experiences (`job.experience_id`), and non-owner direct experiences.
- All user-visible copy added in `desktop/src/i18n.ts` must cover `zh`, `en`, and `ja`.
- `pnpm -C desktop typecheck` and `pnpm -C desktop build` must pass.

## Review Focus

- **Empty intermediate experiences:** An older experience with zero displayable chat events (e.g. only `ExperienceCreated`) must not produce stacked or orphan dividers.
- **Duplicate active experience:** When `activeStream.experience_id` also appears in `listExperiences`, it must not be fetched twice or rendered twice.
- **Refresh while older history is expanded:** When a new turn arrives (`turn_started` / `turn_completed`) and triggers `refreshCharacterView`, older experiences already loaded by the user must remain visible rather than snapping back to only the latest 3.
- **Revoking a message in a non-active experience:** Clicking revoke on a message from an older experience must call `client.revokeEvents` with that message's `experienceId`, not `activeExpId`.
- **Proactive inbox deduplication & divider safety:** `withProactiveMessages` in `Notifications.tsx` must not attach `unreadId` to `divider` items and must still deduplicate messages present in older loaded experiences.

---

### Task 1: Pure Timeline Assembly & Revoke Resolution Module

**Files:**
- Create: `desktop/src/timeline.ts`
- Create: `desktop/src/timeline.test.ts`

**Interfaces:**
- Consumes: `ActiveStreamResponse`, `ExperienceSummary` from `@animus/client`; `ChatTurnItem` shape (`id`, `eventIds`, `experienceId?`, `time?`, `unreadId?`, `role: "user" | "assistant" | "system" | "divider"`, `text`, `reasoning?`, `toolLog?`, `revoked?`, `streaming?`).
- Produces:
  - `export type TimelineEvent = ActiveStreamResponse["events"][number];`
  - `export interface TimelineExperienceSegment { experience: ExperienceSummary; events: TimelineEvent[]; }`
  - `export function selectDirectTimelineExperiences(experiences: ExperienceSummary[], jobExperienceIds: ReadonlySet<string>, ownerUserId: string | null | undefined, activeExperienceId: string | null): ExperienceSummary[]`
  - `export function convertEventsToChatItems(events: TimelineEvent[], revokedIds: ReadonlySet<string>, experienceId: string | null): ChatTurnItem[]`
  - `export function assembleTimelineItems(segments: TimelineExperienceSegment[], revokedIds: ReadonlySet<string>): ChatTurnItem[]`
  - `export function resolveRevokeExperienceId(items: ChatTurnItem[], eventIds: string[], fallbackExperienceId: string | null): string | null`

- [ ] **Step 1: Write the failing unit tests in `desktop/src/timeline.test.ts`**

Create `desktop/src/timeline.test.ts` using `node:test` and `node:assert/strict` covering:
1. `selectDirectTimelineExperiences` filters out `group`, `jobExperienceIds`, and non-owner `direct` experiences, keeps `owner` / matching `ownerUserId` / legacy missing-`kind` experiences, always preserves `activeExperienceId`, and sorts oldest-to-newest by `(created_at, experience_id)`.
2. `convertEventsToChatItems` maps `user_client` to `"user"`, `external_trigger` to `"system"`, `agent_step_completed` to `"assistant"`, marks `revoked` from `revokedIds`, and stamps `experienceId` on every item.
3. `assembleTimelineItems` concatenates multiple segments chronologically with a `role: "divider"` item between adjacent non-empty segments, skips dividers for empty intermediate segments (Review Focus), and deduplicates if the same `experience_id` is passed twice (Review Focus).
4. `resolveRevokeExperienceId` returns the `experienceId` of the matching older item rather than `fallbackExperienceId`, and falls back when no item matches (Review Focus).

- [ ] **Step 2: Run test to verify it fails**

Run: `node --test desktop/src/timeline.test.ts`
Expected: FAIL with module not found for `./timeline.ts`.

- [ ] **Step 3: Implement `desktop/src/timeline.ts`**

Implement the four exported functions with clean types (importing `type { ActiveStreamResponse, ExperienceSummary } from "@animus/client"` and `type { ChatTurnItem } from "./components/ChatPane.tsx"` — use extensionless imports compatible with both `tsc` and Node 26, or keep `ChatTurnItem` imported via type-only import so Node strips it cleanly).
Divider `text` format: use `experience.title?.trim()` when present, otherwise a compact `YYYY-MM-DD HH:mm` local timestamp derived from `experience.created_at || experience.last_active_at`. Divider `id` is `exp-divider-${experience.experience_id}`, `eventIds: []`, `role: "divider"`, `experienceId: experience.experience_id`.

- [ ] **Step 4: Run test to verify it passes**

Run: `node --test desktop/src/timeline.test.ts`
Expected: PASS (all tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/timeline.ts desktop/src/timeline.test.ts
git commit -m "feat(desktop): add pure multi-experience timeline assembly helpers"
```

---

### Task 2: UI Rendering for Dividers, Older-History Button, and Proactive Safety

**Files:**
- Modify: `desktop/src/components/ChatPane.tsx`
- Modify: `desktop/src/components/Notifications.tsx:124-145`
- Modify: `desktop/src/plugins/types.ts`
- Modify: `desktop/src/plugins/builtins/CaffeineRoomShell.tsx`
- Modify: `desktop/src/plugins/builtins/CloudraAcidShell.tsx`
- Modify: `desktop/src/i18n.ts`

**Interfaces:**
- Consumes: `ChatTurnItem` with `role: "user" | "assistant" | "system" | "divider"` and `experienceId?: string`.
- Produces:
  - Optional props on `ChatPaneProps` and `UiPluginShellProps`: `hasOlderExperiences?: boolean`, `loadingOlderExperiences?: boolean`, `onLoadOlderExperiences?: () => void`.
  - i18n keys on `Messages`: `loadOlderExperiences: string`, `loadingOlderExperiences: string`.

- [ ] **Step 1: Add i18n copy in `desktop/src/i18n.ts`**

Add `loadOlderExperiences` (`"加载更早的经历"` / `"Load older experiences"` / `"以前の履歴を読み込む"`) and `loadingOlderExperiences` (`"正在加载…"` / `"Loading…"` / `"読み込み中…"`) to `Messages` and all three locale tables (`zh`, `en`, `ja`).

- [ ] **Step 2: Update `ChatTurnItem`, `ChatPane.tsx`, `plugins/types.ts`, and built-in shells**

- In `desktop/src/components/ChatPane.tsx`:
  - Update `ChatTurnItem.role` to `"user" | "assistant" | "system" | "divider"` and add `experienceId?: string`.
  - Add optional `hasOlderExperiences`, `loadingOlderExperiences`, `onLoadOlderExperiences` to `ChatPaneProps`.
  - At the top of the message list (when `hasOlderExperiences` is true), render a compact centered button calling `onLoadOlderExperiences`, disabled while `loadingOlderExperiences`.
  - Render `item.role === "divider"` as a subtle centered horizontal rule with `item.text` (no revoke button).
- In `desktop/src/plugins/types.ts`, add the same three optional props to `UiPluginShellProps`.
- In `desktop/src/plugins/builtins/CaffeineRoomShell.tsx` and `desktop/src/plugins/builtins/CloudraAcidShell.tsx`, handle `item.role === "divider"` cleanly as a subtle divider line (and show the top load-older button if `hasOlderExperiences` is true).
- In `desktop/src/components/Notifications.tsx`, ensure `withProactiveMessages` skips `item.role === "divider"` when attaching `unreadId`.

- [ ] **Step 3: Run typecheck to verify**

Run: `pnpm -C desktop typecheck`
Expected: PASS with 0 errors.

- [ ] **Step 4: Commit**

```bash
git add desktop/src/i18n.ts desktop/src/components/ChatPane.tsx desktop/src/components/Notifications.tsx desktop/src/plugins/types.ts desktop/src/plugins/builtins/CaffeineRoomShell.tsx desktop/src/plugins/builtins/CloudraAcidShell.tsx
git commit -m "feat(desktop): render experience dividers and load-older control across shells"
```

---

### Task 3: Wire Incremental Multi-Experience Loading & Revoke Resolution in `App.tsx`

**Files:**
- Modify: `desktop/src/App.tsx`

**Interfaces:**
- Consumes: `selectDirectTimelineExperiences`, `assembleTimelineItems`, `resolveRevokeExperienceId` from `./timeline`; `hasOlderExperiences`, `loadingOlderExperiences`, `onLoadOlderExperiences` props on `ChatPane` and `shellProps`.
- Produces: Continuous multi-experience chat timeline in `App.tsx` with session-preserved expanded history and per-experience revocation.

- [ ] **Step 1: Replace single-stream snapshot loading in `desktop/src/App.tsx`**

- Remove the local `convertStreamToChatItems` helper and import `selectDirectTimelineExperiences`, `assembleTimelineItems`, `resolveRevokeExperienceId`, `type TimelineEvent` from `./timeline`.
- Extend `snapshot` state with `timelineExperiences: ExperienceSummary[]`, `loadedCount: number`, `revokedIds: string[]`, and keep a ref (`olderStreamsRef`) caching fetched older `Experience` streams by `${characterKey}:${experienceId}` so refreshes (`turn_started`, `turn_completed`, etc.) do not re-fetch unchanged older experiences or collapse already-expanded history (Review Focus).
- In `refreshCharacterView(cid)`:
  - Fetch `client.getMemory(cid)`, `client.getActiveStream(cid)`, `client.listExperiences(cid)`, and `client.listJobs(cid)` via `Promise.allSettled`.
  - Compute the ordered direct timeline list via `selectDirectTimelineExperiences(experiences, jobExpIds, rootIdentity?.user_id, stream.experience_id)`.
  - Determine how many trailing experiences to show: `Math.max(INITIAL_TIMELINE_EXPERIENCES /* 3 */, previousLoadedCountForSameCharacter)`.
  - For each selected experience in the window: use `stream.events` directly if `exp.experience_id === stream.experience_id`; otherwise reuse cached events from `olderStreamsRef` or fetch via `client.getExperienceStream(cid, exp.experience_id)` in parallel.
  - Assemble `nextCommitted` via `assembleTimelineItems(segments, revokedSet)` and store in `snapshot`.
- Add `handleLoadOlderExperiences`: loads up to `2` older experiences preceding the current window via `client.getExperienceStream`, caches them in `olderStreamsRef`, increments `loadedCount`, and re-assembles `snapshot.items` while preserving scroll position or without jumping to bottom (Note: ensure `ChatPane`'s auto-scroll `useEffect` only scrolls to bottom when the last item changes or streaming progresses, not when prepending older history).
- Update `handleRevoke(eventIds)`: resolve target experience via `resolveRevokeExperienceId(committedItems, eventIds, activeExpId)` before calling `client.revokeEvents`. If the revoked message belongs to a cached older experience, invalidate that entry in `olderStreamsRef` (or rely on `revokedIds` from `getActiveStream` which already includes all revoked IDs for the character).
- Pass `hasOlderExperiences`, `loadingOlderExperiences`, and `onLoadOlderExperiences` to both `shellProps` and `<ChatPane />`.

- [ ] **Step 2: Fix `ChatPane` auto-scroll on prepend**

Check `desktop/src/components/ChatPane.tsx`'s `bottomRef.current?.scrollIntoView` effect so prepending older experiences does not yank the scrollbar back to the bottom; only auto-scroll when the newest (last) item ID/text changes or a new live turn streams.

- [ ] **Step 3: Run tests, typecheck, and full desktop build**

Run: `node --test desktop/src/timeline.test.ts && pnpm -C desktop typecheck && pnpm -C desktop build`
Expected: All unit tests PASS, `typecheck` exits 0, `build` succeeds cleanly.

- [ ] **Step 4: Commit**

```bash
git add desktop/src/App.tsx desktop/src/components/ChatPane.tsx
git commit -m "feat(desktop): stitch direct experiences into continuous chat timeline"
```
