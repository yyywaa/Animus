use super::*;
use crate::core::{CORE_STATE_SNAPSHOT_VERSION, CoreStateSnapshot, jobs::Phase};
use crate::storage::{EncryptedEventWire, archive};
use animus_crypto::{CompactionManifest, HybridSignature};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct Signed {
    pub manifest: CompactionManifest,
    pub owner_sig: HybridSignature,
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
    pub(crate) fn ledger_cutoff(&self, cid: Uuid) -> Result<u64, StorageError> {
        let row=self.conn.query_row("SELECT cutoff_cloud_seq,local_cutoff_seq FROM committed_snapshots WHERE character_uuid=?",[cid.to_string()],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,Option<i64>>(1)?))).optional()?;
        match row {
            Some((_, Some(_))) => Err(invalid(
                "standalone archive needs initial import before cloud sync",
            )),
            Some((seq, None)) => Ok(seq as u64),
            None => Ok(0),
        }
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
            if let Some(id) = e.payload.experience_id() {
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
                && !full.revoked_event_ids.contains(&e.event_id)
                && !full.dream_digested_event_ids.contains(&e.event_id)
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
        let owner = vault
            .user_signing_key()
            .ok_or_else(|| invalid("missing trusted owner key"))?;
        m.verify(owner.verify_key(), &p.signed.owner_sig)?;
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
            || snap.state.policy.owner_user_id != owner.user_id()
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
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
