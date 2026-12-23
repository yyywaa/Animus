import assert from "node:assert/strict";
import test from "node:test";
import type { ExperienceSummary, RuntimeStreamEvent } from "@animus/client";
import type { TimelineEvent } from "../src/timeline.ts";
import {
  dreamLiveBase,
  dreamLiveForSelected,
  dreamScopeLabel,
  parseDreamSteps,
  selectDreamExperiences,
} from "../src/dreamView.ts";

function makeExp(
  id: string,
  lastActiveAt: number,
  overrides: Partial<ExperienceSummary> = {},
): ExperienceSummary {
  return {
    experience_id: id,
    title: "Dream",
    kind: { kind: "direct", peer_user_id: "user-owner" },
    status: "completed",
    source_device_id: "mac-1",
    created_at: lastActiveAt - 100,
    last_active_at: lastActiveAt,
    latest_checkpoint_id: null,
    ...overrides,
  };
}

test("selectDreamExperiences keeps only Dream entries, newest first", () => {
  const list: ExperienceSummary[] = [
    makeExp("chat", 9000, { category: "conversation" }),
    makeExp("dream-old", 1000, { category: "dream" }),
    makeExp("dream-new", 2000, { category: "dream" }),
  ];

  assert.deepEqual(
    selectDreamExperiences(list).map((exp) => exp.experience_id),
    ["dream-new", "dream-old"],
  );
});

test("parseDreamSteps pairs tool calls with results and keeps messages and reasoning", () => {
  const events: TimelineEvent[] = [
    {
      event_id: "step-1",
      character_id: "char-1",
      occurred_at: 10,
      source_device_id: "mac-1",
      payload: {
        type: "agent_step_completed",
        outputs: [
          { type: "reasoning", summary: ["thinking"] },
          {
            type: "tool_call",
            call_id: "call-1",
            tool_name: "memory_update_private",
            arguments_json: '{"layer":"recent","content":"snow"}',
          },
          { type: "message", text: "I will remember the snow." },
        ],
        tool_results: [
          { call_id: "call-1", output: '{"updated":true}', is_error: false },
        ],
      },
    },
  ];

  const steps = parseDreamSteps(events);
  assert.equal(steps.length, 1);
  assert.equal(steps[0]!.reasoning, "thinking");
  assert.equal(steps[0]!.message, "I will remember the snow.");
  assert.equal(steps[0]!.tools.length, 1);
  assert.equal(steps[0]!.tools[0]!.toolName, "memory_update_private");
  assert.equal(steps[0]!.tools[0]!.output, '{"updated":true}');
  assert.equal(steps[0]!.tools[0]!.isError, false);
});

test("dreamScopeLabel describes direct and group scopes", () => {
  assert.equal(
    dreamScopeLabel(makeExp("owner-dream", 1, { kind: { kind: "direct", peer_user_id: "u1:owner" } })),
    "1:1 · u1:owner",
  );
  assert.equal(
    dreamScopeLabel(
      makeExp("group-dream", 1, {
        kind: { kind: "group" },
        participants: ["u1:owner", "u1:friend"],
      }),
    ),
    "群聊 · 2 人",
  );
});


test("dreamLiveBase resets previous live steps when a new dream turn starts", () => {
  const previous = {
    active: false,
    pendingUsers: [],
    steps: [{ step: 0, text: "old dream step", reasoning: "", tools: [] }],
  };
  const started: RuntimeStreamEvent = {
    type: "turn_started",
    character_id: "char-1",
    experience_id: "dream-new",
  };
  assert.equal(dreamLiveBase(previous, started), undefined);
  const delta: RuntimeStreamEvent = {
    type: "delta",
    step: 0,
    field: "message",
    delta: "new text",
  };
  assert.equal(dreamLiveBase(previous, delta), previous);
});

test("dreamLiveForSelected only exposes live state for the latest dream", () => {
  const live = { active: true, pendingUsers: [], steps: [] };
  assert.equal(dreamLiveForSelected(live, "dream-old", "dream-new"), null);
  assert.equal(dreamLiveForSelected(live, "dream-new", "dream-new"), live);
});
