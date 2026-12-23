use super::*;
use crate::core::{CORE_STATE_SNAPSHOT_VERSION as VERSION, CoreStateSnapshot};
use chacha20poly1305::{
    XChaCha20Poly1305,
    aead::{Aead, KeyInit, Payload},
};

fn aad(cid: Uuid, cut: u64, v: u32, committed: bool) -> Vec<u8> {
    [
        if committed {
            b"animus/snapshot/v1".as_slice()
        } else {
            b"animus/fold/v1".as_slice()
        },
        cid.as_bytes(),
        &VERSION.to_be_bytes(),
        &cut.to_be_bytes(),
        &v.to_be_bytes(),
    ]
    .concat()
}

pub(super) fn invalidate_fold_cache(tx: &Connection, cid: Uuid) -> Result<(), StorageError> {
    tx.execute(
        "DELETE FROM fold_cache WHERE character_uuid=?",
        [cid.to_string()],
    )?;
    Ok(())
}

impl SqliteStore {
    fn cached(&self, cid: Uuid, limit: u64) -> Result<Option<CoreStateSnapshot>, StorageError> {
        let row = self
            .conn
            .query_row(
                "SELECT cutoff_cloud_seq,dek_version,state_enc FROM fold_cache
 WHERE character_uuid=? AND schema_version=? AND cutoff_cloud_seq BETWEEN 1 AND ?",
                params![cid.to_string(), VERSION, to_sqlite_seq(limit)?],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)? as u64,
                        r.get::<_, u32>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((cut, v, data)) = row else {
            return Ok(None);
        };
        let key = Zeroizing::new(self.get_dek(cid, v)?);
        Ok(Some(open_snapshot(cid, cut, v, &key, &data, false)?))
    }

    fn cache(&self, snap: &CoreStateSnapshot) -> Result<(), StorageError> {
        let cid = snap.character_uuid;
        let cut = snap.cutoff_cloud_seq;
        let (v, key) = self
            .vault
            .read()
            .map_err(|_| StorageError::Vault("vault lock poisoned".into()))?
            .active_dek(cid)?;
        let key = Zeroizing::new(key);
        let data = seal_snapshot(snap, v, &key, false)?;
        self.conn.execute(
            "INSERT OR REPLACE INTO fold_cache VALUES(?,?,?,?,?,unixepoch())",
            params![cid.to_string(), VERSION, to_sqlite_seq(cut)?, v, data],
        )?;
        Ok(())
    }

    pub fn load_core_state(&self, cid: Uuid) -> Result<CoreState, StorageError> {
        let limit = self
            .get_cursor(cid, SyncChannel::Priority)?
            .min(self.get_cursor(cid, SyncChannel::Stream)?);
        let floor:i64=self.conn.query_row("SELECT coalesce((SELECT cutoff_cloud_seq FROM committed_snapshots WHERE character_uuid=?),0)",[cid.to_string()],|r|r.get(0))?;
        let limit = limit.max(floor as u64);
        let mut snap = match self.cached(cid, limit).unwrap_or_default() {
            Some(s) if s.cutoff_cloud_seq >= floor as u64 => s,
            _ => committed(&self.conn, &self.vault, cid)?.unwrap_or_else(|| CoreStateSnapshot {
                schema_version: VERSION,
                character_uuid: cid,
                cutoff_cloud_seq: 0,
                local_cutoff_seq: None,
                state: CoreState::new(cid),
            }),
        };
        if limit > snap.cutoff_cloud_seq {
            let prefix = self.fold_rows(cid, snap.cutoff_cloud_seq, Some(limit))?;
            snap.state = CoreState::fold_from(snap.state, &prefix);
            snap.cutoff_cloud_seq = limit;
            // A disposable cache must never make an otherwise readable ledger unavailable.
            let _ = self.cache(&snap);
        }
        Ok(CoreState::fold_from(
            snap.state,
            &self.fold_rows(cid, limit, None)?,
        ))
    }
    pub fn load_state_and_events(
        &self,
        cid: Uuid,
    ) -> Result<(CoreState, Vec<EventEnvelope>), StorageError> {
        Ok((self.load_core_state(cid)?, self.load_events(cid)?))
    }
}

pub(super) fn seal_snapshot(
    snap: &CoreStateSnapshot,
    v: u32,
    key: &[u8; 32],
    committed: bool,
) -> Result<Vec<u8>, StorageError> {
    let cid = snap.character_uuid;
    let cut = snap.cutoff_cloud_seq;
    let mut nonce = [0u8; 24];
    getrandom::fill(&mut nonce).map_err(|e| StorageError::Vault(e.to_string()))?;
    let bytes = Zeroizing::new(serde_json::to_vec(snap)?);
    let enc = XChaCha20Poly1305::new((&*key).into())
        .encrypt(
            (&nonce).into(),
            Payload {
                msg: &bytes,
                aad: &aad(cid, cut, v, committed),
            },
        )
        .map_err(|_| StorageError::Vault("snapshot encryption failed".into()))?;

    Ok([nonce.as_slice(), &enc].concat())
}

pub(super) fn open_snapshot(
    cid: Uuid,
    cut: u64,
    v: u32,
    key: &[u8; 32],
    data: &[u8],
    committed: bool,
) -> Result<CoreStateSnapshot, StorageError> {
    let invalid = || StorageError::CorruptData("invalid ledger snapshot".into());
    let (nonce, msg) = data.split_at_checked(24).ok_or_else(invalid)?;
    let nonce: [u8; 24] = nonce.try_into().map_err(|_| invalid())?;
    let bytes = Zeroizing::new(
        XChaCha20Poly1305::new(key.into())
            .decrypt(
                (&nonce).into(),
                Payload {
                    msg,
                    aad: &aad(cid, cut, v, committed),
                },
            )
            .map_err(|_| invalid())?,
    );
    let snap: CoreStateSnapshot = serde_json::from_slice(&bytes)?;
    if !snap.matches(cid, cut) || (!committed && snap.local_cutoff_seq.is_some()) {
        return Err(invalid());
    }
    Ok(snap)
}

pub(super) fn committed(
    conn: &Connection,
    vault: &Arc<RwLock<LocalVault>>,
    cid: Uuid,
) -> Result<Option<CoreStateSnapshot>, StorageError> {
    let Some((cut,v,data,local))=conn.query_row("SELECT cutoff_cloud_seq,dek_version,state_enc,local_cutoff_seq FROM committed_snapshots WHERE character_uuid=?",[cid.to_string()],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,u32>(1)?,r.get::<_,Vec<u8>>(2)?,r.get::<_,Option<i64>>(3)?))).optional()? else{return Ok(None)};
    let key = Zeroizing::new(get_dek_from_vault(vault, cid, v)?);
    let snap = open_snapshot(cid, cut as u64, v, &key, &data, true)?;
    if local != snap.local_cutoff_seq {
        return Err(StorageError::CorruptData("local cutoff mismatch".into()));
    }
    Ok(Some(snap))
}
