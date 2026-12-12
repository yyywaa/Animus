-- Each account's D1 ledger is the sole catalog. R2 keys use random IDs,
-- never caller-supplied names, tokens, device IDs or cross-user digests.
CREATE TABLE IF NOT EXISTS vault_objects (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('file','backup')),
  name TEXT NOT NULL,
  size INTEGER NOT NULL CHECK (size BETWEEN 0 AND 4294967296),
  digest TEXT NOT NULL,
  received INTEGER NOT NULL DEFAULT 0 CHECK (received BETWEEN 0 AND size),
  created INTEGER NOT NULL,
  UNIQUE(kind,digest,name)
);
CREATE INDEX IF NOT EXISTS vault_order ON vault_objects(created DESC, id DESC);
