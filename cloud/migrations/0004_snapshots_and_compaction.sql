CREATE TABLE IF NOT EXISTS archived_experiences (
  character_uuid TEXT NOT NULL,
  experience_id TEXT NOT NULL,
  cutoff_cloud_seq INTEGER NOT NULL,
  PRIMARY KEY(character_uuid,experience_id)
);
