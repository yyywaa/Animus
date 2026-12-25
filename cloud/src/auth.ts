import type {
  AuthContext,
  CharacterAuthClaim,
  DeviceDelegation,
  EventHeader,
  SyncRequest,
} from "./types.ts";

export const HEADER_DEVICE_ID = "x-animus-device-id";
export const HEADER_CHARACTER_UUID = "x-animus-character-uuid";
export const HEADER_TIMESTAMP = "x-animus-timestamp";
export const HEADER_SIGNATURE = "x-animus-signature";
export const HEADER_DEVICE_DELEGATION = "x-animus-device-delegation";
export const HEADER_LEDGER_SCOPE = "x-animus-ledger-scope";

export const DEFAULT_AUTH_WINDOW_MS = 300_000;

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const USER_ID_RE = /^u1:[0-9a-f]{64}$/;

export function isUuid(value: unknown): value is string {
  return typeof value === "string" && UUID_RE.test(value);
}

export function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function validateSyncRequestBody(raw: unknown): string | null {
  if (!isPlainObject(raw)) {
    return "body must be a JSON object";
  }
  if (typeof raw.device_id !== "string" || raw.device_id.trim().length === 0) {
    return "invalid device_id";
  }
  if (raw.character_uuid !== undefined && typeof raw.character_uuid !== "string") {
    return "invalid character_uuid";
  }
  if (raw.channel !== "priority" && raw.channel !== "stream") {
    return "invalid channel";
  }
  if (
    typeof raw.since_cloud_seq !== "number" ||
    !Number.isSafeInteger(raw.since_cloud_seq) ||
    raw.since_cloud_seq < 0
  ) {
    return "invalid since_cloud_seq";
  }
  if (raw.limit !== undefined && (typeof raw.limit !== "number" || !Number.isFinite(raw.limit))) {
    return "invalid limit";
  }
  if (!Array.isArray(raw.pending_events)) {
    return "pending_events must be an array";
  }
  if (!raw.pending_events.every(isPlainObject)) {
    return "pending_events entries must be objects";
  }
  return null;
}

export function validateLeaseRequestBody(raw: unknown): string | null {
  if (!isPlainObject(raw)) {
    return "body must be a JSON object";
  }
  if (typeof raw.lease_key !== "string" || raw.lease_key.trim().length === 0) {
    return "invalid lease_key";
  }
  if (typeof raw.device_id !== "string" || raw.device_id.trim().length === 0) {
    return "invalid device_id";
  }
  if (typeof raw.ttl_ms !== "number" || !Number.isFinite(raw.ttl_ms)) {
    return "invalid ttl_ms";
  }
  if (raw.character_uuid !== undefined && typeof raw.character_uuid !== "string") {
    return "invalid character_uuid";
  }
  return null;
}

export function base64ToBytes(b64: string): Uint8Array {
  if (typeof b64 !== "string" || b64.length === 0) {
    throw new Error("empty base64 string");
  }
  const binary = atob(b64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

export function bytesToBase64(bytes: Uint8Array): string {
  const chunkSize = 8192;
  let binary = "";
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const chunk = bytes.subarray(i, i + chunkSize);
    binary += String.fromCharCode(...chunk);
  }
  return btoa(binary);
}

export function extractEventHeader(ev: EventHeader): EventHeader {
  return {
    event_id: ev.event_id,
    character_uuid: ev.character_uuid,
    channel: ev.channel,
    event_type: ev.event_type,
    experience_id: ev.experience_id ?? null,
    slot_key: ev.slot_key ?? null,
    base_revision: ev.base_revision ?? null,
    resolves_conflict_id: ev.resolves_conflict_id ?? null,
    occurred_at: ev.occurred_at,
    source_device_id: ev.source_device_id,
    dek_version: ev.dek_version,
  };
}

export interface PolicyEventVerifyParams {
  headerJson: string;
  payloadEnc: Uint8Array;
  authClaimJson: string;
  ownerPkJson: string;
  ownerEventSigJson: string;
  nowMs: number;
}

export interface CloudRequestVerifyParams {
  method: string;
  pathAndQuery: string;
  timestampMs: number;
  characterUuid: string;
  deviceId: string;
  body: Uint8Array;
  delegationJson: string;
  ownerPkJson: string;
  sigJson: string;
  nowMs: number;
  maxSkewMs: number;
}

export interface PqcVerifier {
  verifyCharacterAuthClaim(claimJson: string, ownerPkJson: string, nowMs: number): Promise<void>;
  verifyDeviceDelegation(delegationJson: string, userPkJson: string, nowMs: number): Promise<void>;
  verifyHybridSignature(pkJson: string, message: Uint8Array, sigJson: string): Promise<void>;
  computeUserId(pkJson: string): Promise<string>;
  blake3(data: Uint8Array): Promise<Uint8Array>;
  verifyPolicyEvent(params: PolicyEventVerifyParams): Promise<CharacterAuthClaim>;
  verifyCloudRequest(params: CloudRequestVerifyParams): Promise<DeviceDelegation>;
}

interface AnimusWasmExports {
  memory: WebAssembly.Memory;
  animus_alloc(len: number): number;
  animus_dealloc(ptr: number, cap: number): void;
  animus_verify_character_auth_claim(
    claimPtr: number,
    claimLen: number,
    pkPtr: number,
    pkLen: number,
    nowMs: bigint,
  ): number;
  animus_verify_device_delegation(
    delPtr: number,
    delLen: number,
    pkPtr: number,
    pkLen: number,
    nowMs: bigint,
  ): number;
  animus_verify_hybrid_signature(
    pkPtr: number,
    pkLen: number,
    msgPtr: number,
    msgLen: number,
    sigPtr: number,
    sigLen: number,
  ): number;
  animus_compute_user_id(
    pkPtr: number,
    pkLen: number,
    outPtr: number,
    outCap: number,
  ): number;
  animus_blake3(dataPtr: number, dataLen: number, outPtr: number): number;
  animus_verify_policy_event(
    headerPtr: number,
    headerLen: number,
    encPtr: number,
    encLen: number,
    claimPtr: number,
    claimLen: number,
    pkPtr: number,
    pkLen: number,
    sigPtr: number,
    sigLen: number,
    nowMs: bigint,
  ): number;
  animus_verify_cloud_request(
    metaPtr: number,
    metaLen: number,
    bodyPtr: number,
    bodyLen: number,
    delPtr: number,
    delLen: number,
    ownerPkPtr: number,
    ownerPkLen: number,
    sigPtr: number,
    sigLen: number,
  ): number;
}

const TEXT_ENCODER = new TextEncoder();
const TEXT_DECODER = new TextDecoder();

/**
 * Production PQC verifier backed by the compiled `animus-crypto-wasm` `cdylib`.
 * Calls the Rust C-ABI exports (`animus_alloc`, `animus_dealloc`, and hybrid verifiers)
 * over shared WebAssembly linear memory.
 */
export class WasmPqcVerifier implements PqcVerifier {
  readonly #exports: AnimusWasmExports;

  private constructor(exports: AnimusWasmExports) {
    this.#exports = exports;
  }

  static fromInstance(instance: WebAssembly.Instance): WasmPqcVerifier {
    const raw = instance.exports as Record<string, unknown>;
    const required = [
      "memory",
      "animus_alloc",
      "animus_dealloc",
      "animus_verify_character_auth_claim",
      "animus_verify_device_delegation",
      "animus_verify_hybrid_signature",
      "animus_compute_user_id",
      "animus_blake3",
      "animus_verify_policy_event",
      "animus_verify_cloud_request",
    ];
    for (const key of required) {
      if (!(key in raw)) {
        throw new Error(`Missing required animus-crypto WASM export: ${key}`);
      }
    }
    return new WasmPqcVerifier(raw as unknown as AnimusWasmExports);
  }

  static async fromModule(wasmModule: WebAssembly.Module): Promise<WasmPqcVerifier> {
    const instance = await WebAssembly.instantiate(wasmModule, {});
    return WasmPqcVerifier.fromInstance(instance);
  }

  #withBuffers<T>(
    inputs: Uint8Array[],
    outputCaps: number[],
    fn: (inPtrs: Array<{ ptr: number; len: number }>, outPtrs: Array<{ ptr: number; cap: number }>) => T,
  ): T {
    const allocations: Array<{ ptr: number; cap: number }> = [];
    try {
      const inPtrs = inputs.map((bytes) => {
        const cap = Math.max(bytes.length, 1);
        const ptr = this.#exports.animus_alloc(cap);
        if (ptr === 0) {
          throw new Error("animus_alloc returned null pointer");
        }
        allocations.push({ ptr, cap });
        if (bytes.length > 0) {
          new Uint8Array(this.#exports.memory.buffer, ptr, bytes.length).set(bytes);
        }
        return { ptr, len: bytes.length };
      });

      const outPtrs = outputCaps.map((capRaw) => {
        const cap = Math.max(capRaw, 1);
        const ptr = this.#exports.animus_alloc(cap);
        if (ptr === 0) {
          throw new Error("animus_alloc returned null pointer");
        }
        allocations.push({ ptr, cap });
        return { ptr, cap };
      });

      return fn(inPtrs, outPtrs);
    } finally {
      for (const alloc of allocations) {
        this.#exports.animus_dealloc(alloc.ptr, alloc.cap);
      }
    }
  }

  #assertCodeZero(code: number, label: string): void {
    if (code === 0) return;
    if (code === 2) throw new Error(`${label}: expired`);
    if (code === 3) throw new Error(`${label}: hybrid signature verification failed`);
    throw new Error(`${label}: verification failed (code ${code})`);
  }

  async verifyCharacterAuthClaim(
    claimJson: string,
    ownerPkJson: string,
    nowMs: number,
  ): Promise<void> {
    const code = this.#withBuffers(
      [TEXT_ENCODER.encode(claimJson), TEXT_ENCODER.encode(ownerPkJson)],
      [],
      ([c, p]) =>
        this.#exports.animus_verify_character_auth_claim(
          c!.ptr,
          c!.len,
          p!.ptr,
          p!.len,
          BigInt(Math.trunc(nowMs)),
        ),
    );
    this.#assertCodeZero(code, "CharacterAuthClaim");
  }

  async verifyDeviceDelegation(
    delegationJson: string,
    userPkJson: string,
    nowMs: number,
  ): Promise<void> {
    const code = this.#withBuffers(
      [TEXT_ENCODER.encode(delegationJson), TEXT_ENCODER.encode(userPkJson)],
      [],
      ([d, p]) =>
        this.#exports.animus_verify_device_delegation(
          d!.ptr,
          d!.len,
          p!.ptr,
          p!.len,
          BigInt(Math.trunc(nowMs)),
        ),
    );
    this.#assertCodeZero(code, "DeviceDelegation");
  }

  async verifyHybridSignature(
    pkJson: string,
    message: Uint8Array,
    sigJson: string,
  ): Promise<void> {
    const code = this.#withBuffers(
      [TEXT_ENCODER.encode(pkJson), message, TEXT_ENCODER.encode(sigJson)],
      [],
      ([p, m, s]) =>
        this.#exports.animus_verify_hybrid_signature(
          p!.ptr,
          p!.len,
          m!.ptr,
          m!.len,
          s!.ptr,
          s!.len,
        ),
    );
    this.#assertCodeZero(code, "HybridSignature");
  }

  async computeUserId(pkJson: string): Promise<string> {
    return this.#withBuffers([TEXT_ENCODER.encode(pkJson)], [128], ([p], [out]) => {
      const written = this.#exports.animus_compute_user_id(p!.ptr, p!.len, out!.ptr, out!.cap);
      if (written <= 0 || written > out!.cap) {
        throw new Error(`computeUserId failed (code ${written})`);
      }
      const slice = new Uint8Array(this.#exports.memory.buffer, out!.ptr, written);
      const uid = TEXT_DECODER.decode(slice);
      if (!USER_ID_RE.test(uid)) {
        throw new Error(`computeUserId returned malformed user_id (len ${uid.length})`);
      }
      return uid;
    });
  }

  async blake3(data: Uint8Array): Promise<Uint8Array> {
    return this.#withBuffers([data], [32], ([d], [out]) => {
      const code = this.#exports.animus_blake3(d!.ptr, d!.len, out!.ptr);
      this.#assertCodeZero(code, "blake3");
      return new Uint8Array(
        new Uint8Array(this.#exports.memory.buffer, out!.ptr, 32),
      );
    });
  }

  async verifyPolicyEvent(params: PolicyEventVerifyParams): Promise<CharacterAuthClaim> {
    const code = this.#withBuffers(
      [
        TEXT_ENCODER.encode(params.headerJson),
        params.payloadEnc,
        TEXT_ENCODER.encode(params.authClaimJson),
        TEXT_ENCODER.encode(params.ownerPkJson),
        TEXT_ENCODER.encode(params.ownerEventSigJson),
      ],
      [],
      ([h, e, c, p, s]) =>
        this.#exports.animus_verify_policy_event(
          h!.ptr,
          h!.len,
          e!.ptr,
          e!.len,
          c!.ptr,
          c!.len,
          p!.ptr,
          p!.len,
          s!.ptr,
          s!.len,
          BigInt(Math.trunc(params.nowMs)),
        ),
    );
    this.#assertCodeZero(code, "CharacterPolicyUpdated");
    return JSON.parse(params.authClaimJson) as CharacterAuthClaim;
  }

  async verifyCloudRequest(params: CloudRequestVerifyParams): Promise<DeviceDelegation> {
    const metaJson = JSON.stringify({
      method: params.method,
      path_and_query: params.pathAndQuery,
      timestamp_ms: params.timestampMs,
      character_uuid: params.characterUuid,
      device_id: params.deviceId,
      now_ms: params.nowMs,
      max_skew_ms: params.maxSkewMs,
    });
    const code = this.#withBuffers(
      [
        TEXT_ENCODER.encode(metaJson),
        params.body,
        TEXT_ENCODER.encode(params.delegationJson),
        TEXT_ENCODER.encode(params.ownerPkJson),
        TEXT_ENCODER.encode(params.sigJson),
      ],
      [],
      ([m, b, d, p, s]) =>
        this.#exports.animus_verify_cloud_request(
          m!.ptr,
          m!.len,
          b!.ptr,
          b!.len,
          d!.ptr,
          d!.len,
          p!.ptr,
          p!.len,
          s!.ptr,
          s!.len,
        ),
    );
    this.#assertCodeZero(code, "CloudRequestAuth");
    return JSON.parse(params.delegationJson) as DeviceDelegation;
  }
}

let cachedProductionVerifier: Promise<PqcVerifier> | null = null;

export async function getDefaultProductionVerifier(
  wasmModule?: WebAssembly.Module,
): Promise<PqcVerifier> {
  if (wasmModule) {
    return WasmPqcVerifier.fromModule(wasmModule);
  }
  if (!cachedProductionVerifier) {
    cachedProductionVerifier = (async () => {
      const mod = await import("./wasm/animus_crypto_wasm.wasm");
      return WasmPqcVerifier.fromModule(mod.default);
    })().catch((err) => {
      cachedProductionVerifier = null;
      throw new Error(
        `Failed to load animus-crypto WASM verifier. Build it via scripts/build_cloud_wasm.sh: ${
          err instanceof Error ? err.message : String(err)
        }`,
      );
    });
  }
  return cachedProductionVerifier;
}

function decodeHeaderJson(raw: string | null): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith("{")) {
    return trimmed;
  }
  try {
    return TEXT_DECODER.decode(base64ToBytes(trimmed));
  } catch {
    return null;
  }
}

export type AuthFailure = {
  ok: false;
  status: 403;
  error: string;
};

export type AuthSuccess = {
  ok: true;
  auth: AuthContext;
};

export type AuthOutcome = AuthSuccess | AuthFailure;

function forbid(error: string): AuthFailure {
  return { ok: false, status: 403, error };
}

async function resolveAndVerifyRequestDelegation(
  db: D1Database,
  verifier: PqcVerifier,
  params: {
    ownerUserId: string;
    ownerPkJson: string;
    deviceId: string;
    headerDelegationJson: string | null;
    method: string;
    pathAndQuery: string;
    timestampMs: number;
    characterUuid: string;
    body: Uint8Array;
    sigJson: string;
    nowMs: number;
    maxSkewMs: number;
  },
): Promise<{ ok: true; delegation: DeviceDelegation } | AuthFailure> {
  let delegationJson = params.headerDelegationJson;
  if (!delegationJson) {
    const cached = await db
      .prepare(
        `SELECT delegation_json
         FROM device_delegations
         WHERE user_id = ?1 AND device_id = ?2`,
      )
      .bind(params.ownerUserId, params.deviceId)
      .first<{ delegation_json: string }>();
    delegationJson = cached?.delegation_json ?? null;
  }

  if (!delegationJson) {
    return forbid("missing_device_delegation");
  }

  let verifiedDelegation: DeviceDelegation;
  try {
    verifiedDelegation = await verifier.verifyCloudRequest({
      method: params.method,
      pathAndQuery: params.pathAndQuery,
      timestampMs: params.timestampMs,
      characterUuid: params.characterUuid,
      deviceId: params.deviceId,
      body: params.body,
      delegationJson,
      ownerPkJson: params.ownerPkJson,
      sigJson: params.sigJson,
      nowMs: params.nowMs,
      maxSkewMs: params.maxSkewMs,
    });
  } catch {
    return forbid("invalid_device_signature_or_delegation");
  }

  if (params.headerDelegationJson) {
    await cacheVerifiedDelegation(
      db,
      verifiedDelegation,
      params.headerDelegationJson,
      params.nowMs,
    );
  }
  return { ok: true, delegation: verifiedDelegation };
}

function parseDelegationHeader(delegationJson: string | null): {
  userId?: string;
  tier?: string;
} {
  if (!delegationJson) return {};
  try {
    const parsed: unknown = JSON.parse(delegationJson);
    if (!isPlainObject(parsed)) return {};
    return {
      userId: typeof parsed.user_id === "string" ? parsed.user_id.trim() : undefined,
      tier: typeof parsed.tier === "string" ? parsed.tier : undefined,
    };
  } catch {
    return {};
  }
}

async function ownerPublicKeyForUserId(
  db: D1Database,
  ownerUserId: string,
): Promise<string | null> {
  const row = await db
    .prepare(
      `SELECT owner_public_key_json
       FROM character_owners
       WHERE owner_user_id = ?1
       LIMIT 1`,
    )
    .bind(ownerUserId)
    .first<{ owner_public_key_json: string }>();
  return row?.owner_public_key_json ?? null;
}

function isChannelOrPhoneOnlySync(request: Request, bodyBytes: Uint8Array): boolean {
  let parsed: unknown;
  try {
    parsed = JSON.parse(TEXT_DECODER.decode(bodyBytes));
  } catch {
    return false;
  }
  if (validateSyncRequestBody(parsed) !== null) return false;
  const syncReq = parsed as SyncRequest;
  if (syncReq.pending_events.length > 0) {
    return syncReq.pending_events.every(
      (event) => event.event_type === "channel" || event.event_type === "phone",
    );
  }
  const declared = request.headers.get(HEADER_LEDGER_SCOPE)?.trim().toLowerCase();
  return declared === "channel" || declared === "phone";
}

async function verifyFullTerritoryDelegation(
  db: D1Database,
  verifier: PqcVerifier,
  params: {
    ownerUserId: string;
    ownerPkJson: string;
    deviceId: string;
    headerDelegationJson: string | null;
    method: string;
    pathAndQuery: string;
    timestampMs: number;
    characterUuid: string;
    body: Uint8Array;
    sigJson: string;
    nowMs: number;
    maxSkewMs: number;
  },
): Promise<{ ok: true; delegation: DeviceDelegation } | AuthFailure> {
  const parsed = parseDelegationHeader(params.headerDelegationJson);
  if (parsed.userId && parsed.userId !== params.ownerUserId) {
    return forbid("channel_scope_forbidden");
  }
  if (parsed.tier && parsed.tier !== "full_territory") {
    return forbid("channel_scope_forbidden");
  }
  const reqAuth = await resolveAndVerifyRequestDelegation(db, verifier, {
    ownerUserId: params.ownerUserId,
    ownerPkJson: params.ownerPkJson,
    deviceId: params.deviceId,
    headerDelegationJson: params.headerDelegationJson,
    method: params.method,
    pathAndQuery: params.pathAndQuery,
    timestampMs: params.timestampMs,
    characterUuid: params.characterUuid,
    body: params.body,
    sigJson: params.sigJson,
    nowMs: params.nowMs,
    maxSkewMs: params.maxSkewMs,
  });
  if (!reqAuth.ok) return reqAuth;
  if (
    reqAuth.delegation.user_id !== params.ownerUserId ||
    reqAuth.delegation.tier !== "full_territory" ||
    reqAuth.delegation.device_id !== params.deviceId
  ) {
    return forbid("channel_scope_forbidden");
  }
  return reqAuth;
}

async function verifyOwnerPolicyHeadSync(
  verifier: PqcVerifier,
  params: {
    bodyBytes: Uint8Array;
    characterUuid: string;
    deviceId: string;
    expectedBaseRevision: number;
    ownerUserId: string | null;
    ownerPkJson: string | null;
    nowMs: number;
  },
): Promise<
  | {
      ok: true;
      ownerUserId: string;
      ownerPkJson: string;
      syncDeviceIds: string[];
      activeDekVersion: number;
    }
  | AuthFailure
> {
  let parsed: unknown;
  try {
    parsed = JSON.parse(TEXT_DECODER.decode(params.bodyBytes));
  } catch {
    return forbid("invalid_policy_head_payload");
  }

  if (validateSyncRequestBody(parsed) !== null) {
    return forbid("invalid_policy_head_request");
  }
  const syncReq = parsed as SyncRequest;

  if (
    syncReq.device_id !== params.deviceId ||
    (syncReq.character_uuid && syncReq.character_uuid.toLowerCase() !== params.characterUuid) ||
    syncReq.pending_events.length === 0
  ) {
    return forbid("missing_required_policy_head_event");
  }

  const first = syncReq.pending_events[0];
  if (
    !first ||
    first.event_type !== "character_policy_updated" ||
    first.channel !== "priority" ||
    typeof first.source_device_id !== "string" ||
    first.source_device_id.trim().length === 0 ||
    !isUuid(first.character_uuid) ||
    first.character_uuid.toLowerCase() !== params.characterUuid ||
    first.base_revision !== params.expectedBaseRevision ||
    !isPlainObject(first.auth_claim) ||
    !isPlainObject(first.owner_policy_signature)
  ) {
    return forbid("invalid_required_policy_head_event");
  }

  const batchIncludesDevice = syncReq.pending_events.some(
    (ev) =>
      ev.event_type === "character_policy_updated" &&
      ev.channel === "priority" &&
      isUuid(ev.character_uuid) &&
      ev.character_uuid.toLowerCase() === params.characterUuid &&
      isPlainObject(ev.auth_claim) &&
      Array.isArray(ev.auth_claim.sync_device_ids) &&
      ev.auth_claim.sync_device_ids.includes(params.deviceId),
  );

  if (
    !isUuid(first.auth_claim.character_uuid) ||
    first.auth_claim.character_uuid.toLowerCase() !== params.characterUuid ||
    first.auth_claim.policy_revision !== params.expectedBaseRevision + 1 ||
    !Array.isArray(first.auth_claim.sync_device_ids) ||
    (!first.auth_claim.sync_device_ids.includes(params.deviceId) && !batchIncludesDevice)
  ) {
    return forbid("policy_head_claim_mismatch");
  }

  let ownerPkJson = params.ownerPkJson;
  let ownerUserId = params.ownerUserId;

  if (!ownerPkJson) {
    if (!isPlainObject(first.owner_public_key)) {
      return forbid("missing_bootstrap_owner_public_key");
    }
    ownerPkJson = JSON.stringify(first.owner_public_key);
    try {
      ownerUserId = await verifier.computeUserId(ownerPkJson);
    } catch {
      return forbid("invalid_bootstrap_owner_public_key");
    }
  } else if (isPlainObject(first.owner_public_key)) {
    try {
      const derived = await verifier.computeUserId(JSON.stringify(first.owner_public_key));
      if (derived !== ownerUserId) {
        return forbid("owner_public_key_mismatch");
      }
    } catch {
      return forbid("invalid_owner_public_key");
    }
  }

  if (!ownerUserId || first.auth_claim.owner_user_id !== ownerUserId) {
    return forbid("policy_head_owner_user_id_mismatch");
  }

  let payloadEnc: Uint8Array;
  try {
    payloadEnc = base64ToBytes(first.payload_enc_b64);
  } catch {
    return forbid("invalid_policy_head_ciphertext");
  }

  let verifiedClaim: CharacterAuthClaim;
  try {
    verifiedClaim = await verifier.verifyPolicyEvent({
      headerJson: JSON.stringify(extractEventHeader(first)),
      payloadEnc,
      authClaimJson: JSON.stringify(first.auth_claim),
      ownerPkJson,
      ownerEventSigJson: JSON.stringify(first.owner_policy_signature),
      nowMs: params.nowMs,
    });
  } catch {
    return forbid("policy_head_signature_failed");
  }

  return {
    ok: true,
    ownerUserId,
    ownerPkJson,
    syncDeviceIds: verifiedClaim.sync_device_ids,
    activeDekVersion: verifiedClaim.active_dek_version,
  };
}

/**
 * Authenticates an incoming Cloudflare Worker request using per-`character_uuid`
 * device hybrid-signature headers (`Ed25519 + ML-DSA-65`) verified against
 * `character_auth_claims.sync_device_ids` (no shared `SYNC_TOKEN`).
 */
export async function authenticateCloudRequest(
  db: D1Database,
  verifier: PqcVerifier,
  request: Request,
  bodyBytes: Uint8Array,
  opts: { nowMs: number; maxSkewMs?: number },
): Promise<AuthOutcome> {
  const nowMs = opts.nowMs;
  const maxSkewMs = opts.maxSkewMs ?? DEFAULT_AUTH_WINDOW_MS;
  const url = new URL(request.url);
  const pathAndQuery = `${url.pathname}${url.search}`;

  const deviceId = request.headers.get(HEADER_DEVICE_ID)?.trim() ?? "";
  const rawCharUuid = request.headers.get(HEADER_CHARACTER_UUID)?.trim() ?? "";
  const rawTimestamp = request.headers.get(HEADER_TIMESTAMP)?.trim() ?? "";
  const sigJson = decodeHeaderJson(request.headers.get(HEADER_SIGNATURE));
  const headerDelegationJson = decodeHeaderJson(
    request.headers.get(HEADER_DEVICE_DELEGATION),
  );

  if (!deviceId || !isUuid(rawCharUuid) || !/^-?\d+$/.test(rawTimestamp) || !sigJson) {
    return forbid("missing_or_invalid_auth_headers");
  }

  const characterUuid = rawCharUuid.toLowerCase();
  const timestampMs = Number(rawTimestamp);
  if (!Number.isSafeInteger(timestampMs)) {
    return forbid("invalid_auth_timestamp");
  }

  if (Math.abs(nowMs - timestampMs) > maxSkewMs) {
    return forbid("auth_timestamp_window_expired");
  }

  const row = await db
    .prepare(
      `SELECT o.owner_user_id, o.owner_public_key_json,
              c.policy_revision, c.active_dek_version, c.sync_device_ids, c.claim_json
       FROM character_owners o
       JOIN character_auth_claims c ON c.character_uuid = o.character_uuid
       WHERE o.character_uuid = ?1`,
    )
    .bind(characterUuid)
    .first<{
      owner_user_id: string;
      owner_public_key_json: string;
      policy_revision: number;
      active_dek_version: number;
      sync_device_ids: string;
      claim_json: string;
    }>();

  if (row) {
    let syncDeviceIds: string[];
    try {
      const parsed = JSON.parse(row.sync_device_ids) as unknown;
      if (!Array.isArray(parsed) || !parsed.every((d) => typeof d === "string")) {
        return forbid("invalid_stored_sync_device_ids");
      }
      syncDeviceIds = parsed;
    } catch {
      return forbid("invalid_stored_sync_device_ids");
    }

    if (!syncDeviceIds.includes(deviceId)) {
      return forbid("device_not_whitelisted");
    }

    let storedClaimValid = true;
    try {
      await verifier.verifyCharacterAuthClaim(
        row.claim_json,
        row.owner_public_key_json,
        nowMs,
      );
    } catch {
      storedClaimValid = false;
    }

    if (storedClaimValid) {
      const reqAuth = await resolveAndVerifyRequestDelegation(db, verifier, {
        ownerUserId: row.owner_user_id,
        ownerPkJson: row.owner_public_key_json,
        deviceId,
        headerDelegationJson,
        method: request.method.toUpperCase(),
        pathAndQuery,
        timestampMs,
        characterUuid,
        body: bodyBytes,
        sigJson,
        nowMs,
        maxSkewMs,
      });
      if (!reqAuth.ok) {
        return reqAuth;
      }

      return {
        ok: true,
        auth: {
          characterUuid,
          deviceId,
          ownerUserId: row.owner_user_id,
          ownerPublicKeyJson: row.owner_public_key_json,
          syncDeviceIds,
          policyRevision: row.policy_revision,
          activeDekVersion: row.active_dek_version,
          isBootstrap: false,
          requiresPolicyHeadCommit: false,
        },
      };
    }

    // Stored CharacterAuthClaim is expired/invalid: reject /lease, /stream, and normal /sync
    // with 403, EXCEPT when POST /api/v1/sync carries a valid owner-signed renewal
    // CharacterPolicyUpdated as pending_events[0].
    if (request.method.toUpperCase() !== "POST" || url.pathname !== "/api/v1/sync") {
      return forbid("character_auth_claim_invalid_or_expired");
    }

    const renewal = await verifyOwnerPolicyHeadSync(verifier, {
      bodyBytes,
      characterUuid,
      deviceId,
      expectedBaseRevision: row.policy_revision,
      ownerUserId: row.owner_user_id,
      ownerPkJson: row.owner_public_key_json,
      nowMs,
    });
    if (!renewal.ok) {
      return forbid("character_auth_claim_invalid_or_expired");
    }

    const reqAuth = await resolveAndVerifyRequestDelegation(db, verifier, {
      ownerUserId: row.owner_user_id,
      ownerPkJson: row.owner_public_key_json,
      deviceId,
      headerDelegationJson,
      method: request.method.toUpperCase(),
      pathAndQuery,
      timestampMs,
      characterUuid,
      body: bodyBytes,
      sigJson,
      nowMs,
      maxSkewMs,
    });
    if (!reqAuth.ok) {
      return reqAuth;
    }

    return {
      ok: true,
      auth: {
        characterUuid,
        deviceId,
        ownerUserId: row.owner_user_id,
        ownerPublicKeyJson: row.owner_public_key_json,
        syncDeviceIds,
        policyRevision: row.policy_revision,
        activeDekVersion: row.active_dek_version,
        isBootstrap: false,
        requiresPolicyHeadCommit: true,
      },
    };
  }

  // Not a registered character: check if it is an existing phone/channel ledger.
  const phoneOwner = await db
    .prepare(
      `SELECT owner_user_id
       FROM phone_channel_owners
       WHERE channel_uuid = ?1`,
    )
    .bind(characterUuid)
    .first<{ owner_user_id: string }>();
  if (phoneOwner) {
    const ownerPkJson = await ownerPublicKeyForUserId(db, phoneOwner.owner_user_id);
    if (!ownerPkJson) return forbid("unknown_owner_user");
    const verified = await verifyFullTerritoryDelegation(db, verifier, {
      ownerUserId: phoneOwner.owner_user_id,
      ownerPkJson,
      deviceId,
      headerDelegationJson,
      method: request.method.toUpperCase(),
      pathAndQuery,
      timestampMs,
      characterUuid,
      body: bodyBytes,
      sigJson,
      nowMs,
      maxSkewMs,
    });
    if (!verified.ok) return verified;
    return {
      ok: true,
      auth: {
        characterUuid,
        deviceId,
        ownerUserId: phoneOwner.owner_user_id,
        ownerPublicKeyJson: ownerPkJson,
        syncDeviceIds: [deviceId],
        policyRevision: 0,
        activeDekVersion: 1,
        isBootstrap: false,
        requiresPolicyHeadCommit: false,
        isPhoneChannel: true,
      },
    };
  }

  // Character does not exist yet: only allow an authenticated owner bootstrap via
  // POST /api/v1/sync whose first pending event is CharacterPolicyUpdated(base_revision=0).
  if (
    request.method.toUpperCase() !== "POST" ||
    url.pathname !== "/api/v1/sync" ||
    !headerDelegationJson
  ) {
    return forbid("unknown_character_or_unauthenticated");
  }

  const bootstrap = await verifyOwnerPolicyHeadSync(verifier, {
    bodyBytes,
    characterUuid,
    deviceId,
    expectedBaseRevision: 0,
    ownerUserId: null,
    ownerPkJson: null,
    nowMs,
  });
  if (!bootstrap.ok) {
    if (headerDelegationJson && isChannelOrPhoneOnlySync(request, bodyBytes)) {
      const parsed = parseDelegationHeader(headerDelegationJson);
      const ownerUserId = parsed.userId ?? "";
      if (
        !USER_ID_RE.test(ownerUserId) ||
        (parsed.tier !== undefined && parsed.tier !== "full_territory")
      ) {
        return forbid("channel_scope_forbidden");
      }
      const ownerPkJson = await ownerPublicKeyForUserId(db, ownerUserId);
      if (!ownerPkJson) return forbid("unknown_owner_user");
      const verified = await verifyFullTerritoryDelegation(db, verifier, {
        ownerUserId,
        ownerPkJson,
        deviceId,
        headerDelegationJson,
        method: request.method.toUpperCase(),
        pathAndQuery,
        timestampMs,
        characterUuid,
        body: bodyBytes,
        sigJson,
        nowMs,
        maxSkewMs,
      });
      if (!verified.ok) return verified;

      await db
        .prepare(
          `INSERT OR IGNORE INTO phone_channel_owners (
            channel_uuid, owner_user_id, created_at
          ) VALUES (?1, ?2, ?3)`,
        )
        .bind(characterUuid, ownerUserId, nowMs)
        .run();
      const registered = await db
        .prepare(
          `SELECT owner_user_id
           FROM phone_channel_owners
           WHERE channel_uuid = ?1`,
        )
        .bind(characterUuid)
        .first<{ owner_user_id: string }>();
      if (!registered || registered.owner_user_id !== ownerUserId) {
        return forbid("channel_scope_forbidden");
      }

      return {
        ok: true,
        auth: {
          characterUuid,
          deviceId,
          ownerUserId,
          ownerPublicKeyJson: ownerPkJson,
          syncDeviceIds: [deviceId],
          policyRevision: 0,
          activeDekVersion: 1,
          isBootstrap: false,
          requiresPolicyHeadCommit: false,
          isPhoneChannel: true,
        },
      };
    }
    return bootstrap;
  }

  const reqAuth = await resolveAndVerifyRequestDelegation(db, verifier, {
    ownerUserId: bootstrap.ownerUserId,
    ownerPkJson: bootstrap.ownerPkJson,
    deviceId,
    headerDelegationJson,
    method: request.method.toUpperCase(),
    pathAndQuery,
    timestampMs,
    characterUuid,
    body: bodyBytes,
    sigJson,
    nowMs,
    maxSkewMs,
  });
  if (!reqAuth.ok) {
    return reqAuth;
  }

  return {
    ok: true,
    auth: {
      characterUuid,
      deviceId,
      ownerUserId: bootstrap.ownerUserId,
      ownerPublicKeyJson: bootstrap.ownerPkJson,
      syncDeviceIds: bootstrap.syncDeviceIds,
      policyRevision: 0,
      activeDekVersion: bootstrap.activeDekVersion,
      isBootstrap: true,
      requiresPolicyHeadCommit: true,
    },
  };
}

export type OwnerAuthOutcome =
  | { ok: true; ownerUserId: string; deviceId: string }
  | AuthFailure;

/**
 * Authenticates an account-scoped request (such as `/api/v1/vault/*`) using the
 * same 5 PQC signed request headers as ledger sync, requiring a verified
 * `full_territory` `DeviceDelegation` belonging to an owner registered in D1.
 */
export async function authenticateOwnerRequest(
  db: D1Database,
  verifier: PqcVerifier,
  request: Request,
  bodyBytes: Uint8Array,
  opts: { nowMs: number; maxSkewMs?: number },
): Promise<OwnerAuthOutcome> {
  const nowMs = opts.nowMs;
  const maxSkewMs = opts.maxSkewMs ?? DEFAULT_AUTH_WINDOW_MS;
  const url = new URL(request.url);
  const pathAndQuery = `${url.pathname}${url.search}`;

  const deviceId = request.headers.get(HEADER_DEVICE_ID)?.trim() ?? "";
  const rawCharUuid = request.headers.get(HEADER_CHARACTER_UUID)?.trim() ?? "";
  const rawTimestamp = request.headers.get(HEADER_TIMESTAMP)?.trim() ?? "";
  const sigJson = decodeHeaderJson(request.headers.get(HEADER_SIGNATURE));
  const headerDelegationJson = decodeHeaderJson(
    request.headers.get(HEADER_DEVICE_DELEGATION),
  );

  if (!deviceId || !isUuid(rawCharUuid) || !/^-?\d+$/.test(rawTimestamp) || !sigJson || !headerDelegationJson) {
    return forbid("missing_or_invalid_auth_headers");
  }

  const characterUuid = rawCharUuid.toLowerCase();
  const timestampMs = Number(rawTimestamp);
  if (!Number.isSafeInteger(timestampMs)) {
    return forbid("invalid_auth_timestamp");
  }
  if (Math.abs(nowMs - timestampMs) > maxSkewMs) {
    return forbid("auth_timestamp_window_expired");
  }

  let parsedDelegation: Partial<DeviceDelegation>;
  try {
    parsedDelegation = JSON.parse(headerDelegationJson) as Partial<DeviceDelegation>;
  } catch {
    return forbid("invalid_device_delegation_json");
  }
  const ownerUserId = typeof parsedDelegation.user_id === "string" ? parsedDelegation.user_id.trim() : "";
  if (!USER_ID_RE.test(ownerUserId)) {
    return forbid("invalid_owner_user_id");
  }
  if (parsedDelegation.tier !== "full_territory") {
    return forbid("vault_requires_full_territory_device");
  }

  const ownerRow = await db
    .prepare(
      `SELECT owner_public_key_json
       FROM character_owners
       WHERE owner_user_id = ?1
       LIMIT 1`,
    )
    .bind(ownerUserId)
    .first<{ owner_public_key_json: string }>();
  if (!ownerRow) {
    return forbid("unknown_owner_user");
  }

  const reqAuth = await resolveAndVerifyRequestDelegation(db, verifier, {
    ownerUserId,
    ownerPkJson: ownerRow.owner_public_key_json,
    deviceId,
    headerDelegationJson,
    method: request.method.toUpperCase(),
    pathAndQuery,
    timestampMs,
    characterUuid,
    body: bodyBytes,
    sigJson,
    nowMs,
    maxSkewMs,
  });
  if (!reqAuth.ok) {
    return reqAuth;
  }

  return { ok: true, ownerUserId, deviceId };
}

async function cacheVerifiedDelegation(
  db: D1Database,
  delegation: DeviceDelegation,
  delegationJson: string,
  nowMs: number,
): Promise<void> {
  await db
    .prepare(
      `INSERT INTO device_delegations (
        user_id, device_id, tier, device_sig_pk_json, delegation_json,
        issued_at, expires_at, updated_at
      ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
      ON CONFLICT(user_id, device_id) DO UPDATE SET
        tier = excluded.tier,
        device_sig_pk_json = excluded.device_sig_pk_json,
        delegation_json = excluded.delegation_json,
        issued_at = excluded.issued_at,
        expires_at = excluded.expires_at,
        updated_at = excluded.updated_at
      WHERE excluded.issued_at >= device_delegations.issued_at`,
    )
    .bind(
      delegation.user_id,
      delegation.device_id,
      delegation.tier,
      JSON.stringify(delegation.device_sig_pk),
      delegationJson,
      delegation.issued_at,
      delegation.expires_at ?? null,
      nowMs,
    )
    .run();
}
