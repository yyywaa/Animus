import { isUuid, type PqcVerifier } from "./auth.ts";
import type { AuthContext } from "./types.ts";

type Manifest = {
  character_uuid: string;
  cutoff_cloud_seq: number;
  prefix_event_count: number;
  prefix_digest: number[];
  snapshot_sha256: number[];
  archive_sha256: number[];
  issued_at: number;
  dek_version: number;
};

function hex(bytes: number[]) {
  if (!Array.isArray(bytes) || bytes.length !== 32 || bytes.some(b => !Number.isInteger(b) || b < 0 || b > 255))
    throw Error("invalid digest");
  return bytes.map(b => b.toString(16).padStart(2, "0")).join("");
}

function uuidBytes(uuid: string) {
  if (!isUuid(uuid)) throw Error("invalid UUID");
  return Uint8Array.from(uuid.replaceAll("-", "").match(/../g)!, b => parseInt(b, 16));
}

function transcript(m: Manifest) {
  const out = [...new TextEncoder().encode("animus-ledger-compaction-v1:"), ...uuidBytes(m.character_uuid)];
  function integer(n: number, width = 8) {
    if (!Number.isSafeInteger(n) || n <= 0 || (width === 4 && n > 0xffffffff)) throw Error("invalid integer");
    for (let i = width - 1; i >= 0; i--) out.push(Math.floor(n / 256 ** i) % 256);
  }
  integer(m.cutoff_cloud_seq);
  integer(m.prefix_event_count);
  for (const hash of [m.prefix_digest, m.snapshot_sha256, m.archive_sha256]) {
    hex(hash);
    out.push(...hash);
  }
  integer(m.issued_at);
  integer(m.dek_version, 4);
  return Uint8Array.from(out);
}

export async function ledgerObjects(db:D1Database, bucket:R2Bucket, auth:AuthContext, verifier:PqcVerifier, request:Request, body:Uint8Array) {
  const cid = auth.characterUuid;
  const url = new URL(request.url);
  const current = await db.prepare("SELECT * FROM character_snapshots WHERE character_uuid=?").bind(cid)
    .first<{cutoff_cloud_seq:number; manifest_json:string; owner_sig:string; r2_key:string; archive_r2_key:string}>();
  const reject = (status=409) => Response.json({error:"ledger_snapshot_rejected"}, {status});
  if (request.method === "GET" && url.pathname.endsWith("/snapshot")) {
    if (!current) return reject(404);
    const part = url.searchParams.get("part");
    if (part === null) return Response.json({manifest:JSON.parse(current.manifest_json), owner_sig:JSON.parse(current.owner_sig),owner_pk:JSON.parse(auth.ownerPublicKeyJson)});
    if (part !== "snapshot" && part !== "archive") return reject(400);
    const obj = await bucket.get(part === "snapshot" ? current.r2_key : current.archive_r2_key);
    return obj ? new Response(obj.body) : reject(404);
  }
  if (request.method !== "POST" || !url.pathname.endsWith("/compact") || auth.isBootstrap) return reject(403);
  const {manifest:m, owner_sig:sig} = JSON.parse(new TextDecoder().decode(body)) as {manifest:Manifest;owner_sig:unknown};
  if (m.character_uuid !== cid || m.dek_version !== auth.activeDekVersion) return reject(403);
  await verifier.verifyHybridSignature(auth.ownerPublicKeyJson, transcript(m), JSON.stringify(sig));
  const cut = m.cutoff_cloud_seq;
  const prev = current?.cutoff_cloud_seq ?? 0;
  const deleting = url.searchParams.get("part") === "delete";
  if (deleting ? (cut !== prev || !current || current.owner_sig !== JSON.stringify(sig)) : cut <= prev) return reject();
  if (m.prefix_event_count > 10000) return reject(400);
  const snapshot = hex(m.snapshot_sha256), archive = hex(m.archive_sha256);
  const key = (hash:string) => `ledger/${cid}/${cut}/${hash}`;
  const part = url.searchParams.get("part");
  if (part !== null && !deleting) {
    if (part !== "snapshot" && part !== "archive") return reject(400);
    const hash = part === "snapshot" ? snapshot : archive;
    const data = Uint8Array.from(atob(JSON.parse(new TextDecoder().decode(body)).data), c => c.charCodeAt(0));
    if (data.length < 40 || hex([...new Uint8Array(await crypto.subtle.digest("SHA-256",data))]) !== hash) return reject();
    await bucket.put(key(hash),data,{sha256:hash,onlyIf:{etagDoesNotMatch:"*"}});
    const read = await bucket.get(key(hash));
    if (!read || hex([...new Uint8Array(await crypto.subtle.digest("SHA-256",await read.arrayBuffer()))]) !== hash) return reject();
    return new Response(null,{status:204});
  }
  for (const hash of [snapshot, archive]) {
    const obj = await bucket.get(key(hash));
    if (!obj || hex([...new Uint8Array(await crypto.subtle.digest("SHA-256",await obj.arrayBuffer()))]) !== hash) return reject();
  }
  if (deleting) {
    // Two 5k batches per UTC day across all characters. Reserve room for
    // tombstones, secondary indexes, normal sync and directory writes.
    const token = crypto.randomUUID();
    const day = new Date().toISOString().slice(0,10);
    const remaining = async () => !!await db.prepare("SELECT 1 FROM cloud_events WHERE character_uuid=? AND cloud_seq<=? LIMIT 1").bind(cid,cut).first();
    if (!await remaining()) return Response.json({deleted:0,more:false});
    const batch = await db.batch([
      db.prepare(`INSERT INTO compaction_budget VALUES(?,1,?)
        ON CONFLICT(utc_day) DO UPDATE SET batches=batches+1,reservation=excluded.reservation
        WHERE batches<2`).bind(day,token),
      db.prepare(`DELETE FROM cloud_events WHERE cloud_seq IN (
        SELECT cloud_seq FROM cloud_events WHERE character_uuid=?1 AND cloud_seq<=?2
        AND EXISTS(SELECT 1 FROM compaction_budget WHERE utc_day=?3 AND reservation=?4)
        AND EXISTS(SELECT 1 FROM character_snapshots WHERE character_uuid=?1 AND cutoff_cloud_seq=?2 AND archive_sha256=?5)
        ORDER BY cloud_seq LIMIT 5000)`).bind(cid,cut,day,token,archive)
    ]);
    return Response.json({deleted:batch[1]?.meta.changes ?? 0,more:await remaining(),size_after:batch[1]?.meta.size_after});
  }
  if (prev && await db.prepare("SELECT 1 FROM cloud_events WHERE character_uuid=? AND cloud_seq<=? LIMIT 1").bind(cid,prev).first()) return reject();
  // cloud_seq is immutable. Page the fixed interval and CAS the previous cutoff.
  const ids = new Uint8Array(16*m.prefix_event_count);
  let last = prev, count = 0;
  while (last < cut) {
    const page = await db.prepare("SELECT cloud_seq,event_id FROM cloud_events WHERE character_uuid=? AND cloud_seq>? AND cloud_seq<=? ORDER BY cloud_seq LIMIT 2000")
      .bind(cid,last,cut).all<{event_id:string;cloud_seq:number}>();
    if (!page.results.length) return reject();
    for (const row of page.results) {
      ids.set(uuidBytes(row.event_id),16*count++);
      last = row.cloud_seq;
    }
  }
  if (count !== m.prefix_event_count || hex([...new Uint8Array(await crypto.subtle.digest("SHA-256",ids))]) !== hex(m.prefix_digest)) return reject();
  const result = await db.batch([
    db.prepare(`INSERT OR REPLACE INTO character_snapshots
      SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9
      WHERE coalesce((SELECT cutoff_cloud_seq FROM character_snapshots WHERE character_uuid=?1),0)=?10
      AND EXISTS(SELECT 1 FROM character_owners WHERE character_uuid=?1 AND owner_user_id=?11)
      AND (SELECT count(*) FROM cloud_events WHERE character_uuid=?1 AND cloud_seq>?10 AND cloud_seq<=?2)=?12`)
      .bind(cid,cut,m.dek_version,key(snapshot),snapshot,key(archive),archive,JSON.stringify(m),JSON.stringify(sig),prev,auth.ownerUserId,count),
    db.prepare(`INSERT OR REPLACE INTO archived_experiences
      SELECT DISTINCT character_uuid,experience_id,?2 FROM cloud_events WHERE character_uuid=?1
      AND channel='stream' AND experience_id IS NOT NULL AND cloud_seq>?3 AND cloud_seq<=?2
      AND EXISTS(SELECT 1 FROM character_snapshots WHERE character_uuid=?1 AND cutoff_cloud_seq=?2)`).bind(cid,cut,prev)
  ]);
  return result[0]?.meta.changes ? new Response(null,{status:204}) : reject();
}
