import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import { fileURLToPath } from "node:url";

import type { PqcVerifier } from "../../src/auth.ts";
import type {
  CharacterAuthClaim,
  DeviceDelegation,
  EncryptedEventWire,
  EventHeader,
  HybridSignature,
  HybridVerifyKey,
} from "../../src/types.ts";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "../../..");
const WASM_CRATE_MANIFEST = path.join(REPO_ROOT, "crates/animus-crypto-wasm/Cargo.toml");
const CLI_BIN_PATH = path.join(
  REPO_ROOT,
  "crates/animus-crypto-wasm/target/debug/animus-crypto-cli",
);

let builtCli = false;

function ensureCliBinary(): string {
  if (!builtCli) {
    execFileSync(
      "cargo",
      [
        "build",
        "--offline",
        "--manifest-path",
        WASM_CRATE_MANIFEST,
        "--features",
        "cli",
        "--bin",
        "animus-crypto-cli",
      ],
      { stdio: "pipe" },
    );
    if (!fs.existsSync(CLI_BIN_PATH)) {
      throw new Error(`Expected native verifier binary at ${CLI_BIN_PATH}`);
    }
    builtCli = true;
  }
  return CLI_BIN_PATH;
}

function callCli<T>(payload: Record<string, unknown>): T {
  const bin = ensureCliBinary();
  // Ledger round trips sign and verify multi-megabyte requests. Feed the
  // native test CLI via a regular file descriptor rather than a synchronous
  // libuv stdin pipe: EOF then depends only on the input length, not pipe
  // backpressure or shutdown. These are synthetic test keys and payloads;
  // unlink the private file before writing them so a killed test leaves no
  // named input file behind.
  const request = Buffer.from(JSON.stringify(payload));
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "animus-crypto-test-"));
  const inputPath = path.join(dir, "request");
  let reader: number | undefined;
  let writer: number | undefined;
  let stdout: string;
  const started = Date.now();
  try {
    writer = fs.openSync(inputPath, "wx", 0o600);
    reader = fs.openSync(inputPath, "r");
    fs.unlinkSync(inputPath);
    fs.writeFileSync(writer, request);
    fs.closeSync(writer);
    writer = undefined;
    stdout = execFileSync(bin, [], {
      stdio: [reader, "pipe", "pipe"],
      encoding: "utf8",
      maxBuffer: 16 * 1024 * 1024,
      timeout: 60_000,
      killSignal: "SIGKILL",
    });
  } catch (err) {
    const code = (err as NodeJS.ErrnoException).code ?? "unknown";
    throw new Error(`native test CLI ${payload.op} failed (${request.length} bytes, ${Date.now() - started} ms, ${code})`);
  } finally {
    if (writer !== undefined) fs.closeSync(writer);
    if (reader !== undefined) fs.closeSync(reader);
    fs.rmSync(dir, { recursive: true, force: true });
  }
  const parsed = JSON.parse(stdout) as { ok: boolean; error?: string; result?: T };
  if (!parsed.ok) {
    throw new Error(parsed.error ?? "animus-crypto-cli verification failed");
  }
  return parsed.result as T;
}

/**
 * Real Ed25519 + ML-DSA-65 + BLAKE3 verifier backed by `crates/animus-crypto` via `animus-crypto-cli`.
 * Used in host test suites where `wasm32-unknown-unknown` target is unavailable.
 */
export class NativeBridgePqcVerifier implements PqcVerifier {
  async verifyCharacterAuthClaim(
    claimJson: string,
    ownerPkJson: string,
    nowMs: number,
  ): Promise<void> {
    callCli({
      op: "verify_claim",
      claim_json: claimJson,
      owner_pk_json: ownerPkJson,
      now_ms: nowMs,
    });
  }

  async verifyDeviceDelegation(
    delegationJson: string,
    userPkJson: string,
    nowMs: number,
  ): Promise<void> {
    callCli({
      op: "verify_delegation",
      delegation_json: delegationJson,
      user_pk_json: userPkJson,
      now_ms: nowMs,
    });
  }

  async verifyHybridSignature(
    pkJson: string,
    message: Uint8Array,
    sigJson: string,
  ): Promise<void> {
    callCli({
      op: "verify_hybrid_sig",
      pk_json: pkJson,
      message_b64: Buffer.from(message).toString("base64"),
      sig_json: sigJson,
    });
  }

  async computeUserId(pkJson: string): Promise<string> {
    const res = callCli<{ user_id: string }>({
      op: "compute_user_id",
      pk_json: pkJson,
    });
    return res.user_id;
  }

  async blake3(data: Uint8Array): Promise<Uint8Array> {
    const res = callCli<{ digest_b64: string }>({
      op: "blake3",
      data_b64: Buffer.from(data).toString("base64"),
    });
    return new Uint8Array(Buffer.from(res.digest_b64, "base64"));
  }

  async verifyPolicyEvent(params: {
    headerJson: string;
    payloadEnc: Uint8Array;
    authClaimJson: string;
    ownerPkJson: string;
    ownerEventSigJson: string;
    nowMs: number;
  }): Promise<CharacterAuthClaim> {
    return callCli<CharacterAuthClaim>({
      op: "verify_policy_event",
      header_json: params.headerJson,
      payload_enc_b64: Buffer.from(params.payloadEnc).toString("base64"),
      auth_claim_json: params.authClaimJson,
      owner_pk_json: params.ownerPkJson,
      owner_event_sig_json: params.ownerEventSigJson,
      now_ms: params.nowMs,
    });
  }

  async verifyCloudRequest(params: {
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
  }): Promise<DeviceDelegation> {
    return callCli<DeviceDelegation>({
      op: "verify_cloud_request",
      meta_json: JSON.stringify({
        method: params.method,
        path_and_query: params.pathAndQuery,
        timestamp_ms: params.timestampMs,
        character_uuid: params.characterUuid,
        device_id: params.deviceId,
        now_ms: params.nowMs,
        max_skew_ms: params.maxSkewMs,
      }),
      body_b64: Buffer.from(params.body).toString("base64"),
      delegation_json: params.delegationJson,
      owner_pk_json: params.ownerPkJson,
      sig_json: params.sigJson,
    });
  }
}

export interface GeneratedUserKeypair {
  user_id: string;
  sk_b64: string;
  pk: HybridVerifyKey;
}

export function keygenUser(seed?: Uint8Array): GeneratedUserKeypair {
  return callCli<GeneratedUserKeypair>({
    op: "keygen_user",
    seed_b64: seed ? Buffer.from(seed).toString("base64") : null,
  });
}

export function signDelegation(params: {
  userSkB64: string;
  deviceId: string;
  deviceSigSkB64: string;
  tier?: "standard_device" | "full_territory";
  issuedAt: number;
  expiresAt?: number | null;
}): DeviceDelegation {
  return callCli<DeviceDelegation>({
    op: "sign_delegation",
    user_sk_b64: params.userSkB64,
    device_id: params.deviceId,
    device_sig_sk_b64: params.deviceSigSkB64,
    tier: params.tier ?? "full_territory",
    issued_at: params.issuedAt,
    expires_at: params.expiresAt ?? null,
  });
}

export function signClaim(params: {
  ownerSkB64: string;
  characterUuid: string;
  policyRevision: number;
  activeDekVersion: number;
  syncDeviceIds: string[];
  territoryGrants?: Record<string, string[]>;
  issuedAt: number;
  expiresAt?: number | null;
}): CharacterAuthClaim {
  return callCli<CharacterAuthClaim>({
    op: "sign_claim",
    owner_sk_b64: params.ownerSkB64,
    character_uuid: params.characterUuid,
    policy_revision: params.policyRevision,
    active_dek_version: params.activeDekVersion,
    sync_device_ids: params.syncDeviceIds,
    territory_grants: params.territoryGrants ?? {},
    issued_at: params.issuedAt,
    expires_at: params.expiresAt ?? null,
  });
}

export function signCloudRequest(params: {
  deviceSigSkB64: string;
  method: string;
  pathAndQuery: string;
  timestampMs: number;
  characterUuid: string;
  deviceId: string;
  bodyBytes: Uint8Array;
}): HybridSignature {
  const res = callCli<{ signature: HybridSignature }>({
    op: "sign_cloud_request",
    device_sig_sk_b64: params.deviceSigSkB64,
    method: params.method,
    path_and_query: params.pathAndQuery,
    timestamp_ms: params.timestampMs,
    character_uuid: params.characterUuid,
    device_id: params.deviceId,
    body_b64: Buffer.from(params.bodyBytes).toString("base64"),
  });
  return res.signature;
}

export function encryptEventWire(params: {
  dek: Uint8Array;
  header: EventHeader;
  plaintextPayload: Record<string, unknown>;
  ownerSkB64?: string;
  authClaim?: CharacterAuthClaim;
  ownerPk?: HybridVerifyKey;
}): EncryptedEventWire {
  const res = callCli<{
    payload_enc_b64: string;
    owner_policy_signature?: HybridSignature | null;
  }>({
    op: "encrypt_event",
    dek_b64: Buffer.from(params.dek).toString("base64"),
    header: params.header,
    plaintext_json: JSON.stringify(params.plaintextPayload),
    owner_sk_b64: params.ownerSkB64 ?? null,
    auth_claim: params.authClaim ?? null,
  });
  return {
    ...params.header,
    payload_enc_b64: res.payload_enc_b64,
    ...(params.authClaim ? { auth_claim: params.authClaim } : {}),
    ...(res.owner_policy_signature
      ? { owner_policy_signature: res.owner_policy_signature }
      : {}),
    ...(params.ownerPk ? { owner_public_key: params.ownerPk } : {}),
  };
}

export function decryptEventWire(params: {
  dek: Uint8Array;
  header: EventHeader;
  payloadEncB64: string;
}): Record<string, unknown> {
  const res = callCli<{ plaintext_json: string }>({
    op: "decrypt_event",
    dek_b64: Buffer.from(params.dek).toString("base64"),
    header: params.header,
    payload_enc_b64: params.payloadEncB64,
  });
  return JSON.parse(res.plaintext_json) as Record<string, unknown>;
}

export function buildSignedCloudRequest(params: {
  baseUrl?: string;
  method: "GET" | "POST";
  pathAndQuery: string;
  characterUuid: string;
  deviceId: string;
  deviceSigSkB64: string;
  delegation: DeviceDelegation;
  timestampMs: number;
  body?: unknown;
  includeDelegationHeader?: boolean;
}): Request {
  const baseUrl = params.baseUrl ?? "https://animus-cloud.test";
  const bodyStr = params.body === undefined ? "" : JSON.stringify(params.body);
  const bodyBytes = new TextEncoder().encode(bodyStr);
  const signature = signCloudRequest({
    deviceSigSkB64: params.deviceSigSkB64,
    method: params.method,
    pathAndQuery: params.pathAndQuery,
    timestampMs: params.timestampMs,
    characterUuid: params.characterUuid,
    deviceId: params.deviceId,
    bodyBytes,
  });

  const headers: Record<string, string> = {
    "x-animus-device-id": params.deviceId,
    "x-animus-character-uuid": params.characterUuid,
    "x-animus-timestamp": String(params.timestampMs),
    "x-animus-signature": JSON.stringify(signature),
  };
  if (params.includeDelegationHeader !== false) {
    headers["x-animus-device-delegation"] = JSON.stringify(params.delegation);
  }
  if (params.body !== undefined) {
    headers["content-type"] = "application/json";
  }

  return new Request(`${baseUrl}${params.pathAndQuery}`, {
    method: params.method,
    headers,
    ...(params.body !== undefined ? { body: bodyStr } : {}),
  });
}
