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
    // Dreams are a separate first-class category and never enter the daytime chat timeline.
    if (exp.category === "dream") {
      return false;
    }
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
    if (a.last_active_at !== b.last_active_at) {
      return a.last_active_at - b.last_active_at;
    }
    if (a.created_at !== b.created_at) {
      return a.created_at - b.created_at;
    }
    return a.experience_id.localeCompare(b.experience_id);
  });
}

function formatReceipt(receipt: Record<string, unknown>): string {
  const device = receipt.executed_device
    ? `executed ${String(receipt.executed_device)}`
    : `attempted ${String(receipt.attempted_device ?? "?")} (unknown)`;
  const account = receipt.account_label ? ` · ${String(receipt.account_label)}` : "";
  const reason = receipt.reason ? ` · ${String(receipt.reason)}` : "";
  return `  ↳ ${device}${account}${reason}`;
}

function describeToolCall(toolName: string, argsJson?: unknown): string {
  if (toolName !== "run_js" || typeof argsJson !== "string") return toolName;
  try {
    const parsed = JSON.parse(argsJson) as { code?: unknown };
    if (typeof parsed?.code !== "string") return toolName;
    const names: string[] = [];
    const re = /callTool\s*\(\s*["'`]([^"'`]+)["'`]/g;
    let m: RegExpExecArray | null;
    while ((m = re.exec(parsed.code)) !== null) {
      const name = m[1]?.trim();
      if (name && !names.includes(name)) names.push(name);
    }
    return names.length > 0 ? names.join(", ") : toolName;
  } catch {
    return toolName;
  }
}

export function convertEventsToChatItems(
  events: TimelineEvent[],
  revokedIds: ReadonlySet<string>,
  experienceId: string | null,
): ChatTurnItem[] {
  const items: ChatTurnItem[] = [];
  const approvalIndexes = new Map<string, number>();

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
      const toolResults = Array.isArray(p.tool_results)
        ? (p.tool_results as Array<Record<string, unknown>>)
        : [];
      const reasoningParts: string[] = [];
      const toolLogs: string[] = [];
      const messageParts: string[] = [];

      for (const out of outputs) {
        if (out.type === "reasoning" && Array.isArray(out.summary)) {
          reasoningParts.push(...out.summary.map(String));
        } else if (out.type === "tool_call") {
          const name = describeToolCall(
            String(out.tool_name ?? "tool"),
            out.arguments_json,
          );
          toolLogs.push(`call ${name}`);
          const result = toolResults.find((row) => row.call_id === out.call_id);
          if (Array.isArray(result?.receipts)) {
            toolLogs.push(
              ...(result.receipts as Array<Record<string, unknown>>).map(formatReceipt),
            );
          }
        } else if (out.type === "message") {
          messageParts.push(String(out.text ?? ""));
        }
      }

      const rawText = messageParts.join("\n");
      const trimmed = rawText.trim();
      const placeholder = trimmed === "" || trimmed === "[NO_REPLY]";
      if (placeholder && toolLogs.length === 0 && reasoningParts.length === 0) {
        continue;
      }
      if (messageParts.length > 0 || toolLogs.length > 0 || reasoningParts.length > 0) {
        items.push({
          id: ev.event_id,
          eventIds: [ev.event_id],
          experienceId: experienceId ?? undefined,
          time: ev.occurred_at,
          role: "assistant",
          text: placeholder ? "" : rawText,
          reasoning: reasoningParts.join("\n") || undefined,
          toolLog: toolLogs.length > 0 ? toolLogs : undefined,
          revoked: isRevoked,
        });
      }
    } else if (p.type === "phone") {
      const action = p.action as Record<string, unknown> | undefined;
      const kind = String(action?.kind ?? "");
      const requestId = String(action?.request_id ?? "");
      if (!requestId) continue;
      if (kind === "member_approval_requested") {
        const item: ChatTurnItem = {
          id: ev.event_id,
          eventIds: [ev.event_id],
          experienceId: experienceId ?? undefined,
          time: ev.occurred_at,
          role: "system",
          text: "",
          kind: "phone_approval",
          phoneApproval: {
            requestId,
            action: action?.action === "add_member" ? "add_member" : "create_group",
            channelId:
              typeof action?.channel_id === "string" ? action.channel_id : null,
            groupName: String(action?.group_name ?? ""),
            targetMembers: Array.isArray(action?.target_members)
              ? action.target_members.map(String)
              : [],
            reason:
              typeof action?.reason === "string" ? action.reason : null,
            status: "pending",
            resolvedChannelId: null,
          },
          revoked: isRevoked,
        };
        approvalIndexes.set(requestId, items.length);
        items.push(item);
      } else if (kind === "member_approval_resolved") {
        const index = approvalIndexes.get(requestId);
        if (index === undefined) continue;
        const item = items[index];
        if (!item?.phoneApproval) continue;
        item.phoneApproval = {
          ...item.phoneApproval,
          status: action?.approved ? "approved" : "rejected",
          resolvedChannelId:
            typeof action?.resolved_channel_id === "string"
              ? action.resolved_channel_id
              : null,
        };
        item.eventIds = [...item.eventIds, ev.event_id];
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
  const expMeta = new Map<string, ExperienceSummary>();
  const flat: Array<{ item: ChatTurnItem; expId: string }> = [];

  for (const seg of segments) {
    const expId = seg.experience.experience_id;
    if (seenExpIds.has(expId)) continue;
    seenExpIds.add(expId);
    expMeta.set(expId, seg.experience);

    const converted = convertEventsToChatItems(seg.events, revokedIds, expId);
    for (const item of converted) {
      flat.push({ item, expId });
    }
  }

  flat.sort((a, b) => {
    const ta = a.item.time ?? 0;
    const tb = b.item.time ?? 0;
    if (ta !== tb) return ta - tb;
    return a.item.id.localeCompare(b.item.id);
  });

  const result: ChatTurnItem[] = [];
  const dividerCounts = new Map<string, number>();
  let prevExpId: string | null = null;

  for (const { item, expId } of flat) {
    if (prevExpId !== null && expId !== prevExpId) {
      const meta = expMeta.get(expId);
      const count = dividerCounts.get(expId) ?? 0;
      dividerCounts.set(expId, count + 1);
      const title = meta?.title?.trim();
      const ts = item.time || meta?.last_active_at || meta?.created_at || 0;
      const label = title || formatDividerTimestamp(ts) || expId.slice(0, 8);
      result.push({
        id: count === 0 ? `exp-divider-${expId}` : `exp-divider-${expId}-${item.id}`,
        eventIds: [],
        experienceId: expId,
        time: ts || undefined,
        role: "divider",
        text: label,
      });
    }
    result.push(item);
    prevExpId = expId;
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

export function sliceTimelineWindow(
  items: ChatTurnItem[],
  visibleLimit: number,
): { items: ChatTurnItem[]; hasHidden: boolean } {
  const limit = Math.max(1, visibleLimit);
  if (items.length <= limit) {
    return { items, hasHidden: false };
  }
  let start = items.length - limit;
  while (start < items.length && items[start]?.role === "divider") {
    start += 1;
  }
  return {
    items: items.slice(start),
    hasHidden: start > 0,
  };
}
