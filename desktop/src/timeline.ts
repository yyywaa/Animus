import type { ActiveStreamResponse, ExperienceSummary } from "@animus/client";
import type { ChatTurnItem } from "./components/ChatPane";

export type TimelineEvent = ActiveStreamResponse["events"][number];

export interface TimelineExperienceSegment {
  experience: ExperienceSummary;
  events: TimelineEvent[];
}

function formatDividerTimestamp(ms: number): string {
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return "";
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function selectDirectTimelineExperiences(
  experiences: ExperienceSummary[],
  jobExperienceIds: ReadonlySet<string>,
  ownerUserId: string | null | undefined,
  activeExperienceId: string | null,
): ExperienceSummary[] {
  const normalizedOwner = ownerUserId?.trim() || "";
  const filtered = experiences.filter((exp) => {
    if (activeExperienceId && exp.experience_id === activeExperienceId) {
      return true;
    }
    if (jobExperienceIds.has(exp.experience_id)) {
      return false;
    }
    if (!exp.kind) {
      return true;
    }
    if (exp.kind.kind === "group") {
      return false;
    }
    const peer = exp.kind.peer_user_id?.trim() || "";
    if (!normalizedOwner || !peer || peer === "owner" || peer === normalizedOwner) {
      return true;
    }
    return false;
  });

  return filtered.sort((a, b) => {
    if (a.created_at !== b.created_at) {
      return a.created_at - b.created_at;
    }
    return a.experience_id.localeCompare(b.experience_id);
  });
}

export function convertEventsToChatItems(
  events: TimelineEvent[],
  revokedIds: ReadonlySet<string>,
  experienceId: string | null,
): ChatTurnItem[] {
  const items: ChatTurnItem[] = [];

  for (const ev of events) {
    const isRevoked = revokedIds.has(ev.event_id);
    const p = ev.payload;
    if (p.type === "input_recorded") {
      const origin = String(p.origin ?? "");
      const content = String(p.content ?? "");
      items.push({
        id: ev.event_id,
        eventIds: [ev.event_id],
        experienceId: experienceId ?? undefined,
        time: ev.occurred_at,
        role: origin === "user_client" ? "user" : "system",
        text: content,
        revoked: isRevoked,
      });
    } else if (p.type === "agent_step_completed") {
      const outputs = Array.isArray(p.outputs) ? (p.outputs as Array<Record<string, unknown>>) : [];
      const reasoningParts: string[] = [];
      const toolLogs: string[] = [];
      const messageParts: string[] = [];

      for (const out of outputs) {
        if (out.type === "reasoning" && Array.isArray(out.summary)) {
          reasoningParts.push(...out.summary.map(String));
        } else if (out.type === "tool_call") {
          toolLogs.push(`call ${String(out.tool_name ?? "tool")}`);
        } else if (out.type === "message") {
          messageParts.push(String(out.text ?? ""));
        }
      }

      if (messageParts.length > 0 || toolLogs.length > 0 || reasoningParts.length > 0) {
        items.push({
          id: ev.event_id,
          eventIds: [ev.event_id],
          experienceId: experienceId ?? undefined,
          time: ev.occurred_at,
          role: "assistant",
          text: messageParts.join("\n"),
          reasoning: reasoningParts.join("\n") || undefined,
          toolLog: toolLogs.length > 0 ? toolLogs : undefined,
          revoked: isRevoked,
        });
      }
    }
  }
  return items;
}

export function assembleTimelineItems(
  segments: TimelineExperienceSegment[],
  revokedIds: ReadonlySet<string>,
): ChatTurnItem[] {
  const seenExpIds = new Set<string>();
  const result: ChatTurnItem[] = [];
  let nonEmptyCount = 0;

  for (const seg of segments) {
    const expId = seg.experience.experience_id;
    if (seenExpIds.has(expId)) continue;
    seenExpIds.add(expId);

    const converted = convertEventsToChatItems(seg.events, revokedIds, expId);
    if (converted.length === 0) continue;

    if (nonEmptyCount > 0) {
      const title = seg.experience.title?.trim();
      const ts = seg.experience.created_at || seg.experience.last_active_at || converted[0]?.time || 0;
      const label = title || formatDividerTimestamp(ts) || expId.slice(0, 8);
      result.push({
        id: `exp-divider-${expId}`,
        eventIds: [],
        experienceId: expId,
        time: ts || undefined,
        role: "divider",
        text: label,
      });
    }

    result.push(...converted);
    nonEmptyCount += 1;
  }

  return result;
}

export function resolveRevokeExperienceId(
  items: ChatTurnItem[],
  eventIds: string[],
  fallbackExperienceId: string | null,
): string | null {
  if (eventIds.length === 0) return fallbackExperienceId;
  const targets = new Set(eventIds);
  for (const item of items) {
    if (!item.experienceId) continue;
    if (item.eventIds.some((eid) => targets.has(eid))) {
      return item.experienceId;
    }
  }
  return fallbackExperienceId;
}
