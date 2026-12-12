import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";

// Exercise the workerd, D1 and R2 implementations shipped with this project's Wrangler.
const fromWrangler = createRequire(createRequire(import.meta.url).resolve("wrangler"));
const { Miniflare, convertV4MiniflareOptions } = fromWrangler("miniflare");
const { buildSync } = fromWrangler("esbuild");
const digest = (data: Uint8Array | string) => createHash("sha256").update(data).digest("hex");

test("R2 transfers are resumable, checksummed and isolated by D1 ledger", async () => {
  const alice = "a".repeat(48);
  const bob = "b".repeat(48);
  const a = "USER_DB_" + digest(alice);
  const b = "USER_DB_" + digest(bob);
  const script = buildSync({
    entryPoints: ["src/index.ts"], bundle: true, write: false, format: "esm", platform: "browser",
  }).outputFiles[0].text;
  const mf = new Miniflare(convertV4MiniflareOptions({
    modules: true, script, compatibilityDate: "2026-12-01",
    bindings: { SYNC_MODE: "per_user" }, d1Databases: [a,b], r2Buckets: ["BACKUP_BUCKET"],
  }));
  try {
    const sql = fs.readFileSync("migrations/0002_vault.sql", "utf8").replace(/^--.*$/gm, "");
    for (const id of [a,b]) {
      const db = await mf.getD1Database(id);
      for (const statement of sql.split(";").filter(s => s.trim())) await db.prepare(statement).run();
    }
    const send = (token: string, path = "", method = "GET", body?: string | Uint8Array, sha?: string) =>
      mf.dispatchFetch("http://vault.test/api/v1/vault" + path, {
        method, body, headers: { Authorization: "Bearer " + token, ...(sha ? { "X-Content-SHA256":sha } : {}) },
      });
    assert.equal((await send("bad")).status, 401);
    const chunk = new Uint8Array(4 * 1024 * 1024).fill(42);
    const tail = new Uint8Array([7,8,9]);
    const data = Buffer.concat([chunk,tail]);
    const info = JSON.stringify({kind:"file",name:"work.txt",size:data.length,digest:digest(data)});
    const start = await send(alice, "", "POST", info);
    assert.equal(start.status, 200);
    const { id } = await start.json();
    assert.equal((await send(bob, "/" + id)).status, 404);
    assert.deepEqual(await (await send(bob)).json(), []);
    assert.equal((await send(alice, "/" + id + "/1", "PUT", tail, digest(tail))).status, 409);
    const spoof = await send(alice, "/" + id + "/0", "PUT", chunk, digest(tail));
    assert.notEqual(spoof.status, 200);
    assert.equal((await (await send(alice, "/" + id)).json()).received, 0);
    const first = await send(alice, "/" + id + "/0", "PUT", chunk, digest(chunk));
    assert.equal(first.status, 200);
    assert.equal((await send(alice, "/" + id + "/0")).status, 409);
    const resumed = await (await send(alice, "", "POST", info)).json();
    assert.equal(resumed.id, id);
    assert.equal(resumed.received, chunk.length);
    const duplicate = await send(alice, "/" + id + "/0", "PUT", chunk, digest(chunk));
    assert.equal(duplicate.status, 200);
    const conflict = new Uint8Array(chunk.length).fill(13);
    assert.equal((await send(alice, "/" + id + "/0", "PUT", conflict, digest(conflict))).status, 409);
    assert.equal((await send(alice, "/" + id + "/1", "PUT", tail, digest(tail))).status, 200);
    assert.equal((await send(bob, "/" + id + "/0")).status, 404);
    const blocks = await Promise.all([0,1].map(async i =>
      Buffer.from(await (await send(alice, "/" + id + "/" + i)).arrayBuffer())));
    assert.equal(digest(Buffer.concat(blocks)),digest(data));
  } finally { await mf.dispose(); }
});
