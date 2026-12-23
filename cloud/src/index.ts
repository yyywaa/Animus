import { ledgerObjects } from "./compaction.ts";
import {
  authenticateCloudRequest,
  authenticateOwnerRequest,
  DEFAULT_AUTH_WINDOW_MS,
  getDefaultProductionVerifier,
  isUuid,
  validateLeaseRequestBody,
  validateSyncRequestBody,
  type PqcVerifier,
} from "./auth.ts";
import {
  BadRequestLedgerError,
  ForbiddenLedgerError,
  handleAcquireLease,
  handlePullExperienceStream,
  handleSync,
} from "./ledger.ts";
import { handleVault } from "./vault.ts";
import type { LeaseRequest, SyncRequest } from "./types.ts";

export interface Env {
  DB?: D1Database;
  BACKUP_BUCKET?: R2Bucket;
  PQC_WASM?: WebAssembly.Module;
  AUTH_WINDOW_MS?: string;
}

export interface WorkerDeps {
  verifier?: PqcVerifier;
  nowMs?: () => number;
  maxSkewMs?: number;
}

const TEXT_DECODER = new TextDecoder();

export function createWorkerHandler(deps: WorkerDeps = {}): ExportedHandler<Env> {
  return {
    async fetch(request: Request, env: Env): Promise<Response> {
      const url = new URL(request.url);

      if (request.method === "GET" && url.pathname === "/health") {
        return Response.json({
          status: "ok",
          service: "animus-cloud",
        });
      }

      if (!env.DB) {
        return Response.json(
          { error: "D1 database binding `DB` is not configured" },
          { status: 503 },
        );
      }

      const nowMs = deps.nowMs ? deps.nowMs() : Date.now();
      const rawWindow = env.AUTH_WINDOW_MS?.trim();
      const envWindow = rawWindow && rawWindow.length > 0 ? Number(rawWindow) : Number.NaN;
      const maxSkewMs =
        deps.maxSkewMs ??
        (Number.isFinite(envWindow) && envWindow >= 0 ? envWindow : DEFAULT_AUTH_WINDOW_MS);
      const verifier = deps.verifier ?? (await getDefaultProductionVerifier(env.PQC_WASM));

      const bodyBytes =
        request.method === "GET" || request.method === "HEAD"
          ? new Uint8Array(0)
          : new Uint8Array(await request.arrayBuffer());

      if (url.pathname === "/api/v1/vault" || url.pathname.startsWith("/api/v1/vault/")) {
        if (!env.BACKUP_BUCKET) {
          return Response.json({ error: "R2 disabled" }, { status: 503 });
        }
        const ownerAuth = await authenticateOwnerRequest(env.DB, verifier, request, bodyBytes, {
          nowMs,
          maxSkewMs,
        });
        if (!ownerAuth.ok) {
          return Response.json({ error: ownerAuth.error }, { status: ownerAuth.status });
        }
        try {
          return await handleVault(
            request,
            url,
            bodyBytes,
            ownerAuth.ownerUserId,
            env.DB,
            env.BACKUP_BUCKET,
          );
        } catch {
          return Response.json(
            { error: "Vault unavailable. Check R2 and migration 0003." },
            { status: 503 },
          );
        }
      }

      const authOutcome = await authenticateCloudRequest(env.DB, verifier, request, bodyBytes, {
        nowMs,
        maxSkewMs,
      });
      if (!authOutcome.ok) {
        return Response.json({ error: authOutcome.error }, { status: authOutcome.status });
      }
      const auth = authOutcome.auth;
      if (url.pathname === "/api/v1/ledger/snapshot" || url.pathname === "/api/v1/ledger/compact") {
        if (!env.BACKUP_BUCKET) return Response.json({error:"R2 disabled"},{status:503});
        try {
          return await ledgerObjects(env.DB,env.BACKUP_BUCKET,auth,verifier,request,bodyBytes);
        } catch {
          return Response.json({error:"invalid_ledger_snapshot"},{status:400});
        }
      }

      if (request.method === "POST" && url.pathname === "/api/v1/sync") {
        let parsed: unknown;
        try {
          parsed = JSON.parse(TEXT_DECODER.decode(bodyBytes));
        } catch {
          return Response.json({ error: "invalid_json" }, { status: 400 });
        }
        const syncErr = validateSyncRequestBody(parsed);
        if (syncErr) {
          return Response.json({ error: "invalid_sync_request", detail: syncErr }, { status: 400 });
        }
        try {
          const res = await handleSync(env.DB, verifier, auth, parsed as SyncRequest, nowMs);
          return Response.json(res);
        } catch (err) {
          if (err instanceof BadRequestLedgerError || err instanceof ForbiddenLedgerError) {
            return Response.json({ error: err.message }, { status: err.status });
          }
          throw err;
        }
      }

      if (request.method === "POST" && url.pathname === "/api/v1/leases/acquire") {
        let parsed: unknown;
        try {
          parsed = JSON.parse(TEXT_DECODER.decode(bodyBytes));
        } catch {
          return Response.json({ error: "invalid_json" }, { status: 400 });
        }
        const leaseErr = validateLeaseRequestBody(parsed);
        if (leaseErr) {
          return Response.json({ error: "invalid_lease_request", detail: leaseErr }, { status: 400 });
        }
        try {
          const res = await handleAcquireLease(env.DB, auth, parsed as LeaseRequest, nowMs);
          return Response.json(res);
        } catch (err) {
          if (err instanceof BadRequestLedgerError || err instanceof ForbiddenLedgerError) {
            return Response.json({ error: err.message }, { status: err.status });
          }
          throw err;
        }
      }

      // GET /api/v1/characters/<character_uuid>/experiences/<experience_id>/stream
      if (request.method === "GET") {
        const segs = url.pathname.split("/").filter(Boolean);
        if (
          segs.length === 7 &&
          segs[0] === "api" &&
          segs[1] === "v1" &&
          segs[2] === "characters" &&
          segs[4] === "experiences" &&
          segs[6] === "stream"
        ) {
          const rawCid = segs[3];
          const rawExpId = segs[5];
          if (rawCid && rawExpId) {
            const characterUuid = decodeURIComponent(rawCid).toLowerCase();
            const experienceId = decodeURIComponent(rawExpId).toLowerCase();
            if (characterUuid !== auth.characterUuid) {
              return Response.json({ error: "character_uuid_mismatch" }, { status: 403 });
            }
            if (!isUuid(experienceId)) {
              return Response.json({ error: "invalid_experience_id" }, { status: 400 });
            }
            const limitParam = Number(url.searchParams.get("limit") ?? "500");
            const limit = Number.isFinite(limitParam) ? limitParam : 500;
            const afterSeqParam = Number(url.searchParams.get("after_seq") ?? "0");
            const afterSeq = Number.isFinite(afterSeqParam) && afterSeqParam > 0 ? afterSeqParam : 0;
            const res = await handlePullExperienceStream(
              env.DB,
              characterUuid,
              experienceId,
              limit,
              afterSeq,
            );
            return Response.json(res);
          }
        }
      }

      return Response.json({ error: "not_found" }, { status: 404 });
    },
  };
}

export default createWorkerHandler();
