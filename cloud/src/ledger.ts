import type {
  CloudEventRecord,
  EventEnvelope,
  LeaseRequest,
  LeaseResponse,
  SyncChannel,
  SyncedAck,
  SyncRequest,
  SyncResponse,
} from "./types.js";

const PRIORITY_TYPES = new Set([
  "memory_updated",
  "board",
  "conflict_recorded",
  "experience_created",
  "experience_updated",
  "wake_rule_upserted",
  "wake_rule_deleted",
]);

const ALLOWED_CLIENT_EVENT_TYPES = new Set([
  "memory_updated",
  "board",
  "experience_created",
  "experience_updated",
  "wake_rule_upserted",
  "wake_rule_deleted",
  "input_recorded",
  "agent_step_completed",
  "compact_checkpoint",
  "event_revoked",
]);

const VALID_MEMORY_LAYERS = new Set([
  "soul",
  "user_long_term",
  "user_recent",
]);

type MemoryCommitResult =
  | { status: "committed"; cloud_seq: number }
  | { status: "conflict" }
  | { status: "already_resolved" };

function channelOf(payloadType: string): SyncChannel {
  return PRIORITY_TYPES.has(payloadType) ? "priority" : "stream";
}

function experienceIdOf(payload: Record<string, unknown>): string | null {
  return typeof payload.experience_id === "string" ? payload.experience_id : null;
}

/**
 * Processes one bidirectional sync round against Cloudflare D1:
 * 1. Deduplicates & validates uploaded pending events.
 * 2. Enforces atomic optimistic locking on `memory_updated` and single-use
 *    resolution constraints on `resolves_conflict_id`.
 * 3. Records immutable `conflict_recorded` events on version mismatch.
 * 4. Pulls authoritative events for `channel` strictly after `since_cloud_seq`.
 */
export async function handleSync(db: D1Database, req: SyncRequest): Promise<SyncResponse> {
  const acked: SyncedAck[] = [];
  const rejected_event_ids: string[] = [];
  const conflictedLayers = new Set<string>();
  const limit = Math.min(Math.max(req.limit ?? 200, 1), 500);

  for (const ev of req.pending_events) {
    if (
      !ev.event_id ||
      !ev.character_id ||
      !ev.source_device_id ||
      !ev.payload?.type ||
      ((ev.character_id === "@boards") !== (ev.payload?.type === "board")) ||
      !ALLOWED_CLIENT_EVENT_TYPES.has(ev.payload.type)
    ) {
      rejected_event_ids.push(ev.event_id ?? "");
      continue;
    }

    // 1. Idempotent dedup: if already committed, return existing cloud_seq.
    const existing = await db
      .prepare("SELECT cloud_seq FROM cloud_events WHERE event_id = ?1")
      .bind(ev.event_id)
      .first<{ cloud_seq: number }>();

    if (existing) {
      acked.push({ event_id: ev.event_id, cloud_seq: existing.cloud_seq });
      continue;
    }

    const evChannel = channelOf(ev.payload.type);
    const expId = experienceIdOf(ev.payload);
    const payloadJson = JSON.stringify(ev.payload);

    if (ev.payload.type === "memory_updated") {
      const layer = typeof ev.payload.layer === "string" ? ev.payload.layer : "";
      const baseRevision =
        typeof ev.payload.base_revision === "number" ? ev.payload.base_revision : Number.NaN;
      const localContent = typeof ev.payload.content === "string" ? ev.payload.content : "";

      if (
        !VALID_MEMORY_LAYERS.has(layer) ||
        !Number.isInteger(baseRevision) ||
        baseRevision < 0
      ) {
        rejected_event_ids.push(ev.event_id);
        continue;
      }

      const layerKey = `${ev.character_id}\0${layer}`;
      if (conflictedLayers.has(layerKey)) {
        // An earlier pipelined update to this (character, layer) already conflicted in this batch.
        // Reject subsequent derived updates so they cannot accidentally match a remote revision.
        await recordConflict(db, ev, layer, baseRevision, localContent);
        rejected_event_ids.push(ev.event_id);
        continue;
      }

      const result = await commitMemoryUpdate(
        db,
        ev,
        evChannel,
        payloadJson,
        layer,
        baseRevision,
        localContent,
      );
      if (result.status === "committed") {
        acked.push({ event_id: ev.event_id, cloud_seq: result.cloud_seq });
      } else {
        conflictedLayers.add(layerKey);
        rejected_event_ids.push(ev.event_id);
      }
      continue;
    }

    // Append-only event: insert directly.
    const inserted = await db
      .prepare(
        `INSERT INTO cloud_events (
          event_id, character_id, channel, experience_id,
          occurred_at, source_device_id, payload_json
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
        RETURNING cloud_seq`,
      )
      .bind(
        ev.event_id,
        ev.character_id,
        evChannel,
        expId,
        ev.occurred_at,
        ev.source_device_id,
        payloadJson,
      )
      .first<{ cloud_seq: number }>();

    if (inserted) {
      acked.push({ event_id: ev.event_id, cloud_seq: inserted.cloud_seq });
    }
  }

  // Pull new authoritative events for this channel only (independent cursor).
  const pulled = await db
    .prepare(
      `SELECT cloud_seq, event_id, character_id, occurred_at, source_device_id, payload_json
       FROM cloud_events
       WHERE channel = ?1 AND cloud_seq > ?2
       ORDER BY cloud_seq ASC
       LIMIT ?3`,
    )
    .bind(req.channel, req.since_cloud_seq, limit)
    .all<{
      cloud_seq: number;
      event_id: string;
      character_id: string;
      occurred_at: number;
      source_device_id: string;
      payload_json: string;
    }>();

  const remote_events: CloudEventRecord[] = (pulled.results ?? []).map((row) => ({
    cloud_seq: row.cloud_seq,
    event: {
      event_id: row.event_id,
      character_id: row.character_id,
      occurred_at: row.occurred_at,
      source_device_id: row.source_device_id,
      payload: JSON.parse(row.payload_json) as EventEnvelope["payload"],
    },
  }));

  const next_cursor =
    remote_events.length > 0
      ? remote_events[remote_events.length - 1]!.cloud_seq
      : req.since_cloud_seq;

  return {
    channel: req.channel,
    acked,
    rejected_event_ids,
    remote_events,
    next_cursor,
  };
}

/**
 * Atomic optimistic-concurrency commit for `memory_updated`.
 * Executes revision initialization, optional single-resolution `resolved_conflicts`
 * insert, conditional `cloud_events` insert, and conditional `memory_revisions`
 * advance inside a single `db.batch` transaction so partial state is impossible.
 */
async function commitMemoryUpdate(
  db: D1Database,
  ev: EventEnvelope,
  channel: SyncChannel,
  payloadJson: string,
  layer: string,
  baseRevision: number,
  localContent: string,
): Promise<MemoryCommitResult> {
  const resolvesConflictId =
    typeof ev.payload.resolves_conflict_id === "string" &&
    ev.payload.resolves_conflict_id.length > 0
      ? ev.payload.resolves_conflict_id
      : null;

  const stmts: D1PreparedStatement[] = [
    // 1. Ensure row exists with revision 0 inside the same transaction.
    db
      .prepare(
        `INSERT OR IGNORE INTO memory_revisions (character_id, layer, current_revision)
         VALUES (?1, ?2, 0)`,
      )
      .bind(ev.character_id, layer),
  ];

  // 2. If resolving a conflict, guard single-resolution via PRIMARY KEY only when revision matches.
  if (resolvesConflictId) {
    stmts.push(
      db
        .prepare(
          `INSERT INTO resolved_conflicts (conflict_event_id, resolved_by_event_id, resolved_at)
           SELECT ?1, ?2, ?3
           WHERE EXISTS (
             SELECT 1 FROM memory_revisions
             WHERE character_id = ?4 AND layer = ?5 AND current_revision = ?6
           )`,
        )
        .bind(resolvesConflictId, ev.event_id, Date.now(), ev.character_id, layer, baseRevision),
    );
  }

  // 3. Conditionally append the authoritative event only if current_revision == baseRevision.
  const insertEventIdx = stmts.length;
  stmts.push(
    db
      .prepare(
        `INSERT INTO cloud_events (
          event_id, character_id, channel, experience_id,
          occurred_at, source_device_id, payload_json
        )
        SELECT ?1, ?2, ?3, NULL, ?4, ?5, ?6
        WHERE EXISTS (
          SELECT 1 FROM memory_revisions
          WHERE character_id = ?2 AND layer = ?7 AND current_revision = ?8
        )
        RETURNING cloud_seq`,
      )
      .bind(
        ev.event_id,
        ev.character_id,
        channel,
        ev.occurred_at,
        ev.source_device_id,
        payloadJson,
        layer,
        baseRevision,
      ),
  );

  // 4. Advance revision in the same atomic batch.
  stmts.push(
    db
      .prepare(
        `UPDATE memory_revisions
         SET current_revision = ?1 + 1
         WHERE character_id = ?2 AND layer = ?3 AND current_revision = ?1`,
      )
      .bind(baseRevision, ev.character_id, layer),
  );

  let results: D1Result[];
  try {
    results = await db.batch(stmts);
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    if (/UNIQUE|PRIMARY KEY|constraint/i.test(msg)) {
      // Concurrent retry of the same event_id: return existing cloud_seq idempotently.
      const existing = await db
        .prepare("SELECT cloud_seq FROM cloud_events WHERE event_id = ?1")
        .bind(ev.event_id)
        .first<{ cloud_seq: number }>();
      if (existing) {
        return { status: "committed", cloud_seq: existing.cloud_seq };
      }

      // Concurrent Fix resolving the same conflict_event_id: transaction rolled back cleanly.
      if (resolvesConflictId) {
        const already = await db
          .prepare("SELECT conflict_event_id FROM resolved_conflicts WHERE conflict_event_id = ?1")
          .bind(resolvesConflictId)
          .first();
        if (already) {
          return { status: "already_resolved" };
        }
      }
    }
    throw err;
  }

  const insertResult = results[insertEventIdx];
  const row = (insertResult?.results?.[0] as { cloud_seq?: number } | undefined) ?? undefined;
  if (typeof row?.cloud_seq === "number") {
    return { status: "committed", cloud_seq: row.cloud_seq };
  }

  // Version mismatch: none of the conditional writes took effect. Record immutable conflict.
  await recordConflict(db, ev, layer, baseRevision, localContent);
  return { status: "conflict" };
}

async function recordConflict(
  db: D1Database,
  ev: EventEnvelope,
  layer: string,
  baseRevision: number,
  localContent: string,
): Promise<void> {
  // Idempotency guard: if a previous retry already recorded a conflict for this
  // rejected_event_id, do not append a duplicate conflict_recorded event.
  const existingConflict = await db
    .prepare(
      `SELECT event_id FROM cloud_events
       WHERE character_id = ?1
         AND channel = 'priority'
         AND json_extract(payload_json, '$.type') = 'conflict_recorded'
         AND json_extract(payload_json, '$.rejected_event_id') = ?2
       LIMIT 1`,
    )
    .bind(ev.character_id, ev.event_id)
    .first<{ event_id: string }>();
  if (existingConflict) {
    return;
  }

  const current = await db
    .prepare(
      `SELECT current_revision FROM memory_revisions
       WHERE character_id = ?1 AND layer = ?2`,
    )
    .bind(ev.character_id, layer)
    .first<{ current_revision: number }>();

  const conflictPayload = {
    type: "conflict_recorded",
    layer,
    rejected_event_id: ev.event_id,
    base_revision: baseRevision,
    cloud_revision: current?.current_revision ?? 0,
    local_content: localContent,
  };

  await db
    .prepare(
      `INSERT INTO cloud_events (
        event_id, character_id, channel, experience_id,
        occurred_at, source_device_id, payload_json
      ) VALUES (?1, ?2, 'priority', NULL, ?3, ?4, ?5)`,
    )
    .bind(
      crypto.randomUUID(),
      ev.character_id,
      Date.now(),
      ev.source_device_id,
      JSON.stringify(conflictPayload),
    )
    .run();
}

/**
 * Atomic expiring lease acquisition for globally exclusive background tasks
 * (Dreaming, Heartbeat, scheduled reminders; AGENTS.md §7).
 */
export async function handleAcquireLease(
  db: D1Database,
  req: LeaseRequest,
): Promise<LeaseResponse> {
  const now = Date.now();
  const expiresAt = now + Math.max(req.ttl_ms, 1000);

  await db
    .prepare(
      `INSERT INTO task_leases (lease_key, holder_device_id, expires_at)
       VALUES (?1, ?2, ?3)
       ON CONFLICT(lease_key) DO UPDATE SET
         holder_device_id = excluded.holder_device_id,
         expires_at = excluded.expires_at
       WHERE task_leases.expires_at <= ?4 OR task_leases.holder_device_id = excluded.holder_device_id`,
    )
    .bind(req.lease_key, req.device_id, expiresAt, now)
    .run();

  const row = await db
    .prepare("SELECT holder_device_id, expires_at FROM task_leases WHERE lease_key = ?1")
    .bind(req.lease_key)
    .first<{ holder_device_id: string; expires_at: number }>();

  const holder = row?.holder_device_id ?? "";
  const exp = row?.expires_at ?? 0;

  return {
    acquired: holder === req.device_id && exp > now,
    lease_key: req.lease_key,
    holder_device_id: holder,
    expires_at: exp,
  };
}

/**
 * On-demand pull of a single experience's authoritative `stream` events from D1.
 * Used by `experience.open` when the local cache does not yet hold that experience.
 */
export async function handlePullExperienceStream(
  db: D1Database,
  characterId: string,
  experienceId: string,
  limitRaw?: number,
  afterSeq = 0,
): Promise<{
  experience_id: string;
  events: CloudEventRecord[];
  next_cursor: number;
  has_more: boolean;
}> {
  const limit = Math.min(Math.max(limitRaw ?? 500, 1), 1000);
  const pulled = await db
    .prepare(
      `SELECT cloud_seq, event_id, character_id, occurred_at, source_device_id, payload_json
       FROM cloud_events
       WHERE character_id = ?1 AND experience_id = ?2 AND channel = 'stream' AND cloud_seq > ?3
       ORDER BY cloud_seq ASC
       LIMIT ?4`,
    )
    .bind(characterId, experienceId, afterSeq, limit + 1)
    .all<{
      cloud_seq: number;
      event_id: string;
      character_id: string;
      occurred_at: number;
      source_device_id: string;
      payload_json: string;
    }>();

  const allRows = pulled.results ?? [];
  const has_more = allRows.length > limit;
  const rows = has_more ? allRows.slice(0, limit) : allRows;

  const events: CloudEventRecord[] = rows.map((row) => ({
    cloud_seq: row.cloud_seq,
    event: {
      event_id: row.event_id,
      character_id: row.character_id,
      occurred_at: row.occurred_at,
      source_device_id: row.source_device_id,
      payload: JSON.parse(row.payload_json) as EventEnvelope["payload"],
    },
  }));

  const next_cursor =
    events.length > 0 ? events[events.length - 1]!.cloud_seq : afterSeq;

  return { experience_id: experienceId, events, next_cursor, has_more };
}
