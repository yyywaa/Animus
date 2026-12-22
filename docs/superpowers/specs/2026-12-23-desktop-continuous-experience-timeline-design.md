# Desktop Continuous Experience Timeline Design

## Intent & Why

Animus treats `Experience` as an internal semantic archive and context-scoping unit (preserving Prefix Cache, per-experience Compact, and per-experience Dreaming), while the user experience is intended to be continuous without manual session switching. Today, the desktop chat view only renders the single active `Experience` returned by `getActiveStream`, so whenever an agent opens a new `Experience` or the user switches devices, the chat pane abruptly clears and hides prior conversation.

## Goals

- Present a character's 1:1 owner direct-chat `Experience`s across devices as one continuous chronological timeline in the desktop chat pane.
- Render a subtle divider (showing title and/or timestamp) between adjacent `Experience`s in the timeline.
- Load the active `Experience` plus up to 2 immediately preceding direct `Experience`s on initial load, and allow loading older `Experience`s on demand from the top of the chat pane.
- Support revoking any message across all loaded `Experience`s by resolving the message's own `experienceId`.
- Keep all built-in desktop shells (`ChatPane`, `CaffeineRoomShell`, `CloudraAcidShell`) compatible.

## Non-Goals & Constraints

- Zero backend (Rust) or Android changes. Reuse existing endpoints: `getActiveStream`, `listExperiences`, `getExperienceStream`, and `listJobs`.
- Do not change model Context construction, Prefix Cache, Compact, or Dreaming behavior.
- Exclude group `Experience`s (`kind.kind === "group"`), scheduled-job `Experience`s (`listJobs`), and direct `Experience`s with non-owner peers.
- Do not alter the `onRevoke: (eventIds: string[]) => void` prop signature on `ChatPane` or `UiPluginShellProps`.

## Approaches Considered

1. **Backend timeline endpoint (rejected):** Add or modify `/active-stream` in Rust to stitch multiple `Experience`s server-side. Trades off backend/protocol churn and Android cache compatibility work for a desktop presentation need when the backend already exposes the directory and per-experience stream APIs.
2. **Frontend timeline assembly (selected):** Keep `getActiveStream` as the source of `revoked_event_ids`, `active_turn`, and the active `experience_id`, and assemble the continuous timeline in `desktop/src/` using `listExperiences`, `listJobs`, and `getExperienceStream`. Zero backend changes, clean separation of pure timeline assembly (`desktop/src/timeline.ts`) from React state (`desktop/src/App.tsx`).

## Design Summary

- **Pure timeline module (`desktop/src/timeline.ts`):**
  - `selectDirectTimelineExperiences(experiences, jobExpIds, ownerUserId, activeExpId)`: filters to owner 1:1 direct `Experience`s (excluding group, job, and non-owner peer experiences, while always keeping `activeExpId` if present), ordered oldest-to-newest by `(created_at, experience_id)` for display.
  - `convertEventsToChatItems(events, revokedIds, experienceId)`: converts raw events of one `Experience` into `ChatTurnItem[]` with `experienceId` attached.
  - `assembleTimelineItems(segments, revokedIds)`: concatenates loaded `Experience` segments chronologically, inserting a `role: "divider"` `ChatTurnItem` between adjacent non-empty segments (labeled with `title` or formatted time).
  - `resolveRevokeExperienceId(items, eventIds, fallbackExpId)`: resolves which `experienceId` owns the target `eventIds` for revocation.
- **Desktop state (`desktop/src/App.tsx`):**
  - On `refreshCharacterView(cid)`, fetch `getMemory`, `getActiveStream`, `listExperiences`, and `listJobs` in parallel.
  - Maintain loaded `Experience` streams per character key; initial load fetches up to 2 preceding `Experience`s in addition to the active stream, and preserves any older `Experience`s the user already loaded during the current session so refreshes do not collapse scrolled history.
  - Expose `hasOlderExperiences`, `loadingOlderExperiences`, and `onLoadOlderExperiences` to load the next batch (up to 2 older `Experience`s per click) via `getExperienceStream`.
  - Update `handleRevoke` to resolve `experienceId` via `resolveRevokeExperienceId`.
- **UI rendering (`ChatPane.tsx`, `CaffeineRoomShell.tsx`, `CloudraAcidShell.tsx`, `i18n.ts`):**
  - Extend `ChatTurnItem` with `role: "user" | "assistant" | "system" | "divider"` and optional `experienceId?: string`.
  - Render `divider` items as subtle centered horizontal dividers in all three shells, and show a compact "Load older experiences" button at the top of `ChatPane` when `hasOlderExperiences` is true.
