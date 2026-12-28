use rusqlite::Connection;
use zeroize::Zeroizing;

use super::types::StorageError;

pub(crate) fn apply_sqlcipher_key(
    conn: &Connection,
    db_key: &[u8; 32],
) -> Result<(), StorageError> {
    let key_hex = Zeroizing::new(hex::encode(db_key));
    let pragma = Zeroizing::new(format!("PRAGMA key = \"x'{}'\";", &*key_hex));
    conn.execute_batch(&pragma)?;
    // Force SQLCipher to validate page 1 MAC/header immediately on open.
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
        row.get::<_, i64>(0)
    })?;
    Ok(())
}

pub(crate) fn configure_connection(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        "PRAGMA auto_vacuum = INCREMENTAL;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;
    Ok(())
}

pub(crate) fn init_schema(conn: &Connection) -> Result<(), StorageError> {
    // A channel-wide high-water mark cannot prove that any one character is
    // complete. Replay from zero on upgrade; event_id deduplicates existing rows.
    if conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('sync_cursors'))
            AND NOT EXISTS(SELECT 1 FROM pragma_table_info('sync_cursors') WHERE name='character_uuid')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        conn.execute_batch("DROP TABLE sync_cursors")?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS events (
            local_seq            INTEGER PRIMARY KEY AUTOINCREMENT,
            event_id             TEXT    NOT NULL UNIQUE,
            character_uuid       TEXT    NOT NULL,
            channel              TEXT    NOT NULL CHECK (channel IN ('priority', 'stream')),
            event_type           TEXT    NOT NULL,
            experience_id        TEXT,
            slot_key             TEXT,
            base_revision        INTEGER,
            resolves_conflict_id TEXT,
            occurred_at          INTEGER NOT NULL,
            source_device_id     TEXT    NOT NULL,
            dek_version          INTEGER NOT NULL,
            payload_enc          BLOB    NOT NULL,
            cloud_seq            INTEGER UNIQUE,
            sync_state           TEXT    NOT NULL CHECK (sync_state IN ('pending', 'synced', 'rejected'))
        );

        CREATE INDEX IF NOT EXISTS idx_events_character_experience_seq
            ON events (character_uuid, experience_id, cloud_seq, local_seq);

        CREATE INDEX IF NOT EXISTS idx_events_character_sync_state
            ON events (character_uuid, sync_state, channel, local_seq);

        CREATE INDEX IF NOT EXISTS idx_events_sync_state
            ON events (sync_state, channel, local_seq);

        CREATE TABLE IF NOT EXISTS task_starts (
            id TEXT PRIMARY KEY,
            character TEXT,
            command TEXT NOT NULL,
            started INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
        );
        CREATE TABLE IF NOT EXISTS task_finishes (
            id TEXT PRIMARY KEY REFERENCES task_starts(id),
            status TEXT NOT NULL,
            code INTEGER,
            finished INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
        );

        CREATE TABLE IF NOT EXISTS local_tool_grants (
            event_id TEXT PRIMARY KEY
        );

        CREATE TABLE IF NOT EXISTS peer_files (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            sender TEXT NOT NULL,
            name TEXT NOT NULL,
            digest TEXT NOT NULL,
            content BLOB NOT NULL,
            UNIQUE(sender, name, digest)
        );

        CREATE TABLE IF NOT EXISTS upload_sessions (
            key TEXT PRIMARY KEY,
            metadata TEXT NOT NULL,
            sender TEXT NOT NULL,
            chat INTEGER NOT NULL,
            id TEXT NOT NULL,
            receipt TEXT,
            touched INTEGER NOT NULL DEFAULT (unixepoch())
        );

        CREATE TABLE IF NOT EXISTS file_progress (
            file_id INTEGER PRIMARY KEY REFERENCES peer_files(id) ON DELETE CASCADE,
            received INTEGER NOT NULL,
            touched INTEGER NOT NULL DEFAULT (unixepoch())
        );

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

        CREATE TABLE IF NOT EXISTS local_archives(
           character_uuid TEXT NOT NULL, cutoff INTEGER NOT NULL, signed BLOB NOT NULL,
           PRIMARY KEY(character_uuid,cutoff)
        );
        CREATE TABLE IF NOT EXISTS archived_ids(
           event_id TEXT PRIMARY KEY,character_uuid TEXT NOT NULL,experience_id TEXT
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS directory_ready(character_uuid TEXT PRIMARY KEY);
        CREATE TABLE IF NOT EXISTS committed_snapshots (
            character_uuid TEXT PRIMARY KEY, schema_version INTEGER NOT NULL,
            cutoff_cloud_seq INTEGER NOT NULL, dek_version INTEGER NOT NULL,
            state_enc BLOB NOT NULL, local_cutoff_seq INTEGER
        );
        CREATE TABLE IF NOT EXISTS fold_cache (
            character_uuid TEXT PRIMARY KEY, schema_version INTEGER NOT NULL,
            cutoff_cloud_seq INTEGER NOT NULL, dek_version INTEGER NOT NULL,
            state_enc BLOB NOT NULL, updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_fold_tail ON events(character_uuid,sync_state,cloud_seq);
        CREATE TABLE IF NOT EXISTS sync_cursors (
            character_uuid TEXT NOT NULL,
            channel        TEXT NOT NULL CHECK (channel IN ('priority', 'stream')),
            last_cloud_seq INTEGER NOT NULL,
            PRIMARY KEY(character_uuid, channel)
        );",
    )?;
    // Even a late acknowledgement can move a pending event into the cached prefix.
    for (action,row) in [("INSERT","NEW"),("UPDATE","NEW"),("UPDATE","OLD"),("DELETE","OLD")] {
        conn.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS invalidate_fold_cache_{action}_{row}
          AFTER {action} ON events WHEN {row}.sync_state='synced'
          BEGIN DELETE FROM fold_cache WHERE character_uuid={row}.character_uuid
          AND cutoff_cloud_seq >= {row}.cloud_seq; END;"))?;
    }
    for (table,filter) in [("events","AND {row}.event_type IN ('experience_created','experience_updated','event_revoked')"),("committed_snapshots","")] {
        for (action,row) in [("INSERT","NEW"),("UPDATE","NEW"),("DELETE","OLD")]{
            let condition=filter.replace("{row}",row);
            conn.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS dirty_directory_{table}_{action} AFTER {action} ON {table}
              BEGIN DELETE FROM directory_ready WHERE character_uuid={row}.character_uuid {condition}; END;"))?;
        }
    }
    Ok(())
}
