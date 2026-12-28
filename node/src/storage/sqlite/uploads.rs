//! Persist the receiver's cursor and completion receipt across reconnects and restarts.
use super::*;

pub(crate) struct Upload {
    pub key: String,
    pub metadata: String,
    pub sender: String,
    pub name: String,
    pub digest: String,
    pub size: i64,
    pub chat: bool,
}

pub(crate) struct UploadState {
    pub id: Uuid,
    pub offset: Option<i64>,
    pub receipt: Option<String>,
}

impl SqliteStore {
    pub(crate) fn upload_state(
        &mut self,
        upload: &Upload,
        complete: Option<String>,
    ) -> Result<UploadState, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A completed but unpublished attachment can survive a crash between
        // digest verification and publication. Collect that staging row too.
        tx.execute(
            "DELETE FROM peer_files WHERE sender IN
            (SELECT sender FROM upload_sessions WHERE chat AND touched < unixepoch()-86400)",
            [],
        )?;
        tx.execute(
            "DELETE FROM upload_sessions WHERE touched < unixepoch()-86400",
            [],
        )?;
        tx.execute(
            "DELETE FROM peer_files WHERE id IN
            (SELECT file_id FROM file_progress WHERE touched < unixepoch()-86400)",
            [],
        )?;
        if complete.is_none() {
            tx.execute(
                "INSERT OR IGNORE INTO upload_sessions(key,metadata,sender,chat,id)
                SELECT ?1,?2,?3,?4,?5 WHERE (SELECT count(*) FROM upload_sessions)<4096",
                params![
                    upload.key,
                    upload.metadata,
                    upload.sender,
                    upload.chat,
                    Uuid::now_v7().to_string()
                ],
            )?;
        }
        let (id, metadata, mut receipt) = tx
            .query_row(
                "SELECT id,metadata,receipt FROM upload_sessions WHERE key=?1",
                [&upload.key],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| {
                StorageError::CorruptData("Upload expired or session limit reached".into())
            })?;
        if metadata != upload.metadata {
            return Err(StorageError::CorruptData(
                "Transfer ID reused with different metadata".into(),
            ));
        }
        let offset = tx
            .query_row(
                "SELECT length(f.content), coalesce(p.received,length(f.content))
            FROM peer_files f LEFT JOIN file_progress p ON f.id=p.file_id
            WHERE f.sender=?1 AND f.name=?2 AND f.digest=?3",
                params![upload.sender, upload.name, upload.digest],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?;
        if offset.is_some_and(|(size, _)| size != upload.size) {
            return Err(StorageError::CorruptData("Upload size mismatch".into()));
        }
        if receipt.is_none() && complete.is_some() {
            if offset != Some((upload.size, upload.size)) {
                return Err(StorageError::CorruptData("Upload incomplete".into()));
            }
            if upload.chat {
                tx.execute("DELETE FROM peer_files WHERE sender=?1", [&upload.sender])?;
            }
            receipt = complete;
        }
        tx.execute(
            "UPDATE upload_sessions SET receipt=?1,touched=unixepoch() WHERE key=?2",
            params![receipt, upload.key],
        )?;
        tx.commit()?;
        Ok(UploadState {
            id: Uuid::parse_str(&id).map_err(|e| StorageError::CorruptData(e.to_string()))?,
            offset: offset.map(|(_, n)| n),
            receipt,
        })
    }
}

#[test]
fn upload_cursor_and_receipt_survive_restart() {
    use sha2::{Digest, Sha256};
    let dir = std::env::temp_dir().join(format!("upload-test-{}", Uuid::new_v4()));
    let paths = DataPaths::from_root(&dir);
    let mut db = SqliteStore::open_in_data_dir(&paths).unwrap();
    let mut u = Upload {
        key: "phone:transfer".into(),
        metadata: "channel A".into(),
        sender: "stream:phone:transfer".into(),
        name: "image.png".into(),
        size: 3,
        digest: hex::encode(Sha256::digest(b"abc")),
        chat: true,
    };
    let id = db.upload_state(&u, None).unwrap().id;
    let part = |offset, bytes| FileChunk {
        sender: u.sender.clone(),
        name: u.name.clone(),
        digest: u.digest.clone(),
        size: u.size,
        offset,
        bytes,
    };
    db.append_file(part(0, b"ab".to_vec())).unwrap();
    assert!(db.upload_state(&u, Some("early".into())).is_err());
    drop(db);
    let mut db = SqliteStore::open_in_data_dir(&paths).unwrap();
    assert_eq!(db.upload_state(&u, None).unwrap().offset, Some(2));
    db.append_file(part(2, b"c".to_vec())).unwrap();
    assert_eq!(db.upload_state(&u, None).unwrap().id, id);
    db.upload_state(&u, Some("original".into())).unwrap();
    drop(db);
    let mut db = SqliteStore::open_in_data_dir(&paths).unwrap();
    let result = db.upload_state(&u, None).unwrap();
    assert_eq!(result.receipt.as_deref(), Some("original"));
    assert_eq!(result.offset, None);
    u.metadata = "channel B".into();
    assert!(db.upload_state(&u, None).is_err());
    drop(db);
    let _ = fs::remove_dir_all(dir);
}
