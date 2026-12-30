import assert from "node:assert/strict";
import test from "node:test";
import type { ExperienceSummary } from "@animus/client";
import {
  assembleTimelineItems,
  convertEventsToChatItems,
  resolveRevokeExperienceId,
  selectDirectTimelineExperiences,
  sliceTimelineWindow,
  type TimelineEvent,
} from "../src/timeline.ts";

function makeExp(
  id: string,
  createdAt: number,
  lastActiveAt: number,
  overrides: Partial<ExperienceSummary> = {},
): ExperienceSummary {
  return {
    experience_id: id,
    title: null,
    kind: { kind: "direct", peer_user_id: "user-owner" },
    status: "active",
    source_device_id: "mac-1",
    created_at: createdAt,
    last_active_at: lastActiveAt,
    latest_checkpoint_id: null,
    ...overrides,
  };
}

function makeUserEvent(id: string, occurredAt: number, content: string): TimelineEvent {
  return {
    event_id: id,
    character_id: "char-1",
    occurred_at: occurredAt,
    source_device_id: "mac-1",
    payload: {
      type: "input_recorded",
      origin: "user_client",
      content,
    },
  };
}

function makeTriggerEvent(id: string, occurredAt: number, content: string): TimelineEvent {
  return {
    event_id: id,
    character_id: "char-1",
    occurred_at: occurredAt,
    source_device_id: "vps-1",
    payload: {
      type: "input_recorded",
      origin: "external_trigger",
      content,
    },
  };
}

function makeAssistantEvent(
  id: string,
  occurredAt: number,
  text: string,
  reasoning?: string,
  toolName?: string,
): TimelineEvent {
  const outputs: Array<Record<string, unknown>> = [];
  if (reasoning) outputs.push({ type: "reasoning", summary: [reasoning] });
  if (toolName) outputs.push({ type: "tool_call", tool_name: toolName });
  if (text) outputs.push({ type: "message", text });
  return {
    event_id: id,
    character_id: "char-1",
    occurred_at: occurredAt,
    source_device_id: "mac-1",
    payload: {
      type: "agent_step_completed",
      outputs,
    },
  };
}

test("selectDirectTimelineExperiences filters group, job, and non-owner experiences and sorts by last_active_at", () => {
  const list: ExperienceSummary[] = [
    makeExp("exp-old-but-active", 1000, 5000, { title: "Long running chat" }),
    makeExp("exp-group", 2500, 2600, { kind: { kind: "group" } }),
    makeExp("exp-job", 2400, 2500, { title: "Daily Job" }),
    makeExp("exp-guest", 2300, 2400, { kind: { kind: "direct", peer_user_id: "guest-9" } }),
    makeExp("exp-legacy", 1200, 1500, { kind: undefined, status: "completed", title: "Legacy" }),
    makeExp("exp-owner-alias", 2000, 3000, {
      kind: { kind: "direct", peer_user_id: "owner" },
      source_device_id: "vps-1",
      title: "From VPS",
    }),
  ];

  const selected = selectDirectTimelineExperiences(
    list,
    new Set(["exp-job"]),
    "user-owner",
    "exp-old-but-active",
  );

  assert.deepEqual(
    selected.map((e) => e.experience_id),
    ["exp-legacy", "exp-owner-alias", "exp-old-but-active"],
  );
});

test("selectDirectTimelineExperiences always preserves activeExperienceId even if peer_user_id differs", () => {
  const list: ExperienceSummary[] = [
    makeExp("exp-active", 5000, 5000, { kind: { kind: "direct", peer_user_id: "alt-owner" } }),
  ];

  const selected = selectDirectTimelineExperiences(list, new Set(), "user-owner", "exp-active");
  assert.deepEqual(selected.map((e) => e.experience_id), ["exp-active"]);
});

test("convertEventsToChatItems maps roles, attaches experienceId, and honors revokedIds", () => {
  const events: TimelineEvent[] = [
    makeUserEvent("ev-1", 100, "hello"),
    makeTriggerEvent("ev-2", 200, "[wake:plugin_event] mail"),
    makeAssistantEvent("ev-3", 300, "hi there", "thinking", "mail.get_message"),
  ];

  const items = convertEventsToChatItems(events, new Set(["ev-2"]), "exp-1");
  assert.equal(items.length, 3);
  assert.equal(items[0]?.role, "user");
  assert.equal(items[0]?.experienceId, "exp-1");
  assert.equal(items[0]?.revoked, false);

  assert.equal(items[1]?.role, "system");
  assert.equal(items[1]?.experienceId, "exp-1");
  assert.equal(items[1]?.revoked, true);

  assert.equal(items[2]?.role, "assistant");
  assert.equal(items[2]?.experienceId, "exp-1");
  assert.equal(items[2]?.reasoning, "thinking");
  assert.deepEqual(items[2]?.toolLog, ["call mail.get_message"]);
  assert.equal(items[2]?.text, "hi there");
});

test("assembleTimelineItems stitches non-empty segments with dividers, skips empty intermediate segments, and deduplicates", () => {
  const exp1 = makeExp("exp-1", 1000, 1200, { title: "Morning chat" });
  const expEmpty = makeExp("exp-empty", 2000, 2000, { title: "Empty" });
  const exp2 = makeExp("exp-2", 3000, 3200, { title: "Mail webhook follow-up" });

  const items = assembleTimelineItems(
    [
      { experience: exp1, events: [makeUserEvent("u1", 1100, "first")] },
      { experience: expEmpty, events: [] },
      { experience: exp2, events: [makeUserEvent("u2", 3100, "second")] },
      // Duplicate segment should be ignored
      { experience: exp2, events: [makeUserEvent("u2", 3100, "second")] },
    ],
    new Set(),
  );

  assert.deepEqual(
    items.map((i) => ({ role: i.role, text: i.text, exp: i.experienceId })),
    [
      { role: "user", text: "first", exp: "exp-1" },
      { role: "divider", text: "Mail webhook follow-up", exp: "exp-2" },
      { role: "user", text: "second", exp: "exp-2" },
    ],
  );
  assert.deepEqual(items[1]?.eventIds, []);
  assert.equal(items[1]?.id, "exp-divider-exp-2");
});

test("assembleTimelineItems interleaves events by occurred_at and inserts dividers on experience switches", () => {
  const expMain = makeExp("exp-main", 1000, 5000, { title: "Main chat" });
  const expSide = makeExp("exp-side", 2000, 2500, { title: "VPS side chat" });

  const items = assembleTimelineItems(
    [
      {
        experience: expMain,
        events: [
          makeUserEvent("u-1", 1100, "yesterday"),
          makeUserEvent("u-3", 5000, "just now"),
        ],
      },
      {
        experience: expSide,
        events: [makeUserEvent("u-2", 2200, "this morning on VPS")],
      },
    ],
    new Set(),
  );

  assert.deepEqual(
    items.map((i) => ({ role: i.role, text: i.text, exp: i.experienceId })),
    [
      { role: "user", text: "yesterday", exp: "exp-main" },
      { role: "divider", text: "VPS side chat", exp: "exp-side" },
      { role: "user", text: "this morning on VPS", exp: "exp-side" },
      { role: "divider", text: "Main chat", exp: "exp-main" },
      { role: "user", text: "just now", exp: "exp-main" },
    ],
  );
  // Divider IDs must stay unique even when returning to an earlier experience
  assert.notEqual(items[1]?.id, items[3]?.id);
});

test("resolveRevokeExperienceId returns the experienceId of the target item rather than fallback", () => {
  const exp1 = makeExp("exp-1", 1000, 1200, { title: "Older" });
  const exp2 = makeExp("exp-2", 2000, 2200, { title: "Active" });
  const items = assembleTimelineItems(
    [
      { experience: exp1, events: [makeUserEvent("u-old", 1100, "old msg")] },
      { experience: exp2, events: [makeUserEvent("u-new", 2100, "new msg")] },
    ],
    new Set(),
  );

  assert.equal(resolveRevokeExperienceId(items, ["u-old"], "exp-2"), "exp-1");
  assert.equal(resolveRevokeExperienceId(items, ["u-new"], "exp-2"), "exp-2");
  assert.equal(resolveRevokeExperienceId(items, ["missing"], "exp-2"), "exp-2");
});

test("sliceTimelineWindow returns trailing items, reports hasHidden, and strips leading orphan divider", () => {
  const exp1 = makeExp("exp-1", 1000, 1200, { title: "Older" });
  const exp2 = makeExp("exp-2", 2000, 2200, { title: "Newer" });
  const items = assembleTimelineItems(
    [
      { experience: exp1, events: [makeUserEvent("u1", 1100, "m1"), makeUserEvent("u2", 1150, "m2")] },
      { experience: exp2, events: [makeUserEvent("u3", 2100, "m3"), makeUserEvent("u4", 2150, "m4")] },
    ],
    new Set(),
  );
  // Full items: [m1, m2, divider(Newer), m3, m4] (length 5)
  const win3 = sliceTimelineWindow(items, 3);
  // Trailing 3 starts with divider(Newer), which should be stripped so the top doesn't start with an orphan divider
  assert.deepEqual(win3.items.map((i) => i.text), ["m3", "m4"]);
  assert.equal(win3.hasHidden, true);

  const winAll = sliceTimelineWindow(items, 10);
  assert.equal(winAll.items.length, 5);
  assert.equal(winAll.hasHidden, false);
});

test("selectDirectTimelineExperiences excludes Dream experiences even when marked active", () => {
  const list: ExperienceSummary[] = [
    makeExp("exp-dream", 1000, 3000, { category: "dream" as never }),
    makeExp("exp-chat", 900, 2000, { category: "conversation" as never }),
  ];

  const selected = selectDirectTimelineExperiences(list, new Set(), "user-owner", "exp-dream");

  assert.deepEqual(selected.map((e) => e.experience_id), ["exp-chat"]);
});

test("convertEventsToChatItems hides pure [NO_REPLY] proactive placeholders", () => {
  const events: TimelineEvent[] = [
    makeAssistantEvent("ev-no-reply", 100, "[NO_REPLY]"),
    makeAssistantEvent("ev-empty", 200, ""),
    makeAssistantEvent("ev-real", 300, "Visible reply"),
  ];
  const items = convertEventsToChatItems(events, new Set(), "exp-1");
  assert.deepEqual(
    items.map((item) => item.text),
    ["Visible reply"],
  );
});

test("convertEventsToChatItems merges an approval request and resolution into one card", () => {
  const requested: TimelineEvent = {
    event_id: "ev-req",
    character_id: "char-1",
    occurred_at: 100,
    source_device_id: "mac-1",
    payload: {
      type: "phone",
      action: {
        kind: "member_approval_requested",
        request_id: "req-1",
        action: "create_group",
        channel_id: null,
        group_name: "Book Club",
        target_members: ["character:bob"],
        reason: "weekly reading",
      },
    },
  };
  const resolved: TimelineEvent = {
    event_id: "ev-res",
    character_id: "char-1",
    occurred_at: 200,
    source_device_id: "mac-1",
    payload: {
      type: "phone",
      action: {
        kind: "member_approval_resolved",
        request_id: "req-1",
        approved: true,
        resolved_channel_id: "chan-1",
      },
    },
  };

  const items = convertEventsToChatItems([requested, resolved], new Set(), "exp-1");
  assert.equal(items.length, 1);
  assert.equal(items[0]?.kind, "phone_approval");
  assert.equal(items[0]?.phoneApproval?.status, "approved");
  assert.equal(items[0]?.phoneApproval?.groupName, "Book Club");
  assert.equal(items[0]?.phoneApproval?.resolvedChannelId, "chan-1");
  assert.deepEqual(items[0]?.eventIds, ["ev-req", "ev-res"]);
});

test("committed tool log shows execution receipts from prior events", () => {
  const events: TimelineEvent[] = [
    {
      event_id: "step-1",
      character_id: "char-1",
      occurred_at: 1,
      source_device_id: "mac-1",
      payload: {
        type: "agent_step_completed",
        outputs: [{ type: "tool_call", call_id: "c1", tool_name: "run_js" }],
        tool_results: [
          {
            call_id: "c1",
            is_error: false,
            receipts: [
              {
                attempted_device: "vps",
                executed_device: "mac",
                account_label: "qq:10001",
                reason: "current device does not support space",
              },
              { attempted_device: "vps", executed_device: null },
            ],
          },
        ],
      },
    },
  ];
  const items = convertEventsToChatItems(events, new Set(), null);
  assert.deepEqual(items[0]?.toolLog, [
    "call run_js",
    "  ↳ executed mac · qq:10001 · current device does not support space",
    "  ↳ attempted vps (unknown)",
  ]);
});
