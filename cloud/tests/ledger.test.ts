import assert from "node:assert/strict";
import crypto from "node:crypto";
import test from "node:test";

import { createWorkerHandler } from "../src/index.ts";
import { handleSync } from "../src/ledger.ts";
import type { AuthContext, EncryptedEventWire, SyncResponse } from "../src/types.ts";
import {
  buildSignedCloudRequest,
  decryptEventWire,
  encryptEventWire,
  keygenUser,
  NativeBridgePqcVerifier,
  signClaim,
  signDelegation,
} from "./helpers/pqc_bridge.ts";
import { SqliteD1Harness } from "./helpers/sqlite_d1.ts";

const verifier = new NativeBridgePqcVerifier();

// Exercise both large requests and large results across the native test CLI
// boundary; the payload is deliberately larger than OS pipe/socket buffers.
test("native bridge: round trips a large encrypted event without truncation", () => {
  const dek = crypto.randomBytes(32);
  const header: Parameters<typeof encryptEventWire>[0]["header"] = {
    event_id: crypto.randomUUID(),
    character_uuid: crypto.randomUUID(),
    channel: "stream",
    event_type: "input_recorded",
    experience_id: crypto.randomUUID(),
    slot_key: null,
    base_revision: null,
    resolves_conflict_id: null,
    occurred_at: 1_765_200_000_000,
    source_device_id: "native-bridge-test",
    dek_version: 1,
  };
  const payload = { type: "input_recorded", content: "x".repeat(512 * 1024) + "end marker" };
  const encrypted = encryptEventWire({ dek, header, plaintextPayload: payload });
  assert.deepEqual(
    decryptEventWire({ dek, header, payloadEncB64: encrypted.payload_enc_b64 }),
    payload,
  );
});


function makeEnv(harness: SqliteD1Harness) {
  return {
    DB: harness.asD1(),
  } as unknown as Parameters<ReturnType<typeof createWorkerHandler>["fetch"]>[1];
}

function makeAuthCtx(opts: {
  characterUuid: string;
  deviceId: string;
  ownerUserId: string;
  ownerPkJson: string;
  syncDeviceIds: string[];
}): AuthContext {
  return {
    characterUuid: opts.characterUuid,
    deviceId: opts.deviceId,
    ownerUserId: opts.ownerUserId,
    ownerPublicKeyJson: opts.ownerPkJson,
    syncDeviceIds: opts.syncDeviceIds,
    policyRevision: 1,
    activeDekVersion: 1,
    isBootstrap: false,
  };
}

test("ledger: memory_updated locks atomically on (character_uuid, slot_key) across all 4 slot families", async () => {
  const nowMs = 1_765_200_000_000;
  const harness = new SqliteD1Harness();
  const db = harness.asD1();

  const owner = keygenUser();
  const charUuid = crypto.randomUUID();
  const dek = crypto.randomBytes(32);
  const aliceUid = "u1:" + "a".repeat(64);

  const claim = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charUuid,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-a", "dev-b"],
    issuedAt: nowMs,
    expiresAt: nowMs + 86_400_000,
  });
  harness.seedCharacterAuth({ characterUuid: charUuid, ownerPk: owner.pk, claim });
  const authA = makeAuthCtx({
    characterUuid: charUuid,
    deviceId: "dev-a",
    ownerUserId: owner.user_id,
    ownerPkJson: JSON.stringify(owner.pk),
    syncDeviceIds: ["dev-a", "dev-b"],
  });

  const slots = [
    "soul",
    `rel:${aliceUid}`,
    `priv_lt:${aliceUid}`,
    `priv_rc:${aliceUid}`,
  ];
  const pending: EncryptedEventWire[] = slots.map((slotKey, idx) =>
    encryptEventWire({
      dek,
      header: {
        event_id: crypto.randomUUID(),
        character_uuid: charUuid,
        channel: "priority",
        event_type: "memory_updated",
        experience_id: null,
        slot_key: slotKey,
        base_revision: 0,
        resolves_conflict_id: null,
        occurred_at: nowMs + idx,
        source_device_id: "dev-a",
        dek_version: 1,
      },
      plaintextPayload: {
        type: "memory_updated",
        slot_key: slotKey,
        content: `TOP_SECRET_MEMORY_${slotKey}`,
      },
    }),
  );

  const res1 = await handleSync(
    db,
    verifier,
    authA,
    {
      device_id: "dev-a",
      channel: "priority",
      since_cloud_seq: 0,
      pending_events: pending,
    },
    nowMs,
  );
  assert.equal(res1.acked.length, 4);
  assert.equal(res1.rejected_event_ids.length, 0);
  for (const slotKey of slots) {
    assert.equal(harness.getMemoryRevision(charUuid, slotKey), 1);
  }

  // Updating priv_lt:<alice> at base_revision=1 leaves soul/rel/priv_rc at revision 1 and bumps only priv_lt to 2
  const privLtNext = encryptEventWire({
    dek,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charUuid,
      channel: "priority",
      event_type: "memory_updated",
      experience_id: null,
      slot_key: `priv_lt:${aliceUid}`,
      base_revision: 1,
      resolves_conflict_id: null,
      occurred_at: nowMs + 10,
      source_device_id: "dev-a",
      dek_version: 1,
    },
    plaintextPayload: {
      type: "memory_updated",
      content: "UPDATED_PRIVATE_LONG_TERM",
    },
  });
  const res2 = await handleSync(
    db,
    verifier,
    authA,
    {
      device_id: "dev-a",
      channel: "priority",
      since_cloud_seq: 0,
      pending_events: [privLtNext],
    },
    nowMs + 10,
  );
  assert.equal(res2.acked.length, 1);
  assert.equal(harness.getMemoryRevision(charUuid, `priv_lt:${aliceUid}`), 2);
  assert.equal(harness.getMemoryRevision(charUuid, "soul"), 1);
  assert.equal(harness.getMemoryRevision(charUuid, `rel:${aliceUid}`), 1);
  assert.equal(harness.getMemoryRevision(charUuid, `priv_rc:${aliceUid}`), 1);

  // Verify zero plaintext in D1 cloud_events and real AAD decryption succeeds via animus-crypto
  const rawRows = harness.listRawCloudEvents();
  assert.equal(rawRows.length, 5);
  for (const row of rawRows) {
    const rawText = Buffer.from(row.payload_enc).toString("utf8");
    assert.equal(rawText.includes("TOP_SECRET_MEMORY"), false);
    assert.equal(rawText.includes("UPDATED_PRIVATE_LONG_TERM"), false);
  }
  const pulledLast = res2.remote_events[res2.remote_events.length - 1]!.event;
  const decrypted = decryptEventWire({
    dek,
    header: pulledLast,
    payloadEncB64: pulledLast.payload_enc_b64,
  });
  assert.equal(decrypted.content, "UPDATED_PRIVATE_LONG_TERM");
});

test("ledger: dream_checkpoint_recorded commits on priority channel without touching memory_revisions", async () => {
  const nowMs = 1_765_200_000_000;
  const harness = new SqliteD1Harness();
  const db = harness.asD1();

  const owner = keygenUser();
  const charUuid = crypto.randomUUID();
  const expUuid = crypto.randomUUID();
  const dek = crypto.randomBytes(32);

  const claim = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charUuid,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-a"],
    issuedAt: nowMs,
    expiresAt: nowMs + 86_400_000,
  });
  harness.seedCharacterAuth({ characterUuid: charUuid, ownerPk: owner.pk, claim });
  const authA = makeAuthCtx({
    characterUuid: charUuid,
    deviceId: "dev-a",
    ownerUserId: owner.user_id,
    ownerPkJson: JSON.stringify(owner.pk),
    syncDeviceIds: ["dev-a"],
  });

  const dreamEv = encryptEventWire({
    dek,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charUuid,
      channel: "priority",
      event_type: "dream_checkpoint_recorded",
      experience_id: expUuid,
      slot_key: null,
      base_revision: null,
      resolves_conflict_id: null,
      occurred_at: nowMs,
      source_device_id: "dev-a",
      dek_version: 1,
    },
    plaintextPayload: {
      type: "dream_checkpoint_recorded",
      experience_id: expUuid,
      digested_event_ids: [crypto.randomUUID()],
    },
  });

  const res = await handleSync(
    db,
    verifier,
    authA,
    {
      device_id: "dev-a",
      channel: "priority",
      since_cloud_seq: 0,
      pending_events: [dreamEv],
    },
    nowMs,
  );
  assert.equal(res.acked.length, 1);
  assert.equal(res.rejected_event_ids.length, 0);
  assert.equal(harness.listMemoryRevisions(charUuid).length, 0);
  const rows = harness.listRawCloudEvents();
  assert.equal(rows.length, 1);
  assert.equal(rows[0]!.event_type, "dream_checkpoint_recorded");
  assert.equal(rows[0]!.channel, "priority");
  assert.equal(rows[0]!.experience_id, expUuid);
});

test("ledger: tampered CharacterAuthClaim, tampered payload_enc, or stale policy_revision is rejected", async () => {
  const nowMs = 1_765_200_000_000;
  const harness = new SqliteD1Harness();
  const worker = createWorkerHandler({ verifier, nowMs: () => nowMs });
  const env = makeEnv(harness);

  const owner = keygenUser();
  const charUuid = crypto.randomUUID();
  const dek = crypto.randomBytes(32);
  const devA = keygenUser();
  const delA = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-a",
    deviceSigSkB64: devA.sk_b64,
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });

  const claim1 = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charUuid,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-a"],
    issuedAt: nowMs,
    expiresAt: nowMs + 86_400_000,
  });
  harness.seedCharacterAuth({ characterUuid: charUuid, ownerPk: owner.pk, claim: claim1 });

  // 1. Tampered CharacterAuthClaim (add unauthorized device after signing)
  const claim2 = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charUuid,
    policyRevision: 2,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-a"],
    issuedAt: nowMs + 100,
    expiresAt: nowMs + 86_400_000,
  });
  const tamperedClaim = {
    ...claim2,
    sync_device_ids: ["dev-a", "dev-evil"],
  };
  const evTamperedClaim = encryptEventWire({
    dek,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charUuid,
      channel: "priority",
      event_type: "character_policy_updated",
      experience_id: null,
      slot_key: null,
      base_revision: 1,
      resolves_conflict_id: null,
      occurred_at: nowMs + 100,
      source_device_id: "dev-a",
      dek_version: 1,
    },
    plaintextPayload: { type: "character_policy_updated", base_revision: 1 },
    ownerSkB64: owner.sk_b64,
    authClaim: tamperedClaim,
  });

  // 2. Valid claim2, but payload_enc tampered after owner signed policy_event_signing_bytes
  const validPolicyEv = encryptEventWire({
    dek,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charUuid,
      channel: "priority",
      event_type: "character_policy_updated",
      experience_id: null,
      slot_key: null,
      base_revision: 1,
      resolves_conflict_id: null,
      occurred_at: nowMs + 200,
      source_device_id: "dev-a",
      dek_version: 1,
    },
    plaintextPayload: { type: "character_policy_updated", base_revision: 1 },
    ownerSkB64: owner.sk_b64,
    authClaim: claim2,
  });
  const encBytes = Buffer.from(validPolicyEv.payload_enc_b64, "base64");
  encBytes[encBytes.length - 1]! ^= 0x42;
  const evTamperedCipher = {
    ...validPolicyEv,
    payload_enc_b64: encBytes.toString("base64"),
  };

  // 3. Stale policy_revision (base_revision = 0 when current_revision = 1)
  const evStaleRev = encryptEventWire({
    dek,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charUuid,
      channel: "priority",
      event_type: "character_policy_updated",
      experience_id: null,
      slot_key: null,
      base_revision: 0,
      resolves_conflict_id: null,
      occurred_at: nowMs + 300,
      source_device_id: "dev-a",
      dek_version: 1,
    },
    plaintextPayload: { type: "character_policy_updated", base_revision: 0 },
    ownerSkB64: owner.sk_b64,
    authClaim: claim1,
  });

  const resp = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-a",
      deviceSigSkB64: devA.sk_b64,
      delegation: delA,
      timestampMs: nowMs + 300,
      body: {
        device_id: "dev-a",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [evTamperedClaim, evTamperedCipher, evStaleRev],
      },
    }),
    env,
  );
  assert.equal(resp.status, 200);
  const body = (await resp.json()) as SyncResponse;
  assert.equal(body.acked.length, 0);
  assert.deepEqual(body.rejected_event_ids, [
    evTamperedClaim.event_id,
    evTamperedCipher.event_id,
    evStaleRev.event_id,
  ]);
  assert.equal(harness.getPolicyRevision(charUuid), 1);
  assert.deepEqual(harness.getAuthClaimRow(charUuid)?.sync_device_ids, ["dev-a"]);
  assert.equal(harness.listRawCloudEvents().length, 0);
});

test("ledger: atomic rollback, pipelined conflict rejection, and single-resolution resolves_conflict_id", async () => {
  const nowMs = 1_765_200_000_000;
  const harness = new SqliteD1Harness();
  const db = harness.asD1();

  const owner = keygenUser();
  const charUuid = crypto.randomUUID();
  const dek = crypto.randomBytes(32);
  const slotKey = `priv_lt:${owner.user_id}`;

  const claim = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charUuid,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-a", "dev-b"],
    issuedAt: nowMs,
    expiresAt: nowMs + 86_400_000,
  });
  harness.seedCharacterAuth({ characterUuid: charUuid, ownerPk: owner.pk, claim });
  const authA = makeAuthCtx({
    characterUuid: charUuid,
    deviceId: "dev-a",
    ownerUserId: owner.user_id,
    ownerPkJson: JSON.stringify(owner.pk),
    syncDeviceIds: ["dev-a", "dev-b"],
  });
  const authB = makeAuthCtx({
    characterUuid: charUuid,
    deviceId: "dev-b",
    ownerUserId: owner.user_id,
    ownerPkJson: JSON.stringify(owner.pk),
    syncDeviceIds: ["dev-a", "dev-b"],
  });

  const makeMem = (deviceId: string, baseRev: number, content: string, resolvesConflictId: string | null = null) =>
    encryptEventWire({
      dek,
      header: {
        event_id: crypto.randomUUID(),
        character_uuid: charUuid,
        channel: "priority",
        event_type: "memory_updated",
        experience_id: null,
        slot_key: slotKey,
        base_revision: baseRev,
        resolves_conflict_id: resolvesConflictId,
        occurred_at: nowMs,
        source_device_id: deviceId,
        dek_version: 1,
      },
      plaintextPayload: { type: "memory_updated", content },
    });

  // 1. Simulated D1 batch failure rolls back memory_revisions atomically
  const evA0 = makeMem("dev-a", 0, "first");
  harness.failBatchOnMatch = /INSERT INTO cloud_events/i;
  await assert.rejects(
    () =>
      handleSync(
        db,
        verifier,
        authA,
        { device_id: "dev-a", channel: "priority", since_cloud_seq: 0, pending_events: [evA0] },
        nowMs,
      ),
    /simulated D1 transient batch failure/,
  );
  assert.equal(harness.listRawCloudEvents().length, 0);
  const revAfterFail = harness.getMemoryRevision(charUuid, slotKey);
  assert.ok(revAfterFail === null || revAfterFail === 0);

  // 2. Device B commits base=0 -> revision 1
  const evB0 = makeMem("dev-b", 0, "remote B");
  const syncB = await handleSync(
    db,
    verifier,
    authB,
    { device_id: "dev-b", channel: "priority", since_cloud_seq: 0, pending_events: [evB0] },
    nowMs,
  );
  assert.equal(syncB.acked.length, 1);
  assert.equal(harness.getMemoryRevision(charUuid, slotKey), 1);

  // 3. Offline Device A pipelines base=0 and base=1 -> both rejected, zero plaintext conflict written to cloud_events
  const evAStale0 = makeMem("dev-a", 0, "offline A v1");
  const evAPipelined1 = makeMem("dev-a", 1, "offline A v2");
  const syncA = await handleSync(
    db,
    verifier,
    authA,
    {
      device_id: "dev-a",
      channel: "priority",
      since_cloud_seq: 0,
      pending_events: [evAStale0, evAPipelined1],
    },
    nowMs,
  );
  assert.equal(syncA.acked.length, 0);
  assert.deepEqual(syncA.rejected_event_ids, [evAStale0.event_id, evAPipelined1.event_id]);
  assert.equal(harness.getMemoryRevision(charUuid, slotKey), 1);
  assert.equal(harness.listRawCloudEvents().length, 1);
  assert.ok((syncA.conflicts?.length ?? 0) >= 1);
  assert.equal(syncA.conflicts![0]!.cloud_revision, 1);

  // 4. First Fix resolves conflict_id at base=1 -> revision 2; duplicate resolves_conflict_id at base=2 is rejected
  const conflictId = crypto.randomUUID();
  const fix1 = makeMem("dev-a", 1, "merged A+B", conflictId);
  const resFix1 = await handleSync(
    db,
    verifier,
    authA,
    { device_id: "dev-a", channel: "priority", since_cloud_seq: 0, pending_events: [fix1] },
    nowMs,
  );
  assert.equal(resFix1.acked.length, 1);
  assert.equal(harness.getMemoryRevision(charUuid, slotKey), 2);

  const fix2 = makeMem("dev-b", 2, "duplicate fix", conflictId);
  const resFix2 = await handleSync(
    db,
    verifier,
    authB,
    { device_id: "dev-b", channel: "priority", since_cloud_seq: 0, pending_events: [fix2] },
    nowMs,
  );
  assert.equal(resFix2.acked.length, 0);
  assert.deepEqual(resFix2.rejected_event_ids, [fix2.event_id]);
  assert.equal(harness.getMemoryRevision(charUuid, slotKey), 2);
});

test("ledger: invalid slot_key, unknown event_type, channel mismatch, and cross-character pull isolation", async () => {
  const nowMs = 1_765_200_000_000;
  const harness = new SqliteD1Harness();
  const db = harness.asD1();

  const owner = keygenUser();
  const charA = crypto.randomUUID();
  const charB = crypto.randomUUID();
  const dekA = crypto.randomBytes(32);
  const dekB = crypto.randomBytes(32);

  for (const cid of [charA, charB]) {
    const claim = signClaim({
      ownerSkB64: owner.sk_b64,
      characterUuid: cid,
      policyRevision: 1,
      activeDekVersion: 1,
      syncDeviceIds: ["dev-a"],
      issuedAt: nowMs,
      expiresAt: nowMs + 86_400_000,
    });
    harness.seedCharacterAuth({ characterUuid: cid, ownerPk: owner.pk, claim });
  }
  const authCharA = makeAuthCtx({
    characterUuid: charA,
    deviceId: "dev-a",
    ownerUserId: owner.user_id,
    ownerPkJson: JSON.stringify(owner.pk),
    syncDeviceIds: ["dev-a"],
  });
  const authCharB = makeAuthCtx({
    characterUuid: charB,
    deviceId: "dev-a",
    ownerUserId: owner.user_id,
    ownerPkJson: JSON.stringify(owner.pk),
    syncDeviceIds: ["dev-a"],
  });

  // Invalid slot_key & unknown event_type & mismatched channel are rejected
  const badSlot = encryptEventWire({
    dek: dekA,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charA,
      channel: "priority",
      event_type: "memory_updated",
      experience_id: null,
      slot_key: "user_long_term", // legacy v1 layer name invalid in v2
      base_revision: 0,
      resolves_conflict_id: null,
      occurred_at: nowMs,
      source_device_id: "dev-a",
      dek_version: 1,
    },
    plaintextPayload: { type: "memory_updated" },
  });
  const unknownType = encryptEventWire({
    dek: dekA,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charA,
      channel: "priority",
      event_type: "totally_unknown_event",
      experience_id: null,
      slot_key: null,
      base_revision: null,
      resolves_conflict_id: null,
      occurred_at: nowMs,
      source_device_id: "dev-a",
      dek_version: 1,
    },
    plaintextPayload: { type: "totally_unknown_event" },
  });
  const wrongChannel = encryptEventWire({
    dek: dekA,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charA,
      channel: "stream", // dream_checkpoint_recorded belongs on priority
      event_type: "dream_checkpoint_recorded",
      experience_id: crypto.randomUUID(),
      slot_key: null,
      base_revision: null,
      resolves_conflict_id: null,
      occurred_at: nowMs,
      source_device_id: "dev-a",
      dek_version: 1,
    },
    plaintextPayload: { type: "dream_checkpoint_recorded" },
  });

  const badRes = await handleSync(
    db,
    verifier,
    authCharA,
    {
      device_id: "dev-a",
      channel: "priority",
      since_cloud_seq: 0,
      pending_events: [badSlot, unknownType, wrongChannel],
    },
    nowMs,
  );
  assert.equal(badRes.acked.length, 0);
  assert.deepEqual(badRes.rejected_event_ids, [
    badSlot.event_id,
    unknownType.event_id,
    wrongChannel.event_id,
  ]);
  assert.equal(harness.listRawCloudEvents().length, 0);

  // Write one event for charA and one for charB -> remote_events for charA only returns charA!
  const evA = encryptEventWire({
    dek: dekA,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charA,
      channel: "priority",
      event_type: "memory_updated",
      experience_id: null,
      slot_key: "soul",
      base_revision: 0,
      resolves_conflict_id: null,
      occurred_at: nowMs,
      source_device_id: "dev-a",
      dek_version: 1,
    },
    plaintextPayload: { type: "memory_updated", content: "charA soul" },
  });
  const evB = encryptEventWire({
    dek: dekB,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charB,
      channel: "priority",
      event_type: "memory_updated",
      experience_id: null,
      slot_key: "soul",
      base_revision: 0,
      resolves_conflict_id: null,
      occurred_at: nowMs,
      source_device_id: "dev-a",
      dek_version: 1,
    },
    plaintextPayload: { type: "memory_updated", content: "charB soul" },
  });

  await handleSync(
    db,
    verifier,
    authCharB,
    { device_id: "dev-a", channel: "priority", since_cloud_seq: 0, pending_events: [evB] },
    nowMs,
  );
  const pullA = await handleSync(
    db,
    verifier,
    authCharA,
    { device_id: "dev-a", channel: "priority", since_cloud_seq: 0, pending_events: [evA] },
    nowMs,
  );
  assert.equal(pullA.acked.length, 1);
  assert.equal(pullA.remote_events.length, 1);
  assert.equal(pullA.remote_events[0]!.event.character_uuid, charA);
  assert.equal(pullA.remote_events[0]!.event.event_id, evA.event_id);
});

test("ledger: authenticated stream pull paginates encrypted experience events and enforces character scope", async () => {
  const nowMs = 1_765_200_000_000;
  const harness = new SqliteD1Harness();
  const worker = createWorkerHandler({ verifier, nowMs: () => nowMs });
  const env = makeEnv(harness);

  const owner = keygenUser();
  const charA = crypto.randomUUID();
  const charB = crypto.randomUUID();
  const expId = crypto.randomUUID();
  const dekA = crypto.randomBytes(32);

  const devA = keygenUser();
  const delA = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-a",
    deviceSigSkB64: devA.sk_b64,
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  const claimA = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charA,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-a"],
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  harness.seedCharacterAuth({ characterUuid: charA, ownerPk: owner.pk, claim: claimA });

  const msg1 = encryptEventWire({
    dek: dekA,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charA,
      channel: "stream",
      event_type: "input_recorded",
      experience_id: expId,
      slot_key: null,
      base_revision: null,
      resolves_conflict_id: null,
      occurred_at: nowMs,
      source_device_id: "dev-a",
      dek_version: 1,
    },
    plaintextPayload: { type: "input_recorded", content: "secret message 1" },
  });
  const msg2 = encryptEventWire({
    dek: dekA,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charA,
      channel: "stream",
      event_type: "input_recorded",
      experience_id: expId,
      slot_key: null,
      base_revision: null,
      resolves_conflict_id: null,
      occurred_at: nowMs + 1,
      source_device_id: "dev-a",
      dek_version: 1,
    },
    plaintextPayload: { type: "input_recorded", content: "secret message 2" },
  });

  const syncResp = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charA,
      deviceId: "dev-a",
      deviceSigSkB64: devA.sk_b64,
      delegation: delA,
      timestampMs: nowMs,
      body: {
        device_id: "dev-a",
        channel: "stream",
        since_cloud_seq: 0,
        pending_events: [msg1, msg2],
      },
    }),
    env,
  );
  assert.equal(syncResp.status, 200);

  // Page 1 (limit=1)
  const page1Resp = await worker.fetch(
    buildSignedCloudRequest({
      method: "GET",
      pathAndQuery: `/api/v1/characters/${charA}/experiences/${expId}/stream?limit=1&after_seq=0`,
      characterUuid: charA,
      deviceId: "dev-a",
      deviceSigSkB64: devA.sk_b64,
      delegation: delA,
      timestampMs: nowMs,
    }),
    env,
  );
  assert.equal(page1Resp.status, 200);
  const page1 = (await page1Resp.json()) as {
    experience_id: string;
    events: Array<{ cloud_seq: number; event: EncryptedEventWire }>;
    next_cursor: number;
    has_more: boolean;
  };
  assert.equal(page1.events.length, 1);
  assert.equal(page1.has_more, true);
  const dec1 = decryptEventWire({
    dek: dekA,
    header: page1.events[0]!.event,
    payloadEncB64: page1.events[0]!.event.payload_enc_b64,
  });
  assert.equal(dec1.content, "secret message 1");

  // Page 2 (after_seq=next_cursor)
  const page2Resp = await worker.fetch(
    buildSignedCloudRequest({
      method: "GET",
      pathAndQuery: `/api/v1/characters/${charA}/experiences/${expId}/stream?limit=1&after_seq=${page1.next_cursor}`,
      characterUuid: charA,
      deviceId: "dev-a",
      deviceSigSkB64: devA.sk_b64,
      delegation: delA,
      timestampMs: nowMs,
    }),
    env,
  );
  assert.equal(page2Resp.status, 200);
  const page2 = (await page2Resp.json()) as typeof page1;
  assert.equal(page2.events.length, 1);
  assert.equal(page2.has_more, false);
  const dec2 = decryptEventWire({
    dek: dekA,
    header: page2.events[0]!.event,
    payloadEncB64: page2.events[0]!.event.payload_enc_b64,
  });
  assert.equal(dec2.content, "secret message 2");

  // Path characterUuid mismatch against signed header characterUuid -> 403
  const crossPathResp = await worker.fetch(
    buildSignedCloudRequest({
      method: "GET",
      pathAndQuery: `/api/v1/characters/${charB}/experiences/${expId}/stream?limit=10&after_seq=0`,
      characterUuid: charA,
      deviceId: "dev-a",
      deviceSigSkB64: devA.sk_b64,
      delegation: delA,
      timestampMs: nowMs,
    }),
    env,
  );
  assert.equal(crossPathResp.status, 403);
});

test("ledger: job_changed locks atomically on (character_uuid, job:<uuid>) and requires experience_id", async () => {
  const harness = new SqliteD1Harness();
  const env = makeEnv(harness);
  const nowMs = 1_750_000_000_000;
  const worker = createWorkerHandler({ verifier, nowMs: () => nowMs });

  const owner = keygenUser();
  const devA = keygenUser();
  const charA = crypto.randomUUID();
  const jobId = crypto.randomUUID();
  const expId = crypto.randomUUID();
  const dekA = crypto.randomBytes(32);

  const delA = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-a",
    deviceSigSkB64: devA.sk_b64,
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  const claimA = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charA,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-a"],
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  harness.seedCharacterAuth({ characterUuid: charA, ownerPk: owner.pk, claim: claimA });

  const makeJobEv = (baseRevision: number, phase: string) =>
    encryptEventWire({
      dek: dekA,
      header: {
        event_id: crypto.randomUUID(),
        character_uuid: charA,
        channel: "priority",
        event_type: "job_changed",
        experience_id: expId,
        slot_key: `job:${jobId}`,
        base_revision: baseRevision,
        resolves_conflict_id: null,
        occurred_at: nowMs + baseRevision,
        source_device_id: "dev-a",
        dek_version: 1,
      },
      plaintextPayload: { type: "job_changed", base_revision: baseRevision, phase },
    });

  const first = makeJobEv(0, "ready");
  const stale = makeJobEv(0, "running");
  const next = makeJobEv(1, "done");

  const sync = async (pending: EncryptedEventWire[]) => {
    const resp = await worker.fetch(
      buildSignedCloudRequest({
        method: "POST",
        pathAndQuery: "/api/v1/sync",
        characterUuid: charA,
        deviceId: "dev-a",
        deviceSigSkB64: devA.sk_b64,
        delegation: delA,
        timestampMs: nowMs,
        body: {
          device_id: "dev-a",
          channel: "priority",
          since_cloud_seq: 0,
          pending_events: pending,
        },
      }),
      env,
    );
    assert.equal(resp.status, 200);
    return (await resp.json()) as {
      acked: Array<{ event_id: string; cloud_seq: number }>;
      rejected_event_ids: string[];
      conflicts?: unknown[];
    };
  };

  const r1 = await sync([first]);
  assert.equal(r1.acked.length, 1);
  assert.equal(r1.rejected_event_ids.length, 0);

  const r2 = await sync([stale]);
  assert.equal(r2.acked.length, 0);
  assert.deepEqual(r2.rejected_event_ids, [stale.event_id]);
  assert.equal(r2.conflicts?.length ?? 0, 0);

  const r3 = await sync([next]);
  assert.equal(r3.acked.length, 1);
  assert.equal(r3.rejected_event_ids.length, 0);
});

test("ledger: inbox_receipt commits append-only on priority channel", async () => {
  const harness = new SqliteD1Harness();
  const env = makeEnv(harness);
  const nowMs = 1_750_000_000_000;
  const worker = createWorkerHandler({ verifier, nowMs: () => nowMs });

  const owner = keygenUser();
  const devA = keygenUser();
  const charA = crypto.randomUUID();
  const msgId = crypto.randomUUID();
  const dekA = crypto.randomBytes(32);

  const delA = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-a",
    deviceSigSkB64: devA.sk_b64,
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  const claimA = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charA,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-a"],
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  harness.seedCharacterAuth({ characterUuid: charA, ownerPk: owner.pk, claim: claimA });

  const receipt = encryptEventWire({
    dek: dekA,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charA,
      channel: "priority",
      event_type: "inbox_receipt",
      experience_id: null,
      slot_key: null,
      base_revision: null,
      resolves_conflict_id: null,
      occurred_at: nowMs,
      source_device_id: "dev-a",
      dek_version: 1,
    },
    plaintextPayload: { type: "inbox_receipt", message_id: msgId, read: true },
  });

  const resp = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charA,
      deviceId: "dev-a",
      deviceSigSkB64: devA.sk_b64,
      delegation: delA,
      timestampMs: nowMs,
      body: {
        device_id: "dev-a",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [receipt],
      },
    }),
    env,
  );
  assert.equal(resp.status, 200);
  const body = (await resp.json()) as { acked: unknown[]; rejected_event_ids: string[] };
  assert.equal(body.acked.length, 1);
  assert.equal(body.rejected_event_ids.length, 0);
});

test("ledger: channel and phone events use priority while board is rejected", async () => {
  const nowMs = 1_765_200_000_000;
  const harness = new SqliteD1Harness();
  const db = harness.asD1();
  const owner = keygenUser();
  const charUuid = crypto.randomUUID();
  const dek = crypto.randomBytes(32);
  const claim = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charUuid,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-a"],
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  harness.seedCharacterAuth({ characterUuid: charUuid, ownerPk: owner.pk, claim });
  const auth = makeAuthCtx({
    characterUuid: charUuid,
    deviceId: "dev-a",
    ownerUserId: owner.user_id,
    ownerPkJson: JSON.stringify(owner.pk),
    syncDeviceIds: ["dev-a"],
  });
  const eventFor = (eventType: string) =>
    encryptEventWire({
      dek,
      header: {
        event_id: crypto.randomUUID(),
        character_uuid: charUuid,
        channel: "priority",
        event_type: eventType,
        experience_id: null,
        slot_key: null,
        base_revision: null,
        resolves_conflict_id: null,
        occurred_at: nowMs,
        source_device_id: "dev-a",
        dek_version: 1,
      },
      plaintextPayload: { type: eventType },
    });
  const channelEvent = eventFor("channel");
  const phoneEvent = eventFor("phone");
  const boardEvent = eventFor("board");

  const res = await handleSync(
    db,
    verifier,
    auth,
    {
      device_id: "dev-a",
      character_uuid: charUuid,
      channel: "priority",
      since_cloud_seq: 0,
      pending_events: [channelEvent, phoneEvent, boardEvent],
    },
    nowMs,
  );
  assert.deepEqual(
    res.acked.map((entry) => entry.event_id),
    [channelEvent.event_id, phoneEvent.event_id],
  );
  assert.deepEqual(res.rejected_event_ids, [boardEvent.event_id]);

  const rows = harness.listRawCloudEvents();
  assert.equal(
    rows.find((row) => row.event_id === channelEvent.event_id)?.channel,
    "priority",
  );
  assert.equal(
    rows.find((row) => row.event_id === phoneEvent.event_id)?.channel,
    "priority",
  );
  assert.equal(rows.find((row) => row.event_id === boardEvent.event_id), undefined);
});
