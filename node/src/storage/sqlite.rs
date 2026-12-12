use std::fs;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::core::{EventEnvelope, EventPayload, SyncChannel};

use super::backup::backup_connection_to;
use super::paths::DataPaths;
use super::schema::{configure_connection, init_schema};
use super::types::{
    AppendOutcome, PendingExperienceSummary, StorageError, StoredEvent, SyncBatch, SyncState,
    channel_as_str,
};

/// Single-writer local SQLite ledger. Owned by the dedicated `animus-sqlite`
/// worker thread via `StoreHandle` in async runtimes.
pub struct SqliteStore {
    conn: Connection,
}

impl SqliteStore {
    pub fn open_in_data_dir(paths: &DataPaths) -> Result<Self, StorageError> {
        paths.ensure_dirs()?;
        Self::open(&paths.ledger_db)
    }

    pub fn open(db_path: &Path) -> Result<Self, StorageError> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let conn = Connection::open(db_path)?;
        configure_connection(&conn)?;
        init_schema(&conn)?;
        Ok(Self { conn })
    }

    pub fn append_local(&mut self, event: &EventEnvelope) -> Result<AppendOutcome, StorageError> {
        event.validate()?;

        let channel = channel_as_str(event.payload.sync_channel());
        let experience_id = event.payload.experience_id().map(|id| id.to_string());
        let payload_json = serde_json::to_string(&event.payload)?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO events (
                event_id, character_id, channel, experience_id, occurred_at,
                source_device_id, payload_json, cloud_seq, sync_state
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8)",
            params![
                event.event_id.to_string(),
                event.character_id,
                channel,
                experience_id,
                event.occurred_at,
                event.source_device_id,
                payload_json,
                SyncState::Pending.as_str(),
            ],
        )?;

        let outcome = if inserted == 0 {
            AppendOutcome::AlreadyExists
        } else {
            AppendOutcome::Inserted {
                local_seq: tx.last_insert_rowid(),
            }
        };
        tx.commit()?;
        Ok(outcome)
    }

    /// Validates and atomically appends multiple local pending events in one
    /// `BEGIN IMMEDIATE` transaction. Either all commit or all roll back.
    pub fn append_local_batch(
        &mut self,
        events: &[EventEnvelope],
    ) -> Result<Vec<AppendOutcome>, StorageError> {
        for event in events {
            event.validate()?;
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let outcomes = Self::insert_batch(&tx, events)?;
        tx.commit()?;
        Ok(outcomes)
    }

    /// Claim a client-generated input ID in the same transaction as the input
    /// and any new experience. A retry returns its original experience ID.
    pub fn accept_chat_input(&mut self, events: &[EventEnvelope]) -> Result<Option<Uuid>, StorageError> {
        for event in events {
            event.validate()?;
        }
        let Some(input) = events.last() else {
            return Err(StorageError::CorruptData("missing chat input".into()));
        };
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior: Option<(String, String, String)> = tx.query_row(
            "SELECT character_id, source_device_id, payload_json FROM events WHERE event_id = ?1",
            [input.event_id.to_string()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        ).optional()?;
        if let Some((character, device, payload)) = prior {
            if let (
                EventPayload::InputRecorded { experience_id, origin, content },
                EventPayload::InputRecorded { origin: new_origin, content: new_text, .. }
            ) = (serde_json::from_str(&payload)?, &input.payload)
                && character == input.character_id && device == input.source_device_id
                && &origin == new_origin && &content == new_text {
                return Ok(Some(experience_id));
            }
            return Err(StorageError::CorruptData("chat request ID reused for a different input".into()));
        }
        Self::insert_batch(&tx, events)?;
        tx.commit()?;
        Ok(None)
    }

    fn insert_batch(tx: &rusqlite::Transaction<'_>, events: &[EventEnvelope]) -> Result<Vec<AppendOutcome>, StorageError> {
        let mut outcomes = Vec::with_capacity(events.len());

        for event in events {
            let channel = channel_as_str(event.payload.sync_channel());
            let experience_id = event.payload.experience_id().map(|id| id.to_string());
            let payload_json = serde_json::to_string(&event.payload)?;

            let inserted = tx.execute(
                "INSERT OR IGNORE INTO events (
                    event_id, character_id, channel, experience_id, occurred_at,
                    source_device_id, payload_json, cloud_seq, sync_state
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8)",
                params![
                    event.event_id.to_string(),
                    event.character_id,
                    channel,
                    experience_id,
                    event.occurred_at,
                    event.source_device_id,
                    payload_json,
                    SyncState::Pending.as_str(),
                ],
            )?;

            if inserted == 0 {
                outcomes.push(AppendOutcome::AlreadyExists);
            } else {
                outcomes.push(AppendOutcome::Inserted {
                    local_seq: tx.last_insert_rowid(),
                });
            }
        }

        Ok(outcomes)
    }

    pub fn apply_sync_batch(&mut self, batch: &SyncBatch) -> Result<(), StorageError> {
        for (_, event) in &batch.remote_events {
            event.validate()?;
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        for ack in &batch.acked {
            let cloud_seq = to_sqlite_seq(ack.cloud_seq)?;
            tx.execute(
                "UPDATE events SET cloud_seq = ?1, sync_state = ?2 WHERE event_id = ?3",
                params![
                    cloud_seq,
                    SyncState::Synced.as_str(),
                    ack.event_id.to_string()
                ],
            )?;
        }

        for rejected_id in &batch.rejected_event_ids {
            tx.execute(
                "UPDATE events SET sync_state = ?1 WHERE event_id = ?2 AND sync_state = ?3",
                params![
                    SyncState::Rejected.as_str(),
                    rejected_id.to_string(),
                    SyncState::Pending.as_str(),
                ],
            )?;
        }

        for (cloud_seq, event) in &batch.remote_events {
            let seq = to_sqlite_seq(*cloud_seq)?;
            let channel = channel_as_str(event.payload.sync_channel());
            let experience_id = event.payload.experience_id().map(|id| id.to_string());
            let payload_json = serde_json::to_string(&event.payload)?;

            tx.execute(
                "INSERT INTO events (
                    event_id, character_id, channel, experience_id, occurred_at,
                    source_device_id, payload_json, cloud_seq, sync_state
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                ON CONFLICT(event_id) DO UPDATE SET
                    cloud_seq = excluded.cloud_seq,
                    sync_state = excluded.sync_state",
                params![
                    event.event_id.to_string(),
                    event.character_id,
                    channel,
                    experience_id,
                    event.occurred_at,
                    event.source_device_id,
                    payload_json,
                    seq,
                    SyncState::Synced.as_str(),
                ],
            )?;
        }

        if let Some(new_cursor) = batch.new_cursor {
            let cursor_i64 = to_sqlite_seq(new_cursor)?;
            tx.execute(
                "INSERT INTO sync_cursors (channel, last_cloud_seq)
                 VALUES (?1, ?2)
                 ON CONFLICT(channel) DO UPDATE SET
                    last_cloud_seq = MAX(last_cloud_seq, excluded.last_cloud_seq)",
                params![channel_as_str(batch.channel), cursor_i64],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    pub fn load_for_fold(&self, character_id: &str) -> Result<Vec<EventEnvelope>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT local_seq, event_id, character_id, occurred_at, source_device_id,
                    payload_json, cloud_seq, sync_state
             FROM events
             WHERE character_id = ?1 AND sync_state != 'rejected'
             ORDER BY
                 CASE WHEN sync_state = 'synced' THEN 0 ELSE 1 END ASC,
                 cloud_seq ASC,
                 local_seq ASC",
        )?;

        let rows = stmt.query_map(params![character_id], map_stored_event)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??.envelope);
        }
        Ok(out)
    }

    pub fn load_experience_stream(
        &self,
        character_id: &str,
        experience_id: Uuid,
    ) -> Result<Vec<EventEnvelope>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT local_seq, event_id, character_id, occurred_at, source_device_id,
                    payload_json, cloud_seq, sync_state
             FROM events
             WHERE character_id = ?1
               AND sync_state != 'rejected'
               AND channel = 'stream'
               AND experience_id = ?2
             ORDER BY
                 CASE WHEN sync_state = 'synced' THEN 0 ELSE 1 END ASC,
                 cloud_seq ASC,
                 local_seq ASC",
        )?;

        let rows = stmt.query_map(
            params![character_id, experience_id.to_string()],
            map_stored_event,
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??.envelope);
        }
        Ok(out)
    }

    pub fn list_pending(
        &self,
        channel: SyncChannel,
        limit: usize,
    ) -> Result<Vec<StoredEvent>, StorageError> {
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare(
            "SELECT local_seq, event_id, character_id, occurred_at, source_device_id,
                    payload_json, cloud_seq, sync_state
             FROM events
             WHERE sync_state = 'pending' AND channel = ?1
             ORDER BY local_seq ASC
             LIMIT ?2",
        )?;

        let rows = stmt.query_map(params![channel_as_str(channel), limit_i64], map_stored_event)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Aggregates local pending `stream` events grouped by `experience_id` so the UI
    /// or API can display per-project upload queues with titles and approximate byte sizes.
    pub fn list_pending_experiences(&self) -> Result<Vec<PendingExperienceSummary>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT experience_id, character_id, COUNT(*) AS cnt, SUM(LENGTH(payload_json)) AS bytes
             FROM events
             WHERE sync_state = 'pending'
               AND channel = 'stream'
               AND experience_id IS NOT NULL
             GROUP BY experience_id, character_id
             ORDER BY MAX(occurred_at) DESC",
        )?;

        let rows = stmt.query_map([], |row| {
            let exp_str: String = row.get(0)?;
            let character_id: String = row.get(1)?;
            let cnt: i64 = row.get(2)?;
            let bytes: i64 = row.get(3)?;
            Ok((exp_str, character_id, cnt, bytes))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (exp_str, character_id, cnt, bytes) = row?;
            let experience_id = Uuid::parse_str(&exp_str).map_err(|_| {
                StorageError::CorruptData(format!("invalid experience_id `{exp_str}`"))
            })?;
            let title = self.lookup_experience_title(&character_id, experience_id)?;
            out.push(PendingExperienceSummary {
                experience_id,
                character_id,
                title,
                pending_count: usize::try_from(cnt).unwrap_or(0),
                approx_bytes: usize::try_from(bytes).unwrap_or(0),
            });
        }
        Ok(out)
    }

    /// Lists local pending `stream` events belonging exclusively to the requested
    /// `experience_ids` set, preserving local chronological order.
    pub fn list_pending_stream_for_experiences(
        &self,
        experience_ids: &[Uuid],
        limit: usize,
    ) -> Result<Vec<StoredEvent>, StorageError> {
        if experience_ids.is_empty() {
            return Ok(Vec::new());
        }
        let wanted: std::collections::HashSet<Uuid> = experience_ids.iter().copied().collect();
        let all_pending = self.list_pending(SyncChannel::Stream, usize::MAX)?;
        let out = all_pending
            .into_iter()
            .filter(|ev| {
                ev.envelope
                    .payload
                    .experience_id()
                    .is_some_and(|id| wanted.contains(&id))
            })
            .take(limit)
            .collect();
        Ok(out)
    }

    fn lookup_experience_title(
        &self,
        character_id: &str,
        experience_id: Uuid,
    ) -> Result<Option<String>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT payload_json FROM events
             WHERE character_id = ?1
               AND experience_id = ?2
               AND channel = 'priority'
               AND sync_state != 'rejected'
             ORDER BY local_seq DESC",
        )?;
        let rows = stmt.query_map(params![character_id, experience_id.to_string()], |row| {
            row.get::<_, String>(0)
        })?;
        for row in rows {
            let raw = row?;
            if let Ok(payload) = serde_json::from_str::<crate::core::EventPayload>(&raw) {
                match payload {
                    crate::core::EventPayload::ExperienceUpdated {
                        title: Some(t), ..
                    }
                    | crate::core::EventPayload::ExperienceCreated {
                        title: Some(t), ..
                    } => return Ok(Some(t)),
                    _ => {}
                }
            }
        }
        Ok(None)
    }

    pub fn get_cursor(&self, channel: SyncChannel) -> Result<u64, StorageError> {
        let raw: Option<i64> = self
            .conn
            .query_row(
                "SELECT last_cloud_seq FROM sync_cursors WHERE channel = ?1",
                params![channel_as_str(channel)],
                |row| row.get(0),
            )
            .optional()?;

        match raw {
            None => Ok(0),
            Some(v) => u64::try_from(v)
                .map_err(|_| StorageError::CorruptData(format!("negative cursor value {v}"))),
        }
    }

    pub fn backup_to(&self, dest_path: &Path) -> Result<(), StorageError> {
        backup_connection_to(&self.conn, dest_path)
    }

    pub(super) fn diagnostics(&self, rates: &str) -> Result<serde_json::Value, StorageError> {
        let pending = self.conn.query_row(
            "SELECT count(*) FROM events WHERE sync_state='pending'", [], |row| row.get::<_,i64>(0),
        )?;
        let metered = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='model_usage')",
            [], |r| r.get::<_,bool>(0),
        )?;
        let usage = if metered {
            self.conn.query_row(
                "WITH priced AS (
                   SELECT m.input + m.output AS tokens,
                     coalesce(m.cost_nanos,
                       (m.input - m.cached)*json_extract(rate.value,'$.input') +
                       m.cached*json_extract(rate.value,'$.cached') +
                       m.output*json_extract(rate.value,'$.output')) AS estimate
                   FROM model_usage m LEFT JOIN json_each(?1) rate ON rate.key=m.model
                   WHERE m.month=strftime('%Y-%m','now')
                 )
                 SELECT count(*), coalesce(sum(tokens),0), coalesce(sum(estimate),0),
                        coalesce(sum(estimate IS NULL),0) FROM priced",
                [rates], |r| Ok(serde_json::json!({
                    "calls":r.get::<_,i64>(0)?, "tokens":r.get::<_,i64>(1)?,
                    "cost_nanos":r.get::<_,i64>(2)?, "unknown":r.get::<_,i64>(3)?,
                })),
            )?
        } else { serde_json::Value::Null };
        Ok(serde_json::json!({"pending":pending,"usage":usage}))
    }
}

fn to_sqlite_seq(seq: u64) -> Result<i64, StorageError> {
    i64::try_from(seq).map_err(|_| StorageError::CorruptData(format!("cloud_seq overflow: {seq}")))
}

fn map_stored_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<StoredEvent, StorageError>> {
    let local_seq: i64 = row.get(0)?;
    let event_id_str: String = row.get(1)?;
    let character_id: String = row.get(2)?;
    let occurred_at: i64 = row.get(3)?;
    let source_device_id: String = row.get(4)?;
    let payload_json: String = row.get(5)?;
    let cloud_seq_raw: Option<i64> = row.get(6)?;
    let sync_state_raw: String = row.get(7)?;

    let parsed = (|| -> Result<StoredEvent, StorageError> {
        let event_id = Uuid::parse_str(&event_id_str)
            .map_err(|e| StorageError::CorruptData(format!("invalid event_id: {e}")))?;
        let payload: EventPayload = serde_json::from_str(&payload_json)?;
        let cloud_seq = match cloud_seq_raw {
            None => None,
            Some(v) => Some(u64::try_from(v).map_err(|_| {
                StorageError::CorruptData(format!("negative cloud_seq: {v}"))
            })?),
        };
        let sync_state = SyncState::parse(&sync_state_raw)?;
        Ok(StoredEvent {
            local_seq,
            cloud_seq,
            sync_state,
            envelope: EventEnvelope {
                event_id,
                character_id,
                occurred_at,
                source_device_id,
                payload,
            },
        })
    })();

    Ok(parsed)
}
