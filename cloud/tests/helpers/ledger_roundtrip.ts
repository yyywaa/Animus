// Spawned by the Rust integration fixture. Uses a fresh database, test-only
// device delegation and in-memory object storage. No network credentials.
import assert from "node:assert/strict";
import {createWorkerHandler} from "../../src/index.ts";
import {SqliteD1Harness} from "./sqlite_d1.ts";
import {buildSignedCloudRequest, NativeBridgePqcVerifier} from "./pqc_bridge.ts";
import fs from "node:fs";
const f=JSON.parse(fs.readFileSync(0,"utf8"));
const h=new SqliteD1Harness();
const cid=f.claim.character_uuid;
h.seedCharacterAuth({characterUuid:cid,claim:f.claim,ownerPk:f.pk});
for (const [i,e] of f.events.entries()) {
 h.raw.prepare("INSERT INTO cloud_events(cloud_seq,event_id,character_uuid,channel,event_type,experience_id,occurred_at,source_device_id,dek_version,payload_enc) VALUES(?,?,?,?,?,?,?,?,?,?)")
 .run(i+1,e.event_id,cid,e.channel,e.event_type,e.experience_id??null,e.occurred_at,e.source_device_id,e.dek_version,Buffer.from(e.payload_enc_b64,"base64"));
}
const objects=new Map<string,Uint8Array>();
const bucket={
 async put(key:string,data:Uint8Array){if(!objects.has(key))objects.set(key,data.slice());},
 async get(key:string){
   const data=objects.get(key);
   return data?{body:data, arrayBuffer:async()=>data.slice().buffer}:null;
 }
};
const worker=createWorkerHandler({verifier:new NativeBridgePqcVerifier(),nowMs:()=>f.now});
async function send(pathAndQuery:string,body?:unknown){
 const req=buildSignedCloudRequest({pathAndQuery,body,method:body?"POST":"GET",timestampMs:f.now,characterUuid:cid,deviceId:"mac",delegation:f.delegation,deviceSigSkB64:f.device});
 return await worker.fetch!(req,{DB:h.asD1(),BACKUP_BUCKET:bucket as unknown as R2Bucket},{} as ExecutionContext);
}
async function ok(path:string,body?:unknown){
 const r=await send(path,body);
 if (!r.ok) throw Error(path+" "+r.status+" "+await r.text());
 return r;
}
const compact="/api/v1/ledger/compact";
const snapshot="/api/v1/ledger/snapshot";
const count=()=>h.raw.prepare("SELECT count(*) AS n FROM cloud_events").get()!.n;
const forged=structuredClone(f.signed);
forged.manifest.cutoff_cloud_seq++;
assert.equal((await send(compact,forged)).ok,false);
assert.equal((await send(compact,f.signed)).ok,false);
for (const part of ["archive","snapshot"]) await ok(compact+"?part="+part,{...f.signed,data:f[part]});
const [key,data]=objects.entries().next().value!;
objects.set(key,Uint8Array.of(0));
assert.equal((await send(compact,f.signed)).ok,false);
objects.set(key,data);
const old=f.events[0].event_id;
h.raw.prepare("UPDATE cloud_events SET event_id=? WHERE cloud_seq=1").run(crypto.randomUUID());
assert.equal((await send(compact,f.signed)).ok,false);
h.raw.prepare("UPDATE cloud_events SET event_id=? WHERE cloud_seq=1").run(old);
assert.equal(count(),f.events.length);
await ok(compact,f.signed);
assert.equal(count(),f.events.length);
assert.equal((await send(compact,f.signed)).ok,false);
const sync={device_id:"mac",channel:"stream",since_cloud_seq:0,pending_events:[]};
assert.equal((await send("/api/v1/sync",sync)).ok,false);
const result=await (await ok("/api/v1/sync",{...sync,snapshot_version:1})).json();
assert.equal(result.snapshot_required,true);
assert.deepEqual(result.remote_events,[]);
assert.equal(result.latest_cutoff_cloud_seq,f.events.length);
const stream=await (await ok(`/api/v1/characters/${cid}/experiences/${f.exp}/stream`)).json();
assert.equal(stream.archived,true);
assert.deepEqual(stream.events,[]);
const deletion=compact+"?part=delete";
h.failBatchOnMatch=/DELETE FROM cloud_events/;
assert.equal((await send(deletion,f.signed)).ok,false);
assert.equal(count(),f.events.length);
assert.equal(h.raw.prepare("SELECT count(*) n FROM archived_event_ids").get()!.n,0);
objects.set(key,Uint8Array.of(0));
assert.equal((await send(deletion,f.signed)).ok,false);
assert.equal(count(),f.events.length);
objects.set(key,data);
assert.equal((await (await ok(deletion,f.signed)).json()).deleted,5000);
assert.equal(count(),1);
const interrupted=await (await ok("/api/v1/sync",{...sync,snapshot_version:1,channel:"priority"})).json();
assert.deepEqual(interrupted.remote_events,[]);
h.raw.exec("UPDATE compaction_budget SET batches=2");
assert.equal((await (await ok(deletion,f.signed)).json()).deleted,0);
assert.equal(count(),1);
h.raw.exec("UPDATE compaction_budget SET utc_day='2000-01-01'");
assert.equal((await (await ok(deletion,f.signed)).json()).deleted,1);
assert.equal(count(),0);
assert.equal((await (await ok(deletion,f.signed)).json()).deleted,0);
assert.equal(h.raw.prepare("SELECT count(*) n FROM archived_event_ids").get()!.n,f.events.length);
const signed=await (await ok(snapshot)).json();
assert.deepEqual(signed,f.signed);
const get=async(part:string)=>Buffer.from(await (await ok(snapshot+"?part="+part)).arrayBuffer()).toString("base64");
process.stdout.write(JSON.stringify({signed,snapshot:await get("snapshot"),archive:await get("archive")}));
