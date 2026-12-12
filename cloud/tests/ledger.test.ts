import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { fileURLToPath } from "node:url";

import worker, { type Env } from "../src/index.ts";
import { handleSync } from "../src/ledger.ts";
import type { EventEnvelope } from "../src/types.ts";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const MIGRATION_SQL = fs.readFileSync(
  path.resolve(__dirname, "../migrations/0001_init.sql"),
  "utf8",
);

interface StatementOp {
  sql: string;
  params: unknown[];
}

class SqliteD1Harness {
  readonly raw: DatabaseSync;
  failBatchOnMatch: RegExp | null = null;

  constructor() {
    this.raw = new DatabaseSync(":memory:");
    this.raw.exec(MIGRATION_SQL);
  }

  asD1(): D1Database {
    const self = this;
    const makeStmt = (sql: string, params: unknown[] = []) => {
      const op: StatementOp = { sql, params };
      return {
        _op: op,
        bind(...bound: unknown[]) {
          return makeStmt(sql, bound);
        },
        async first<T = Record<string, unknown>>() {
          const stmt = self.raw.prepare(sql);
          const row = stmt.get(...(params as never[]));
          return (row as T | undefined) ?? null;
        },
        async all<T = Record<string, unknown>>() {
          const stmt = self.raw.prepare(sql);
          const rows = stmt.all(...(params as never[])) as T[];
          return { results: rows, success: true, meta: { changes: rows.length } };
        },
        async run() {
          const stmt = self.raw.prepare(sql);
          const info = stmt.run(...(params as never[]));
          return {
            results: [],
            success: true,
            meta: { changes: Number(info.changes ?? 0) },
          };
        },
      };
    };

    return {
      prepare(sql: string) {
        return makeStmt(sql);
      },
      async batch(stmts: Array<{ _op: StatementOp }>) {
        self.raw.exec("BEGIN IMMEDIATE");
        try {
          const results = [];
          for (const s of stmts) {
            const { sql, params } = s._op;
            if (self.failBatchOnMatch && self.failBatchOnMatch.test(sql)) {
              self.failBatchOnMatch = null;
              throw new Error("simulated D1 transient batch failure");
            }
            const stmt = self.raw.prepare(sql);
            if (/\bRETURNING\b/i.test(sql) || /^\s*SELECT\b/i.test(sql)) {
              const rows = stmt.all(...(params as never[]));
              results.push({ results: rows, success: true, meta: { changes: rows.length } });
            } else {
              const info = stmt.run(...(params as never[]));
              results.push({
                results: [],
                success: true,
                meta: { changes: Number(info.changes ?? 0) },
              });
            }
          }
          self.raw.exec("COMMIT");
          return results;
        } catch (err) {
          self.raw.exec("ROLLBACK");
          throw err;
        }
      },
    } as unknown as D1Database;
  }

  getRevision(characterId: string, layer: string): number | null {
    const row = this.raw
      .prepare("SELECT current_revision FROM memory_revisions WHERE character_id = ?1 AND layer = ?2")
      .get(characterId, layer) as { current_revision: number } | undefined;
    return row ? row.current_revision : null;
  }

  listCloudEvents(): Array<{ cloud_seq: number; event_id: string; payload: Record<string, unknown> }> {
    const rows = this.raw
      .prepare("SELECT cloud_seq, event_id, payload_json FROM cloud_events ORDER BY cloud_seq ASC")
      .all() as Array<{ cloud_seq: number; event_id: string; payload_json: string }>;
    return rows.map((r) => ({
      cloud_seq: r.cloud_seq,
      event_id: r.event_id,
      payload: JSON.parse(r.payload_json) as Record<string, unknown>,
    }));
  }
}

function makeMemoryEvent(opts: {
  event_id: string;
  character_id?: string;
  device?: string;
  layer?: string;
  base_revision: number;
  content: string;
  resolves_conflict_id?: string;
}): EventEnvelope {
  return {
    event_id: opts.event_id,
    character_id: opts.character_id ?? "char-1",
    occurred_at: Date.now(),
    source_device_id: opts.device ?? "dev-a",
    payload: {
      type: "memory_updated",
      layer: opts.layer ?? "user_long_term",
      base_revision: opts.base_revision,
      content: opts.content,
      source: "dreaming",
      digested_event_ids: [],
      ...(opts.resolves_conflict_id ? { resolves_conflict_id: opts.resolves_conflict_id } : {}),
    },
  };
}

test("P0-1: failed cloud_events insert must not advance memory_revisions (atomic commit)", async () => {
  const harness = new SqliteD1Harness();
  const db = harness.asD1();

  // Inject failure on INSERT INTO cloud_events inside db.batch.
  harness.failBatchOnMatch = /INSERT INTO cloud_events/i;

  await assert.rejects(
    () =>
      handleSync(db, {
        device_id: "dev-a",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [
          makeMemoryEvent({
            event_id: "ev-1",
            base_revision: 0,
            content: "first memory",
          }),
        ],
      }),
    /simulated D1 transient batch failure/,
  );

  // Revision must still be 0 (or row rolled back), NOT permanently stuck at 1 with 0 events.
  assert.equal(harness.listCloudEvents().length, 0);
  const revAfterFailure = harness.getRevision("char-1", "user_long_term");
  assert.ok(
    revAfterFailure === null || revAfterFailure === 0,
    `expected revision 0/null after rolled-back batch, got ${revAfterFailure}`,
  );

  // Retrying the same event with base_revision=0 must succeed cleanly.
  const retry = await handleSync(db, {
    device_id: "dev-a",
    channel: "priority",
    since_cloud_seq: 0,
    pending_events: [
      makeMemoryEvent({
        event_id: "ev-1",
        base_revision: 0,
        content: "first memory",
      }),
    ],
  });
  assert.equal(retry.acked.length, 1);
  assert.equal(retry.rejected_event_ids.length, 0);
  assert.equal(harness.getRevision("char-1", "user_long_term"), 1);
});

test("P0-2: pipelined MemoryUpdated in one batch must not silently overwrite remote cloud write", async () => {
  const harness = new SqliteD1Harness();
  const db = harness.asD1();

  // Device B commits MB(base=0) -> cloud advances to revision 1.
  const syncB = await handleSync(db, {
    device_id: "dev-b",
    channel: "priority",
    since_cloud_seq: 0,
    pending_events: [
      makeMemoryEvent({
        event_id: "ev-b1",
        device: "dev-b",
        base_revision: 0,
        content: "remote B content",
      }),
    ],
  });
  assert.equal(syncB.acked.length, 1);
  assert.equal(harness.getRevision("char-1", "user_long_term"), 1);

  // Device A was offline and queued M1(base=0) and M2(base=1), then syncs both in one batch.
  const syncA = await handleSync(db, {
    device_id: "dev-a",
    channel: "priority",
    since_cloud_seq: 0,
    pending_events: [
      makeMemoryEvent({
        event_id: "ev-a1",
        device: "dev-a",
        base_revision: 0,
        content: "offline A v1",
      }),
      makeMemoryEvent({
        event_id: "ev-a2",
        device: "dev-a",
        base_revision: 1,
        content: "offline A v2",
      }),
    ],
  });

  // Neither M1 nor M2 may overwrite MB.
  assert.equal(syncA.acked.length, 0, "pipelined M2 must not be acked after M1 conflicted");
  assert.deepEqual(syncA.rejected_event_ids, ["ev-a1", "ev-a2"]);
  assert.equal(harness.getRevision("char-1", "user_long_term"), 1);

  const memoryUpdates = harness
    .listCloudEvents()
    .filter((e) => e.payload.type === "memory_updated");
  assert.equal(memoryUpdates.length, 1);
  assert.equal(memoryUpdates[0]!.event_id, "ev-b1");
});

test("P0-1: duplicate resolves_conflict_id resolution is rejected atomically without advancing revision", async () => {
  const harness = new SqliteD1Harness();
  const db = harness.asD1();

  // Seed revision 1 via dev-b, then cause conflict via dev-a.
  await handleSync(db, {
    device_id: "dev-b",
    channel: "priority",
    since_cloud_seq: 0,
    pending_events: [makeMemoryEvent({ event_id: "ev-b1", device: "dev-b", base_revision: 0, content: "B" })],
  });
  await handleSync(db, {
    device_id: "dev-a",
    channel: "priority",
    since_cloud_seq: 0,
    pending_events: [makeMemoryEvent({ event_id: "ev-a1", device: "dev-a", base_revision: 0, content: "A" })],
  });

  const conflictEv = harness
    .listCloudEvents()
    .find((e) => e.payload.type === "conflict_recorded");
  assert.ok(conflictEv, "expected conflict_recorded event");

  // First Fix resolves conflict at base_revision=1 -> revision 2.
  const fix1 = await handleSync(db, {
    device_id: "dev-a",
    channel: "priority",
    since_cloud_seq: 0,
    pending_events: [
      makeMemoryEvent({
        event_id: "ev-fix-1",
        device: "dev-a",
        base_revision: 1,
        content: "merged A+B",
        resolves_conflict_id: conflictEv.event_id,
      }),
    ],
  });
  assert.equal(fix1.acked.length, 1);
  assert.equal(harness.getRevision("char-1", "user_long_term"), 2);

  // Second Fix attempting to resolve the same conflict_id at base_revision=2 must be rejected cleanly.
  const fix2 = await handleSync(db, {
    device_id: "dev-b",
    channel: "priority",
    since_cloud_seq: 0,
    pending_events: [
      makeMemoryEvent({
        event_id: "ev-fix-2",
        device: "dev-b",
        base_revision: 2,
        content: "duplicate fix",
        resolves_conflict_id: conflictEv.event_id,
      }),
    ],
  });
  assert.equal(fix2.acked.length, 0);
  assert.deepEqual(fix2.rejected_event_ids, ["ev-fix-2"]);
  assert.equal(harness.getRevision("char-1", "user_long_term"), 2);
});

test("P0-2: sequential pipelined updates without remote conflict still commit in order", async () => {
  const harness = new SqliteD1Harness();
  const db = harness.asD1();

  const res = await handleSync(db, {
    device_id: "dev-a",
    channel: "priority",
    since_cloud_seq: 0,
    pending_events: [
      makeMemoryEvent({ event_id: "ev-a1", base_revision: 0, content: "v1" }),
      makeMemoryEvent({ event_id: "ev-a2", base_revision: 1, content: "v2" }),
    ],
  });

  assert.equal(res.acked.length, 2);
  assert.equal(res.rejected_event_ids.length, 0);
  assert.equal(harness.getRevision("char-1", "user_long_term"), 2);
});

test("P0-1: invalid memory layer is rejected without poisoning cloud_events", async () => {
  const harness = new SqliteD1Harness();
  const db = harness.asD1();

  const res = await handleSync(db, {
    device_id: "dev-a",
    channel: "priority",
    since_cloud_seq: 0,
    pending_events: [
      makeMemoryEvent({
        event_id: "ev-bad-layer",
        layer: "bogus_layer",
        base_revision: 0,
        content: "bad",
      }),
    ],
  });

  assert.equal(res.acked.length, 0);
  assert.deepEqual(res.rejected_event_ids, ["ev-bad-layer"]);
  assert.equal(harness.listCloudEvents().length, 0);
});

test("P1-4: retrying a rejected memory_updated does not append duplicate conflict_recorded", async () => {
  const harness = new SqliteD1Harness();
  const db = harness.asD1();

  await handleSync(db, {
    device_id: "dev-b",
    channel: "priority",
    since_cloud_seq: 0,
    pending_events: [makeMemoryEvent({ event_id: "ev-b1", device: "dev-b", base_revision: 0, content: "B" })],
  });

  const staleEvent = makeMemoryEvent({ event_id: "ev-a-stale", device: "dev-a", base_revision: 0, content: "A" });
  await handleSync(db, { device_id: "dev-a", channel: "priority", since_cloud_seq: 0, pending_events: [staleEvent] });
  await handleSync(db, { device_id: "dev-a", channel: "priority", since_cloud_seq: 0, pending_events: [staleEvent] });

  const conflicts = harness
    .listCloudEvents()
    .filter((e) => e.payload.type === "conflict_recorded");
  assert.equal(conflicts.length, 1, "retry must not duplicate conflict_recorded");
});

test("P1-4: unknown or client-forged event types are rejected", async () => {
  const harness = new SqliteD1Harness();
  const db = harness.asD1();

  const res = await handleSync(db, {
    device_id: "dev-a",
    channel: "priority",
    since_cloud_seq: 0,
    pending_events: [
      {
        event_id: "ev-forged-conflict",
        character_id: "char-1",
        occurred_at: Date.now(),
        source_device_id: "dev-a",
        payload: { type: "conflict_recorded", layer: "user_long_term" },
      },
      {
        event_id: "ev-unknown-type",
        character_id: "char-1",
        occurred_at: Date.now(),
        source_device_id: "dev-a",
        payload: { type: "totally_unknown_event" },
      },
    ],
  });

  assert.equal(res.acked.length, 0);
  assert.deepEqual(res.rejected_event_ids, ["ev-forged-conflict", "ev-unknown-type"]);
  assert.equal(harness.listCloudEvents().length, 0);
});

test("latest activity wins, stale clients cannot clear another desktop and expired devices fall back", async () => {
  const db = new SqliteD1Harness();
  const env: Env = { DB: db.asD1(), SYNC_TOKEN:"test" };
  async function heartbeat(device: string, action: string) {
    const response = await callWorker(env, "test", "presence", {device,action});
    assert.equal(response.status,200);
    return (await response.json()).active?.device ?? null;
  }
  assert.equal(await heartbeat("mac","active"),"mac");
  assert.equal(await heartbeat("pc","active"),"pc");
  assert.equal(await heartbeat("mac","away"),"pc");
  db.raw.exec("UPDATE task_leases SET expires_at=0");
  assert.equal(await heartbeat("mac","check"),null);
  assert.equal((await callWorker(env,"wrong","presence",{device:"x",action:"active"})).status,401);
});

function callWorker(env: Env, token: string, route: string, body?: unknown) {
  return worker.fetch(new Request("https://sync.example/api/v1/" + route, {
    method: body === undefined ? "GET" : "POST",
    headers: { Authorization: `Bearer ${token}` },
    body: body === undefined ? undefined : JSON.stringify(body),
  }), env);
}

test("per-user credentials isolate sync, stream reads and leases with identical resource IDs", async () => {
  const env: Env = { SYNC_MODE: "per_user" };
  const alice = "a".repeat(64);
  const bob = "b".repeat(64);
  for (const token of [alice, bob]) {
    const digest = createHash("sha256").update(token).digest("hex");
    env[`USER_DB_${digest}`] = new SqliteD1Harness().asD1();
  }

  for (const [token, content] of [[alice, "Alice's entry"], [bob, "Bob's entry"]]) {
    const ev = {
      event_id: "shared-id", character_id: "char", occurred_at: 1, source_device_id: "dev",
      payload: { type: "input_recorded", experience_id: "exp", content },
    };
    const response = await callWorker(env, token, "sync", {
      device_id: "dev", channel: "stream", since_cloud_seq: 0, pending_events: [ev],
    });
    assert.equal(response.status, 200);
    const sync = await response.json();
    assert.deepEqual(sync.remote_events.map(row => row.event), [ev]);
  }

  for (const [token, owner] of [[alice, "Alice"], [bob, "Bob"]]) {
    const response = await callWorker(env, token, "characters/char/experiences/exp/stream");
    const stream = await response.json();
    assert.deepEqual(stream.events.map(row => row.event.payload.content), [owner + "'s entry"]);

    const lease = await callWorker(env, token, "leases/acquire", {
      device_id: owner, lease_key: "dream", ttl_ms: 60000,
    });
    assert.equal((await lease.json()).acquired, true);
  }
});

test("per-user mode never falls back to the shared ledger", async () => {
  const token = "c".repeat(64);
  const env: Env = { DB: new SqliteD1Harness().asD1(), SYNC_TOKEN: token };
  const route = "characters/char/experiences/exp/stream";
  assert.equal((await callWorker(env, token, route)).status, 200);
  assert.equal((await callWorker(env, "wrong", route)).status, 401);
  env.SYNC_MODE = "per_user";
  for (const denied of [token, "", "malformed"]) {
    assert.equal((await callWorker(env, denied, route)).status, 401);
  }
  env.SYNC_MODE = "unknown";
  assert.equal((await callWorker(env, token, route)).status, 503);
});
