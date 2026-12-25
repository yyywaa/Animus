import assert from "node:assert/strict";
import crypto from "node:crypto";
import test from "node:test";

import { WasmPqcVerifier } from "../src/auth.ts";
import { createWorkerHandler } from "../src/index.ts";
import type { LeaseResponse, SyncResponse } from "../src/types.ts";
import {
  buildSignedCloudRequest,
  encryptEventWire,
  keygenUser,
  NativeBridgePqcVerifier,
  signClaim,
  signCloudRequest,
  signDelegation,
} from "./helpers/pqc_bridge.ts";
import { SqliteD1Harness } from "./helpers/sqlite_d1.ts";

const verifier = new NativeBridgePqcVerifier();

function makeEnv(harness: SqliteD1Harness, extra: Record<string, unknown> = {}) {
  return {
    DB: harness.asD1(),
    ...extra,
  } as unknown as Parameters<ReturnType<typeof createWorkerHandler>["fetch"]>[1];
}

test("auth: unauthenticated, SYNC_TOKEN-only, and non-whitelisted requests receive 403", async () => {
  let nowMs = 1_765_200_000_000;
  const harness = new SqliteD1Harness();
  const worker = createWorkerHandler({ verifier, nowMs: () => nowMs });
  const env = makeEnv(harness, { SYNC_TOKEN: "legacy-shared-secret" });

  const owner = keygenUser();
  const charUuid = crypto.randomUUID();
  const devAllowed = keygenUser();
  const devStranger = keygenUser();

  const allowedDelegation = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-mac",
    deviceSigSkB64: devAllowed.sk_b64,
    issuedAt: nowMs - 10_000,
    expiresAt: nowMs + 3_600_000,
  });
  const strangerDelegation = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-stranger",
    deviceSigSkB64: devStranger.sk_b64,
    issuedAt: nowMs - 10_000,
    expiresAt: nowMs + 3_600_000,
  });

  const claim = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charUuid,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-mac"],
    issuedAt: nowMs - 10_000,
    expiresAt: nowMs + 86_400_000,
  });
  harness.seedCharacterAuth({ characterUuid: charUuid, ownerPk: owner.pk, claim });

  // 1. Completely unauthenticated /sync & /lease -> 403
  const unauthSync = await worker.fetch(
    new Request("https://animus-cloud.test/api/v1/sync", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        device_id: "dev-mac",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [],
      }),
    }),
    env,
  );
  assert.equal(unauthSync.status, 403);

  const unauthLease = await worker.fetch(
    new Request("https://animus-cloud.test/api/v1/leases/acquire", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        lease_key: `dream:${charUuid}`,
        device_id: "dev-mac",
        ttl_ms: 30_000,
      }),
    }),
    env,
  );
  assert.equal(unauthLease.status, 403);

  // 2. Legacy Bearer SYNC_TOKEN without PQC device auth -> 403 (SYNC_TOKEN is gone)
  const legacyBearerSync = await worker.fetch(
    new Request("https://animus-cloud.test/api/v1/sync", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: "Bearer legacy-shared-secret",
      },
      body: JSON.stringify({
        device_id: "dev-mac",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [],
      }),
    }),
    env,
  );
  assert.equal(legacyBearerSync.status, 403);

  // 3. Valid owner delegation for non-whitelisted device calling /sync, /lease, and /stream -> 403
  const nonWhitelistedSync = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-stranger",
      deviceSigSkB64: devStranger.sk_b64,
      delegation: strangerDelegation,
      timestampMs: nowMs,
      body: {
        device_id: "dev-stranger",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [],
      },
    }),
    env,
  );
  assert.equal(nonWhitelistedSync.status, 403);

  const nonWhitelistedLease = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/leases/acquire",
      characterUuid: charUuid,
      deviceId: "dev-stranger",
      deviceSigSkB64: devStranger.sk_b64,
      delegation: strangerDelegation,
      timestampMs: nowMs,
      body: {
        lease_key: `dream:${charUuid}`,
        device_id: "dev-stranger",
        ttl_ms: 30_000,
      },
    }),
    env,
  );
  assert.equal(nonWhitelistedLease.status, 403);

  const nonWhitelistedStream = await worker.fetch(
    buildSignedCloudRequest({
      method: "GET",
      pathAndQuery: `/api/v1/characters/${charUuid}/experiences/${crypto.randomUUID()}/stream`,
      characterUuid: charUuid,
      deviceId: "dev-stranger",
      deviceSigSkB64: devStranger.sk_b64,
      delegation: strangerDelegation,
      timestampMs: nowMs,
    }),
    env,
  );
  assert.equal(nonWhitelistedStream.status, 403);

  // 4. Whitelisted device succeeds on /sync & /lease, and second call without delegation header uses D1 cache
  const okSync = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devAllowed.sk_b64,
      delegation: allowedDelegation,
      timestampMs: nowMs,
      body: {
        device_id: "dev-mac",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [],
      },
    }),
    env,
  );
  assert.equal(okSync.status, 200);

  const okLeaseCached = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/leases/acquire",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devAllowed.sk_b64,
      delegation: allowedDelegation,
      timestampMs: nowMs,
      includeDelegationHeader: false,
      body: {
        lease_key: `dream:${charUuid}`,
        device_id: "dev-mac",
        ttl_ms: 30_000,
      },
    }),
    env,
  );
  assert.equal(okLeaseCached.status, 200);
  const leaseBody = (await okLeaseCached.json()) as LeaseResponse;
  assert.equal(leaseBody.acquired, true);
  assert.equal(leaseBody.holder_device_id, "dev-mac");

  // 5. Cross-character lease hijack attempt from whitelisted dev-mac -> 403
  const otherCharUuid = crypto.randomUUID();
  const crossLease = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/leases/acquire",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devAllowed.sk_b64,
      delegation: allowedDelegation,
      timestampMs: nowMs,
      body: {
        lease_key: `dream:${otherCharUuid}`,
        device_id: "dev-mac",
        ttl_ms: 30_000,
      },
    }),
    env,
  );
  assert.equal(crossLease.status, 403);

  // 6. Tampered request body (with original signature) -> 403
  const signedReq = buildSignedCloudRequest({
    method: "POST",
    pathAndQuery: "/api/v1/sync",
    characterUuid: charUuid,
    deviceId: "dev-mac",
    deviceSigSkB64: devAllowed.sk_b64,
    delegation: allowedDelegation,
    timestampMs: nowMs,
    body: {
      device_id: "dev-mac",
      channel: "priority",
      since_cloud_seq: 0,
      pending_events: [],
    },
  });
  const tamperedReq = new Request(signedReq.url, {
    method: "POST",
    headers: signedReq.headers,
    body: JSON.stringify({
      device_id: "dev-mac",
      channel: "stream",
      since_cloud_seq: 0,
      pending_events: [],
    }),
  });
  const tamperedResp = await worker.fetch(tamperedReq, env);
  assert.equal(tamperedResp.status, 403);

  // 7. Expired timestamp window (both past and future) -> 403
  const expiredPast = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devAllowed.sk_b64,
      delegation: allowedDelegation,
      timestampMs: nowMs - 301_000,
      body: {
        device_id: "dev-mac",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [],
      },
    }),
    env,
  );
  assert.equal(expiredPast.status, 403);

  const expiredFuture = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devAllowed.sk_b64,
      delegation: allowedDelegation,
      timestampMs: nowMs + 301_000,
      body: {
        device_id: "dev-mac",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [],
      },
    }),
    env,
  );
  assert.equal(expiredFuture.status, 403);

  // 8. Expired DeviceDelegation (while CharacterAuthClaim is still valid) -> 403
  const shortDel = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-mac",
    deviceSigSkB64: devAllowed.sk_b64,
    issuedAt: nowMs - 10_000,
    expiresAt: nowMs + 5_000,
  });
  nowMs += 6_000;
  const expiredDelResp = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devAllowed.sk_b64,
      delegation: shortDel,
      timestampMs: nowMs,
      body: {
        device_id: "dev-mac",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [],
      },
    }),
    env,
  );
  assert.equal(expiredDelResp.status, 403);

  // 9. Expired CharacterAuthClaim rejects sync/lease -> 403
  nowMs += 86_500_000;
  const expiredClaimResp = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devAllowed.sk_b64,
      delegation: allowedDelegation,
      timestampMs: nowMs,
      body: {
        device_id: "dev-mac",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [],
      },
    }),
    env,
  );
  assert.equal(expiredClaimResp.status, 403);
});

test("auth: CharacterPolicyUpdated dynamically grants/revokes sync_device_ids and rotates active_dek_version", async () => {
  const nowMs = 1_765_200_000_000;
  const harness = new SqliteD1Harness();
  const worker = createWorkerHandler({ verifier, nowMs: () => nowMs });
  const env = makeEnv(harness);

  const owner = keygenUser();
  const charUuid = crypto.randomUUID();
  const dek1 = crypto.randomBytes(32);
  const dek2 = crypto.randomBytes(32);

  const devMac = keygenUser();
  const devVps = keygenUser();
  const delMac = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-mac",
    deviceSigSkB64: devMac.sk_b64,
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  const delVps = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-vps",
    deviceSigSkB64: devVps.sk_b64,
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });

  // Bootstrap brand-new character via CharacterPolicyUpdated (base_revision = 0)
  const claim1 = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charUuid,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-mac"],
    issuedAt: nowMs,
    expiresAt: nowMs + 86_400_000,
  });
  const ev1 = encryptEventWire({
    dek: dek1,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charUuid,
      channel: "priority",
      event_type: "character_policy_updated",
      experience_id: null,
      slot_key: null,
      base_revision: 0,
      resolves_conflict_id: null,
      occurred_at: nowMs,
      source_device_id: "dev-mac",
      dek_version: 1,
    },
    plaintextPayload: {
      type: "character_policy_updated",
      base_revision: 0,
      secret_policy_note: "plaintext must never leak to D1",
    },
    ownerSkB64: owner.sk_b64,
    authClaim: claim1,
    ownerPk: owner.pk,
  });

  const bootResp = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devMac.sk_b64,
      delegation: delMac,
      timestampMs: nowMs,
      body: {
        device_id: "dev-mac",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [ev1],
      },
    }),
    env,
  );
  assert.equal(bootResp.status, 200);
  const bootJson = (await bootResp.json()) as SyncResponse;
  assert.equal(bootJson.acked.length, 1);
  assert.equal(harness.getPolicyRevision(charUuid), 1);

  // dev-vps is not yet in sync_device_ids -> 403
  const vpsBefore = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-vps",
      deviceSigSkB64: devVps.sk_b64,
      delegation: delVps,
      timestampMs: nowMs,
      body: {
        device_id: "dev-vps",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [],
      },
    }),
    env,
  );
  assert.equal(vpsBefore.status, 403);

  // Policy update (base_revision = 1 -> 2): add dev-vps, remove dev-mac, rotate active_dek_version = 2
  const claim2 = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charUuid,
    policyRevision: 2,
    activeDekVersion: 2,
    syncDeviceIds: ["dev-vps"],
    issuedAt: nowMs + 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  const ev2 = encryptEventWire({
    dek: dek2,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charUuid,
      channel: "priority",
      event_type: "character_policy_updated",
      experience_id: null,
      slot_key: null,
      base_revision: 1,
      resolves_conflict_id: null,
      occurred_at: nowMs + 1_000,
      source_device_id: "dev-mac",
      dek_version: 2,
    },
    plaintextPayload: { type: "character_policy_updated", base_revision: 1 },
    ownerSkB64: owner.sk_b64,
    authClaim: claim2,
  });

  const updateResp = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devMac.sk_b64,
      delegation: delMac,
      timestampMs: nowMs + 1_000,
      body: {
        device_id: "dev-mac",
        channel: "priority",
        since_cloud_seq: 1,
        pending_events: [ev2],
      },
    }),
    env,
  );
  assert.equal(updateResp.status, 200);
  const updateJson = (await updateResp.json()) as SyncResponse;
  assert.equal(updateJson.acked.length, 1);
  assert.equal(harness.getPolicyRevision(charUuid), 2);
  const claimRow = harness.getAuthClaimRow(charUuid);
  assert.ok(claimRow);
  assert.deepEqual(claimRow.sync_device_ids, ["dev-vps"]);
  assert.equal(claimRow.active_dek_version, 2);

  // Now dev-vps is allowed (200), while revoked dev-mac is rejected (403)!
  const vpsAfter = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-vps",
      deviceSigSkB64: devVps.sk_b64,
      delegation: delVps,
      timestampMs: nowMs + 2_000,
      body: {
        device_id: "dev-vps",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [],
      },
    }),
    env,
  );
  assert.equal(vpsAfter.status, 200);

  const macAfterRevoke = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devMac.sk_b64,
      delegation: delMac,
      timestampMs: nowMs + 2_000,
      body: {
        device_id: "dev-mac",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [],
      },
    }),
    env,
  );
  assert.equal(macAfterRevoke.status, 403);
});

test("auth: repeated /sync and repeated /lease within window are idempotent", async () => {
  let nowMs = 1_765_200_000_000;
  const harness = new SqliteD1Harness();
  const worker = createWorkerHandler({ verifier, nowMs: () => nowMs });
  const env = makeEnv(harness);

  const owner = keygenUser();
  const charUuid = crypto.randomUUID();
  const dek = crypto.randomBytes(32);

  const devA = keygenUser();
  const devB = keygenUser();
  const delA = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-a",
    deviceSigSkB64: devA.sk_b64,
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  const delB = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-b",
    deviceSigSkB64: devB.sk_b64,
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  const claim = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charUuid,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-a", "dev-b"],
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  harness.seedCharacterAuth({ characterUuid: charUuid, ownerPk: owner.pk, claim });

  const ev = encryptEventWire({
    dek,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charUuid,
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
    plaintextPayload: { type: "memory_updated", content: "quiet precision" },
  });

  const syncReqParams = {
    method: "POST" as const,
    pathAndQuery: "/api/v1/sync",
    characterUuid: charUuid,
    deviceId: "dev-a",
    deviceSigSkB64: devA.sk_b64,
    delegation: delA,
    timestampMs: nowMs,
    body: {
      device_id: "dev-a",
      channel: "priority",
      since_cloud_seq: 0,
      pending_events: [ev],
    },
  };

  const sync1 = (await (await worker.fetch(buildSignedCloudRequest(syncReqParams), env)).json()) as SyncResponse;
  const sync2 = (await (await worker.fetch(buildSignedCloudRequest(syncReqParams), env)).json()) as SyncResponse;
  assert.equal(sync1.acked.length, 1);
  assert.deepEqual(sync2.acked, sync1.acked);
  assert.equal(harness.getMemoryRevision(charUuid, "soul"), 1);
  assert.equal(harness.listRawCloudEvents().length, 1);

  // Lease idempotency: repeated /lease from dev-a within window succeeds idempotently and never shortens expiry
  const leaseKey = `dream:${charUuid}`;
  const lease1 = (await (
    await worker.fetch(
      buildSignedCloudRequest({
        method: "POST",
        pathAndQuery: "/api/v1/leases/acquire",
        characterUuid: charUuid,
        deviceId: "dev-a",
        deviceSigSkB64: devA.sk_b64,
        delegation: delA,
        timestampMs: nowMs,
        body: { lease_key: leaseKey, device_id: "dev-a", ttl_ms: 30_000 },
      }),
      env,
    )
  ).json()) as LeaseResponse;
  assert.equal(lease1.acquired, true);
  assert.equal(lease1.expires_at, nowMs + 30_000);

  // Shorter replay from dev-a within window does not shrink expires_at
  const leaseReplay = (await (
    await worker.fetch(
      buildSignedCloudRequest({
        method: "POST",
        pathAndQuery: "/api/v1/leases/acquire",
        characterUuid: charUuid,
        deviceId: "dev-a",
        deviceSigSkB64: devA.sk_b64,
        delegation: delA,
        timestampMs: nowMs + 1_000,
        body: { lease_key: leaseKey, device_id: "dev-a", ttl_ms: 5_000 },
      }),
      env,
    )
  ).json()) as LeaseResponse;
  assert.equal(leaseReplay.acquired, true);
  assert.equal(leaseReplay.expires_at, nowMs + 30_000);

  // Competing device dev-b cannot acquire while lease is active
  const leaseBBlocked = (await (
    await worker.fetch(
      buildSignedCloudRequest({
        method: "POST",
        pathAndQuery: "/api/v1/leases/acquire",
        characterUuid: charUuid,
        deviceId: "dev-b",
        deviceSigSkB64: devB.sk_b64,
        delegation: delB,
        timestampMs: nowMs + 5_000,
        body: { lease_key: leaseKey, device_id: "dev-b", ttl_ms: 30_000 },
      }),
      env,
    )
  ).json()) as LeaseResponse;
  assert.equal(leaseBBlocked.acquired, false);
  assert.equal(leaseBBlocked.holder_device_id, "dev-a");

  // Advance clock past lease expiry -> dev-b takes over, and old replay from dev-a cannot steal it
  nowMs += 35_000;
  const leaseBAcquired = (await (
    await worker.fetch(
      buildSignedCloudRequest({
        method: "POST",
        pathAndQuery: "/api/v1/leases/acquire",
        characterUuid: charUuid,
        deviceId: "dev-b",
        deviceSigSkB64: devB.sk_b64,
        delegation: delB,
        timestampMs: nowMs,
        body: { lease_key: leaseKey, device_id: "dev-b", ttl_ms: 30_000 },
      }),
      env,
    )
  ).json()) as LeaseResponse;
  assert.equal(leaseBAcquired.acquired, true);
  assert.equal(leaseBAcquired.holder_device_id, "dev-b");

  const leaseAReplayBlocked = (await (
    await worker.fetch(
      buildSignedCloudRequest({
        method: "POST",
        pathAndQuery: "/api/v1/leases/acquire",
        characterUuid: charUuid,
        deviceId: "dev-a",
        deviceSigSkB64: devA.sk_b64,
        delegation: delA,
        timestampMs: nowMs,
        body: { lease_key: leaseKey, device_id: "dev-a", ttl_ms: 30_000 },
      }),
      env,
    )
  ).json()) as LeaseResponse;
  assert.equal(leaseAReplayBlocked.acquired, false);
  assert.equal(leaseAReplayBlocked.holder_device_id, "dev-b");
});

test("auth: WasmPqcVerifier linear-memory ABI marshalling passes UTF-8, bytes, BigInt i64, and deallocates cleanly", async () => {
  const watBytes = buildAbiProbeWasmModule();
  const wasmVerifier = await WasmPqcVerifier.fromModule(new WebAssembly.Module(watBytes));
  const digest = await wasmVerifier.blake3(new Uint8Array([1, 2, 3, 4]));
  assert.equal(digest.length, 32);
  assert.equal(digest[0], 4); // probe writes input length in byte 0
  const uid = await wasmVerifier.computeUserId('{"ed25519":"a"}');
  assert.equal(uid, "u1:" + "0".repeat(64));
  await assert.rejects(
    () => wasmVerifier.computeUserId("invalid-key-json"),
    /computeUserId failed \(code -4\)/,
  );
  await wasmVerifier.verifyCharacterAuthClaim("{}", "{}", 1_765_200_000_000);
  await wasmVerifier.verifyDeviceDelegation("{}", "{}", 1_765_200_000_000);
  await wasmVerifier.verifyHybridSignature("{}", new Uint8Array([1, 2]), "{}");
  await wasmVerifier.verifyPolicyEvent({
    headerJson: "{}",
    payloadEnc: new Uint8Array(40),
    authClaimJson: '{"version":2}',
    ownerPkJson: "{}",
    ownerEventSigJson: "{}",
    nowMs: 1_765_200_000_000,
  });
  await wasmVerifier.verifyCloudRequest({
    method: "POST",
    pathAndQuery: "/api/v1/sync",
    timestampMs: 1_765_200_000_000,
    characterUuid: crypto.randomUUID(),
    deviceId: "dev-1",
    body: new Uint8Array(0),
    delegationJson: '{"device_id":"dev-1"}',
    ownerPkJson: "{}",
    sigJson: "{}",
    nowMs: 1_765_200_000_000,
    maxSkewMs: 300_000,
  });
});

test("auth: losing concurrent bootstrap batch [bootstrap_policy, memory_updated] fails with 403 and writes/leaks zero events", async () => {
  const nowMs = 1_765_200_000_000;
  const harness = new SqliteD1Harness();
  const worker = createWorkerHandler({ verifier, nowMs: () => nowMs });
  const env = makeEnv(harness);

  const charUuid = crypto.randomUUID();
  const ownerA = keygenUser();
  const ownerB = keygenUser();
  const devB = keygenUser();
  const dekA = crypto.randomBytes(32);
  const dekB = crypto.randomBytes(32);

  const delB = signDelegation({
    userSkB64: ownerB.sk_b64,
    deviceId: "dev-b",
    deviceSigSkB64: devB.sk_b64,
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });

  const claimA = signClaim({
    ownerSkB64: ownerA.sk_b64,
    characterUuid: charUuid,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-a"],
    issuedAt: nowMs,
    expiresAt: nowMs + 86_400_000,
  });
  const claimB = signClaim({
    ownerSkB64: ownerB.sk_b64,
    characterUuid: charUuid,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-b"],
    issuedAt: nowMs,
    expiresAt: nowMs + 86_400_000,
  });

  const evAPolicy = encryptEventWire({
    dek: dekA,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charUuid,
      channel: "priority",
      event_type: "character_policy_updated",
      experience_id: null,
      slot_key: null,
      base_revision: 0,
      resolves_conflict_id: null,
      occurred_at: nowMs,
      source_device_id: "dev-a",
      dek_version: 1,
    },
    plaintextPayload: { type: "character_policy_updated", secret: "ownerA secret" },
    ownerSkB64: ownerA.sk_b64,
    authClaim: claimA,
    ownerPk: ownerA.pk,
  });

  const evBPolicy = encryptEventWire({
    dek: dekB,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charUuid,
      channel: "priority",
      event_type: "character_policy_updated",
      experience_id: null,
      slot_key: null,
      base_revision: 0,
      resolves_conflict_id: null,
      occurred_at: nowMs,
      source_device_id: "dev-b",
      dek_version: 1,
    },
    plaintextPayload: { type: "character_policy_updated", secret: "ownerB" },
    ownerSkB64: ownerB.sk_b64,
    authClaim: claimB,
    ownerPk: ownerB.pk,
  });
  const evBMem = encryptEventWire({
    dek: dekB,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charUuid,
      channel: "priority",
      event_type: "memory_updated",
      experience_id: null,
      slot_key: "soul",
      base_revision: 0,
      resolves_conflict_id: null,
      occurred_at: nowMs + 1,
      source_device_id: "dev-b",
      dek_version: 1,
    },
    plaintextPayload: { type: "memory_updated", content: "rogue injection" },
  });

  // Simulate Owner A committing bootstrap right after Owner B's initial owner lookup sees empty DB.
  harness.afterFirstMatchHook = {
    match: /FROM character_owners o/i,
    fn: () => {
      harness.seedCharacterAuth({
        characterUuid: charUuid,
        ownerPk: ownerA.pk,
        claim: claimA,
        policyRevision: 1,
      });
      harness.raw
        .prepare(
          `INSERT INTO cloud_events (
            event_id, character_uuid, channel, event_type, experience_id,
            slot_key, base_revision, resolves_conflict_id, occurred_at,
            source_device_id, dek_version, payload_enc
          ) VALUES (?1, ?2, 'priority', 'character_policy_updated', NULL, NULL, 0, NULL, ?3, 'dev-a', 1, ?4)`,
        )
        .run(
          evAPolicy.event_id,
          charUuid,
          nowMs,
          Buffer.from(evAPolicy.payload_enc_b64, "base64"),
        );
    },
  };

  const losingResp = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-b",
      deviceSigSkB64: devB.sk_b64,
      delegation: delB,
      timestampMs: nowMs,
      body: {
        device_id: "dev-b",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [evBPolicy, evBMem],
      },
    }),
    env,
  );
  assert.equal(losingResp.status, 403);

  // Zero Owner B events written, Owner A's event untouched, memory_revisions untouched.
  const events = harness.listRawCloudEvents();
  assert.equal(events.length, 1);
  assert.equal(events[0]!.event_id, evAPolicy.event_id);
  assert.equal(harness.getMemoryRevision(charUuid, "soul"), null);
  assert.equal(harness.getPolicyRevision(charUuid), 1);
  assert.equal(harness.getAuthClaimRow(charUuid)?.owner_user_id, ownerA.user_id);
});

test("auth: expired stored CharacterAuthClaim keeps /lease, /stream, normal /sync at 403 while owner-signed renewal restores access", async () => {
  let nowMs = 1_765_200_000_000;
  const harness = new SqliteD1Harness();
  const worker = createWorkerHandler({ verifier, nowMs: () => nowMs });
  const env = makeEnv(harness);

  const owner = keygenUser();
  const charUuid = crypto.randomUUID();
  const dek = crypto.randomBytes(32);
  const devMac = keygenUser();
  const delMac = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-mac",
    deviceSigSkB64: devMac.sk_b64,
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  const shortClaim = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charUuid,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-mac"],
    issuedAt: nowMs - 10_000,
    expiresAt: nowMs + 1_000,
  });
  harness.seedCharacterAuth({ characterUuid: charUuid, ownerPk: owner.pk, claim: shortClaim });

  // Advance past CharacterAuthClaim expiry (while DeviceDelegation remains valid).
  nowMs += 5_000;

  // Normal /sync, /lease, and /stream are all blocked with 403.
  const normalSyncAfterExpiry = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devMac.sk_b64,
      delegation: delMac,
      timestampMs: nowMs,
      body: {
        device_id: "dev-mac",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [],
      },
    }),
    env,
  );
  assert.equal(normalSyncAfterExpiry.status, 403);

  const leaseAfterExpiry = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/leases/acquire",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devMac.sk_b64,
      delegation: delMac,
      timestampMs: nowMs,
      body: { lease_key: `dream:${charUuid}`, device_id: "dev-mac", ttl_ms: 30_000 },
    }),
    env,
  );
  assert.equal(leaseAfterExpiry.status, 403);

  const streamAfterExpiry = await worker.fetch(
    buildSignedCloudRequest({
      method: "GET",
      pathAndQuery: `/api/v1/characters/${charUuid}/experiences/${crypto.randomUUID()}/stream`,
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devMac.sk_b64,
      delegation: delMac,
      timestampMs: nowMs,
    }),
    env,
  );
  assert.equal(streamAfterExpiry.status, 403);

  // Renewal with a STILL-EXPIRED claim or wrong base_revision must still get 403.
  const staleRenewal = encryptEventWire({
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
      occurred_at: nowMs,
      source_device_id: "dev-mac",
      dek_version: 1,
    },
    plaintextPayload: { type: "character_policy_updated" },
    ownerSkB64: owner.sk_b64,
    authClaim: signClaim({
      ownerSkB64: owner.sk_b64,
      characterUuid: charUuid,
      policyRevision: 2,
      activeDekVersion: 1,
      syncDeviceIds: ["dev-mac"],
      issuedAt: nowMs - 5_000,
      expiresAt: nowMs - 1,
    }),
  });
  const expiredRenewalResp = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devMac.sk_b64,
      delegation: delMac,
      timestampMs: nowMs,
      body: {
        device_id: "dev-mac",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [staleRenewal],
      },
    }),
    env,
  );
  assert.equal(expiredRenewalResp.status, 403);

  const freshClaim = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charUuid,
    policyRevision: 2,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-mac"],
    issuedAt: nowMs,
    expiresAt: nowMs + 86_400_000,
  });

  // Losing concurrent renewal race (another renewal commits first) must return 403 without writing memEv2
  const lostRenewEv = encryptEventWire({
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
      occurred_at: nowMs,
      source_device_id: "dev-mac",
      dek_version: 1,
    },
    plaintextPayload: { type: "character_policy_updated", base_revision: 1 },
    ownerSkB64: owner.sk_b64,
    authClaim: freshClaim,
  });
  const memBeforeRenew = encryptEventWire({
    dek,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charUuid,
      channel: "priority",
      event_type: "memory_updated",
      experience_id: null,
      slot_key: "soul",
      base_revision: 0,
      resolves_conflict_id: null,
      occurred_at: nowMs + 1,
      source_device_id: "dev-mac",
      dek_version: 1,
    },
    plaintextPayload: { type: "memory_updated", content: "must not commit on lost renewal" },
  });
  harness.afterFirstMatchHook = {
    match: /FROM character_owners o/i,
    fn: () => {
      harness.raw
        .prepare("UPDATE character_policy_revisions SET current_revision = 2 WHERE character_uuid = ?1")
        .run(charUuid);
    },
  };
  const lostRenewResp = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devMac.sk_b64,
      delegation: delMac,
      timestampMs: nowMs,
      body: {
        device_id: "dev-mac",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [lostRenewEv, memBeforeRenew],
      },
    }),
    env,
  );
  assert.equal(lostRenewResp.status, 403);
  assert.equal(harness.listRawCloudEvents().length, 0);
  assert.equal(harness.getMemoryRevision(charUuid, "soul"), null);

  // Restore DB policy_revision back to 1 so the genuine renewal can commit cleanly.
  harness.raw
    .prepare("UPDATE character_policy_revisions SET current_revision = 1 WHERE character_uuid = ?1")
    .run(charUuid);

  // Valid owner-signed renewal CharacterPolicyUpdated as pending_events[0] restores access.
  const renewalEv = encryptEventWire({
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
      occurred_at: nowMs,
      source_device_id: "dev-mac",
      dek_version: 1,
    },
    plaintextPayload: { type: "character_policy_updated", base_revision: 1 },
    ownerSkB64: owner.sk_b64,
    authClaim: freshClaim,
  });
  const memEv = encryptEventWire({
    dek,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: charUuid,
      channel: "priority",
      event_type: "memory_updated",
      experience_id: null,
      slot_key: "soul",
      base_revision: 0,
      resolves_conflict_id: null,
      occurred_at: nowMs + 1,
      source_device_id: "dev-mac",
      dek_version: 1,
    },
    plaintextPayload: { type: "memory_updated", content: "renewed memory" },
  });

  const renewResp = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devMac.sk_b64,
      delegation: delMac,
      timestampMs: nowMs,
      body: {
        device_id: "dev-mac",
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [renewalEv, memEv],
      },
    }),
    env,
  );
  assert.equal(renewResp.status, 200);
  const renewJson = (await renewResp.json()) as SyncResponse;
  assert.equal(renewJson.acked.length, 2);
  assert.equal(harness.getPolicyRevision(charUuid), 2);
  assert.equal(harness.getMemoryRevision(charUuid, "soul"), 1);

  // Subsequent normal /sync and /lease now succeed with 200.
  const leaseRestored = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/leases/acquire",
      characterUuid: charUuid,
      deviceId: "dev-mac",
      deviceSigSkB64: devMac.sk_b64,
      delegation: delMac,
      timestampMs: nowMs + 100,
      body: { lease_key: `dream:${charUuid}`, device_id: "dev-mac", ttl_ms: 30_000 },
    }),
    env,
  );
  assert.equal(leaseRestored.status, 200);
});

test("auth: malformed JSON bodies on /sync and /leases/acquire return 400 instead of 500", async () => {
  const nowMs = 1_765_200_000_000;
  const harness = new SqliteD1Harness();
  const worker = createWorkerHandler({ verifier, nowMs: () => nowMs });
  const env = makeEnv(harness);

  const owner = keygenUser();
  const charUuid = crypto.randomUUID();
  const devMac = keygenUser();
  const delMac = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-mac",
    deviceSigSkB64: devMac.sk_b64,
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  const claim = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: charUuid,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-mac"],
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  harness.seedCharacterAuth({ characterUuid: charUuid, ownerPk: owner.pk, claim });

  const sendRawSigned = async (pathAndQuery: string, rawBody: string) => {
    const bodyBytes = new TextEncoder().encode(rawBody);
    const sig = signCloudRequest({
      deviceSigSkB64: devMac.sk_b64,
      method: "POST",
      pathAndQuery,
      timestampMs: nowMs,
      characterUuid: charUuid,
      deviceId: "dev-mac",
      bodyBytes,
    });
    return worker.fetch(
      new Request(`https://animus-cloud.test${pathAndQuery}`, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          "x-animus-device-id": "dev-mac",
          "x-animus-character-uuid": charUuid,
          "x-animus-timestamp": String(nowMs),
          "x-animus-signature": JSON.stringify(sig),
          "x-animus-device-delegation": JSON.stringify(delMac),
        },
        body: rawBody,
      }),
      env,
    );
  };

  for (const badSyncBody of [
    "null",
    "[]",
    "{}",
    "{invalid",
    JSON.stringify({
      device_id: "dev-mac",
      channel: "priority",
      since_cloud_seq: 0,
      pending_events: "not-an-array",
    }),
    JSON.stringify({
      device_id: "dev-mac",
      channel: "priority",
      since_cloud_seq: 0,
      pending_events: [null],
    }),
  ]) {
    const resp = await sendRawSigned("/api/v1/sync", badSyncBody);
    assert.equal(resp.status, 400, `expected 400 for sync body: ${badSyncBody}`);
  }

  for (const badLeaseBody of [
    "null",
    "[]",
    "{}",
    "{invalid",
    JSON.stringify({ lease_key: 123, device_id: "dev-mac", ttl_ms: 1000 }),
  ]) {
    const resp = await sendRawSigned("/api/v1/leases/acquire", badLeaseBody);
    assert.equal(resp.status, 400, `expected 400 for lease body: ${badLeaseBody}`);
  }
});

function buildAbiProbeWasmModule(): Uint8Array {
  // Minimal hand-assembled valid WASM binary exporting:
  // memory, animus_alloc, animus_dealloc, animus_blake3, animus_compute_user_id,
  // animus_verify_character_auth_claim, animus_verify_device_delegation,
  // animus_verify_hybrid_signature, animus_verify_policy_event, animus_verify_cloud_request.
  const encU32 = (n: number): number[] => {
    const out: number[] = [];
    let v = n >>> 0;
    do {
      let b = v & 0x7f;
      v >>>= 7;
      if (v !== 0) b |= 0x80;
      out.push(b);
    } while (v !== 0);
    return out;
  };
  const encS32 = (n: number): number[] => {
    const out: number[] = [];
    let v = n | 0;
    let more = true;
    while (more) {
      const byte = v & 0x7f;
      v >>= 7;
      if ((v === 0 && (byte & 0x40) === 0) || (v === -1 && (byte & 0x40) !== 0)) {
        more = false;
        out.push(byte);
      } else {
        out.push(byte | 0x80);
      }
    }
    return out;
  };
  const encStr = (s: string): number[] => {
    const b = Array.from(new TextEncoder().encode(s));
    return [...encU32(b.length), ...b];
  };
  const section = (id: number, body: number[]): number[] => [id, ...encU32(body.length), ...body];

  // Types:
  // 0: (i32) -> i32  [alloc]
  // 1: (i32, i32) -> ()  [dealloc]
  // 2: (i32, i32, i32) -> i32  [blake3]
  // 3: (i32, i32, i32, i32) -> i32  [compute_user_id]
  // 4: (i32, i32, i32, i32, i64) -> i32  [verify_claim, verify_delegation]
  // 5: (i32, i32, i32, i32, i32, i32) -> i32  [verify_hybrid_sig]
  // 6: (i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, i64) -> i32  [verify_policy_event]
  // 7: (i32, i32, i32, i32, i32, i32, i32, i32, i32, i32) -> i32  [verify_cloud_request]
  const I32 = 0x7f;
  const I64 = 0x7e;
  const funcType = (params: number[], results: number[]) => [
    0x60,
    ...encU32(params.length),
    ...params,
    ...encU32(results.length),
    ...results,
  ];
  const types = [
    funcType([I32], [I32]),
    funcType([I32, I32], []),
    funcType([I32, I32, I32], [I32]),
    funcType([I32, I32, I32, I32], [I32]),
    funcType([I32, I32, I32, I32, I64], [I32]),
    funcType([I32, I32, I32, I32, I32, I32], [I32]),
    funcType([I32, I32, I32, I32, I32, I32, I32, I32, I32, I32, I64], [I32]),
    funcType([I32, I32, I32, I32, I32, I32, I32, I32, I32, I32], [I32]),
  ];
  const typeSec = section(1, [...encU32(types.length), ...types.flat()]);

  // Functions (9 funcs mapped to types):
  // 0: alloc -> type 0
  // 1: dealloc -> type 1
  // 2: blake3 -> type 2
  // 3: compute_user_id -> type 3
  // 4: verify_claim -> type 4
  // 5: verify_delegation -> type 4
  // 6: verify_hybrid_sig -> type 5
  // 7: verify_policy_event -> type 6
  // 8: verify_cloud_request -> type 7
  const funcTypes = [0, 1, 2, 3, 4, 4, 5, 6, 7];
  const funcSec = section(3, [...encU32(funcTypes.length), ...funcTypes]);

  // Memory: 1 page min (64 KiB)
  const memSec = section(5, [1, 0x00, 1]);

  // Global 0: mutable i32 bump pointer initialized at 1024
  const globalSec = section(6, [1, I32, 0x01, 0x41, ...encS32(1024), 0x0b]);

  // Exports
  const exports: Array<[string, number, number]> = [
    ["memory", 0x02, 0],
    ["animus_alloc", 0x00, 0],
    ["animus_dealloc", 0x00, 1],
    ["animus_blake3", 0x00, 2],
    ["animus_compute_user_id", 0x00, 3],
    ["animus_verify_character_auth_claim", 0x00, 4],
    ["animus_verify_device_delegation", 0x00, 5],
    ["animus_verify_hybrid_signature", 0x00, 6],
    ["animus_verify_policy_event", 0x00, 7],
    ["animus_verify_cloud_request", 0x00, 8],
  ];
  const exportSec = section(7, [
    ...encU32(exports.length),
    ...exports.flatMap(([name, kind, idx]) => [...encStr(name), kind, ...encU32(idx)]),
  ]);

  // Code bodies
  const body = (locals: Array<[number, number]>, instrs: number[]) => {
    const raw = [
      ...encU32(locals.length),
      ...locals.flatMap(([count, valType]) => [...encU32(count), valType]),
      ...instrs,
      0x0b,
    ];
    return [...encU32(raw.length), ...raw];
  };
  // alloc(len): old = global0; global0 = old + len; return old
  const bAlloc = body(
    [[1, I32]],
    [
      0x23, 0x00, // global.get 0
      0x21, 0x01, // local.set 1
      0x23, 0x00, // global.get 0
      0x20, 0x00, // local.get 0
      0x6a,       // i32.add
      0x24, 0x00, // global.set 0
      0x20, 0x01, // local.get 1
    ],
  );
  // dealloc(ptr, cap): no-op
  const bDealloc = body([], []);
  // blake3(data_ptr, data_len, out_ptr): out_ptr[0] = data_len; return 0
  const bBlake3 = body(
    [],
    [
      0x20, 0x02, // local.get 2 (out_ptr)
      0x20, 0x01, // local.get 1 (data_len)
      0x3a, 0x00, 0x00, // i32.store8
      0x41, 0x00, // i32.const 0
    ],
  );
  // compute_user_id(pk_ptr, pk_len, out_ptr, out_cap):
  // returns -4 if first byte != '{', otherwise writes "u1:" + 64 '0's and returns 67.
  const writeBytesAtOut = [
    0x20, 0x00,             // local.get 0 (pk_ptr)
    0x2d, 0x00, 0x00,       // i32.load8_u
    0x41, ...encS32(0x7b),  // i32.const '{'
    0x47,                   // i32.ne
    0x04, 0x40,             // if void
    0x41, ...encS32(-4),    // i32.const -4
    0x0f,                   // return
    0x0b,                   // end
    0x20, 0x02, 0x41, ...encS32(0x75), 0x3a, 0x00, 0x00, // 'u'
    0x20, 0x02, 0x41, ...encS32(0x31), 0x3a, 0x00, 0x01, // '1'
    0x20, 0x02, 0x41, ...encS32(0x3a), 0x3a, 0x00, 0x02, // ':'
  ];
  for (let i = 3; i < 67; i++) {
    writeBytesAtOut.push(0x20, 0x02, 0x41, ...encS32(0x30), 0x3a, 0x00, i);
  }
  writeBytesAtOut.push(0x41, ...encS32(67));
  const bComputeUid = body([], writeBytesAtOut);
  const bReturnZero = body([], [0x41, 0x00]);

  const bodies = [
    bAlloc,
    bDealloc,
    bBlake3,
    bComputeUid,
    bReturnZero,
    bReturnZero,
    bReturnZero,
    bReturnZero,
    bReturnZero,
  ];
  const codeSec = section(10, [...encU32(bodies.length), ...bodies.flat()]);

  return new Uint8Array([
    0x00, 0x61, 0x73, 0x6d, // magic
    0x01, 0x00, 0x00, 0x00, // version 1
    ...typeSec,
    ...funcSec,
    ...memSec,
    ...globalSec,
    ...exportSec,
    ...codeSec,
  ]);
}

test("auth: full_territory devices bootstrap channel streams while owner and tier mismatches are rejected", async () => {
  const nowMs = 1_765_200_000_000;
  const harness = new SqliteD1Harness();
  const worker = createWorkerHandler({ verifier, nowMs: () => nowMs });
  const env = makeEnv(harness);

  const owner = keygenUser();
  const devMac = keygenUser();
  const devVps = keygenUser();
  const devVps2 = keygenUser();
  const ownerChar = crypto.randomUUID();
  const claim = signClaim({
    ownerSkB64: owner.sk_b64,
    characterUuid: ownerChar,
    policyRevision: 1,
    activeDekVersion: 1,
    syncDeviceIds: ["dev-mac"],
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  // The owner already has a character, so D1 can verify delegations from this owner.
  harness.seedCharacterAuth({ characterUuid: ownerChar, ownerPk: owner.pk, claim });
  const delVps = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-vps",
    deviceSigSkB64: devVps.sk_b64,
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  const delVps2 = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-vps-2",
    deviceSigSkB64: devVps2.sk_b64,
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });

  const channelUuid = crypto.randomUUID();
  const dek = crypto.randomBytes(32);
  const channelEvent = encryptEventWire({
    dek,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: channelUuid,
      channel: "priority",
      event_type: "channel",
      experience_id: null,
      slot_key: null,
      base_revision: null,
      resolves_conflict_id: null,
      occurred_at: nowMs,
      source_device_id: "dev-vps",
      dek_version: 1,
    },
    plaintextPayload: { type: "channel", note: "plaintext must stay encrypted" },
  });

  const boot = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: channelUuid,
      deviceId: "dev-vps",
      deviceSigSkB64: devVps.sk_b64,
      delegation: delVps,
      timestampMs: nowMs,
      body: {
        device_id: "dev-vps",
        character_uuid: channelUuid,
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [channelEvent],
      },
    }),
    env,
  );
  assert.equal(boot.status, 200);
  const bootBody = (await boot.json()) as SyncResponse;
  assert.equal(bootBody.acked.length, 1);
  assert.equal(
    (
      harness.raw
        .prepare("SELECT owner_user_id FROM phone_channel_owners WHERE channel_uuid = ?1")
        .get(channelUuid) as { owner_user_id: string } | undefined
    )?.owner_user_id,
    owner.user_id,
  );

  // Empty pending_events is allowed to pull when the channel scope header is declared;
  // the cached full_territory delegation is reused without a per-device whitelist.
  const pullReq = buildSignedCloudRequest({
    method: "POST",
    pathAndQuery: "/api/v1/sync",
    characterUuid: channelUuid,
    deviceId: "dev-vps",
    deviceSigSkB64: devVps.sk_b64,
    delegation: delVps,
    timestampMs: nowMs,
    includeDelegationHeader: false,
    body: {
      device_id: "dev-vps",
      character_uuid: channelUuid,
      channel: "priority",
      since_cloud_seq: 0,
      pending_events: [],
    },
  });
  pullReq.headers.set("x-animus-ledger-scope", "channel");
  const pull = await worker.fetch(pullReq, env);
  assert.equal(pull.status, 200);
  const pullBody = (await pull.json()) as SyncResponse;
  assert.equal(pullBody.remote_events.length, 1);
  assert.equal(pullBody.remote_events[0]!.event.event_id, channelEvent.event_id);

  // A second full_territory device of the same owner is accepted without editing claims.
  const secondDevice = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: channelUuid,
      deviceId: "dev-vps-2",
      deviceSigSkB64: devVps2.sk_b64,
      delegation: delVps2,
      timestampMs: nowMs,
      body: {
        device_id: "dev-vps-2",
        character_uuid: channelUuid,
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [],
      },
    }),
    env,
  );
  assert.equal(secondDevice.status, 200);

  // Real desktop/VPS nodes stamp events with config.device_id (e.g. "node-..."),
  // which differs from the Iroh endpoint_id stored in delegation.device_id.
  // Phone/channel ledgers must accept events from any verified full_territory device.
  const crossIdEvent = encryptEventWire({
    dek,
    header: {
      event_id: crypto.randomUUID(),
      character_uuid: channelUuid,
      channel: "priority",
      event_type: "channel",
      experience_id: null,
      slot_key: null,
      base_revision: null,
      resolves_conflict_id: null,
      occurred_at: nowMs + 50,
      source_device_id: "node-01a24926-config-id",
      dek_version: 1,
    },
    plaintextPayload: { type: "channel", action: { kind: "message_posted" } },
  });
  const crossIdResp = await worker.fetch(
    buildSignedCloudRequest({
      method: "POST",
      pathAndQuery: "/api/v1/sync",
      characterUuid: channelUuid,
      deviceId: "dev-vps-2",
      deviceSigSkB64: devVps2.sk_b64,
      delegation: delVps2,
      timestampMs: nowMs,
      body: {
        device_id: "dev-vps-2",
        character_uuid: channelUuid,
        channel: "priority",
        since_cloud_seq: 0,
        pending_events: [crossIdEvent],
      },
    }),
    env,
  );
  assert.equal(crossIdResp.status, 200);
  const crossIdBody = (await crossIdResp.json()) as {
    acked: Array<{ event_id: string }>;
    rejected_event_ids: string[];
  };
  assert.equal(crossIdBody.acked.length, 1);
  assert.deepEqual(crossIdBody.rejected_event_ids, []);

  // A different owner's full_territory delegation is rejected.
  const otherOwner = keygenUser();
  const otherDev = keygenUser();
  const otherDelegation = signDelegation({
    userSkB64: otherOwner.sk_b64,
    deviceId: "dev-other",
    deviceSigSkB64: otherDev.sk_b64,
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  const otherOwnerReq = buildSignedCloudRequest({
    method: "POST",
    pathAndQuery: "/api/v1/sync",
    characterUuid: channelUuid,
    deviceId: "dev-other",
    deviceSigSkB64: otherDev.sk_b64,
    delegation: otherDelegation,
    timestampMs: nowMs,
    body: {
      device_id: "dev-other",
      character_uuid: channelUuid,
      channel: "priority",
      since_cloud_seq: 0,
      pending_events: [],
    },
  });
  otherOwnerReq.headers.set("x-animus-ledger-scope", "channel");
  const otherOwnerResp = await worker.fetch(otherOwnerReq, env);
  assert.equal(otherOwnerResp.status, 403);
  assert.equal(
    ((await otherOwnerResp.json()) as { error: string }).error,
    "channel_scope_forbidden",
  );

  // A standard_device delegation of the owning user is rejected for channel scopes.
  const standardDev = keygenUser();
  const standardDelegation = signDelegation({
    userSkB64: owner.sk_b64,
    deviceId: "dev-standard",
    deviceSigSkB64: standardDev.sk_b64,
    tier: "standard_device",
    issuedAt: nowMs - 1_000,
    expiresAt: nowMs + 86_400_000,
  });
  const standardReq = buildSignedCloudRequest({
    method: "POST",
    pathAndQuery: "/api/v1/sync",
    characterUuid: channelUuid,
    deviceId: "dev-standard",
    deviceSigSkB64: standardDev.sk_b64,
    delegation: standardDelegation,
    timestampMs: nowMs,
    body: {
      device_id: "dev-standard",
      character_uuid: channelUuid,
      channel: "priority",
      since_cloud_seq: 0,
      pending_events: [],
    },
  });
  standardReq.headers.set("x-animus-ledger-scope", "channel");
  const standardResp = await worker.fetch(standardReq, env);
  assert.equal(standardResp.status, 403);
  assert.equal(
    ((await standardResp.json()) as { error: string }).error,
    "channel_scope_forbidden",
  );
});
