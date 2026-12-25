use super::*;
use crate::core::{
    CORE_STATE_SNAPSHOT_VERSION, CoreStateSnapshot, ExperienceStatus, jobs::Phase,
};
use crate::storage::{EncryptedEventWire, archive};
use animus_crypto::{CompactionManifest, HybridSignature};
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
                EventPayload::Channel { .. }
                    | EventPayload::Phone { .. }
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

#[cfg(test)]
mod tests;
