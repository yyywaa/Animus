CREATE TABLE IF NOT EXISTS compaction_budget (
 utc_day TEXT PRIMARY KEY, batches INTEGER NOT NULL, reservation TEXT NOT NULL
);
-- The tombstone and deletion share one SQLite statement and transaction.
CREATE TRIGGER IF NOT EXISTS archive_event_before_delete BEFORE DELETE ON cloud_events
BEGIN
  SELECT CASE WHEN NOT EXISTS (
    SELECT 1 FROM character_snapshots WHERE character_uuid=OLD.character_uuid
      AND cutoff_cloud_seq>=OLD.cloud_seq
  ) THEN RAISE(ABORT,'no committed snapshot') END;
  INSERT INTO archived_event_ids VALUES(OLD.event_id,OLD.character_uuid,OLD.cloud_seq);
END;
