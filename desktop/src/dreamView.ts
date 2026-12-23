import type { ExperienceSummary, RuntimeStreamEvent } from "@animus/client";
import type { TimelineEvent } from "./timeline";

export interface DreamToolStep {
  callId: string;
  toolName: string;
  argumentsJson: string;
  output?: string;
  isError: boolean;
}

export interface DreamStep {
  eventId: string;
  occurredAt: number;
  reasoning: string;
  message: string;
  tools: DreamToolStep[];
}

export function dreamLiveBase<T>(
  previous: T | undefined,
  event: RuntimeStreamEvent,
): T | undefined {
  return event.type === "turn_started" ? undefined : previous;
}

export function dreamLiveForSelected<T>(
  live: T | null | undefined,
  selectedId: string | null,
  latestDreamId: string | null,
): T | null {
  return live && selectedId && latestDreamId && selectedId === latestDreamId ? live : null;
}

export function selectDreamExperiences(experiences: ExperienceSummary[]): ExperienceSummary[] {
  return experiences
    .filter((exp) => exp.category === "dream")
    .sort((a, b) => {
      if (a.last_active_at !== b.last_active_at) return b.last_active_at - a.last_active_at;
      if (a.created_at !== b.created_at) return b.created_at - a.created_at;
      return a.experience_id.localeCompare(b.experience_id);
    });
}

export function parseDreamSteps(events: TimelineEvent[]): DreamStep[] {
  const steps: DreamStep[] = [];
  for (const event of events) {
    const payload = event.payload;
    if (payload.type !== "agent_step_completed") continue;
    const outputs = Array.isArray(payload.outputs)
      ? (payload.outputs as Array<Record<string, unknown>>)
      : [];
    const results = Array.isArray(payload.tool_results)
      ? (payload.tool_results as Array<Record<string, unknown>>)
      : [];
    const resultByCall = new Map<string, Record<string, unknown>>();
    for (const result of results) {
      if (typeof result.call_id === "string") resultByCall.set(result.call_id, result);
    }
    const reasoning: string[] = [];
    const messages: string[] = [];
    const tools: DreamToolStep[] = [];
    for (const output of outputs) {
      if (output.type === "reasoning" && Array.isArray(output.summary)) {
        reasoning.push(...output.summary.map(String));
      } else if (output.type === "message") {
        messages.push(String(output.text ?? ""));
      } else if (output.type === "tool_call") {
        const callId = String(output.call_id ?? "");
        const result = resultByCall.get(callId);
        tools.push({
          callId,
          toolName: String(output.tool_name ?? "tool"),
          argumentsJson: String(output.arguments_json ?? ""),
          output: typeof result?.output === "string" ? result.output : undefined,
          isError: Boolean(result?.is_error),
        });
      }
    }
    steps.push({
      eventId: event.event_id,
      occurredAt: event.occurred_at,
      reasoning: reasoning.join("\n"),
      message: messages.join("\n"),
      tools,
    });
  }
  return steps;
}

export function dreamScopeLabel(experience: ExperienceSummary): string {
  if (experience.kind?.kind === "group") {
    return `群聊 · ${experience.participants?.length ?? 0} 人`;
  }
  if (experience.kind?.kind === "direct") {
    return `1:1 · ${experience.kind.peer_user_id}`;
  }
  return "Dream";
}
