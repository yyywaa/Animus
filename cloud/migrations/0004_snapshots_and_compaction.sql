CREATE TABLE IF NOT EXISTS archived_experiences (
  character_uuid TEXT NOT NULL,
  experience_id TEXT NOT NULL,
  cutoff_cloud_seq INTEGER NOT NULL,
  PRIMARY KEY(character_uuid,experience_id)
);

CREATE TABLE IF NOT EXISTS character_snapshots (
 character_uuid TEXT PRIMARY KEY,
 cutoff_cloud_seq INTEGER NOT NULL,
 dek_version INTEGER NOT NULL,
 r2_key TEXT NOT NULL,
 snapshot_sha256 TEXT NOT NULL,
 archive_r2_key TEXT NOT NULL,
 archive_sha256 TEXT NOT NULL,
 manifest_json TEXT NOT NULL,
 owner_sig TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS archived_event_ids (
 event_id TEXT PRIMARY KEY, character_uuid TEXT NOT NULL, cloud_seq INTEGER NOT NULL
) WITHOUT ROWID;
