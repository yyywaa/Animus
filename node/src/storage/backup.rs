use std::fs::{self, File};
use std::path::Path;
use std::time::Duration;

use rusqlite::Connection;
use rusqlite::backup::Backup;
use uuid::Uuid;

use super::schema::apply_sqlcipher_key;
use super::types::StorageError;

/// Creates an atomic, consistent SQLCipher-encrypted SQLite snapshot (including pending events
/// and sync cursors) via Online Backup API + fsync + atomic rename.
pub(crate) fn backup_connection_to(
    src_conn: &Connection,
    dest_path: &Path,
    db_key: &[u8; 32],
) -> Result<(), StorageError> {
    if let Some(parent) = dest_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let file_name = dest_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ledger.db");
    let tmp_path = dest_path.with_file_name(format!(".{file_name}.tmp-{}", Uuid::now_v7()));

    let result = (|| -> Result<(), StorageError> {
        {
            let mut dst_conn = Connection::open(&tmp_path)?;
            apply_sqlcipher_key(&dst_conn, db_key)?;
            let backup = Backup::new(src_conn, &mut dst_conn)?;
            backup.run_to_completion(100, Duration::from_millis(5), None)?;
            drop(backup);
            dst_conn.execute_batch("DELETE FROM fold_cache")?;
        }
        File::open(&tmp_path)?.sync_all()?;
        fs::rename(&tmp_path, dest_path)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}
