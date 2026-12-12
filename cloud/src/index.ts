import { handleAcquireLease, handlePullExperienceStream, handleSync } from "./ledger.ts";
import { handleVault } from "./vault.ts";
import type { LeaseRequest, SyncRequest } from "./types.js";

export interface Env {
  DB?: D1Database;
  BACKUP_BUCKET?: R2Bucket;
  SYNC_TOKEN?: string;
  SYNC_MODE?: string;
  [binding: `USER_DB_${string}`]: D1Database | undefined;
}

async function authenticateLedger(request: Request, env: Env): Promise<D1Database | Response> {
  const authorization = request.headers.get("Authorization") ?? "";
  const unauthorized = () => Response.json({ error: "unauthorized" }, { status: 401 });

  if (env.SYNC_MODE === "per_user") {
    const match = /^Bearer ([A-Za-z0-9_-]{43,128})$/.exec(authorization);
    if (!match) return unauthorized();

    // The client holds the secret. Only its SHA-256 digest appears in binding names.
    const hash = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(match[1]));
    const digest = Array.from(new Uint8Array(hash), byte => byte.toString(16).padStart(2, "0")).join("");
    return env[`USER_DB_${digest}`] ?? unauthorized();
  }

  if (env.SYNC_MODE !== undefined && env.SYNC_MODE !== "single") {
    return Response.json({ error: "invalid SYNC_MODE" }, { status: 503 });
  }
  if (!env.SYNC_TOKEN) {
    return Response.json({ error: "SYNC_TOKEN is not configured" }, { status: 503 });
  }
  if (authorization !== `Bearer ${env.SYNC_TOKEN}`) return unauthorized();
  return env.DB ?? Response.json({ error: "D1 database binding `DB` is not configured" }, { status: 503 });
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);

    if (request.method === "GET" && url.pathname === "/health") {
      return Response.json({
        status: "ok",
        service: "animus-cloud",
      });
    }

    const db = await authenticateLedger(request, env);
    if (db instanceof Response) return db;

    if (url.pathname === "/api/v1/vault" || url.pathname.startsWith("/api/v1/vault/")) {
      if (!env.BACKUP_BUCKET) return Response.json({ error: "R2 disabled" }, { status: 503 });
      try {
        return await handleVault(request, url, db, env.BACKUP_BUCKET);
      } catch {
        return Response.json({ error: "Vault unavailable. Check R2 and migration 0002." }, { status: 503 });
      }
    }

    if (request.method === "POST" && url.pathname === "/api/v1/sync") {
      const body = (await request.json()) as SyncRequest;
      const res = await handleSync(db, body);
      return Response.json(res);
    }

    if (request.method === "POST" && url.pathname === "/api/v1/leases/acquire") {
      const body = (await request.json()) as LeaseRequest;
      const res = await handleAcquireLease(db, body);
      return Response.json(res);
    }

    // GET /api/v1/characters/<character_id>/experiences/<experience_id>/stream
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
          const characterId = decodeURIComponent(rawCid);
          const experienceId = decodeURIComponent(rawExpId);
          const limitParam = Number(url.searchParams.get("limit") ?? "500");
          const limit = Number.isFinite(limitParam) ? limitParam : 500;
          const afterSeqParam = Number(url.searchParams.get("after_seq") ?? "0");
          const afterSeq = Number.isFinite(afterSeqParam) && afterSeqParam > 0 ? afterSeqParam : 0;
          const res = await handlePullExperienceStream(
            db,
            characterId,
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
} satisfies ExportedHandler<Env>;
