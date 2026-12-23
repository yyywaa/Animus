pub(crate) mod ledger;
mod fold;
mod search;
pub use search::{ExperienceQuery, SearchHit};

use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use animus_crypto::{EventHeader, decrypt_payload, encrypt_payload};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::core::{
    CoreState, EventEnvelope, EventPayload, ExperienceKind, ExperienceStatus, MemorySlot,
    MemoryUpdateSource, SyncChannel, normalize_experience_summary,
};

use super::backup::backup_connection_to;
use super::paths::DataPaths;
use super::schema::{apply_sqlcipher_key, configure_connection, init_schema};
use super::types::{
    AppendOutcome, DreamCommitOutcome, DreamCommitRequest, PendingExperienceSummary,
    ReencryptReport, StorageError, StoredEvent, SyncBatch, SyncState, channel_as_str, parse_channel,
};
use super::vault::{LocalVault, VaultUnlockMode};

/// Single-writer local SQLCipher-encrypted SQLite ledger with full-AAD event payload encryption.
/// Owned by the dedicated `animus-sqlite` worker thread via `StoreHandle` in async runtimes.
pub struct SqliteStore {
    conn: Connection,
    db_key: Zeroizing<[u8; 32]>,
    vault: Arc<RwLock<LocalVault>>,
}

struct RawEventRow {
    local_seq: i64,
    event_id: String,
    character_uuid: String,
    channel: String,
    event_type: String,
    experience_id: Option<String>,
    slot_key: Option<String>,
    base_revision: Option<i64>,
    resolves_conflict_id: Option<String>,
    occurred_at: i64,
    source_device_id: String,
    dek_version: i64,
    payload_enc: Vec<u8>,
    cloud_seq: Option<i64>,
    sync_state: String,
}

pub struct FileChunk {
    pub sender: String,
    pub name: String,
    pub digest: String,
    pub size: i64,
    pub offset: i64,
    pub bytes: Vec<u8>,
}

#[derive(Debug, serde::Serialize)]
pub struct PeerFile {
    pub id: i64,
    pub sender: String,
    pub name: String,
    pub digest: String,
    pub size: i64,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct InboxItem {
    pub id: String,
    pub character: String,
    pub character_uuid: String,
    pub time: i64,
    pub read: bool,
    pub text: String,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct JobHead {
    pub revision: u64,
    pub event_id: Uuid,
    pub synced: bool,
    pub local_grant: bool,
    pub job: crate::core::jobs::Job,
}

/// Node-local process metadata. Never enqueue commands for cloud sync or replay.
#[derive(serde::Serialize, Debug)]
pub struct TaskSummary {
    pub id: String,
    pub character: Option<String>,
    pub command: String,
    pub started: i64,
    pub finished: Option<i64>,
    pub status: String,
    pub code: Option<i32>,
}

impl SqliteStore {
    pub(super) fn append_file(&mut self, part: FileChunk) -> Result<i64, StorageError> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let FileChunk {
            sender,
            name,
            digest,
            size,
            offset,
            bytes,
        } = part;
        let invalid = || StorageError::CorruptData("Invalid transfer offset, size or digest".into());
        if !(0..=134_217_728).contains(&size)
            || !(0..=size).contains(&offset)
            || bytes.len() > 1_048_576
            || (bytes.is_empty() && size != 0)
            || offset + bytes.len() as i64 > size
            || digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(invalid());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM peer_files WHERE id IN
             (SELECT file_id FROM file_progress WHERE touched < unixepoch() - 86400)",
            [],
        )?;
        let prior = tx
            .query_row(
                "SELECT f.id, length(f.content), p.received FROM peer_files f
                 LEFT JOIN file_progress p ON p.file_id = f.id
                 WHERE f.sender = ?1 AND f.name = ?2 AND f.digest = ?3",
                params![sender, name, digest],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<i64>>(2)?)),
            )
            .optional()?;
        let id = match prior {
            Some((_, total, _)) if total != size => return Err(invalid()),
            Some((_, _, None)) => return Ok(size),
            Some((_, _, Some(received))) if received != offset => return Ok(received),
            Some((id, _, _)) => id,
            None if offset != 0 => return Ok(0),
            None => {
                let inserted = tx.execute(
                    "INSERT INTO peer_files(sender, name, digest, content)
                     SELECT ?1, ?2, ?3, zeroblob(?4)
                     WHERE (SELECT count(*) FROM peer_files) < 128
                       AND (SELECT coalesce(sum(length(content)), 0) FROM peer_files) + ?4 <= 536870912",
                    params![sender, name, digest, size],
                )?;
                if inserted == 0 {
                    return Err(StorageError::CorruptData("File storage full".into()));
                }
                let id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO file_progress(file_id, received) VALUES (?1, 0)",
                    [id],
                )?;
                id
            }
        };
        let next = offset + bytes.len() as i64;
        if !bytes.is_empty() {
            let mut blob = tx.blob_open("main", "peer_files", "content", id, false)?;
            blob.write_at(&bytes, offset as usize)?;
        }
        if next == size {
            let mut hash = Sha256::new();
            if size != 0 {
                let mut blob = tx.blob_open("main", "peer_files", "content", id, true)?;
                let mut buffer = vec![0u8; 65_536];
                loop {
                    let n = blob.read(&mut buffer)?;
                    if n == 0 {
                        break;
                    }
                    hash.update(&buffer[..n]);
                }
            }
            let computed: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
            if computed != digest {
                tx.execute("DELETE FROM peer_files WHERE id = ?1", [id])?;
                tx.commit()?;
                return Err(invalid());
            }
            tx.execute("DELETE FROM file_progress WHERE file_id = ?1", [id])?;
        } else {
            tx.execute(
                "UPDATE file_progress SET received = ?2, touched = unixepoch() WHERE file_id = ?1",
                params![id, next],
            )?;
        }
        tx.commit()?;
        Ok(next)
    }

    pub(super) fn receive_file(
        &mut self,
        sender: &str,
        name: &str,
        content: &[u8],
    ) -> Result<bool, StorageError> {
        use sha2::{Digest, Sha256};
        let digest: String = Sha256::digest(content)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let size = content.len() as i64;
        self.append_file(FileChunk {
            sender: sender.into(),
            name: name.into(),
            size,
            offset: 0,
            digest,
            bytes: content.to_vec(),
        })
        .map(|n| n == size)
    }

    pub(super) fn files(&self) -> Result<Vec<PeerFile>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, sender, name, digest, length(content) FROM peer_files
             WHERE id NOT IN (SELECT file_id FROM file_progress) ORDER BY id DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(PeerFile {
                id: row.get(0)?,
                sender: row.get(1)?,
                name: row.get(2)?,
                digest: row.get(3)?,
                size: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub(super) fn file_content(
        &self,
        id: i64,
        offset: i64,
        recipient: Option<String>,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT CASE WHEN length(content) = 0 THEN zeroblob(0) ELSE substr(content, ?2 + 1, 1048576) END
                 FROM peer_files
                 WHERE id = ?1
                   AND ?2 BETWEEN 0 AND length(content)
                   AND (?3 IS NULL OR sender = 'out:' || ?3)
                   AND id NOT IN (SELECT file_id FROM file_progress)",
                params![id, offset, recipient],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub(super) fn delete_file(&self, id: i64) -> Result<bool, StorageError> {
        Ok(self.conn.execute("DELETE FROM peer_files WHERE id = ?1", [id])? > 0)
    }

    pub(super) fn inbox(&self) -> Result<Vec<InboxItem>, StorageError> {
        let mut receipt_stmt = self.conn.prepare(
            "SELECT local_seq, event_id, character_uuid, channel, event_type,
                    experience_id, slot_key, base_revision, resolves_conflict_id,
                    occurred_at, source_device_id, dek_version, payload_enc,
                    cloud_seq, sync_state
             FROM events
             WHERE event_type = 'inbox_receipt'
               AND sync_state != 'rejected'",
        )?;
        let mut receipts = std::collections::HashMap::<(Uuid, Uuid), (bool, bool)>::new();
        for row in receipt_stmt.query_map([], read_raw_event_row)? {
            let Ok(stored) = self.decrypt_raw_row(row?) else {
                continue;
            };
            if let EventPayload::InboxReceipt { message_id, read } = stored.envelope.payload {
                let entry = receipts
                    .entry((stored.envelope.character_uuid, message_id))
                    .or_insert((false, false));
                if read {
                    entry.1 = true;
                } else {
                    entry.0 = true;
                }
            }
        }
        receipts.retain(|_, (has_unread, _)| *has_unread);
        if receipts.is_empty() {
            return Ok(Vec::new());
        }

        let mut revoked = std::collections::HashSet::<(Uuid, Uuid)>::new();
        let mut rev_stmt = self.conn.prepare(
            "SELECT local_seq, event_id, character_uuid, channel, event_type,
                    experience_id, slot_key, base_revision, resolves_conflict_id,
                    occurred_at, source_device_id, dek_version, payload_enc,
                    cloud_seq, sync_state
             FROM events
             WHERE event_type = 'event_revoked'
               AND sync_state != 'rejected'",
        )?;
        for row in rev_stmt.query_map([], read_raw_event_row)? {
            let Ok(stored) = self.decrypt_raw_row(row?) else {
                continue;
            };
            if let EventPayload::EventRevoked {
                target_event_ids, ..
            } = stored.envelope.payload
            {
                for target in target_event_ids {
                    revoked.insert((stored.envelope.character_uuid, target));
                }
            }
        }

        let mut msg_stmt = self.conn.prepare(
            "SELECT local_seq, event_id, character_uuid, channel, event_type,
                    experience_id, slot_key, base_revision, resolves_conflict_id,
                    occurred_at, source_device_id, dek_version, payload_enc,
                    cloud_seq, sync_state
             FROM events
             WHERE event_id = ?1
               AND character_uuid = ?2
               AND event_type = 'agent_step_completed'
               AND sync_state != 'rejected'
             LIMIT 1",
        )?;
        let mut candidates: Vec<(i64, i64, InboxItem)> = Vec::new();
        for ((char_uuid, message_id), (_, is_read)) in receipts {
            if revoked.contains(&(char_uuid, message_id)) {
                continue;
            }
            let Some(raw) = msg_stmt
                .query_row(
                    params![message_id.to_string(), char_uuid.to_string()],
                    read_raw_event_row,
                )
                .optional()?
            else {
                continue;
            };
            let local_seq = raw.local_seq;
            let Ok(stored) = self.decrypt_raw_row(raw) else {
                continue;
            };
            if let EventPayload::AgentStepCompleted { outputs, .. } = stored.envelope.payload
                && let Some(text) = outputs.into_iter().rev().find_map(|o| match o {
                    crate::core::ModelOutputItem::Message { text }
                        if !text.trim().is_empty() =>
                    {
                        Some(text)
                    }
                    _ => None,
                })
            {
                let cid_str = char_uuid.to_string();
                candidates.push((
                    stored.envelope.occurred_at,
                    local_seq,
                    InboxItem {
                        id: message_id.to_string(),
                        character: cid_str.clone(),
                        character_uuid: cid_str,
                        time: stored.envelope.occurred_at,
                        read: is_read,
                        text,
                    },
                ));
            }
        }
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        candidates.truncate(100);
        Ok(candidates.into_iter().map(|(_, _, item)| item).collect())
    }

    pub(super) fn jobs(&self, character_uuid: Uuid) -> Result<Vec<JobHead>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT e.local_seq, e.event_id, e.character_uuid, e.channel, e.event_type,
                    e.experience_id, e.slot_key, e.base_revision, e.resolves_conflict_id,
                    e.occurred_at, e.source_device_id, e.dek_version, e.payload_enc,
                    e.cloud_seq, e.sync_state,
                    EXISTS(SELECT 1 FROM local_tool_grants g WHERE g.event_id = e.event_id)
             FROM events e
             WHERE e.character_uuid = ?1
               AND e.event_type = 'job_changed'
               AND e.sync_state != 'rejected'
             ORDER BY (e.sync_state = 'pending') DESC, e.cloud_seq DESC, e.local_seq DESC",
        )?;
        let mut rows = stmt.query(params![character_uuid.to_string()])?;
        let mut result = Vec::new();
        let mut seen = std::collections::HashSet::new();
        while let Some(row) = rows.next()? {
            let raw = read_raw_event_row(row)?;
            let local_grant: bool = row.get(15)?;
            let stored = self.decrypt_raw_row(raw)?;
            if let EventPayload::JobChanged { base_revision, job } = stored.envelope.payload
                && seen.insert(job.id)
            {
                result.push(JobHead {
                    revision: base_revision.saturating_add(1),
                    event_id: stored.envelope.event_id,
                    synced: stored.sync_state == SyncState::Synced,
                    local_grant,
                    job: *job,
                });
            }
        }
        Ok(result)
    }

    pub(super) fn change_job(&mut self, event: &EventEnvelope) -> Result<bool, StorageError> {
        event.validate()?;
        let EventPayload::JobChanged { base_revision, job } = &event.payload else {
            return Ok(false);
        };
        let (header, payload_enc) = self.encrypt_envelope(event)?;
        let slot_key = job.slot_key();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let latest_base: Option<i64> = tx
            .query_row(
                "SELECT base_revision FROM events
                 WHERE character_uuid = ?1
                   AND event_type = 'job_changed'
                   AND slot_key = ?2
                   AND sync_state != 'rejected'
                 ORDER BY (sync_state = 'pending') DESC, cloud_seq DESC, local_seq DESC
                 LIMIT 1",
                params![event.character_uuid.to_string(), slot_key],
                |row| row.get(0),
            )
            .optional()?;
        let expected_base = match latest_base {
            None => 0u64,
            Some(v) => u64::try_from(v)
                .map_err(|_| StorageError::CorruptData(format!("negative job base_revision {v}")))?
                .saturating_add(1),
        };
        if expected_base != *base_revision {
            return Ok(false);
        }
        let outcome = insert_encrypted_row(&tx, &header, &payload_enc)?;
        if outcome == AppendOutcome::AlreadyExists {
            return Ok(false);
        }
        // A cloud event alone never authorizes tool execution on this device.
        if job.allow_tools && job.phase == crate::core::jobs::Phase::Ready {
            tx.execute(
                "INSERT OR IGNORE INTO local_tool_grants(event_id) VALUES (?1)",
                params![event.event_id.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    pub(super) fn task_start(&self, id: String, character: Option<String>, command: String) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO task_starts(id,character,command) VALUES (?1,?2,?3)",
            params![id, character, command],
        )?;
        Ok(())
    }

    pub(super) fn task_finish(&self, id: String, status: &str, code: Option<i32>) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO task_finishes(id,status,code) VALUES (?1,?2,?3)",
            params![id, status, code],
        )?;
        Ok(())
    }

    pub(super) fn task_list(&self) -> Result<Vec<TaskSummary>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT s.id, character, command, started, finished, coalesce(status,'unknown'), code
             FROM task_starts s LEFT JOIN task_finishes f USING(id)
             ORDER BY s.rowid DESC LIMIT 100",
        )?;
        let rows = stmt.query_map([], |row| Ok(TaskSummary {
            id: row.get(0)?, character: row.get(1)?, command: row.get(2)?,
            started: row.get(3)?, finished: row.get(4)?, status: row.get(5)?, code: row.get(6)?,
        }))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn open_in_data_dir(paths: &DataPaths) -> Result<Self, StorageError> {
        paths.ensure_dirs()?;
        let vault = LocalVault::unlock_or_init(
            &paths.root().join("vault.enc"),
            VaultUnlockMode::Auto,
        )?;
        let db_key = vault.db_key();
        Self::open_encrypted(&paths.ledger_db, db_key, Arc::new(RwLock::new(vault)))
    }

    pub fn open_encrypted(
        db_path: &Path,
        db_key: [u8; 32],
        vault: Arc<RwLock<LocalVault>>,
    ) -> Result<Self, StorageError> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let conn = Connection::open(db_path)?;
        apply_sqlcipher_key(&conn, &db_key)?;
        configure_connection(&conn)?;
        init_schema(&conn)?;
        Ok(Self {
            conn,
            db_key: Zeroizing::new(db_key),
            vault,
        })
    }

    pub fn vault(&self) -> Arc<RwLock<LocalVault>> {
        Arc::clone(&self.vault)
    }

    pub fn append_local(&mut self, event: &EventEnvelope) -> Result<AppendOutcome, StorageError> {
        event.validate()?;
        let (header, payload_enc) = self.encrypt_envelope(event)?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let outcome = insert_encrypted_row(&tx, &header, &payload_enc)?;
        tx.commit()?;
        Ok(outcome)
    }

    /// Validates revisions and lock state under the same `BEGIN IMMEDIATE` write
    /// lock as the append, so a slow Dreaming/Fix/model turn can never overwrite
    /// a concurrent manual edit or a locked slot.
    pub(super) fn commit_memory(&mut self, events: &[EventEnvelope]) -> Result<bool, StorageError> {
        let Some(first) = events.first() else {
            return Ok(false);
        };
        let char_uuid = first.character_uuid;
        let mut encrypted = Vec::with_capacity(events.len());
        for event in events {
            event.validate()?;
            if event.character_uuid != char_uuid {
                return Ok(false);
            }
            encrypted.push(self.encrypt_envelope(event)?);
        }

        let vault = Arc::clone(&self.vault);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut raw_rows = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT local_seq, event_id, character_uuid, channel, event_type,
                        experience_id, slot_key, base_revision, resolves_conflict_id,
                        occurred_at, source_device_id, dek_version, payload_enc,
                        cloud_seq, sync_state
                 FROM events
                 WHERE character_uuid = ?1
                   AND channel = 'priority'
                   AND sync_state != 'rejected'
                   AND event_type = 'memory_updated'
                   AND local_seq>coalesce((SELECT local_cutoff_seq FROM committed_snapshots WHERE character_uuid=?1),0)
                   AND (sync_state!='synced' OR cloud_seq>coalesce((SELECT cutoff_cloud_seq FROM committed_snapshots WHERE character_uuid=?1),0))
                 ORDER BY (sync_state != 'synced'), cloud_seq, local_seq",
            )?;
            for row in stmt.query_map(params![char_uuid.to_string()], read_raw_event_row)? {
                raw_rows.push(row?);
            }
        }
        let mut state = fold::committed(&tx,&vault,char_uuid)?.map(|s|s.state).unwrap_or_else(||crate::core::CoreState::new(char_uuid));
        for raw in raw_rows {
            if let Ok(stored) = decrypt_raw_row_with_vault(&vault, raw) {
                state.apply_in_place(&stored.envelope);
            }
        }

        for event in events {
            match &event.payload {
                EventPayload::MemoryUpdated {
                    slot,
                    source,
                    base_revision,
                    ..
                } => {
                    if !memory_update_allowed(&state, slot, *source, *base_revision) {
                        return Ok(false);
                    }
                    state.apply_in_place(event);
                }
                EventPayload::DreamCheckpointRecorded { .. } => {
                    state.apply_in_place(event);
                }
                _ => return Ok(false),
            }
        }

        for (header, payload_enc) in &encrypted {
            let outcome = insert_encrypted_row(&tx, header, payload_enc)?;
            if outcome == AppendOutcome::AlreadyExists {
                return Ok(false);
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// Atomically validates and commits one Dreaming unit: memory updates (or a
    /// `DreamCheckpointRecorded` progress marker) plus an optional waking-self
    /// letter pair (`ExperienceCreated` + `ExperienceUpdated`). Any stale
    /// revision, lock, revocation, duplicate batch, or failure rolls back the
    /// entire unit.
    pub(super) fn commit_dream_unit(
        &mut self,
        req: &DreamCommitRequest,
    ) -> Result<DreamCommitOutcome, StorageError> {
        if req.cancel.load(Ordering::SeqCst) {
            return Ok(DreamCommitOutcome::Cancelled);
        }
        let vault = Arc::clone(&self.vault);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let character_key = req.character_uuid.to_string();

        // Step B: load authoritative state (Priority + stream revocations).
        let mut raw_rows = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT local_seq, event_id, character_uuid, channel, event_type,
                        experience_id, slot_key, base_revision, resolves_conflict_id,
                        occurred_at, source_device_id, dek_version, payload_enc,
                        cloud_seq, sync_state
                 FROM events
                 WHERE character_uuid = ?1
                   AND sync_state != 'rejected'
                   AND (channel = 'priority' OR event_type = 'event_revoked')
                   AND local_seq>coalesce((SELECT local_cutoff_seq FROM committed_snapshots WHERE character_uuid=?1),0)
                   AND (sync_state!='synced' OR cloud_seq>coalesce((SELECT cutoff_cloud_seq FROM committed_snapshots WHERE character_uuid=?1),0))
                 ORDER BY (sync_state != 'synced'), cloud_seq, local_seq",
            )?;
            for row in stmt.query_map(params![character_key], read_raw_event_row)? {
                raw_rows.push(row?);
            }
        }
        let mut state = fold::committed(&tx,&vault,req.character_uuid)?.map(|s|s.state).unwrap_or_else(||CoreState::new(req.character_uuid));
        for raw in raw_rows {
            if let Ok(stored) = decrypt_raw_row_with_vault(&vault, raw) {
                state.apply_in_place(&stored.envelope);
            }
        }

        // Verify every digested source event is an existing non-rejected stream
        // row tied to this exact source experience (or to no experience for
        // orphan events). These rows are intentionally absent from the fold query.
        let expected_experience_id = req.source_experience_id.map(|id| id.to_string());
        for event_id in &req.digested_event_ids {
            let row: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT channel, experience_id FROM events
                     WHERE event_id = ?1 AND character_uuid = ?2 AND sync_state != 'rejected'",
                    params![event_id.to_string(), character_key],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            match row {
                Some((channel, experience_id))
                    if channel == "stream" && experience_id == expected_experience_id => {}
                _ => {
                    return Ok(DreamCommitOutcome::ConflictOrStale(
                        "digested source event missing, rejected, or from another experience"
                            .into(),
                    ));
                }
            }
        }

        // Step C: re-validate invariants against authoritative state.
        if req.digested_event_ids.is_empty() {
            return Ok(DreamCommitOutcome::ConflictOrStale(
                "empty digestion unit".into(),
            ));
        }
        let already = state.all_digested_event_ids();
        let overlap = req
            .digested_event_ids
            .iter()
            .filter(|id| already.contains(id))
            .count();
        if overlap == req.digested_event_ids.len() {
            return Ok(DreamCommitOutcome::AlreadyDigested);
        }
        if overlap > 0 {
            return Ok(DreamCommitOutcome::ConflictOrStale(
                "partial digestion overlap".into(),
            ));
        }
        if req
            .digested_event_ids
            .iter()
            .any(|id| state.revoked_event_ids.contains(id))
        {
            return Ok(DreamCommitOutcome::ConflictOrStale(
                "source event revoked".into(),
            ));
        }
        if let Some(exp_id) = req.source_experience_id
            && !state.experiences.contains_key(&exp_id)
        {
            return Ok(DreamCommitOutcome::ConflictOrStale(
                "unknown source experience".into(),
            ));
        }

        let mut seen_slots = std::collections::BTreeSet::new();
        for event in &req.memory_events {
            event.validate()?;
            if event.character_uuid != req.character_uuid {
                return Ok(DreamCommitOutcome::ConflictOrStale(
                    "memory event belongs to another character".into(),
                ));
            }
            match &event.payload {
                EventPayload::MemoryUpdated {
                    slot,
                    source,
                    base_revision,
                    digested_event_ids,
                    ..
                } => {
                    if *source != MemoryUpdateSource::Dreaming
                        || digested_event_ids.as_slice() != req.digested_event_ids.as_slice()
                        || !memory_update_allowed(&state, slot, *source, *base_revision)
                        || state.memory(slot).is_some_and(|doc| doc.locked)
                        || !seen_slots.insert(slot.clone())
                    {
                        return Ok(DreamCommitOutcome::ConflictOrStale(
                            "dream memory update is stale, locked, or invalid".into(),
                        ));
                    }
                }
                _ => {
                    return Ok(DreamCommitOutcome::ConflictOrStale(
                        "non-memory event in dream memory batch".into(),
                    ));
                }
            }
        }

        let letter = if let Some(raw) = &req.letter_summary {
            let Some(exp_id) = req.source_experience_id else {
                return Ok(DreamCommitOutcome::ConflictOrStale(
                    "letter requires a source experience".into(),
                ));
            };
            let Some(exp) = state.experiences.get(&exp_id) else {
                return Ok(DreamCommitOutcome::ConflictOrStale(
                    "unknown source experience".into(),
                ));
            };
            let ExperienceKind::Direct { peer_user_id } = &exp.kind else {
                return Ok(DreamCommitOutcome::ConflictOrStale(
                    "letter requires a Direct experience".into(),
                ));
            };
            if !state.policy.is_owner(peer_user_id) {
                return Ok(DreamCommitOutcome::ConflictOrStale(
                    "letter requires the confirmed owner".into(),
                ));
            }
            let Ok(clean) = normalize_experience_summary(raw) else {
                return Ok(DreamCommitOutcome::ConflictOrStale(
                    "invalid letter summary".into(),
                ));
            };
            if clean.is_empty() {
                return Ok(DreamCommitOutcome::ConflictOrStale(
                    "empty letter summary".into(),
                ));
            }
            Some((clean, peer_user_id.clone()))
        } else {
            None
        };

        // Step D: build the final atomic batch.
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as i64)
            .unwrap_or(0);
        let mut final_batch = Vec::new();
        if !req.memory_events.is_empty() {
            final_batch.extend(req.memory_events.iter().cloned());
        } else {
            final_batch.push(EventEnvelope::new(
                Uuid::now_v7(),
                req.character_uuid,
                now_ms,
                req.device_id.clone(),
                EventPayload::DreamCheckpointRecorded {
                    experience_id: req.source_experience_id.unwrap_or(Uuid::nil()),
                    digested_event_ids: req.digested_event_ids.clone(),
                },
            )?);
        }
        if let Some((clean, owner)) = letter {
            let letter_experience_id = Uuid::now_v7();
            final_batch.push(EventEnvelope::new(
                Uuid::now_v7(),
                req.character_uuid,
                now_ms,
                req.device_id.clone(),
                EventPayload::ExperienceCreated {
                    category: crate::core::ExperienceCategory::Conversation,
                    experience_id: letter_experience_id,
                    title: Some("给醒来的自己".into()),
                    summary: Some(clean),
                    kind: ExperienceKind::Direct {
                        peer_user_id: owner.clone(),
                    },
                    participants: std::collections::BTreeSet::from([owner]),
                    tags: std::collections::BTreeSet::from(["dream".into()]),
                },
            )?);
            final_batch.push(EventEnvelope::new(
                Uuid::now_v7(),
                req.character_uuid,
                now_ms,
                req.device_id.clone(),
                EventPayload::ExperienceUpdated {
                    stream_tip: None,
                    source_endpoint: None,
                    experience_id: letter_experience_id,
                    title: None,
                    summary: None,
                    status: Some(ExperienceStatus::Completed),
                    participants: None,
                    tags: None,
                },
            )?);
        }

        // Step E: validate, encrypt, insert, final cancel check, commit.
        let mut encrypted = Vec::with_capacity(final_batch.len());
        for event in &final_batch {
            event.validate()?;
            encrypted.push(encrypt_envelope_with_vault(&vault, event)?);
        }
        #[cfg(test)]
        let mut inserted = 0usize;
        for (header, payload_enc) in &encrypted {
            let outcome = insert_encrypted_row(&tx, header, payload_enc)?;
            if outcome == AppendOutcome::AlreadyExists {
                return Ok(DreamCommitOutcome::ConflictOrStale(
                    "dream event already exists".into(),
                ));
            }
            #[cfg(test)]
            {
                inserted += 1;
                dream_commit_test_hooks::after_insert(inserted, &req.cancel)?;
            }
        }
        if req.cancel.load(Ordering::SeqCst) {
            drop(tx);
            return Ok(DreamCommitOutcome::Cancelled);
        }
        tx.commit()?;
        Ok(DreamCommitOutcome::Committed(final_batch))
    }

    /// Validates and atomically appends multiple local pending events in one
    /// `BEGIN IMMEDIATE` transaction. Either all commit or all roll back.
    pub fn append_local_batch(
        &mut self,
        events: &[EventEnvelope],
    ) -> Result<Vec<AppendOutcome>, StorageError> {
        let mut encrypted = Vec::with_capacity(events.len());
        for event in events {
            event.validate()?;
            encrypted.push(self.encrypt_envelope(event)?);
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut outcomes = Vec::with_capacity(encrypted.len());
        for (header, payload_enc) in &encrypted {
            outcomes.push(insert_encrypted_row(&tx, header, payload_enc)?);
        }
        tx.commit()?;
        Ok(outcomes)
    }

    /// Claim a client-generated input ID in the same transaction as the input
    /// and any new experience. A retry returns its original experience ID.
    pub fn accept_chat_input(&mut self, events: &[EventEnvelope]) -> Result<Option<Uuid>, StorageError> {
        let mut encrypted = Vec::with_capacity(events.len());
        for event in events {
            event.validate()?;
            encrypted.push(self.encrypt_envelope(event)?);
        }
        let Some(input) = events.last() else {
            return Err(StorageError::CorruptData("missing chat input".into()));
        };

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior: Option<RawEventRow> = tx
            .query_row(
                "SELECT local_seq, event_id, character_uuid, channel, event_type,
                        experience_id, slot_key, base_revision, resolves_conflict_id,
                        occurred_at, source_device_id, dek_version, payload_enc,
                        cloud_seq, sync_state
                 FROM events WHERE event_id = ?1",
                [input.event_id.to_string()],
                read_raw_event_row,
            )
            .optional()?;

        if let Some(exp)=tx.query_row("SELECT experience_id FROM archived_ids WHERE event_id=? AND character_uuid=?",
            params![input.event_id.to_string(),input.character_uuid.to_string()],|r|r.get::<_,String>(0)).optional()? {
            return Uuid::parse_str(&exp).map(Some).map_err(|_|StorageError::CorruptData("invalid archive ID".into()));
        }
        if let Some(raw_row) = prior {
            let stored = decrypt_raw_row_with_vault(&self.vault, raw_row)?;
            if let (
                EventPayload::InputRecorded {
                    experience_id,
                    origin,
                    content,
                    ..
                },
                EventPayload::InputRecorded {
                    origin: new_origin,
                    content: new_text,
                    ..
                },
            ) = (stored.envelope.payload, &input.payload)
                && stored.envelope.character_uuid == input.character_uuid
                && stored.envelope.source_device_id == input.source_device_id
                && &origin == new_origin
                && &content == new_text
            {
                return Ok(Some(experience_id));
            }
            return Err(StorageError::CorruptData(
                "chat request ID reused for a different input".into(),
            ));
        }

        for (header, payload_enc) in &encrypted {
            insert_encrypted_row(&tx, header, payload_enc)?;
        }
        tx.commit()?;
        Ok(None)
    }

    pub fn apply_sync_batch(&mut self, batch: &SyncBatch) -> Result<(), StorageError> {
        // Verify AAD decryption and core invariants for all remote events before writing.
        for (_, record) in &batch.remote_events {
            let dek = self.get_dek(record.header.character_uuid, record.header.dek_version)?;
            let plaintext =
                Zeroizing::new(decrypt_payload(&dek, &record.header, &record.payload_enc)?);
            let payload: EventPayload = serde_json::from_slice(&plaintext)?;
            let envelope = EventEnvelope {
                event_id: record.header.event_id,
                character_uuid: record.header.character_uuid,
                occurred_at: record.header.occurred_at,
                source_device_id: record.header.source_device_id.clone(),
                payload,
            };
            envelope.validate()?;
            let expected_header = event_header_for_envelope(&envelope, record.header.dek_version);
            if record.header != expected_header {
                return Err(StorageError::CorruptData(
                    "event header does not match decrypted payload".to_string(),
                ));
            }
        }

        let mut conflicts = std::collections::BTreeMap::new();
        for (id, event) in &batch.conflicts {
            conflicts.insert(*id, self.encrypt_envelope(event)?);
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
            let changed = tx.execute(
                "UPDATE events SET sync_state = ?1 WHERE event_id = ?2 AND sync_state = ?3",
                params![
                    SyncState::Rejected.as_str(),
                    rejected_id.to_string(),
                    SyncState::Pending.as_str(),
                ],
            )?;
            // Concurrent retries may have observed the same pending event.
            // Only the transaction that rejected it can append its conflict.
            if changed == 1
                && let Some((header, ciphertext)) = conflicts.get(rejected_id)
            {
                insert_encrypted_row(&tx, header, ciphertext)?;
            }
        }

        for (cloud_seq, record) in &batch.remote_events {
            let seq = to_sqlite_seq(*cloud_seq)?;
            let h = &record.header;
            let base_rev = h.base_revision.map(to_sqlite_seq).transpose()?;
            tx.execute(
                "INSERT INTO events (
                    event_id, character_uuid, channel, event_type, experience_id,
                    slot_key, base_revision, resolves_conflict_id, occurred_at,
                    source_device_id, dek_version, payload_enc, cloud_seq, sync_state
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                ON CONFLICT(event_id) DO UPDATE SET
                    cloud_seq = excluded.cloud_seq,
                    sync_state = excluded.sync_state",
                params![
                    h.event_id.to_string(),
                    h.character_uuid.to_string(),
                    channel_as_str(h.channel),
                    h.event_type,
                    h.experience_id.map(|id| id.to_string()),
                    h.slot_key,
                    base_rev,
                    h.resolves_conflict_id.map(|id| id.to_string()),
                    h.occurred_at,
                    h.source_device_id,
                    i64::from(h.dek_version),
                    record.payload_enc,
                    seq,
                    SyncState::Synced.as_str(),
                ],
            )?;
        }

        if let Some((cid, new_cursor)) = batch.new_cursor {
            let cursor_i64 = to_sqlite_seq(new_cursor)?;
            tx.execute(
                "INSERT INTO sync_cursors (character_uuid, channel, last_cloud_seq)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(character_uuid, channel) DO UPDATE SET
                    last_cloud_seq = MAX(last_cloud_seq, excluded.last_cloud_seq)",
                params![cid.to_string(), channel_as_str(batch.channel), cursor_i64],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    /// Loads and decrypts all non-rejected events for `character_uuid` in canonical fold order,
    /// verifying full [`EventHeader`] AAD binding on every row.
    pub fn load_events(&self, character_uuid: Uuid) -> Result<Vec<EventEnvelope>, StorageError> {
        self.fold_rows(character_uuid,0,None)
    }

    fn fold_rows(&self,character_uuid:Uuid,after:u64,through:Option<u64>)->Result<Vec<EventEnvelope>,StorageError>{
        let mut stmt = self.conn.prepare(
            "SELECT local_seq, event_id, character_uuid, channel, event_type,
                    experience_id, slot_key, base_revision, resolves_conflict_id,
                    occurred_at, source_device_id, dek_version, payload_enc,
                    cloud_seq, sync_state
             FROM events
             WHERE character_uuid = ?1
               AND local_seq>coalesce((SELECT local_cutoff_seq FROM committed_snapshots WHERE character_uuid=?1),0)
               AND ((sync_state='synced' AND cloud_seq>max(?2,coalesce((SELECT cutoff_cloud_seq FROM committed_snapshots WHERE character_uuid=?1),0)) AND cloud_seq<=coalesce(?3,9223372036854775807)) OR (?3 IS NULL AND sync_state='pending'))
             ORDER BY
                 CASE WHEN sync_state = 'synced' THEN 0 ELSE 1 END ASC,
                 cloud_seq ASC,
                 local_seq ASC",
        )?;

        let rows = stmt.query_map(params![character_uuid.to_string(),to_sqlite_seq(after)?,through.map(to_sqlite_seq).transpose()?], read_raw_event_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(self.decrypt_raw_row(row?)?.envelope);
        }
        Ok(out)
    }

    pub fn load_for_fold(&self, character_id: &str) -> Result<Vec<EventEnvelope>, StorageError> {
        let character_uuid = resolve_character_uuid(character_id);
        self.load_events(character_uuid)
    }

    pub fn load_experience_stream(
        &self,
        character_id: &str,
        experience_id: Uuid,
    ) -> Result<Vec<EventEnvelope>, StorageError> {
        let character_uuid = resolve_character_uuid(character_id);
        let mut stmt = self.conn.prepare(
            "SELECT local_seq, event_id, character_uuid, channel, event_type,
                    experience_id, slot_key, base_revision, resolves_conflict_id,
                    occurred_at, source_device_id, dek_version, payload_enc,
                    cloud_seq, sync_state
             FROM events
             WHERE character_uuid = ?1
               AND sync_state != 'rejected'
               AND channel = 'stream'
               AND local_seq>coalesce((SELECT local_cutoff_seq FROM committed_snapshots WHERE character_uuid=?1),0)
               AND (sync_state!='synced' OR cloud_seq>coalesce((SELECT cutoff_cloud_seq FROM committed_snapshots WHERE character_uuid=?1),0))
               AND experience_id = ?2
             ORDER BY
                 CASE WHEN sync_state = 'synced' THEN 0 ELSE 1 END ASC,
                 cloud_seq ASC,
                 local_seq ASC",
        )?;

        let rows = stmt.query_map(
            params![character_uuid.to_string(), experience_id.to_string()],
            read_raw_event_row,
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(self.decrypt_raw_row(row?)?.envelope);
        }
        Ok(out)
    }

    pub fn list_pending(
        &self,
        channel: SyncChannel,
        limit: usize,
    ) -> Result<Vec<StoredEvent>, StorageError> {
        self.pending_page(channel, limit, None, None)
    }

    pub(super) fn pending_characters(
        &self,
        channel: SyncChannel,
        experiences: Option<&[Uuid]>,
    ) -> Result<Vec<Uuid>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT character_uuid FROM events
             WHERE sync_state = 'pending' AND channel = ?1
               AND (?2 IS NULL OR experience_id IN (SELECT value FROM json_each(?2)))
             UNION SELECT character_uuid FROM local_archives WHERE ?2 IS NULL",
        )?;
        let ids = experiences.map(serde_json::to_string).transpose()?;
        let rows = stmt.query_map(params![channel_as_str(channel), ids], |r| {
            r.get::<_, String>(0)
        })?;
        rows.map(|row| Uuid::parse_str(&row?).map_err(|e| StorageError::CorruptData(e.to_string())))
            .collect()
    }

    pub(super) fn pending_page(
        &self,
        channel: SyncChannel,
        limit: usize,
        character: Option<Uuid>,
        experiences: Option<&[Uuid]>,
    ) -> Result<Vec<StoredEvent>, StorageError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let ids = experiences.map(serde_json::to_string).transpose()?;
        // Keep the scoped predicate indexable by idx_events_character_sync_state.
        let scope = if character.is_some() {
            "AND character_uuid = ?3"
        } else {
            ""
        };
        let mut stmt = self.conn.prepare(&format!(
            "SELECT local_seq, event_id, character_uuid, channel, event_type,
                    experience_id, slot_key, base_revision, resolves_conflict_id,
                    occurred_at, source_device_id, dek_version, payload_enc,
                    cloud_seq, sync_state
             FROM events
             WHERE sync_state = 'pending' AND channel = ?1
               {scope}
               AND (?4 IS NULL OR experience_id IN (SELECT value FROM json_each(?4)))
             ORDER BY (event_type != 'character_policy_updated') ASC, local_seq ASC
             LIMIT ?2",
        ))?;
        let rows = stmt.query_map(
            params![
                channel_as_str(channel),
                limit,
                character.map(|id| id.to_string()),
                ids
            ],
            read_raw_event_row,
        )?;
        rows.map(|row| self.decrypt_raw_row(row?)).collect()
    }

    /// Re-encrypts normal local pending events for `character_uuid` under `new_dek_version`.
    /// Never mutates or re-signs `CharacterPolicyUpdated` (or `OwnerKeyRotated`) events;
    /// those are skipped and reported in `skipped_policy_event_ids`.
    pub fn reencrypt_pending_after_dek_rotation(
        &mut self,
        character_uuid: Uuid,
        new_dek_version: u32,
    ) -> Result<ReencryptReport, StorageError> {
        let new_dek = Zeroizing::new(self.get_dek(character_uuid, new_dek_version)?);

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        fold::invalidate_fold_cache(&tx,character_uuid)?;
        if let Some(snapshot)=fold::committed(&tx,&self.vault,character_uuid)? {
            let data=fold::seal_snapshot(&snapshot,new_dek_version,&new_dek,true)?;
            tx.execute("UPDATE committed_snapshots SET dek_version=?,state_enc=? WHERE character_uuid=?",params![new_dek_version,data,character_uuid.to_string()])?;
        }
        let pending_rows: Vec<RawEventRow> = {
            let mut stmt = tx.prepare(
                "SELECT local_seq, event_id, character_uuid, channel, event_type,
                        experience_id, slot_key, base_revision, resolves_conflict_id,
                        occurred_at, source_device_id, dek_version, payload_enc,
                        cloud_seq, sync_state
                 FROM events
                 WHERE character_uuid = ?1
                   AND sync_state = 'pending'
                   AND dek_version < ?2
                 ORDER BY local_seq ASC",
            )?;
            let mapped = stmt.query_map(
                params![character_uuid.to_string(), i64::from(new_dek_version)],
                read_raw_event_row,
            )?;
            let mut rows = Vec::new();
            for row in mapped {
                rows.push(row?);
            }
            rows
        };

        let mut reencrypted_event_ids = Vec::new();
        let mut skipped_policy_event_ids = Vec::new();

        for raw in pending_rows {
            let local_seq = raw.local_seq;
            let header = parse_header_from_raw(&raw)?;
            if is_owner_signed_policy_event(&header.event_type) {
                skipped_policy_event_ids.push(header.event_id);
                continue;
            }

            let old_dek = Zeroizing::new(get_dek_from_vault(
                &self.vault,
                header.character_uuid,
                header.dek_version,
            )?);
            let plaintext = Zeroizing::new(decrypt_payload(&old_dek, &header, &raw.payload_enc)?);

            let mut new_header = header;
            new_header.dek_version = new_dek_version;
            let new_payload_enc = encrypt_payload(&new_dek, &new_header, &plaintext)?;

            tx.execute(
                "UPDATE events SET dek_version = ?1, payload_enc = ?2 WHERE local_seq = ?3",
                params![i64::from(new_dek_version), new_payload_enc, local_seq],
            )?;
            reencrypted_event_ids.push(new_header.event_id);
        }

        tx.commit()?;
        Ok(ReencryptReport {
            reencrypted_event_ids,
            skipped_policy_event_ids,
        })
    }

    /// Aggregates local pending `stream` events grouped by `experience_id` so the UI
    /// or API can display per-project upload queues with titles and approximate byte sizes.
    pub fn list_pending_experiences(&self) -> Result<Vec<PendingExperienceSummary>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT experience_id, character_uuid, COUNT(*) AS cnt, SUM(LENGTH(payload_enc)) AS bytes
             FROM events
             WHERE sync_state = 'pending'
               AND channel = 'stream'
               AND experience_id IS NOT NULL
             GROUP BY experience_id, character_uuid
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

    fn lookup_experience_title(
        &self,
        character_id: &str,
        experience_id: Uuid,
    ) -> Result<Option<String>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT local_seq, event_id, character_uuid, channel, event_type,
                    experience_id, slot_key, base_revision, resolves_conflict_id,
                    occurred_at, source_device_id, dek_version, payload_enc,
                    cloud_seq, sync_state
             FROM events
             WHERE character_uuid = ?1
               AND experience_id = ?2
               AND channel = 'priority'
               AND sync_state != 'rejected'
             ORDER BY local_seq DESC",
        )?;
        let rows = stmt.query_map(
            params![character_id, experience_id.to_string()],
            read_raw_event_row,
        )?;
        for row in rows {
            if let Ok(stored) = self.decrypt_raw_row(row?) {
                match stored.envelope.payload {
                    EventPayload::ExperienceUpdated {
                        title: Some(t), ..
                    }
                    | EventPayload::ExperienceCreated {
                        title: Some(t), ..
                    } => return Ok(Some(t)),
                    _ => {}
                }
            }
        }
        Ok(None)
    }

    pub fn get_cursor(&self, cid: Uuid, channel: SyncChannel) -> Result<u64, StorageError> {
        let raw: Option<i64> = self
            .conn
            .query_row(
                "SELECT last_cloud_seq FROM sync_cursors WHERE character_uuid = ?1 AND channel = ?2",
                params![cid.to_string(), channel_as_str(channel)],
                |row| row.get(0),
            )
            .optional()?;

        match raw {
            None => Ok(0),
            Some(v) => u64::try_from(v)
                .map_err(|_| StorageError::CorruptData(format!("negative cursor value {v}"))),
        }
    }

    pub(super) fn usage(
        &self,
        entry: Option<crate::runtime::usage::Usage>,
    ) -> Result<Vec<crate::runtime::usage::Totals>, StorageError> {
        use crate::runtime::usage::Totals;
        if let Some(row) = entry {
            let as_sql = |n: Option<u64>| n.map(|v| v.min(i64::MAX as u64) as i64);
            self.conn.execute(
                "INSERT INTO model_usage(requested,model,input,cached,output,cost_nanos)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    row.requested,
                    row.model,
                    as_sql(row.input),
                    as_sql(row.cached),
                    as_sql(row.output),
                    as_sql(row.cost_nanos)
                ],
            )?;
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT model, count(*), sum(requested!=model), coalesce(sum(input),0),
                    coalesce(sum(cached),0), coalesce(sum(output),0),
                    coalesce(sum(cost_nanos),0), sum(input IS NULL), sum(cost_nanos IS NULL),
                    coalesce(sum(input) FILTER (WHERE cost_nanos IS NULL),0),
                    coalesce(sum(cached) FILTER (WHERE cost_nanos IS NULL),0),
                    coalesce(sum(output) FILTER (WHERE cost_nanos IS NULL),0)
             FROM model_usage WHERE month=strftime('%Y-%m','now') GROUP BY model ORDER BY model",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Totals {
                model: r.get(0)?,
                calls: r.get::<_, i64>(1)? as u64,
                redirected: r.get::<_, i64>(2)? as u64,
                input: r.get::<_, i64>(3)? as u64,
                cached: r.get::<_, i64>(4)? as u64,
                output: r.get::<_, i64>(5)? as u64,
                cost_nanos: r.get::<_, i64>(6)? as u64,
                unreported: r.get::<_, i64>(7)? as u64,
                unpriced: r.get::<_, i64>(8)? as u64,
                outstanding: [
                    r.get::<_, i64>(9)? as u64,
                    r.get::<_, i64>(10)? as u64,
                    r.get::<_, i64>(11)? as u64,
                ],
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub(super) fn media_root(&self) -> Option<std::path::PathBuf> {
        let path = Path::new(self.conn.path()?);
        path.parent().map(|p| p.join("media"))
    }

    pub(super) fn db_key(&self) -> [u8; 32] {
        *self.db_key
    }

    /// Collects non-revoked local image attachments from E2EE `AgentStepCompleted` events
    /// authored by `device_id` so `archive::create` can bundle readable workspace images.
    pub(super) fn local_media_candidates(
        &self,
        device_id: &str,
    ) -> Result<Vec<(Uuid, usize, usize, crate::core::MediaAttachment)>, StorageError> {
        let mut revoked: std::collections::HashSet<(String, Uuid)> = std::collections::HashSet::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT local_seq, event_id, character_uuid, channel, event_type,
                        experience_id, slot_key, base_revision, resolves_conflict_id,
                        occurred_at, source_device_id, dek_version, payload_enc,
                        cloud_seq, sync_state
                 FROM events
                 WHERE event_type = 'event_revoked' AND sync_state != 'rejected'",
            )?;
            let rows = stmt.query_map([], read_raw_event_row)?;
            for row in rows {
                let raw = row?;
                let char_uuid = raw.character_uuid.clone();
                if let Ok(stored) = self.decrypt_raw_row(raw)
                    && let EventPayload::EventRevoked { target_event_ids, .. } =
                        stored.envelope.payload
                {
                    for target_id in target_event_ids {
                        revoked.insert((char_uuid.clone(), target_id));
                    }
                }
            }
        }

        let mut stmt = self.conn.prepare(
            "SELECT local_seq, event_id, character_uuid, channel, event_type,
                    experience_id, slot_key, base_revision, resolves_conflict_id,
                    occurred_at, source_device_id, dek_version, payload_enc,
                    cloud_seq, sync_state
             FROM events
             WHERE source_device_id = ?1
               AND event_type = 'agent_step_completed'
               AND sync_state != 'rejected'",
        )?;
        let rows = stmt.query_map(params![device_id], read_raw_event_row)?;
        let mut out = Vec::new();
        for row in rows {
            let raw = row?;
            let char_uuid = raw.character_uuid.clone();
            let Ok(stored) = self.decrypt_raw_row(raw) else {
                continue;
            };
            let event_id = stored.envelope.event_id;
            if revoked.contains(&(char_uuid, event_id)) {
                continue;
            }
            if let EventPayload::AgentStepCompleted { tool_results, .. } = stored.envelope.payload {
                for (i, result) in tool_results.into_iter().enumerate() {
                    for (j, att) in result.attachments.into_iter().enumerate() {
                        if att.source_device_id.as_deref().is_some_and(|d| d != device_id) {
                            continue;
                        }
                        out.push((event_id, i, j, att));
                    }
                }
            }
        }
        Ok(out)
    }

    pub fn backup_to(&self, dest_path: &Path) -> Result<(), StorageError> {
        backup_connection_to(&self.conn, dest_path, &self.db_key)
    }

    pub(super) fn diagnostics(&self, rates: &str) -> Result<serde_json::Value, StorageError> {
        let pending = self.conn.query_row(
            "SELECT count(*) FROM events WHERE sync_state='pending'",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        let metered = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='model_usage')",
            [],
            |r| r.get::<_, bool>(0),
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
                [rates],
                |r| {
                    Ok(serde_json::json!({
                        "calls": r.get::<_, i64>(0)?,
                        "tokens": r.get::<_, i64>(1)?,
                        "cost_nanos": r.get::<_, i64>(2)?,
                        "unknown": r.get::<_, i64>(3)?,
                    }))
                },
            )?
        } else {
            serde_json::Value::Null
        };
        Ok(serde_json::json!({"pending": pending, "usage": usage}))
    }

    fn get_dek(&self, character_uuid: Uuid, dek_version: u32) -> Result<[u8; 32], StorageError> {
        get_dek_from_vault(&self.vault, character_uuid, dek_version)
    }

    fn encrypt_envelope(
        &self,
        event: &EventEnvelope,
    ) -> Result<(EventHeader, Vec<u8>), StorageError> {
        encrypt_envelope_with_vault(&self.vault, event)
    }

    fn decrypt_raw_row(&self, raw: RawEventRow) -> Result<StoredEvent, StorageError> {
        decrypt_raw_row_with_vault(&self.vault, raw)
    }
}

fn get_dek_from_vault(
    vault: &Arc<RwLock<LocalVault>>,
    character_uuid: Uuid,
    dek_version: u32,
) -> Result<[u8; 32], StorageError> {
    let guard = vault
        .read()
        .map_err(|_| StorageError::Vault("vault lock poisoned".to_string()))?;
    guard.get_dek(character_uuid, dek_version)
}

fn memory_update_allowed(
    state: &CoreState,
    slot: &MemorySlot,
    source: MemoryUpdateSource,
    base_revision: u64,
) -> bool {
    let cur_rev = state.memory_revision(slot);
    let cur_locked = state.memory(slot).is_some_and(|doc| doc.locked);
    cur_rev == base_revision && !(cur_locked && source != MemoryUpdateSource::Manual)
}

fn encrypt_envelope_with_vault(
    vault: &Arc<RwLock<LocalVault>>,
    event: &EventEnvelope,
) -> Result<(EventHeader, Vec<u8>), StorageError> {
    let (dek_version, dek) = {
        let guard = vault
            .read()
            .map_err(|_| StorageError::Vault("vault lock poisoned".to_string()))?;
        let (ver, key) = guard.active_dek(event.character_uuid)?;
        (ver, Zeroizing::new(key))
    };
    let header = event_header_for_envelope(event, dek_version);
    let plaintext = Zeroizing::new(serde_json::to_vec(&event.payload)?);
    let payload_enc = encrypt_payload(&dek, &header, &plaintext)?;
    Ok((header, payload_enc))
}

fn decrypt_raw_row_with_vault(
    vault: &Arc<RwLock<LocalVault>>,
    raw: RawEventRow,
) -> Result<StoredEvent, StorageError> {
    let local_seq = raw.local_seq;
    let cloud_seq = match raw.cloud_seq {
        None => None,
        Some(v) => Some(u64::try_from(v).map_err(|_| {
            StorageError::CorruptData(format!("negative cloud_seq: {v}"))
        })?),
    };
    let sync_state = SyncState::parse(&raw.sync_state)?;
    let header = parse_header_from_raw(&raw)?;
    let dek = Zeroizing::new(get_dek_from_vault(
        vault,
        header.character_uuid,
        header.dek_version,
    )?);
    let plaintext = Zeroizing::new(decrypt_payload(&dek, &header, &raw.payload_enc)?);
    let payload: EventPayload = serde_json::from_slice(&plaintext)?;

    let envelope = EventEnvelope {
        event_id: header.event_id,
        character_uuid: header.character_uuid,
        occurred_at: header.occurred_at,
        source_device_id: header.source_device_id.clone(),
        payload,
    };
    let expected_header = event_header_for_envelope(&envelope, header.dek_version);
    if header != expected_header {
        return Err(StorageError::CorruptData(
            "event header does not match decrypted payload".to_string(),
        ));
    }

    Ok(StoredEvent {
        local_seq,
        cloud_seq,
        sync_state,
        header,
        payload_enc: raw.payload_enc,
        envelope,
    })
}

pub fn payload_event_type(payload: &EventPayload) -> &'static str {
    match payload {
        EventPayload::MemoryUpdated { .. } => "memory_updated",
        EventPayload::ConflictRecorded { .. } => "conflict_recorded",
        EventPayload::ExperienceCreated { .. } => "experience_created",
        EventPayload::ExperienceUpdated { .. } => "experience_updated",
        EventPayload::InputRecorded { .. } => "input_recorded",
        EventPayload::AgentStepCompleted { .. } => "agent_step_completed",
        EventPayload::CompactCheckpoint { .. } => "compact_checkpoint",
        EventPayload::EventRevoked { .. } => "event_revoked",
        EventPayload::WakeRuleUpserted { .. } => "wake_rule_upserted",
        EventPayload::WakeRuleDeleted { .. } => "wake_rule_deleted",
        EventPayload::CharacterPolicyUpdated { .. } => "character_policy_updated",
        EventPayload::DreamCheckpointRecorded { .. } => "dream_checkpoint_recorded",
        EventPayload::OwnerKeyRotated { .. } => "owner_key_rotated",
        EventPayload::JobChanged { .. } => "job_changed",
        EventPayload::InboxReceipt { .. } => "inbox_receipt",
        EventPayload::Board { .. } => "board",
        EventPayload::SkillChanged { .. } => "skill_changed",
    }
}

pub fn event_header_for_envelope(event: &EventEnvelope, dek_version: u32) -> EventHeader {
    let base_revision = match &event.payload {
        EventPayload::MemoryUpdated { base_revision, .. }
        | EventPayload::ConflictRecorded { base_revision, .. }
        | EventPayload::CharacterPolicyUpdated { base_revision, .. }
        | EventPayload::JobChanged { base_revision, .. } => Some(*base_revision),
        _ => None,
    };
    let resolves_conflict_id = match &event.payload {
        EventPayload::MemoryUpdated {
            resolves_conflict_id,
            ..
        } => *resolves_conflict_id,
        _ => None,
    };

    EventHeader {
        event_id: event.event_id,
        character_uuid: event.character_uuid,
        channel: event.payload.sync_channel(),
        event_type: payload_event_type(&event.payload).to_string(),
        experience_id: event.payload.experience_id(),
        slot_key: event.payload.slot_key(),
        base_revision,
        resolves_conflict_id,
        occurred_at: event.occurred_at,
        source_device_id: event.source_device_id.clone(),
        dek_version,
    }
}

fn is_owner_signed_policy_event(event_type: &str) -> bool {
    matches!(
        event_type,
        "character_policy_updated" | "owner_key_rotated"
    )
}

fn resolve_character_uuid(character_id: &str) -> Uuid {
    Uuid::parse_str(character_id).unwrap_or_else(|_| crate::legacy_character_uuid(character_id))
}

fn insert_encrypted_row(
    tx: &rusqlite::Transaction<'_>,
    header: &EventHeader,
    payload_enc: &[u8],
) -> Result<AppendOutcome, StorageError> {
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM archived_ids WHERE event_id=?)",[header.event_id.to_string()],|r|r.get::<_,bool>(0))? {
        return Ok(AppendOutcome::AlreadyExists)
    }
    let base_rev = header.base_revision.map(to_sqlite_seq).transpose()?;
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO events (
            event_id, character_uuid, channel, event_type, experience_id,
            slot_key, base_revision, resolves_conflict_id, occurred_at,
            source_device_id, dek_version, payload_enc, cloud_seq, sync_state
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, ?13)",
        params![
            header.event_id.to_string(),
            header.character_uuid.to_string(),
            channel_as_str(header.channel),
            header.event_type,
            header.experience_id.map(|id| id.to_string()),
            header.slot_key,
            base_rev,
            header.resolves_conflict_id.map(|id| id.to_string()),
            header.occurred_at,
            header.source_device_id,
            i64::from(header.dek_version),
            payload_enc,
            SyncState::Pending.as_str(),
        ],
    )?;

    if inserted == 0 {
        Ok(AppendOutcome::AlreadyExists)
    } else {
        Ok(AppendOutcome::Inserted {
            local_seq: tx.last_insert_rowid(),
        })
    }
}

fn read_raw_event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawEventRow> {
    Ok(RawEventRow {
        local_seq: row.get(0)?,
        event_id: row.get(1)?,
        character_uuid: row.get(2)?,
        channel: row.get(3)?,
        event_type: row.get(4)?,
        experience_id: row.get(5)?,
        slot_key: row.get(6)?,
        base_revision: row.get(7)?,
        resolves_conflict_id: row.get(8)?,
        occurred_at: row.get(9)?,
        source_device_id: row.get(10)?,
        dek_version: row.get(11)?,
        payload_enc: row.get(12)?,
        cloud_seq: row.get(13)?,
        sync_state: row.get(14)?,
    })
}

fn parse_header_from_raw(raw: &RawEventRow) -> Result<EventHeader, StorageError> {
    let event_id = Uuid::parse_str(&raw.event_id)
        .map_err(|e| StorageError::CorruptData(format!("invalid event_id: {e}")))?;
    let character_uuid = Uuid::parse_str(&raw.character_uuid)
        .map_err(|e| StorageError::CorruptData(format!("invalid character_uuid: {e}")))?;
    let channel = parse_channel(&raw.channel)?;
    let experience_id = raw
        .experience_id
        .as_deref()
        .map(|s| {
            Uuid::parse_str(s)
                .map_err(|e| StorageError::CorruptData(format!("invalid experience_id: {e}")))
        })
        .transpose()?;
    let base_revision = raw
        .base_revision
        .map(|v| {
            u64::try_from(v)
                .map_err(|_| StorageError::CorruptData(format!("negative base_revision: {v}")))
        })
        .transpose()?;
    let resolves_conflict_id = raw
        .resolves_conflict_id
        .as_deref()
        .map(|s| {
            Uuid::parse_str(s).map_err(|e| {
                StorageError::CorruptData(format!("invalid resolves_conflict_id: {e}"))
            })
        })
        .transpose()?;
    let dek_version = u32::try_from(raw.dek_version)
        .map_err(|_| StorageError::CorruptData(format!("invalid dek_version: {}", raw.dek_version)))?;

    Ok(EventHeader {
        event_id,
        character_uuid,
        channel,
        event_type: raw.event_type.clone(),
        experience_id,
        slot_key: raw.slot_key.clone(),
        base_revision,
        resolves_conflict_id,
        occurred_at: raw.occurred_at,
        source_device_id: raw.source_device_id.clone(),
        dek_version,
    })
}

fn to_sqlite_seq(seq: u64) -> Result<i64, StorageError> {
    i64::try_from(seq).map_err(|_| StorageError::CorruptData(format!("cloud_seq overflow: {seq}")))
}

#[cfg(test)]
mod dream_commit_test_hooks {
    use std::cell::Cell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::storage::StorageError;

    #[derive(Clone, Copy)]
    pub(super) enum Hook {
        FailAfterInsert(usize),
        SetCancelAfterInsert(usize),
    }

    thread_local! {
        static HOOK: Cell<Option<Hook>> = const { Cell::new(None) };
    }

    pub(super) fn set(hook: Option<Hook>) {
        HOOK.with(|cell| cell.set(hook));
    }

    pub(super) fn after_insert(
        inserted: usize,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(), StorageError> {
        let hook = HOOK.with(|cell| cell.get());
        match hook {
            Some(Hook::FailAfterInsert(after)) if inserted >= after => Err(StorageError::CorruptData(
                "injected dream commit failure".to_string(),
            )),
            Some(Hook::SetCancelAfterInsert(after)) if inserted >= after => {
                cancel.store(true, Ordering::SeqCst);
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod dream_commit_tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use super::dream_commit_test_hooks::{Hook, set as set_hook};
    use super::*;
    use crate::core::CharacterPolicy;

    fn seed_source(prefix: &str) -> (std::path::PathBuf, SqliteStore, Uuid, Uuid, Uuid) {
        let dir = std::env::temp_dir().join(format!("animus-{prefix}-{}", Uuid::now_v7()));
        let paths = DataPaths::from_root(&dir);
        let mut store = SqliteStore::open_in_data_dir(&paths).unwrap();
        let character_uuid = Uuid::now_v7();
        store
            .vault()
            .write()
            .unwrap()
            .ensure_character_dek(character_uuid)
            .unwrap();
        let exp_id = Uuid::now_v7();
        let msg = EventEnvelope::new(
            Uuid::now_v7(),
            character_uuid,
            1_700_000_001_000,
            "mac",
            EventPayload::InputRecorded {
                experience_id: exp_id,
                origin: crate::core::InputOrigin::UserClient,
                speaker_user_id: Some("owner".into()),
                content: "FAULT_SOURCE".into(),
            },
        )
        .unwrap();
        let msg_id = msg.event_id;
        store
            .append_local_batch(&[
                EventEnvelope::new(
                    Uuid::now_v7(),
                    character_uuid,
                    1_700_000_000_000,
                    "mac",
                    EventPayload::CharacterPolicyUpdated {
                        policy: CharacterPolicy::new("owner"),
                        base_revision: 0,
                        auth_claim: None,
                    },
                )
                .unwrap(),
                EventEnvelope::new(
                    Uuid::now_v7(),
                    character_uuid,
                    1_700_000_000_500,
                    "mac",
                    EventPayload::ExperienceCreated {
                        category: crate::core::ExperienceCategory::Conversation,
                        experience_id: exp_id,
                        title: Some("Fault source".into()),
                        summary: None,
                        kind: ExperienceKind::Direct {
                            peer_user_id: "owner".into(),
                        },
                        participants: std::collections::BTreeSet::from(["owner".to_string()]),
                        tags: std::collections::BTreeSet::new(),
                    },
                )
                .unwrap(),
                msg,
            ])
            .unwrap();
        (dir, store, character_uuid, exp_id, msg_id)
    }

    #[test]
    fn committed_prefix_survives_rotation_and_cache_corruption() {
        let (dir,mut db,cid,exp,msg)=seed_source("snapshot");
        let events=db.load_events(cid).unwrap();
        db.conn.execute_batch("UPDATE events SET sync_state='synced',cloud_seq=local_seq").unwrap();
        for ch in ["priority","stream"] {
            db.conn.execute("INSERT INTO sync_cursors VALUES(?,?,3)",params![cid.to_string(),ch]).unwrap();
        }
        let mut state=db.load_core_state(cid).unwrap();
        for mutation in ["state_enc=x'ff'","schema_version=99"] {
            assert_eq!(db.conn.execute(&format!("UPDATE fold_cache SET {mutation}"),[]).unwrap(),1);
            assert_eq!(db.load_core_state(cid).unwrap(),state);
        }
        state.revoked_event_ids.insert(msg);
        state.compact_for_cutoff(&events);
        assert!(state.experiences[&exp].stream_archived);
        let snap=crate::core::CoreStateSnapshot{schema_version:1,character_uuid:cid,cutoff_cloud_seq:3,local_cutoff_seq:None,state};
        let (v,key)=db.vault.read().unwrap().active_dek(cid).unwrap();
        let data=fold::seal_snapshot(&snap,v,&key,true).unwrap();
        db.conn.execute("INSERT INTO committed_snapshots VALUES(?,1,3,?,?,NULL)",params![cid.to_string(),v,data]).unwrap();
        fold::invalidate_fold_cache(&db.conn,cid).unwrap();
        assert_eq!(db.load_state_and_events(cid).unwrap(),(snap.state.clone(),vec![]));
        let (new_v,_)=db.vault.write().unwrap().rotate_dek(cid).unwrap();
        db.reencrypt_pending_after_dek_rotation(cid,new_v).unwrap();
        assert_eq!(db.conn.query_row("SELECT dek_version FROM committed_snapshots",[],|r|r.get::<_,u32>(0)).unwrap(),new_v);
        assert_eq!(db.load_core_state(cid).unwrap(),snap.state);
        db.conn.execute("DELETE FROM events WHERE event_type='experience_created'",[]).unwrap();
        let hits=db.search_experiences(cid,ExperienceQuery{query:"Fault source".into(),..Default::default()}).unwrap();
        assert_eq!(hits[0].experience_id,exp.to_string());
        db.conn.execute("UPDATE committed_snapshots SET state_enc=x'ff'",[]).unwrap();
        assert!(db.load_core_state(cid).is_err());
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }

    fn pure_letter_request(
        character_uuid: Uuid,
        exp_id: Uuid,
        msg_id: Uuid,
    ) -> DreamCommitRequest {
        DreamCommitRequest {
            character_uuid,
            source_experience_id: Some(exp_id),
            device_id: "mac".into(),
            digested_event_ids: vec![msg_id],
            memory_events: vec![],
            letter_summary: Some("A letter".into()),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    #[test]
    fn dream_commit_fault_after_letter_created_rolls_back_every_event() {
        let (dir, mut store, cid, exp_id, msg_id) = seed_source("dream-fault");
        let before = store.load_events(cid).unwrap().len();
        let request = pure_letter_request(cid, exp_id, msg_id);
        // Pure-letter batch: checkpoint (1), ExperienceCreated (2), ExperienceUpdated (3).
        set_hook(Some(Hook::FailAfterInsert(2)));
        let result = store.commit_dream_unit(&request);
        set_hook(None);
        assert!(result.is_err(), "injected insert failure must abort the transaction");
        let events = store.load_events(cid).unwrap();
        assert_eq!(events.len(), before);
        assert!(!events.iter().any(|event| {
            matches!(event.payload, EventPayload::DreamCheckpointRecorded { .. })
                || matches!(
                    &event.payload,
                    EventPayload::ExperienceCreated { title: Some(title), .. }
                        if title == "给醒来的自己"
                )
        }));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dream_commit_cancel_after_insert_rolls_back_every_event() {
        let (dir, mut store, cid, exp_id, msg_id) = seed_source("dream-cancel");
        let before = store.load_events(cid).unwrap().len();
        let request = pure_letter_request(cid, exp_id, msg_id);
        set_hook(Some(Hook::SetCancelAfterInsert(1)));
        let result = store.commit_dream_unit(&request);
        set_hook(None);
        assert_eq!(result.unwrap(), DreamCommitOutcome::Cancelled);
        let events = store.load_events(cid).unwrap();
        assert_eq!(events.len(), before);
        assert!(!events.iter().any(|event| {
            matches!(event.payload, EventPayload::DreamCheckpointRecorded { .. })
                || matches!(
                    &event.payload,
                    EventPayload::ExperienceCreated { title: Some(title), .. }
                        if title == "给醒来的自己"
                )
        }));
        let _ = std::fs::remove_dir_all(dir);
    }
}
