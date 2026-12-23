use super::*;
use crate::core::{CORE_STATE_SNAPSHOT_VERSION as VERSION, CoreStateSnapshot};
use chacha20poly1305::{
    XChaCha20Poly1305,
    aead::{Aead, KeyInit, Payload},
};

fn aad(cid: Uuid, cut: u64, v: u32) -> Vec<u8> {
    [
        b"animus/fold/v1".as_slice(),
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
        let Some((nonce, msg)) = data.split_at_checked(24) else {
            return Ok(None);
        };
        let nonce: [u8; 24] = nonce.try_into().unwrap();
        let Ok(bytes) = XChaCha20Poly1305::new((&*key).into()).decrypt(
            (&nonce).into(),
            Payload {
                msg,
                aad: &aad(cid, cut, v),
            },
        ) else {
            return Ok(None);
        };
        let snap: CoreStateSnapshot = serde_json::from_slice(&Zeroizing::new(bytes))?;
        Ok((snap.matches(cid, cut) && snap.local_cutoff_seq.is_none()).then_some(snap))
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
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).map_err(|e| StorageError::Vault(e.to_string()))?;
        let bytes = Zeroizing::new(serde_json::to_vec(snap)?);
        let enc = XChaCha20Poly1305::new((&*key).into())
            .encrypt(
                (&nonce).into(),
                Payload {
                    msg: &bytes,
                    aad: &aad(cid, cut, v),
                },
            )
            .map_err(|_| StorageError::Vault("snapshot encryption failed".into()))?;
        self.conn.execute(
            "INSERT OR REPLACE INTO fold_cache VALUES(?,?,?,?,?,unixepoch())",
            params![
                cid.to_string(),
                VERSION,
                to_sqlite_seq(cut)?,
                v,
                [nonce.as_slice(), &enc].concat()
            ],
        )?;
        Ok(())
    }

    pub fn load_core_state(&self, cid: Uuid) -> Result<CoreState, StorageError> {
        let limit = self
            .get_cursor(cid, SyncChannel::Priority)?
            .min(self.get_cursor(cid, SyncChannel::Stream)?);
        let mut snap = self
            .cached(cid, limit)
            .unwrap_or_default()
            .unwrap_or_else(|| CoreStateSnapshot {
                schema_version: VERSION,
                character_uuid: cid,
                cutoff_cloud_seq: 0,
                local_cutoff_seq: None,
                state: CoreState::new(cid),
            });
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
