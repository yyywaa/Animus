const PART = 4 * 1024 * 1024;
const MAX = 4 * 1024 * 1024 * 1024;
const HASH = /^[0-9a-f]{64}$/;
const ID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

type Entry = {
  id: string;
  kind: "file" | "backup";
  name: string;
  size: number;
  digest: string;
  received: number;
  created: number;
};

const refuse = (status: number, error: string) => Response.json({ error }, { status });
const key = (entry: Entry, index: number) => `animus/v1/${entry.id}/${index}`;

async function begin(request: Request, db: D1Database) {
  const size = Number(request.headers.get("Content-Length"));
  if (!Number.isInteger(size) || size < 1 || size > 4096) return refuse(413, "Invalid metadata size");
  const body: Partial<Entry> | null = await request.json<Partial<Entry>>().catch(() => null);
  if (!body || !Number.isSafeInteger(body.size) || typeof body.size !== "number" ||
      body.size < 0 || body.size > MAX || typeof body.name !== "string" ||
      !body.name.trim() || body.name.length > 255 || /^[.]{1,2}$|[/\\:\x00-\x1f]/.test(body.name) ||
      (body.kind !== "file" && body.kind !== "backup") ||
      (body.kind === "backup" && !body.name.endsWith(".animus")) ||
      typeof body.digest !== "string" || !HASH.test(body.digest)) {
    return refuse(400, "Invalid metadata");
  }
  // Idempotent begin: a lost response never requires a new transfer.
  await db.prepare(
    "INSERT OR IGNORE INTO vault_objects(id,kind,name,size,digest,created) VALUES (?1,?2,?3,?4,?5,?6)",
  ).bind(crypto.randomUUID(), body.kind, body.name, body.size, body.digest, Date.now()).run();
  const entry = await db.prepare(
    "SELECT * FROM vault_objects WHERE kind=?1 AND digest=?2 AND name=?3",
  ).bind(body.kind, body.digest, body.name).first<Entry>();
  if (!entry || entry.size !== body.size) return refuse(409, "Inconsistent transfer");
  return Response.json(entry);
}

export async function handleVault(request: Request, url: URL, db: D1Database, bucket: R2Bucket) {
  const path = url.pathname.split("/");
  if (path.length === 4) {
    if (request.method === "POST") return begin(request, db);
    if (request.method !== "GET") return refuse(405, "GET or POST required");
    const page = Number(url.searchParams.get("page") ?? "0");
    if (!Number.isSafeInteger(page) || page < 0 || page > 1000000) return refuse(400, "Invalid page");
    const entries = await db.prepare(
      "SELECT * FROM vault_objects ORDER BY created DESC,id DESC LIMIT 50 OFFSET ?1",
    ).bind(page * 50).all<Entry>();
    return Response.json(entries.results, { headers: { "Cache-Control": "private, no-store" } });
  }

  const id = path[4];
  if (!id || !ID.test(id) || path.length > 6) return refuse(404, "Unknown object");
  const entry = await db.prepare("SELECT * FROM vault_objects WHERE id=?1").bind(id).first<Entry>();
  if (!entry) return refuse(404, "Unknown object");
  if (path.length === 5 && request.method === "GET") return Response.json(entry);
  const part = path[5];
  if (!part || !/^\d{1,4}$/.test(part)) return refuse(400, "Invalid part");
  const index = Number(part);
  const offset = index * PART;
  if (offset >= entry.size) return refuse(416, "Out of range");
  const length = Math.min(PART, entry.size - offset);
  const objectKey = key(entry, index);
  if (request.method === "GET") {
    if (entry.received !== entry.size) return refuse(409, "Transfer incomplete");
    const object = await bucket.get(objectKey);
    if (!object || object.size !== length) return refuse(404, "Part unavailable");
    return new Response(object.body, { headers: {
      "Content-Type": "application/octet-stream",
      "Cache-Control": "private, no-store",
      "Content-Length": String(object.size),
      "X-Content-SHA256": object.customMetadata?.digest ?? "",
    } });
  }
  if (request.method !== "PUT") return refuse(405, "GET or PUT required");
  const digest = request.headers.get("X-Content-SHA256");
  if (!request.body || Number(request.headers.get("Content-Length")) !== length ||
      !digest || !HASH.test(digest)) return refuse(400, "Expected exact length and SHA-256");
  if (offset > entry.received) return refuse(409, "Out of order");
  // Stream a fixed-size body to R2. If a response was lost after R2 committed
  // but before D1 advanced, the next PUT repairs the offset without overwriting.
  const written = await bucket.put(objectKey, request.body, {
    sha256: digest, customMetadata: { digest }, onlyIf: { etagDoesNotMatch: "*" },
  });
  const existing = written ?? await bucket.head(objectKey);
  if (existing?.customMetadata?.digest !== digest || existing.size !== length) {
    return refuse(409, "Conflicting bytes");
  }
  await db.prepare(
    "UPDATE vault_objects SET received=?1 WHERE id=?2 AND received=?3",
  ).bind(offset + length, id, offset).run();
  const updated = await db.prepare("SELECT received FROM vault_objects WHERE id=?1").bind(id).first<{ received: number }>();
  return Response.json({ next: updated?.received });
}
