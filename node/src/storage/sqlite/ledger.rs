use super::*;
use crate::core::{
    CORE_STATE_SNAPSHOT_VERSION, CoreStateSnapshot, ExperienceCategory, ExperienceStatus,
    jobs::Phase,
};
use crate::storage::{EncryptedEventWire, archive};
use animus_crypto::{CompactionManifest, HybridSignature, HybridVerifyKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct Signed {
    pub manifest: CompactionManifest,
    pub owner_sig: HybridSignature,
    pub owner_pk: animus_crypto::HybridVerifyKey,
}
#[derive(Clone)]
pub(crate) struct Package {
    pub signed: Signed,
    pub snapshot: Vec<u8>,
    pub archive: Vec<u8>,
}
#[derive(Serialize, Default)]
pub(crate) struct Preview {
    pub rows: usize,
    pub cutoff: u64,
    pub blocked: Option<String>,
    #[serde(skip)]
    pub package: Option<Package>,
}
pub(crate) struct Prepare {
    pub cid: Uuid,
    pub local: bool,
    pub stale_before: Option<i64>,
    pub dry_run: bool,
}
fn invalid(reason: &str) -> StorageError {
    StorageError::CorruptData(reason.into())
}
fn hash(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}
impl SqliteStore {
    pub(crate) fn ledger_sizes(&self) -> Result<Vec<(Uuid, i64)>, StorageError> {
        let mut stmt=self.conn.prepare("SELECT character_uuid,sum(bytes) FROM (
            SELECT character_uuid,length(payload_enc) AS bytes FROM events WHERE sync_state!='rejected'
            UNION ALL SELECT character_uuid,0 FROM committed_snapshots
        ) GROUP BY character_uuid ORDER BY sum(bytes) DESC")?;
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
            .map(|r| {
                let (id, n) = r?;
                Ok((
                    Uuid::parse_str(&id).map_err(|_| invalid("invalid role id"))?,
                    n,
                ))
            })
            .collect()
    }
    pub(crate) fn ledger_cutoff(&mut self, cid: Uuid) -> Result<u64, StorageError> {
        let row=self.conn.query_row("SELECT cutoff_cloud_seq,local_cutoff_seq FROM committed_snapshots WHERE character_uuid=?",[cid.to_string()],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,Option<i64>>(1)?))).optional()?;
        match row {
            Some((_, Some(cut))) => {
                self.restore_for_cloud(cid, cut)?;
                Ok(0)
            }
            Some((seq, None)) => Ok(seq as u64),
            None => Ok(0),
        }
    }
    // A local sequence cannot be presented as a D1 sequence. Restore the exact
    // encrypted records in one transaction so normal owner-policy bootstrap,
    // deduplication and conflict handling still run on first cloud contact.
    fn restore_for_cloud(&mut self, cid: Uuid, cut: i64) -> Result<(), StorageError> {
        let root = Path::new(self.conn.path().ok_or_else(|| invalid("missing path"))?)
            .parent()
            .ok_or_else(|| invalid("missing root"))?
            .to_path_buf();
        let vault = self.vault.read().map_err(|_| invalid("vault lock"))?;
        let owner = vault
            .user_signing_key()
            .ok_or_else(|| invalid("missing owner key"))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = cid.to_string();
        let mut last = 0;
        {
            let mut stmt = tx.prepare(
                "SELECT signed FROM local_archives WHERE character_uuid=? ORDER BY cutoff",
            )?;
            for entry in stmt.query_map([&id], |r| r.get::<_, Vec<u8>>(0))? {
                let signed: Signed = serde_json::from_slice(&entry?)?;
                let m = signed.manifest;
                m.verify(owner.verify_key(), &signed.owner_sig)?;
                let seq = m.cutoff_cloud_seq;
                let version = m.dek_version;
                let file = format!(
                    "compact-{seq}-{}.tar.zst.enc",
                    hex::encode(m.archive_sha256)
                );
                let archive = fs::read(root.join("archives").join(&id).join(file))?;
                if hash(&archive) != m.archive_sha256 || cid != m.character_uuid {
                    return Err(invalid("invalid local archive"));
                }
                let key = Zeroizing::new(vault.get_dek(cid, version)?);
                let bytes = archive::cold_unpack(
                    &root,
                    &key,
                    format!("animus/archive/v1/{cid}/{seq}/{version}").as_bytes(),
                    &archive,
                )?;
                let (base, records, snapshot): (i64, Vec<(i64, EncryptedEventWire)>, Vec<u8>) =
                    serde_json::from_slice(&bytes)?;
                if base != last
                    || hash(&snapshot) != m.snapshot_sha256
                    || records.len() as u64 != m.prefix_event_count
                {
                    return Err(invalid("incomplete archive chain"));
                }
                for (local_seq, wire) in records {
                    let record = wire.into_record().map_err(StorageError::CorruptData)?;
                    let h = &record.header;
                    if h.character_uuid != cid || local_seq <= last {
                        return Err(invalid("archive order"));
                    }
                    tx.execute("INSERT INTO events(local_seq,event_id,character_uuid,channel,event_type,experience_id,slot_key,base_revision,resolves_conflict_id,occurred_at,source_device_id,dek_version,payload_enc,sync_state)
                        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,'pending')",params![local_seq,h.event_id.to_string(),id,channel_as_str(h.channel),h.event_type,h.experience_id.map(|x|x.to_string()),h.slot_key,h.base_revision.map(to_sqlite_seq).transpose()?,h.resolves_conflict_id.map(|x|x.to_string()),h.occurred_at,h.source_device_id,h.dek_version,record.payload_enc])?;
                    last = local_seq;
                }
                if last != to_sqlite_seq(seq)? {
                    return Err(invalid("archive cutoff mismatch"));
                }
            }
        }
        if last != cut {
            return Err(invalid("missing cold archive"));
        }
        for table in ["committed_snapshots", "archived_ids", "local_archives"] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE character_uuid=?"),
                [&id],
            )?;
        }
        if tx.table_exists(None, "search_progress")? {
            tx.execute("DELETE FROM search_progress", [])?;
        }
        fold::invalidate_fold_cache(&tx, cid)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn prepare_ledger(&self, request: Prepare) -> Result<Preview, StorageError> {
        let Prepare {
            cid,
            local,
            stale_before,
            dry_run,
        } = request;
        let blocked = |s: &str| {
            Ok(Preview {
                blocked: Some(s.to_string()),
                ..Default::default()
            })
        };
        let previous = fold::committed(&self.conn, &self.vault, cid)?;
        let floor = previous.as_ref().map_or(0, |s| {
            s.local_cutoff_seq.unwrap_or(s.cutoff_cloud_seq as i64)
        });
        if previous
            .as_ref()
            .is_some_and(|s| s.local_cutoff_seq.is_some() != local)
        {
            return blocked("ledger mode changed");
        }
        let priority = self.get_cursor(cid, SyncChannel::Priority)?;
        let stream = self.get_cursor(cid, SyncChannel::Stream)?;
        let bound = if local {
            if priority!=0||stream!=0||self.conn.query_row("SELECT EXISTS(SELECT 1 FROM events WHERE character_uuid=? AND sync_state!='pending')",[cid.to_string()],|r|r.get::<_,bool>(0))?{return blocked("cloud history present")}
            i64::MAX
        } else {
            to_sqlite_seq(priority.min(stream))?
        };
        let full = self.load_core_state(cid)?;
        if !full.open_conflicts.is_empty() || full.wake_rules.values().any(|w| w.enabled) {
            return blocked("unresolved conflict or enabled wake rule");
        }
        // Pending completions and Dreaming checkpoints cannot authorize deleting synced history.
        let certified = if local {
            full.clone()
        } else {
            let base = previous
                .as_ref()
                .map(|s| s.state.clone())
                .unwrap_or_else(|| CoreState::new(cid));
            CoreState::fold_from(
                base,
                &self.fold_rows(cid, floor as u64, Some(bound as u64))?,
            )
        };
        if !certified.open_conflicts.is_empty() || certified.wake_rules.values().any(|w| w.enabled)
        {
            return blocked("unconfirmed resolution");
        }
        let mut stmt=self.conn.prepare("SELECT local_seq,event_id,character_uuid,channel,event_type,experience_id,slot_key,base_revision,resolves_conflict_id,occurred_at,source_device_id,dek_version,payload_enc,cloud_seq,sync_state
 FROM events WHERE character_uuid=?1 AND ((?2 AND local_seq>?3) OR (NOT ?2 AND sync_state='synced' AND cloud_seq>?3 AND cloud_seq<=?4)) ORDER BY cloud_seq,local_seq")?;
        let mut state = previous.map_or_else(|| CoreState::new(cid), |s| s.state);
        let mut records = vec![];
        let mut events = vec![];
        let mut digest = Sha256::new();
        let mut cut = 0;
        let mut bytes = 0usize;
        for raw in stmt.query_map(
            params![cid.to_string(), local, floor, bound],
            read_raw_event_row,
        )? {
            let row = self.decrypt_raw_row(raw?)?;
            let e = &row.envelope;
            // These projections still read raw events, including job result streams.
            if matches!(
                e.payload,
                EventPayload::Board { .. }
                    | EventPayload::InboxReceipt { .. }
                    | EventPayload::JobChanged { .. }
            ) {
                break;
            }
            if let Some(id) = e.payload.experience_id() {
                let Some(saved) = certified.experiences.get(&id) else {
                    break;
                };
                if saved.status != ExperienceStatus::Completed
                    && !stale_before.is_some_and(|t| saved.last_active_at < t)
                {
                    break;
                }
                let Some(exp) = full.experiences.get(&id) else {
                    break;
                };
                if exp.status != ExperienceStatus::Completed
                    && !stale_before.is_some_and(|t| exp.last_active_at < t)
                {
                    break;
                }
                if full.jobs.values().any(|j| {
                    j.experience_id == id && !matches!(j.phase, Phase::Done | Phase::Cancelled)
                }) {
                    break;
                }
            }
            if e.payload.sync_channel() == SyncChannel::Stream
                && !certified.revoked_event_ids.contains(&e.event_id)
                && !certified.dream_digested_event_ids.contains(&e.event_id)
            {
                break;
            }
            // Keep each upload within Worker memory limits, even with JSON/base64 overhead.
            bytes += row.payload_enc.len() + 512;
            if bytes > 8 * 1024 * 1024 || events.len() >= 10000 {
                break;
            }
            cut = if local {
                row.local_seq as u64
            } else {
                row.cloud_seq
                    .ok_or_else(|| invalid("missing cloud sequence"))?
            };
            digest.update(e.event_id.as_bytes());
            records.push((cut, EncryptedEventWire::from_stored(&row)));
            state.apply_in_place(e);
            events.push(row.envelope);
        }
        if events.is_empty() {
            return blocked("no eligible prefix");
        }
        if !state.open_conflicts.is_empty()
            || state.policy.owner_user_id != full.policy.owner_user_id
        {
            return blocked("incomplete conflict or ownership transition");
        }
        let mut preview = Preview {
            rows: events.len(),
            cutoff: cut,
            ..Default::default()
        };
        let vault = self.vault.read().map_err(|_| invalid("vault lock"))?;
        let Some(owner) = vault.user_signing_key() else {
            return blocked("owner key required");
        };
        if owner.user_id() != full.policy.owner_user_id {
            return blocked("owner mismatch");
        }
        if dry_run {
            return Ok(preview);
        }
        let (v, key) = vault.active_dek(cid)?;
        let key = Zeroizing::new(key);
        state.compact_for_cutoff(&events);
        let snap = CoreStateSnapshot {
            schema_version: CORE_STATE_SNAPSHOT_VERSION,
            character_uuid: cid,
            cutoff_cloud_seq: if local { 0 } else { cut },
            local_cutoff_seq: local.then_some(cut as i64),
            state,
        };
        let snapshot = fold::seal_snapshot(&snap, v, &key, true)?;
        let root = Path::new(self.conn.path().ok_or_else(|| invalid("missing path"))?)
            .parent()
            .ok_or_else(|| invalid("missing root"))?;
        let binding = format!("animus/archive/v1/{cid}/{cut}/{v}");
        let archive = archive::cold_pack(
            root,
            &key,
            binding.as_bytes(),
            &serde_json::to_vec(&(floor, &records, &snapshot))?,
        )?;
        let manifest = CompactionManifest {
            character_uuid: cid,
            cutoff_cloud_seq: cut,
            prefix_event_count: events.len() as u64,
            prefix_digest: digest.finalize().into(),
            snapshot_sha256: hash(&snapshot),
            archive_sha256: hash(&archive),
            issued_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64,
            dek_version: v,
        };
        let signed = Signed {
            owner_sig: manifest.sign(owner),
            owner_pk: owner.verify_key().clone(),
            manifest,
        };
        drop(vault);
        let package = Package {
            signed,
            snapshot,
            archive,
        };
        self.verify_package(&package, local)?;
        preview.package = Some(package);
        Ok(preview)
    }

    fn verify_package(&self, p: &Package, local: bool) -> Result<CoreStateSnapshot, StorageError> {
        let m = &p.signed.manifest;
        let cid = m.character_uuid;
        let cut = m.cutoff_cloud_seq;
        let vault = self.vault.read().map_err(|_| invalid("vault lock"))?;
        let owner_id = animus_crypto::compute_user_id(&p.signed.owner_pk);
        // Owned peers without the root signing key pin the key to their
        // verified device delegation at the transport boundary.
        if vault.user_id().is_some_and(|id| id != owner_id)
            || (local && vault.user_signing_key().is_none())
        {
            return Err(invalid("untrusted snapshot owner"));
        }
        m.verify(&p.signed.owner_pk, &p.signed.owner_sig)?;
        if cut == 0
            || hash(&p.snapshot) != m.snapshot_sha256
            || hash(&p.archive) != m.archive_sha256
        {
            return Err(invalid("snapshot object mismatch"));
        }
        let key = Zeroizing::new(vault.get_dek(cid, m.dek_version)?);
        let snap = fold::open_snapshot(
            cid,
            if local { 0 } else { cut },
            m.dek_version,
            &key,
            &p.snapshot,
            true,
        )?;
        if snap.local_cutoff_seq != local.then_some(to_sqlite_seq(cut)?)
            || snap.state.policy.owner_user_id != owner_id
        {
            return Err(invalid("snapshot identity mismatch"));
        }
        let root = Path::new(self.conn.path().ok_or_else(|| invalid("missing path"))?)
            .parent()
            .ok_or_else(|| invalid("missing root"))?;
        let name = format!("compact-{cut}-{}", hex::encode(m.archive_sha256));
        archive::persist_cold(root, cid, &format!("{name}.tar.zst.enc"), &p.archive)?;
        archive::persist_cold(root, cid, &format!("{name}.snapshot.enc"), &p.snapshot)?;
        archive::persist_cold(
            root,
            cid,
            &format!("{name}.json"),
            &serde_json::to_vec(&p.signed)?,
        )?;
        Ok(snap)
    }

    pub(crate) fn adopt_ledger(&mut self, p: Package, local: bool) -> Result<(), StorageError> {
        let snap = self.verify_package(&p, local)?;
        let m = &p.signed.manifest;
        let cid = m.character_uuid;
        let cut = to_sqlite_seq(m.cutoff_cloud_seq)?;
        if self
            .conn
            .query_row("PRAGMA auto_vacuum", [], |r| r.get::<_, i32>(0))?
            == 0
        {
            self.conn
                .execute_batch("PRAGMA auto_vacuum=INCREMENTAL; VACUUM;")?;
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = fold::committed(&tx, &self.vault, cid)?;
        if let Some(prev) = old {
            if prev.local_cutoff_seq.is_some() != local
                || prev
                    .local_cutoff_seq
                    .unwrap_or(prev.cutoff_cloud_seq as i64)
                    > cut
            {
                return Err(invalid("snapshot rollback"));
            }
            if prev
                .local_cutoff_seq
                .unwrap_or(prev.cutoff_cloud_seq as i64)
                == cut
            {
                if prev.state != snap.state {
                    return Err(invalid("conflicting cutoff"));
                }
                return Ok(());
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO committed_snapshots VALUES(?,?,?,?,?,?)",
            params![
                cid.to_string(),
                snap.schema_version,
                to_sqlite_seq(snap.cutoff_cloud_seq)?,
                m.dek_version,
                p.snapshot,
                snap.local_cutoff_seq
            ],
        )?;
        fold::invalidate_fold_cache(&tx, cid)?;
        if !local {
            for channel in ["priority", "stream"] {
                tx.execute("INSERT INTO sync_cursors VALUES(?,?,?) ON CONFLICT(character_uuid,channel) DO UPDATE SET last_cloud_seq=max(last_cloud_seq,excluded.last_cloud_seq)",params![cid.to_string(),channel,cut])?;
            }
        }
        let covered = "character_uuid=?1 AND ((?2 AND local_seq<=?3 AND sync_state='pending') OR (NOT ?2 AND sync_state='synced' AND cloud_seq<=?3))";
        let id = cid.to_string();
        let args = params![id, local, cut];
        if local {
            tx.execute(
                "INSERT INTO local_archives VALUES(?,?,?)",
                params![id, cut, serde_json::to_vec(&p.signed)?],
            )?;
            let mut digest = Sha256::new();
            let mut stmt = tx.prepare(&format!(
                "SELECT event_id FROM events WHERE {covered} ORDER BY local_seq"
            ))?;
            let mut count = 0;
            for row in stmt.query_map(args, |r| r.get::<_, String>(0))? {
                digest.update(
                    Uuid::parse_str(&row?)
                        .map_err(|_| invalid("invalid event id"))?
                        .as_bytes(),
                );
                count += 1;
            }
            if count != m.prefix_event_count
                || <[u8; 32]>::from(digest.finalize()) != m.prefix_digest
            {
                return Err(invalid("local prefix changed"));
            }
        }
        tx.execute(&format!("INSERT OR IGNORE INTO archived_ids SELECT event_id,character_uuid,experience_id FROM events WHERE {covered}"),args)?;
        if tx.table_exists(None, "experience_text")? {
            tx.execute(&format!("DELETE FROM experience_text WHERE rowid IN(SELECT local_seq FROM events WHERE {covered})"),args)?;
        }
        tx.execute(&format!("DELETE FROM events WHERE {covered}"), args)?;
        tx.commit()?;
        // SQLite emits one result row per reclaimed page. Stepping just once
        // leaves almost all empty pages in the main SQLCipher file.
        {
            let mut stmt = self.conn.prepare("PRAGMA incremental_vacuum")?;
            let mut rows = stmt.query([])?;
            while rows.next()?.is_some() {}
        }
        self.conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);")?;
        Ok(())
    }
}

#[derive(Serialize, Default, Debug)]
pub(crate) struct StreamEvictionPreview {
    pub rows: usize,
    pub bytes: usize,
    pub experiences: Vec<Uuid>,
    pub blocked: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct DreamStreamArchiveManifest {
    character_uuid: Uuid,
    experience_ids: Vec<Uuid>,
    event_count: u64,
    event_digest: [u8; 32],
    archive_sha256: [u8; 32],
    issued_at: i64,
    dek_version: u32,
}

impl DreamStreamArchiveManifest {
    fn signing_bytes(&self) -> Vec<u8> {
        let mut bytes = b"animus-dream-stream-archive-v1:".to_vec();
        bytes.extend(self.character_uuid.as_bytes());
        bytes.extend((self.experience_ids.len() as u64).to_be_bytes());
        for id in &self.experience_ids {
            bytes.extend(id.as_bytes());
        }
        bytes.extend(self.event_count.to_be_bytes());
        bytes.extend(self.event_digest);
        bytes.extend(self.archive_sha256);
        bytes.extend(self.issued_at.to_be_bytes());
        bytes.extend(self.dek_version.to_be_bytes());
        bytes
    }

    fn verify(&self, owner: &HybridVerifyKey, sig: &HybridSignature) -> Result<(), animus_crypto::CryptoError> {
        owner.verify(&self.signing_bytes(), sig)
    }
}

#[derive(Serialize, Deserialize)]
struct SignedDreamStreamArchive {
    manifest: DreamStreamArchiveManifest,
    owner_sig: HybridSignature,
    owner_pk: HybridVerifyKey,
}

impl SqliteStore {
    fn has_hot_stream(&self, cid: Uuid, experience_id: Uuid) -> Result<bool, StorageError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE character_uuid=?1 AND experience_id=?2 AND channel='stream' AND sync_state!='rejected')",
            params![cid.to_string(), experience_id.to_string()],
            |row| row.get::<_, bool>(0),
        )?)
    }

    /// Completed Dream experiences with hot stream traces, oldest first.
    /// Used by the 450 MB automatic maintenance path so Dream traces are
    /// evicted ahead of ordinary Conversation streams.
    pub(crate) fn dream_stream_eviction_candidates(
        &self,
        cid: Uuid,
    ) -> Result<Vec<Uuid>, StorageError> {
        let state = self.load_core_state(cid)?;
        let mut candidates = Vec::new();
        for experience in state.experiences.values() {
            if experience.category != ExperienceCategory::Dream
                || experience.status != ExperienceStatus::Completed
                || experience.stream_archived
            {
                continue;
            }
            if state.jobs.values().any(|job| {
                job.experience_id == experience.experience_id
                    && !matches!(job.phase, Phase::Done | Phase::Cancelled)
            }) {
                continue;
            }
            if self.has_hot_stream(cid, experience.experience_id)? {
                candidates.push((experience.created_at, experience.experience_id));
            }
        }
        candidates.sort_by_key(|(created_at, experience_id)| (*created_at, *experience_id));
        Ok(candidates
            .into_iter()
            .map(|(_, experience_id)| experience_id)
            .collect())
    }

    /// Archives and evicts the hot stream traces of completed Dream
    /// experiences while keeping their directory entries and summaries.
    /// This is intentionally limited to local-only ledgers: cloud-synced
    /// history still uses the owner-signed prefix compaction protocol so D1
    /// and every device agree on one contiguous cutoff.
    pub(crate) fn evict_dream_streams(
        &mut self,
        cid: Uuid,
        experience_ids: &[Uuid],
        device_id: &str,
        local: bool,
        dry_run: bool,
    ) -> Result<StreamEvictionPreview, StorageError> {
        let blocked = |reason: &str| {
            Ok(StreamEvictionPreview {
                blocked: Some(reason.to_string()),
                ..Default::default()
            })
        };
        if !local {
            return blocked(
                "selective Dream stream cleanup requires a local-only ledger; use full prefix compaction for cloud-synced history",
            );
        }
        let selected = if experience_ids.is_empty() {
            self.dream_stream_eviction_candidates(cid)?
        } else {
            experience_ids.to_vec()
        };
        if selected.is_empty() {
            return blocked("no eligible completed Dream streams");
        }
        let state = self.load_core_state(cid)?;
        for experience_id in &selected {
            let Some(experience) = state.experiences.get(experience_id) else {
                return blocked("unknown experience");
            };
            if experience.category != ExperienceCategory::Dream {
                return blocked("selective stream cleanup only supports Dream experiences");
            }
            if experience.status != ExperienceStatus::Completed {
                return blocked("Dream experience is not completed");
            }
            if experience.stream_archived {
                return blocked("Dream stream is already archived");
            }
            if state.jobs.values().any(|job| {
                job.experience_id == *experience_id
                    && !matches!(job.phase, Phase::Done | Phase::Cancelled)
            }) {
                return blocked("Dream experience is protected by an active job");
            }
        }

        let mut rows = Vec::new();
        for experience_id in &selected {
            let mut stmt = self.conn.prepare(
                "SELECT local_seq,event_id,character_uuid,channel,event_type,experience_id,slot_key,base_revision,resolves_conflict_id,occurred_at,source_device_id,dek_version,payload_enc,cloud_seq,sync_state
                 FROM events WHERE character_uuid=?1 AND experience_id=?2 AND channel='stream' AND sync_state!='rejected'
                 ORDER BY local_seq",
            )?;
            for raw in stmt.query_map(
                params![cid.to_string(), experience_id.to_string()],
                read_raw_event_row,
            )? {
                let raw = raw?;
                let local_seq = raw.local_seq;
                let stored = self.decrypt_raw_row(raw)?;
                rows.push((*experience_id, local_seq, stored));
            }
        }
        rows.sort_by_key(|(_, local_seq, _)| *local_seq);
        if rows.is_empty() {
            return blocked("no hot stream events");
        }
        let bytes: usize = rows
            .iter()
            .map(|(_, _, stored)| stored.payload_enc.len() + 512)
            .sum();
        if dry_run {
            return Ok(StreamEvictionPreview {
                rows: rows.len(),
                bytes,
                experiences: selected,
                blocked: None,
            });
        }

        let root = Path::new(self.conn.path().ok_or_else(|| invalid("missing path"))?)
            .parent()
            .ok_or_else(|| invalid("missing root"))?;
        let vault = self.vault.clone();
        let (dek_version, key) = {
            let guard = vault.read().map_err(|_| invalid("vault lock"))?;
            let (version, key) = guard.active_dek(cid)?;
            (version, Zeroizing::new(key))
        };
        let mut digest = Sha256::new();
        let records: Vec<(i64, EncryptedEventWire)> = rows
            .iter()
            .map(|(_, local_seq, stored)| {
                digest.update(stored.envelope.event_id.as_bytes());
                (*local_seq, EncryptedEventWire::from_stored(stored))
            })
            .collect();
        let event_digest: [u8; 32] = digest.finalize().into();
        let records_json = serde_json::to_vec(&serde_json::json!({
            "character_uuid": cid,
            "experience_ids": selected,
            "events": records,
        }))?;
        let binding = format!(
            "animus/dream-streams/v1/{cid}/{}",
            hex::encode(event_digest)
        );
        let archive_bytes = archive::cold_pack(root, &key, binding.as_bytes(), &records_json)?;
        let archive_sha256 = hash(&archive_bytes);
        let manifest = DreamStreamArchiveManifest {
            character_uuid: cid,
            experience_ids: selected.clone(),
            event_count: rows.len() as u64,
            event_digest,
            archive_sha256,
            issued_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64,
            dek_version,
        };
        let signed = {
            let guard = vault.read().map_err(|_| invalid("vault lock"))?;
            let owner = guard
                .user_signing_key()
                .ok_or_else(|| invalid("owner key required"))?;
            let owner_sig = owner.sign(&manifest.signing_bytes());
            manifest.verify(owner.verify_key(), &owner_sig)?;
            SignedDreamStreamArchive {
                manifest,
                owner_sig,
                owner_pk: owner.verify_key().clone(),
            }
        };
        let file_stem = format!("dream-streams-{}", hex::encode(event_digest));
        archive::persist_cold(
            root,
            cid,
            &format!("{file_stem}.tar.zst.enc"),
            &archive_bytes,
        )?;
        archive::persist_cold(
            root,
            cid,
            &format!("{file_stem}.json"),
            &serde_json::to_vec(&signed)?,
        )?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let has_experience_text = tx.table_exists(None, "experience_text")?;
        for (experience_id, local_seq, stored) in &rows {
            if has_experience_text {
                tx.execute(
                    "DELETE FROM experience_text WHERE rowid=?1",
                    params![local_seq],
                )?;
            }
            tx.execute(
                "INSERT OR IGNORE INTO archived_ids(event_id,character_uuid,experience_id) VALUES(?1,?2,?3)",
                params![
                    stored.envelope.event_id.to_string(),
                    cid.to_string(),
                    experience_id.to_string()
                ],
            )?;
            tx.execute("DELETE FROM events WHERE local_seq=?1", params![local_seq])?;
        }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        for experience_id in &selected {
            let marker = EventEnvelope::new(
                Uuid::now_v7(),
                cid,
                now_ms,
                device_id.to_string(),
                EventPayload::ExperienceStreamArchived {
                    experience_id: *experience_id,
                },
            )?;
            let (header, payload_enc) = encrypt_envelope_with_vault(&vault, &marker)?;
            let outcome = insert_encrypted_row(&tx, &header, &payload_enc)?;
            if outcome == AppendOutcome::AlreadyExists {
                return Err(invalid("dream archive marker already exists"));
            }
        }
        fold::invalidate_fold_cache(&tx, cid)?;
        tx.commit()?;
        {
            let mut stmt = self.conn.prepare("PRAGMA incremental_vacuum")?;
            let mut rows = stmt.query([])?;
            while rows.next()?.is_some() {}
        }
        self.conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);")?;
        Ok(StreamEvictionPreview {
            rows: rows.len(),
            bytes,
            experiences: selected,
            blocked: None,
        })
    }
}

#[cfg(test)]
mod tests;
