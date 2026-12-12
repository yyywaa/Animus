use rusqlite::Connection;

use super::types::StorageError;

pub(crate) fn configure_connection(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;
    Ok(())
}

pub(crate) fn init_schema(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS events (
            local_seq        INTEGER PRIMARY KEY AUTOINCREMENT,
            event_id         TEXT    NOT NULL UNIQUE,
            character_id     TEXT    NOT NULL,
            channel          TEXT    NOT NULL CHECK (channel IN ('priority', 'stream')),
            experience_id    TEXT,
            occurred_at      INTEGER NOT NULL,
            source_device_id TEXT    NOT NULL,
            payload_json     TEXT    NOT NULL,
            cloud_seq        INTEGER UNIQUE,
            sync_state       TEXT    NOT NULL CHECK (sync_state IN ('pending', 'synced', 'rejected'))
        );

        CREATE INDEX IF NOT EXISTS idx_events_character_experience_seq
            ON events (character_id, experience_id, cloud_seq, local_seq);

        CREATE TABLE IF NOT EXISTS model_usage (
            id INTEGER PRIMARY KEY,
            month TEXT NOT NULL DEFAULT (strftime('%Y-%m','now')),
            requested TEXT NOT NULL,
            model TEXT NOT NULL,
            input INTEGER,
            cached INTEGER,
            output INTEGER,
            cost_nanos INTEGER
        );
        CREATE INDEX IF NOT EXISTS model_usage_month ON model_usage(month, model);

        CREATE INDEX IF NOT EXISTS idx_events_character_sync_state
            ON events (character_id, sync_state, channel, local_seq);

        CREATE INDEX IF NOT EXISTS idx_events_sync_state
            ON events (sync_state, channel, local_seq);

        CREATE TABLE IF NOT EXISTS sync_cursors (
            channel        TEXT    PRIMARY KEY CHECK (channel IN ('priority', 'stream')),
            last_cloud_seq INTEGER NOT NULL
        );",
    )?;
    Ok(())
}
