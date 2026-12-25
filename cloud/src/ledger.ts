import {
  base64ToBytes,
  bytesToBase64,
  extractEventHeader,
  isUuid,
  validateLeaseRequestBody,
  validateSyncRequestBody,
  type PqcVerifier,
} from "./auth.ts";
import type {
  AuthContext,
  CharacterAuthClaim,
  CloudEventRecord,
  EncryptedEventWire,
  LeaseRequest,
  LeaseResponse,
  SyncChannel,
  SyncConflictInfo,
  SyncedAck,
  SyncRequest,
  SyncResponse,
} from "./types.ts";

const MIN_AEAD_PAYLOAD_BYTES = 40; // 24-byte XNonce + 16-byte Poly1305 tag

const EVENT_CHANNEL_MAP: Record<string, SyncChannel> = {
  memory_updated: "priority",
  conflict_recorded: "priority",
  experience_created: "priority",
  experience_updated: "priority",
  wake_rule_upserted: "priority",
  wake_rule_deleted: "priority",
  character_policy_updated: "priority",
  dream_checkpoint_recorded: "priority",
  owner_key_rotated: "priority",
  job_changed: "priority",
  inbox_receipt: "priority",
  channel: "priority",
  phone: "priority",
  skill_changed: "priority",
  input_recorded: "stream",
  agent_step_completed: "stream",
  compact_checkpoint: "stream",
  event_revoked: "stream",
};

const REQUIRES_EXPERIENCE_ID = new Set([
  "experience_created",
  "experience_updated",
  "dream_checkpoint_recorded",
  "input_recorded",
  "agent_step_completed",
  "compact_checkpoint",
  "event_revoked",
  "job_changed",
]);

const REQUIRES_SLOT_KEY = new Set(["memory_updated", "conflict_recorded", "job_changed"]);

const REQUIRES_BASE_REVISION = new Set([
  "memory_updated",
  "conflict_recorded",
  "character_policy_updated",
  "job_changed",
]);

type CommitResult =
  | { status: "committed"; cloud_seq: number }
  | { status: "conflict" }
  | { status: "already_resolved" };

export class ForbiddenLedgerError extends Error {
  readonly status = 403;
  constructor(message: string) {
    super(message);
  }
}

export class BadRequestLedgerError extends Error {
  readonly status = 400;
  constructor(message: string) {
    super(message);
  }
}

export function isValidSlotKey(key: unknown): key is string {
  if (typeof key !== "string") return false;
  if (key === "soul") return true;
  for (const prefix of ["rel:", "priv_lt:", "priv_rc:"]) {
    if (key.startsWith(prefix)) {
      return key.slice(prefix.length).trim().length > 0;
    }
  }
  return false;
}

export function isValidJobSlotKey(key: unknown): key is string {
  return typeof key === "string" && key.startsWith("job:") && isUuid(key.slice(4));
}

export function isLeaseKeyForCharacter(leaseKey: unknown, characterUuid: string): boolean {
  if (typeof leaseKey !== "string" || leaseKey.trim().length === 0) {
    return false;
  }
  const normalizedTarget = characterUuid.toLowerCase();
  if (leaseKey.toLowerCase() === normalizedTarget) {
    return true;
  }
  const parts = leaseKey.split(":");
  return (
    parts.length >= 2 &&
    parts[0]!.trim().length > 0 &&
    parts[1]!.toLowerCase() === normalizedTarget
  );
}

function toUint8Array(value: unknown): Uint8Array {
  if (value instanceof Uint8Array) return value;
  if (value instanceof ArrayBuffer) return new Uint8Array(value);
  if (Array.isArray(value)) return new Uint8Array(value);
  throw new Error("unexpected payload_enc BLOB column type");
}

function validateEncryptedWireHeader(
  ev: EncryptedEventWire,
  expectedCharacterUuid: string,
): { payloadEnc: Uint8Array } | null {
  if (
    !isUuid(ev.event_id) ||
    !isUuid(ev.character_uuid) ||
    ev.character_uuid.toLowerCase() !== expectedCharacterUuid ||
    typeof ev.source_device_id !== "string" ||
    ev.source_device_id.trim().length === 0 ||
    !Number.isSafeInteger(ev.occurred_at) ||
    !Number.isInteger(ev.dek_version) ||
    ev.dek_version < 1
  ) {
    return null;
  }

  const expectedChannel = EVENT_CHANNEL_MAP[ev.event_type];
  if (!expectedChannel || ev.channel !== expectedChannel) {
    return null;
  }

  if (REQUIRES_EXPERIENCE_ID.has(ev.event_type)) {
    if (!isUuid(ev.experience_id)) return null;
  } else if (ev.experience_id !== null && ev.experience_id !== undefined) {
    return null;
  }

  if (ev.event_type === "job_changed") {
    if (!isValidJobSlotKey(ev.slot_key)) return null;
  } else if (REQUIRES_SLOT_KEY.has(ev.event_type)) {
    if (!isValidSlotKey(ev.slot_key)) return null;
  } else if (ev.slot_key !== null && ev.slot_key !== undefined) {
    return null;
  }

  if (REQUIRES_BASE_REVISION.has(ev.event_type)) {
    if (!Number.isInteger(ev.base_revision) || (ev.base_revision ?? -1) < 0) return null;
  } else if (ev.base_revision !== null && ev.base_revision !== undefined) {
    return null;
  }

  if (ev.event_type === "memory_updated") {
    if (
      ev.resolves_conflict_id !== null &&
      ev.resolves_conflict_id !== undefined &&
      !isUuid(ev.resolves_conflict_id)
    ) {
      return null;
    }
  } else if (ev.resolves_conflict_id !== null && ev.resolves_conflict_id !== undefined) {
    return null;
  }

  let payloadEnc: Uint8Array;
  try {
    payloadEnc = base64ToBytes(ev.payload_enc_b64);
  } catch {
    return null;
  }
  if (payloadEnc.byteLength < MIN_AEAD_PAYLOAD_BYTES) {
    return null;
  }

  return { payloadEnc };
}

/**
 * Processes one bidirectional encrypted sync round against Cloudflare D1:
 * 1. Enforces character scoping, header validation, and idempotent `event_id` deduplication.
 * 2. Verifies `CharacterPolicyUpdated` owner signatures (`CharacterAuthClaim` +
 *    `EventHeader || BLAKE3(payload_enc)`) without decrypting `payload_enc` and
 *    atomically advances `character_policy_revisions` + `character_auth_claims`.
 * 3. Enforces atomic optimistic locking on `(character_uuid, slot_key)` for `memory_updated`
 *    and single-resolution constraints on `resolves_conflict_id`, returning conflict metadata
 *    without ever inserting plaintext into `cloud_events`.
 * 4. Pulls authoritative encrypted events strictly for `(character_uuid, channel)` after `since_cloud_seq`.
 */
export async function handleSync(
  db: D1Database,
  verifier: PqcVerifier,
  auth: AuthContext,
  req: SyncRequest,
  nowMs = Date.now(),
): Promise<SyncResponse> {
  const bodyErr = validateSyncRequestBody(req);
  if (bodyErr) {
    throw new BadRequestLedgerError(bodyErr);
  }
  if (req.device_id !== auth.deviceId) {
    throw new ForbiddenLedgerError("request device_id mismatch");
  }
  if (req.character_uuid && req.character_uuid.toLowerCase() !== auth.characterUuid) {
    throw new ForbiddenLedgerError("request character_uuid mismatch");
  }
  for (const ev of req.pending_events) {
    if (!isUuid(ev.character_uuid) || ev.character_uuid.toLowerCase() !== auth.characterUuid) {
      throw new ForbiddenLedgerError("cross-character event injection forbidden");
    }
  }

  const mustCommitHeadPolicy = Boolean(auth.isBootstrap || auth.requiresPolicyHeadCommit);
  if (mustCommitHeadPolicy) {
    const head = req.pending_events[0];
    if (!head || head.event_type !== "character_policy_updated") {
      throw new ForbiddenLedgerError("policy_head_required");
    }
    const expectedBaseRev = auth.isBootstrap ? 0 : auth.policyRevision;
    if (head.base_revision !== expectedBaseRev) {
      throw new ForbiddenLedgerError("policy_head_base_revision_mismatch");
    }
  }

  const acked: SyncedAck[] = [];
  const rejected_event_ids: string[] = [];
  const conflicts: SyncConflictInfo[] = [];
  const conflictedSlots = new Set<string>();
  const failedPolicyChars = new Set<string>();
  let allowedDevices = new Set<string>(auth.syncDeviceIds);

  const headSnapshot = await db.prepare("SELECT cutoff_cloud_seq FROM character_snapshots WHERE character_uuid=?")
    .bind(auth.characterUuid).first<{cutoff_cloud_seq:number}>();
  const cutoff = headSnapshot?.cutoff_cloud_seq ?? 0;
  if (cutoff && req.snapshot_version !== 1) throw new ForbiddenLedgerError("snapshot_upgrade_required");
  const sinceSeq =
    Number.isSafeInteger(req.since_cloud_seq) && req.since_cloud_seq >= 0
      ? req.since_cloud_seq
      : 0;
  const limit = Math.min(Math.max(req.limit ?? 200, 1), 500);

  const batchAuthorizesDevice = req.pending_events.some(
    (ev) =>
      ev.event_type === "character_policy_updated" &&
      ev.channel === "priority" &&
      typeof ev.auth_claim === "object" &&
      ev.auth_claim !== null &&
      Array.isArray(ev.auth_claim.sync_device_ids) &&
      ev.auth_claim.sync_device_ids.includes(auth.deviceId),
  );

  for (let idx = 0; idx < req.pending_events.length; idx++) {
    const ev = req.pending_events[idx]!;
    const isRequiredHeadPolicy = mustCommitHeadPolicy && idx === 0;
    const validated = validateEncryptedWireHeader(ev, auth.characterUuid);
    if (!validated) {
      if (isRequiredHeadPolicy) {
        throw new ForbiddenLedgerError("invalid_required_policy_head");
      }
      rejected_event_ids.push(ev.event_id ?? "");
      continue;
    }
    if (
      auth.isPhoneChannel &&
      ev.event_type !== "channel" &&
      ev.event_type !== "phone"
    ) {
      rejected_event_ids.push(ev.event_id);
      continue;
    }
    if (
      !allowedDevices.has(auth.deviceId) &&
      !(ev.event_type === "character_policy_updated" && batchAuthorizesDevice)
    ) {
      if (isRequiredHeadPolicy) {
        throw new ForbiddenLedgerError("device_not_whitelisted_for_policy_head");
      }
      rejected_event_ids.push(ev.event_id);
      continue;
    }
    if (
      !auth.isPhoneChannel &&
      ev.event_type !== "character_policy_updated" &&
      ev.source_device_id !== auth.deviceId &&
      !allowedDevices.has(ev.source_device_id)
    ) {
      rejected_event_ids.push(ev.event_id);
      continue;
    }

    const eventId = ev.event_id.toLowerCase();
    const charUuid = auth.characterUuid;
    const { payloadEnc } = validated;

    // 1. Idempotent dedup scoped to character_uuid.
    const existing = await db
      .prepare("SELECT cloud_seq, character_uuid FROM cloud_events WHERE event_id = ?1 UNION ALL SELECT cloud_seq, character_uuid FROM archived_event_ids WHERE event_id=?1")
      .bind(eventId)
      .first<{ cloud_seq: number; character_uuid: string }>();

    if (existing) {
      if (isRequiredHeadPolicy) {
        throw new ForbiddenLedgerError("policy_head_conflict");
      }
      if (existing.character_uuid === charUuid) {
        acked.push({ event_id: ev.event_id, cloud_seq: existing.cloud_seq });
      } else {
        rejected_event_ids.push(ev.event_id);
      }
      continue;
    }

    // 2. Owner-signed CharacterPolicyUpdated (verified without decrypting payload_enc).
    if (ev.event_type === "character_policy_updated") {
      if (failedPolicyChars.has(charUuid) || !ev.auth_claim || !ev.owner_policy_signature) {
        if (isRequiredHeadPolicy) {
          throw new ForbiddenLedgerError("policy_head_missing_claim_or_signature");
        }
        failedPolicyChars.add(charUuid);
        rejected_event_ids.push(ev.event_id);
        continue;
      }

      if (ev.owner_public_key) {
        try {
          const derived = await verifier.computeUserId(JSON.stringify(ev.owner_public_key));
          if (derived !== auth.ownerUserId) {
            if (isRequiredHeadPolicy) {
              throw new ForbiddenLedgerError("policy_head_owner_mismatch");
            }
            failedPolicyChars.add(charUuid);
            rejected_event_ids.push(ev.event_id);
            continue;
          }
        } catch (err) {
          if (err instanceof ForbiddenLedgerError) throw err;
          if (isRequiredHeadPolicy) {
            throw new ForbiddenLedgerError("policy_head_invalid_owner_key");
          }
          failedPolicyChars.add(charUuid);
          rejected_event_ids.push(ev.event_id);
          continue;
        }
      }

      let verifiedClaim: CharacterAuthClaim;
      try {
        verifiedClaim = await verifier.verifyPolicyEvent({
          headerJson: JSON.stringify(extractEventHeader(ev)),
          payloadEnc,
          authClaimJson: JSON.stringify(ev.auth_claim),
          ownerPkJson: auth.ownerPublicKeyJson,
          ownerEventSigJson: JSON.stringify(ev.owner_policy_signature),
          nowMs,
        });
      } catch {
        if (isRequiredHeadPolicy) {
          throw new ForbiddenLedgerError("policy_head_signature_failed");
        }
        failedPolicyChars.add(charUuid);
        rejected_event_ids.push(ev.event_id);
        continue;
      }

      const policyRes = await commitPolicyUpdate(
        db,
        ev,
        eventId,
        charUuid,
        payloadEnc,
        verifiedClaim,
        auth.ownerPublicKeyJson,
        nowMs,
      );
      if (policyRes.status === "committed") {
        acked.push({ event_id: ev.event_id, cloud_seq: policyRes.cloud_seq });
        allowedDevices = new Set<string>(verifiedClaim.sync_device_ids);
      } else {
        if (isRequiredHeadPolicy) {
          throw new ForbiddenLedgerError("policy_head_not_committed");
        }
        failedPolicyChars.add(charUuid);
        rejected_event_ids.push(ev.event_id);
      }
      continue;
    }

    // 3. Optimistic-concurrency memory_updated keyed on (character_uuid, slot_key).
    if (ev.event_type === "memory_updated") {
      const slotKey = ev.slot_key!;
      const baseRevision = ev.base_revision!;
      const compoundKey = `${charUuid}\0${slotKey}`;

      if (conflictedSlots.has(compoundKey)) {
        const revRow = await db
          .prepare(
            "SELECT current_revision FROM memory_revisions WHERE character_uuid = ?1 AND slot_key = ?2",
          )
          .bind(charUuid, slotKey)
          .first<{ current_revision: number }>();
        conflicts.push({
          rejected_event_id: ev.event_id,
          character_uuid: charUuid,
          slot_key: slotKey,
          base_revision: baseRevision,
          cloud_revision: revRow?.current_revision ?? 0,
        });
        rejected_event_ids.push(ev.event_id);
        continue;
      }

      const result = await commitMemoryUpdate(
        db,
        ev,
        eventId,
        charUuid,
        payloadEnc,
        slotKey,
        baseRevision,
        nowMs,
      );
      if (result.status === "committed") {
        acked.push({ event_id: ev.event_id, cloud_seq: result.cloud_seq });
      } else {
        conflictedSlots.add(compoundKey);
        rejected_event_ids.push(ev.event_id);
        if (result.status === "conflict") {
          const revRow = await db
            .prepare(
              "SELECT current_revision FROM memory_revisions WHERE character_uuid = ?1 AND slot_key = ?2",
            )
            .bind(charUuid, slotKey)
            .first<{ current_revision: number }>();
          conflicts.push({
            rejected_event_id: ev.event_id,
            character_uuid: charUuid,
            slot_key: slotKey,
            base_revision: baseRevision,
            cloud_revision: revRow?.current_revision ?? 0,
          });
        }
      }
      continue;
    }

    // 3b. Optimistic-concurrency job_changed keyed on (character_uuid, slot_key = "job:<uuid>").
    if (ev.event_type === "job_changed") {
      const slotKey = ev.slot_key!;
      const baseRevision = ev.base_revision!;
      const compoundKey = `${charUuid}\0${slotKey}`;
      if (conflictedSlots.has(compoundKey)) {
        rejected_event_ids.push(ev.event_id);
        continue;
      }
      const result = await commitMemoryUpdate(
        db,
        ev,
        eventId,
        charUuid,
        payloadEnc,
        slotKey,
        baseRevision,
        nowMs,
      );
      if (result.status === "committed") {
        acked.push({ event_id: ev.event_id, cloud_seq: result.cloud_seq });
      } else {
        conflictedSlots.add(compoundKey);
        rejected_event_ids.push(ev.event_id);
      }
      continue;
    }

    // 4. Append-only encrypted event (including dream_checkpoint_recorded without touching memory_revisions).
    try {
      const inserted = await db
        .prepare(
          `INSERT INTO cloud_events (
            event_id, character_uuid, channel, event_type, experience_id,
            slot_key, base_revision, resolves_conflict_id, occurred_at,
            source_device_id, dek_version, payload_enc
          ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
          RETURNING cloud_seq`,
        )
        .bind(
          eventId,
          charUuid,
          ev.channel,
          ev.event_type,
          ev.experience_id ? ev.experience_id.toLowerCase() : null,
          ev.slot_key ?? null,
          ev.base_revision ?? null,
          ev.resolves_conflict_id ? ev.resolves_conflict_id.toLowerCase() : null,
          ev.occurred_at,
          ev.source_device_id,
          ev.dek_version,
          payloadEnc,
        )
        .first<{ cloud_seq: number }>();

      if (inserted) {
        acked.push({ event_id: ev.event_id, cloud_seq: inserted.cloud_seq });
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      if (/UNIQUE|PRIMARY KEY|constraint/i.test(msg)) {
        const raceExisting = await db
          .prepare("SELECT cloud_seq, character_uuid FROM cloud_events WHERE event_id = ?1 UNION ALL SELECT cloud_seq, character_uuid FROM archived_event_ids WHERE event_id=?1")
          .bind(eventId)
          .first<{ cloud_seq: number; character_uuid: string }>();
        if (raceExisting && raceExisting.character_uuid === charUuid) {
          acked.push({ event_id: ev.event_id, cloud_seq: raceExisting.cloud_seq });
          continue;
        }
      }
      throw err;
    }
  }

  // Pull authoritative encrypted events strictly for (character_uuid, channel).
  const pulled = await db
    .prepare(
      `SELECT cloud_seq, event_id, character_uuid, channel, event_type,
              experience_id, slot_key, base_revision, resolves_conflict_id,
              occurred_at, source_device_id, dek_version, payload_enc
       FROM cloud_events
       WHERE character_uuid = ?1 AND channel = ?2 AND cloud_seq > ?3
       ORDER BY cloud_seq ASC
       LIMIT ?4`,
    )
    .bind(auth.characterUuid, req.channel, Math.max(cutoff,sinceSeq), limit)
    .all<{
      cloud_seq: number;
      event_id: string;
      character_uuid: string;
      channel: SyncChannel;
      event_type: string;
      experience_id: string | null;
      slot_key: string | null;
      base_revision: number | null;
      resolves_conflict_id: string | null;
      occurred_at: number;
      source_device_id: string;
      dek_version: number;
      payload_enc: unknown;
    }>();

  const remote_events: CloudEventRecord[] = (pulled.results ?? []).map((row) => ({
    cloud_seq: row.cloud_seq,
    event: {
      event_id: row.event_id,
      character_uuid: row.character_uuid,
      channel: row.channel,
      event_type: row.event_type,
      experience_id: row.experience_id,
      slot_key: row.slot_key,
      base_revision: row.base_revision,
      resolves_conflict_id: row.resolves_conflict_id,
      occurred_at: row.occurred_at,
      source_device_id: row.source_device_id,
      dek_version: row.dek_version,
      payload_enc_b64: bytesToBase64(toUint8Array(row.payload_enc)),
    },
  }));

  const next_cursor =
    remote_events.length > 0
      ? remote_events[remote_events.length - 1]!.cloud_seq
      : Math.max(cutoff,sinceSeq);

  return {
    channel: req.channel,
    latest_cutoff_cloud_seq: cutoff,
    snapshot_required: sinceSeq < cutoff,
    size_after: pulled.meta.size_after,
    acked,
    rejected_event_ids,
    remote_events,
    next_cursor,
    ...(conflicts.length > 0 ? { conflicts } : {}),
  };
}

async function commitPolicyUpdate(
  db: D1Database,
  ev: EncryptedEventWire,
  eventId: string,
  charUuid: string,
  payloadEnc: Uint8Array,
  claim: CharacterAuthClaim,
  ownerPkJson: string,
  nowMs: number,
): Promise<CommitResult> {
  const baseRevision = ev.base_revision!;
  const stmts: D1PreparedStatement[] = [];

  if (baseRevision === 0) {
    stmts.push(
      db
        .prepare(
          `INSERT OR IGNORE INTO character_policy_revisions (character_uuid, current_revision)
           VALUES (?1, 0)`,
        )
        .bind(charUuid),
    );
  }

  stmts.push(
    db
      .prepare(
        `INSERT INTO character_owners (character_uuid, owner_user_id, owner_public_key_json, updated_at)
         SELECT ?1, ?2, ?3, ?4
         WHERE EXISTS (
           SELECT 1 FROM character_policy_revisions
           WHERE character_uuid = ?1 AND current_revision = ?5
         )
         ON CONFLICT(character_uuid) DO NOTHING`,
      )
      .bind(charUuid, claim.owner_user_id, ownerPkJson, nowMs, baseRevision),
  );

  stmts.push(
    db
      .prepare(
        `INSERT INTO character_auth_claims (
          character_uuid, policy_revision, active_dek_version, owner_user_id,
          sync_device_ids, claim_json, issued_at, expires_at, updated_at
        )
        SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9
        WHERE EXISTS (
          SELECT 1 FROM character_policy_revisions
          WHERE character_uuid = ?1 AND current_revision = ?10
        )
        ON CONFLICT(character_uuid) DO UPDATE SET
          policy_revision = excluded.policy_revision,
          active_dek_version = excluded.active_dek_version,
          owner_user_id = excluded.owner_user_id,
          sync_device_ids = excluded.sync_device_ids,
          claim_json = excluded.claim_json,
          issued_at = excluded.issued_at,
          expires_at = excluded.expires_at,
          updated_at = excluded.updated_at`,
      )
      .bind(
        charUuid,
        claim.policy_revision,
        claim.active_dek_version,
        claim.owner_user_id,
        JSON.stringify(claim.sync_device_ids),
        JSON.stringify(claim),
        claim.issued_at,
        claim.expires_at ?? null,
        nowMs,
        baseRevision,
      ),
  );

  const insertEventIdx = stmts.length;
  stmts.push(
    db
      .prepare(
        `INSERT INTO cloud_events (
          event_id, character_uuid, channel, event_type, experience_id,
          slot_key, base_revision, resolves_conflict_id, occurred_at,
          source_device_id, dek_version, payload_enc
        )
        SELECT ?1, ?2, ?3, ?4, NULL, NULL, ?5, NULL, ?6, ?7, ?8, ?9
        WHERE EXISTS (
          SELECT 1 FROM character_policy_revisions
          WHERE character_uuid = ?2 AND current_revision = ?5
        )
        RETURNING cloud_seq`,
      )
      .bind(
        eventId,
        charUuid,
        ev.channel,
        ev.event_type,
        baseRevision,
        ev.occurred_at,
        ev.source_device_id,
        ev.dek_version,
        payloadEnc,
      ),
  );

  stmts.push(
    db
      .prepare(
        `UPDATE character_policy_revisions
         SET current_revision = ?1 + 1
         WHERE character_uuid = ?2 AND current_revision = ?1`,
      )
      .bind(baseRevision, charUuid),
  );

  let results: D1Result[];
  try {
    results = await db.batch(stmts);
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    if (/UNIQUE|PRIMARY KEY|constraint/i.test(msg)) {
      const existing = await db
        .prepare("SELECT cloud_seq, character_uuid FROM cloud_events WHERE event_id = ?1 UNION ALL SELECT cloud_seq, character_uuid FROM archived_event_ids WHERE event_id=?1")
        .bind(eventId)
        .first<{ cloud_seq: number; character_uuid: string }>();
      if (existing && existing.character_uuid === charUuid) {
        return { status: "committed", cloud_seq: existing.cloud_seq };
      }
    }
    throw err;
  }

  const insertResult = results[insertEventIdx];
  const row = (insertResult?.results?.[0] as { cloud_seq?: number } | undefined) ?? undefined;
  if (typeof row?.cloud_seq === "number") {
    return { status: "committed", cloud_seq: row.cloud_seq };
  }
  return { status: "conflict" };
}

/**
 * Atomic optimistic-concurrency commit for `memory_updated` keyed on `(character_uuid, slot_key)`.
 */
async function commitMemoryUpdate(
  db: D1Database,
  ev: EncryptedEventWire,
  eventId: string,
  charUuid: string,
  payloadEnc: Uint8Array,
  slotKey: string,
  baseRevision: number,
  nowMs: number,
): Promise<CommitResult> {
  const resolvesConflictId =
    typeof ev.resolves_conflict_id === "string" && ev.resolves_conflict_id.length > 0
      ? ev.resolves_conflict_id.toLowerCase()
      : null;

  const stmts: D1PreparedStatement[] = [
    db
      .prepare(
        `INSERT OR IGNORE INTO memory_revisions (character_uuid, slot_key, current_revision)
         VALUES (?1, ?2, 0)`,
      )
      .bind(charUuid, slotKey),
  ];

  if (resolvesConflictId) {
    stmts.push(
      db
        .prepare(
          `INSERT INTO resolved_conflicts (conflict_event_id, resolved_by_event_id, resolved_at)
           SELECT ?1, ?2, ?3
           WHERE EXISTS (
             SELECT 1 FROM memory_revisions
             WHERE character_uuid = ?4 AND slot_key = ?5 AND current_revision = ?6
           )`,
        )
        .bind(resolvesConflictId, eventId, nowMs, charUuid, slotKey, baseRevision),
    );
  }

  const experienceId =
    typeof ev.experience_id === "string" && ev.experience_id.length > 0
      ? ev.experience_id.toLowerCase()
      : null;

  const insertEventIdx = stmts.length;
  stmts.push(
    db
      .prepare(
        `INSERT INTO cloud_events (
          event_id, character_uuid, channel, event_type, experience_id,
          slot_key, base_revision, resolves_conflict_id, occurred_at,
          source_device_id, dek_version, payload_enc
        )
        SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12
        WHERE EXISTS (
          SELECT 1 FROM memory_revisions
          WHERE character_uuid = ?2 AND slot_key = ?6 AND current_revision = ?7
        )
        RETURNING cloud_seq`,
      )
      .bind(
        eventId,
        charUuid,
        ev.channel,
        ev.event_type,
        experienceId,
        slotKey,
        baseRevision,
        resolvesConflictId,
        ev.occurred_at,
        ev.source_device_id,
        ev.dek_version,
        payloadEnc,
      ),
  );

  stmts.push(
    db
      .prepare(
        `UPDATE memory_revisions
         SET current_revision = ?1 + 1
         WHERE character_uuid = ?2 AND slot_key = ?3 AND current_revision = ?1`,
      )
      .bind(baseRevision, charUuid, slotKey),
  );

  let results: D1Result[];
  try {
    results = await db.batch(stmts);
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    if (/UNIQUE|PRIMARY KEY|constraint/i.test(msg)) {
      const existing = await db
        .prepare("SELECT cloud_seq, character_uuid FROM cloud_events WHERE event_id = ?1 UNION ALL SELECT cloud_seq, character_uuid FROM archived_event_ids WHERE event_id=?1")
        .bind(eventId)
        .first<{ cloud_seq: number; character_uuid: string }>();
      if (existing && existing.character_uuid === charUuid) {
        return { status: "committed", cloud_seq: existing.cloud_seq };
      }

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

  return { status: "conflict" };
}

/**
 * Atomic, idempotent expiring lease acquisition for globally exclusive per-character
 * background tasks (Dreaming, Heartbeat, Wake triggers).
 */
export async function handleAcquireLease(
  db: D1Database,
  auth: AuthContext,
  req: LeaseRequest,
  nowMs = Date.now(),
): Promise<LeaseResponse> {
  const bodyErr = validateLeaseRequestBody(req);
  if (bodyErr) {
    throw new BadRequestLedgerError(bodyErr);
  }
  if (req.device_id !== auth.deviceId) {
    throw new ForbiddenLedgerError("lease device_id mismatch");
  }
  if (req.character_uuid && req.character_uuid.toLowerCase() !== auth.characterUuid) {
    throw new ForbiddenLedgerError("lease character_uuid mismatch");
  }
  if (!isLeaseKeyForCharacter(req.lease_key, auth.characterUuid)) {
    throw new ForbiddenLedgerError("lease_key is not scoped to authorized character_uuid");
  }

  const ttlMs = Number.isFinite(req.ttl_ms)
    ? Math.min(Math.max(Math.trunc(req.ttl_ms), 1_000), 3_600_000)
    : 30_000;
  const expiresAt = nowMs + ttlMs;

  await db
    .prepare(
      `INSERT INTO task_leases (lease_key, character_uuid, holder_device_id, expires_at)
       VALUES (?1, ?2, ?3, ?4)
       ON CONFLICT(lease_key) DO UPDATE SET
         holder_device_id = excluded.holder_device_id,
         expires_at = MAX(task_leases.expires_at, excluded.expires_at)
       WHERE task_leases.character_uuid = excluded.character_uuid
         AND (task_leases.expires_at <= ?5 OR task_leases.holder_device_id = excluded.holder_device_id)`,
    )
    .bind(req.lease_key, auth.characterUuid, req.device_id, expiresAt, nowMs)
    .run();

  const row = await db
    .prepare(
      "SELECT holder_device_id, expires_at FROM task_leases WHERE lease_key = ?1 AND character_uuid = ?2",
    )
    .bind(req.lease_key, auth.characterUuid)
    .first<{ holder_device_id: string; expires_at: number }>();

  const holder = row?.holder_device_id ?? "";
  const exp = row?.expires_at ?? 0;

  return {
    acquired: holder === req.device_id && exp > nowMs,
    lease_key: req.lease_key,
    holder_device_id: holder,
    expires_at: exp,
  };
}

/**
 * On-demand pull of a single experience's authoritative encrypted `stream` events from D1.
 */
export async function handlePullExperienceStream(
  db: D1Database,
  characterUuid: string,
  experienceId: string,
  limitRaw?: number,
  afterSeq = 0,
): Promise<{
  experience_id: string;
  events: CloudEventRecord[];
  next_cursor: number;
  has_more: boolean;
  archived?: boolean;
  archive_ref?: string;
}> {
  const archive = await db.prepare("SELECT cutoff_cloud_seq FROM archived_experiences WHERE character_uuid=? AND experience_id=?")
    .bind(characterUuid.toLowerCase(), experienceId.toLowerCase()).first<{cutoff_cloud_seq:number}>();
  afterSeq = Math.max(afterSeq, archive?.cutoff_cloud_seq ?? 0);
  const limit = Math.min(Math.max(limitRaw ?? 500, 1), 1000);
  const pulled = await db
    .prepare(
      `SELECT cloud_seq, event_id, character_uuid, channel, event_type,
              experience_id, slot_key, base_revision, resolves_conflict_id,
              occurred_at, source_device_id, dek_version, payload_enc
       FROM cloud_events
       WHERE character_uuid = ?1 AND experience_id = ?2 AND channel = 'stream' AND cloud_seq > ?3
       ORDER BY cloud_seq ASC
       LIMIT ?4`,
    )
    .bind(characterUuid.toLowerCase(), experienceId.toLowerCase(), afterSeq, limit + 1)
    .all<{
      cloud_seq: number;
      event_id: string;
      character_uuid: string;
      channel: SyncChannel;
      event_type: string;
      experience_id: string | null;
      slot_key: string | null;
      base_revision: number | null;
      resolves_conflict_id: string | null;
      occurred_at: number;
      source_device_id: string;
      dek_version: number;
      payload_enc: unknown;
    }>();

  const allRows = pulled.results ?? [];
  const has_more = allRows.length > limit;
  const rows = has_more ? allRows.slice(0, limit) : allRows;

  const events: CloudEventRecord[] = rows.map((row) => ({
    cloud_seq: row.cloud_seq,
    event: {
      event_id: row.event_id,
      character_uuid: row.character_uuid,
      channel: row.channel,
      event_type: row.event_type,
      experience_id: row.experience_id,
      slot_key: row.slot_key,
      base_revision: row.base_revision,
      resolves_conflict_id: row.resolves_conflict_id,
      occurred_at: row.occurred_at,
      source_device_id: row.source_device_id,
      dek_version: row.dek_version,
      payload_enc_b64: bytesToBase64(toUint8Array(row.payload_enc)),
    },
  }));

  const next_cursor =
    events.length > 0 ? events[events.length - 1]!.cloud_seq : afterSeq;

  return { experience_id: experienceId, events, next_cursor, has_more,
    ...(archive ? { archived: true, archive_ref: `archives/${characterUuid}/` } : {}) };
}
