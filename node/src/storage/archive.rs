//! Self-contained, authenticated recovery snapshots.
//!
//! Format `ANIMUSB2` derives a 256-bit key with Argon2id (via `animus_crypto`)
//! and encrypts every descriptor and bounded chunk with `XChaCha20-Poly1305`
//! using strictly monotonic sequence nonces and an authenticated end sentinel.
//! Extraction is always isolated to a fresh private directory under `restores/`,
//! never mutating a live data root.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use animus_crypto::derive_key_argon2id;
use chacha20poly1305::{
    XChaCha20Poly1305,
    aead::{Aead, KeyInit, Payload},
};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::core::MediaAttachment;
use crate::runtime::{CharacterConfig, NodeConfig};

use super::schema::apply_sqlcipher_key;
use super::{DataPaths, StoreHandle};

const MAGIC: &[u8; 8] = b"ANIMUSB2";
const CHUNK: usize = 1024 * 1024;
const AEAD_TAG_LEN: usize = 16;
const SQLITE_PLAIN_HEADER: &[u8; 16] = b"SQLite format 3\0";

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn random_32() -> io::Result<[u8; 32]> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| invalid("Random source unavailable"))?;
    Ok(bytes)
}

fn exclusive(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn local_key(root: &Path, create: bool) -> io::Result<Zeroizing<Vec<u8>>> {
    let path = root.join("backup.key");
    if create && !path.exists() {
        let mut f = exclusive(&path)?;
        f.write_all(&random_32()?)?;
        f.sync_all()?;
    }
    if !path.symlink_metadata()?.is_file() {
        return Err(invalid("Invalid key file"));
    }
    let key = Zeroizing::new(fs::read(path)?);
    if key.len() != 32 {
        return Err(invalid("Invalid local backup key"));
    }
    Ok(key)
}

struct Records {
    cipher: XChaCha20Poly1305,
    nonce_prefix: [u8; 16],
    sequence: u64,
}

impl Records {
    fn new(secret: &[u8], salt: &[u8; 32]) -> io::Result<Self> {
        let derived = derive_key_argon2id(secret, salt)
            .map_err(|_| invalid("Archive key derivation failed"))?;
        let cipher = XChaCha20Poly1305::new((&*derived).into());
        let mut nonce_prefix = [0u8; 16];
        nonce_prefix.copy_from_slice(&salt[..16]);
        Ok(Self {
            cipher,
            nonce_prefix,
            sequence: 0,
        })
    }

    fn next_nonce(&mut self) -> io::Result<[u8; 24]> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| invalid("Archive too large"))?;
        let mut nonce = [0u8; 24];
        nonce[..16].copy_from_slice(&self.nonce_prefix);
        nonce[16..].copy_from_slice(&self.sequence.to_be_bytes());
        Ok(nonce)
    }

    fn write(&mut self, file: &mut File, bytes: &[u8]) -> io::Result<()> {
        let nonce = self.next_nonce()?;
        let ciphertext = self
            .cipher
            .encrypt(
                (&nonce).into(),
                Payload {
                    msg: bytes,
                    aad: MAGIC,
                },
            )
            .map_err(|_| invalid("Archive encryption failed"))?;
        let len = u32::try_from(ciphertext.len())
            .map_err(|_| invalid("Archive record exceeds 32-bit length"))?;
        file.write_all(&len.to_le_bytes())?;
        file.write_all(&ciphertext)
    }

    fn read(&mut self, file: &mut File, limit: usize) -> io::Result<Vec<u8>> {
        let mut len = [0u8; 4];
        file.read_exact(&mut len)?;
        let len = u32::from_le_bytes(len) as usize;
        if len < AEAD_TAG_LEN || len > limit + AEAD_TAG_LEN {
            return Err(invalid("Invalid archive record size"));
        }
        let mut bytes = vec![0u8; len];
        file.read_exact(&mut bytes)?;
        let nonce = self.next_nonce()?;
        self.cipher
            .decrypt(
                (&nonce).into(),
                Payload {
                    msg: &bytes,
                    aad: MAGIC,
                },
            )
            .map_err(|_| invalid("Incorrect password or damaged archive"))
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(parent: &Path) -> io::Result<Self> {
        fs::create_dir_all(parent)?;
        let path = parent.join(format!(".building-{}", Uuid::new_v4()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn simple_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
}

#[derive(Serialize, Deserialize)]
struct Entry {
    folder: String,
    name: String,
    bytes: u64,
}

impl Entry {
    fn validate(&self) -> io::Result<()> {
        if !simple_name(&self.name)
            || !match self.folder.as_str() {
                "" => matches!(self.name.as_str(), "ledger.db" | "config.json"),
                "characters" => self.name.ends_with(".json"),
                "media" | "blobs" => true,
                folder if folder.starts_with("archives/") => {
                    let id = &folder[9..];
                    Uuid::parse_str(id).is_ok_and(|value| value.to_string() == id)
                }
                _ => false,
            }
        {
            return Err(invalid("Unexpected archive entry"));
        }
        Ok(())
    }
}

fn add(records: &mut Records, out: &mut File, source: &Path, folder: &str) -> io::Result<()> {
    if !source.symlink_metadata()?.is_file() {
        return Err(invalid("Expected regular file"));
    }
    let mut input = File::open(source)?;
    let name = source
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| invalid("Invalid filename"))?;
    let mut left = input.metadata()?.len();
    let descriptor = Entry {
        folder: folder.into(),
        name: name.into(),
        bytes: left,
    };
    descriptor.validate()?;
    let desc_bytes = serde_json::to_vec(&descriptor)?;
    records.write(out, &desc_bytes)?;
    while left > 0 {
        let n = left.min(CHUNK as u64) as usize;
        let mut buf = vec![0u8; n];
        input.read_exact(&mut buf)?;
        records.write(out, &buf)?;
        left -= n as u64;
    }
    Ok(())
}

/// Only collect local workspace images that are still readable at snapshot
/// time. Never follow a remote device's attachment path or materialize deleted
/// images in the live node. Restored copies stay under the new private root.
fn collect_media(
    paths: &DataPaths,
    cfg: &NodeConfig,
    candidates: &[(Uuid, usize, usize, MediaAttachment)],
    scratch: &Path,
) -> io::Result<()> {
    use crate::runtime::SecurityGuardrails;
    use crate::runtime::tools::fs::{MAX_IMAGE_BYTES, detect_image_mime};

    let Ok(workspace) = cfg.workspace_root.canonicalize() else {
        return Ok(());
    };
    let guard = SecurityGuardrails::default_for_data_dir(
        Some(&paths.root),
        &cfg.bash.extra_denied_paths,
        None,
        true,
    );
    for (id, i, j, att) in candidates {
        if att
            .source_device_id
            .as_ref()
            .is_some_and(|d| d != &cfg.device_id)
        {
            continue;
        }
        let name = format!("{id}-{i}-{j}");
        if paths.root.join("media").join(&name).exists() {
            continue;
        }
        let Ok(source) = Path::new(&att.source_path).canonicalize() else {
            continue;
        };
        if !source.starts_with(&workspace) || guard.is_denied(&source) || !source.is_file() {
            continue;
        }
        let mut bytes = Vec::new();
        File::open(source)?
            .take(MAX_IMAGE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_IMAGE_BYTES
            || bytes.len() as u64 != att.bytes
            || detect_image_mime(&bytes) != Some(att.mime_type.as_str())
        {
            continue;
        }
        fs::create_dir_all(scratch.join("media"))?;
        fs::write(scratch.join("media").join(name), bytes)?;
    }
    Ok(())
}

fn pack(
    paths: &DataPaths,
    scratch: &Path,
    db_key: &[u8; 32],
    media_candidates: &[(Uuid, usize, usize, MediaAttachment)],
    secret: Option<String>,
) -> io::Result<PathBuf> {
    let ext = if secret.is_some() { "animus" } else { "auto" };
    let key = match secret {
        Some(pass) if pass.chars().count() >= 12 => Zeroizing::new(pass.into_bytes()),
        Some(_) => return Err(invalid("Use at least 12 characters")),
        None => local_key(&paths.root, true)?,
    };
    let salt = random_32()?;
    let mut records = Records::new(&key, &salt)?;
    let tmp = scratch.join("snapshot");
    let mut out = exclusive(&tmp)?;
    out.write_all(MAGIC)?;
    out.write_all(&salt)?;
    let db = scratch.join("ledger.db");
    check_ledger(&db, Some(db_key), true)?;
    add(&mut records, &mut out, &db, "")?;
    let cfg_path = paths.root.join("config.json");
    if cfg_path.is_file() {
        let mut cfg: NodeConfig = serde_json::from_slice(&fs::read(cfg_path)?)?;
        collect_media(paths, &cfg, media_candidates, scratch)?;
        for connection in cfg.llm.connections.values_mut() {
            connection.api_key.clear();
        }
        cfg.cloud.sync_token = None;
        cfg.cloud.sync_url = None;
        let redacted = scratch.join("config.json");
        fs::write(&redacted, serde_json::to_vec_pretty(&cfg)?)?;
        add(&mut records, &mut out, &redacted, "")?;
    }
    if scratch.join("media").exists() {
        for entry in fs::read_dir(scratch.join("media"))? {
            add(&mut records, &mut out, &entry?.path(), "media")?;
        }
    }
    for sub in ["characters", "media", "blobs"] {
        let source = paths.root.join(sub);
        if !source.try_exists()? {
            continue;
        }
        if !source.symlink_metadata()?.is_dir() {
            return Err(invalid("Unexpected directory link"));
        }
        for entry in fs::read_dir(source)? {
            let file = entry?;
            if !file.file_type()?.is_file() {
                continue;
            }
            if sub == "characters" && file.path().extension().is_none_or(|s| s != "json") {
                continue;
            }
            add(&mut records, &mut out, &file.path(), sub)?;
        }
    }
    let cold = paths.root.join("archives");
    if cold.try_exists()? {
        if !cold.symlink_metadata()?.is_dir() {
            return Err(invalid("Invalid cold archive root"));
        }
        for dir in fs::read_dir(cold)? {
            let dir = dir?;
            if !dir.file_type()?.is_dir() {
                return Err(invalid("Invalid cold archive directory"));
            }
            let folder = format!("archives/{}", dir.file_name().to_string_lossy());
            for entry in fs::read_dir(dir.path())? {
                let file = entry?;
                if file.file_name().to_string_lossy().starts_with("compact-") {
                    add(&mut records, &mut out, &file.path(), &folder)?;
                }
            }
        }
    }
    // Authenticated empty descriptor seals the final entry. EOF alone is never accepted.
    records.write(&mut out, &[])?;
    out.sync_all()?;
    drop(out);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let dest = paths
        .backups_dir
        .join(format!("animus-{now}-{}.{ext}", Uuid::now_v7()));
    fs::rename(tmp, &dest)?;
    Ok(dest)
}

fn check_ledger(path: &Path, db_key: Option<&[u8; 32]>, require_unlock: bool) -> io::Result<()> {
    let meta = fs::metadata(path)?;
    if meta.len() < 16 {
        return Err(invalid("Ledger snapshot is truncated"));
    }
    let mut header = [0u8; 16];
    File::open(path)?.read_exact(&mut header)?;
    let is_plain = &header == SQLITE_PLAIN_HEADER;

    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(io::Error::other)?;
    if !is_plain {
        let Some(key) = db_key else {
            if require_unlock {
                return Err(invalid("Missing SQLCipher database key"));
            }
            if meta.len() < 4096 || meta.len() % 4096 != 0 {
                return Err(invalid(
                    "Encrypted SQLCipher ledger has invalid page alignment",
                ));
            }
            return Ok(());
        };
        if apply_sqlcipher_key(&conn, key).is_err() {
            if require_unlock {
                return Err(invalid("SQLCipher integrity check failed"));
            }
            // Portable `.animus` archive created on another node uses that node's
            // SQLCipher db_key. Outer Argon2id + XChaCha20-Poly1305 AEAD already
            // authenticated the file bytes; verify page alignment here.
            if meta.len() < 4096 || meta.len() % 4096 != 0 {
                return Err(invalid(
                    "Encrypted SQLCipher ledger has invalid page alignment",
                ));
            }
            return Ok(());
        }
    }

    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(io::Error::other)?;
    if integrity != "ok" {
        return Err(invalid("SQLite integrity check failed"));
    }
    conn.prepare("SELECT event_id, sync_state FROM events LIMIT 0")
        .map_err(io::Error::other)?;
    conn.prepare("SELECT channel, last_cloud_seq FROM sync_cursors LIMIT 0")
        .map_err(io::Error::other)?;
    Ok(())
}

pub async fn create(
    paths: DataPaths,
    store: StoreHandle,
    pass: Option<String>,
) -> Result<PathBuf, String> {
    let scratch = Scratch::new(&paths.backups_dir).map_err(|e| e.to_string())?;
    store
        .backup_to(scratch.0.join("ledger.db"))
        .await
        .map_err(|e| e.to_string())?;
    let cfg_path = paths.root.join("config.json");
    let media_candidates = if cfg_path.is_file() {
        let cfg_bytes = fs::read(&cfg_path).map_err(|e| e.to_string())?;
        let cfg: NodeConfig = serde_json::from_slice(&cfg_bytes).map_err(|e| e.to_string())?;
        store
            .local_media_candidates(cfg.device_id)
            .await
            .map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };
    let db_key = store.db_key.clone();
    tokio::task::spawn_blocking(move || {
        pack(&paths, &scratch.0, &**db_key, &media_candidates, pass)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub files: usize,
    pub bytes: u64,
    pub directory: Option<PathBuf>,
}

pub fn restore(
    paths: &DataPaths,
    db_key: Option<&[u8; 32]>,
    name: &str,
    pass: Option<String>,
    verify_only: bool,
) -> io::Result<Report> {
    if !simple_name(name) {
        return Err(invalid("Invalid backup name"));
    }
    let path = paths.backups_dir.join(name);
    if !path.symlink_metadata()?.is_file() {
        return Err(invalid("Invalid archive"));
    }
    if name.starts_with("animus-") && name.ends_with(".db") {
        // Legacy ledger-only SQLite backup (plain or SQLCipher-encrypted).
        let scratch = Scratch::new(&paths.root.join("restores"))?;
        let ledger = scratch.0.join("ledger.db");
        let bytes = io::copy(&mut File::open(&path)?, &mut exclusive(&ledger)?)?;
        check_ledger(&ledger, db_key, true)?;
        let directory = if verify_only {
            None
        } else {
            let target = paths.root.join("restores").join(Uuid::new_v4().to_string());
            fs::rename(&scratch.0, &target)?;
            Some(target)
        };
        return Ok(Report {
            files: 1,
            bytes,
            directory,
        });
    }
    let is_auto = name.ends_with(".auto");
    let secret = if is_auto {
        local_key(&paths.root, false)?
    } else if name.ends_with(".animus") {
        Zeroizing::new(
            pass.ok_or_else(|| invalid("Password required"))?
                .into_bytes(),
        )
    } else {
        return Err(invalid("Unknown backup type"));
    };
    let mut input = File::open(path)?;
    let mut magic = [0u8; 8];
    input.read_exact(&mut magic)?;
    if &magic != MAGIC {
        return Err(invalid("Invalid archive header"));
    }
    let mut salt = [0u8; 32];
    input.read_exact(&mut salt)?;
    let mut records = Records::new(&secret, &salt)?;
    let parent = paths.root.join("restores");
    let scratch = Scratch::new(&parent)?;
    let mut report = Report {
        files: 0,
        bytes: 0,
        directory: None,
    };
    loop {
        let header = records.read(&mut input, 4096)?;
        if header.is_empty() {
            break;
        }
        let entry: Entry = serde_json::from_slice(&header)?;
        entry.validate()?;
        let dir = scratch.0.join(&entry.folder);
        fs::create_dir_all(&dir)?;
        let path = dir.join(&entry.name);
        let mut output = exclusive(&path)?;
        let mut left = entry.bytes;
        while left > 0 {
            let data = records.read(&mut input, CHUNK)?;
            if data.len() as u64 != left.min(CHUNK as u64) {
                return Err(invalid("Incomplete entry"));
            }
            output.write_all(&data)?;
            left -= data.len() as u64;
        }
        output.sync_all()?;
        if entry.folder == "characters" {
            let cfg = CharacterConfig::load_from_file(&path)?;
            CharacterConfig::validate_id(&cfg.character_id).map_err(io::Error::other)?;
            if entry.name != format!("{}.json", cfg.character_id) {
                return Err(invalid("Role mismatch"));
            }
        } else if entry.folder.is_empty() && entry.name == "config.json" {
            let _: NodeConfig = serde_json::from_slice(&fs::read(path)?)?;
        }
        report.files += 1;
        report.bytes += entry.bytes;
    }
    if input.read(&mut [0])? != 0 {
        return Err(invalid("Trailing archive data"));
    }
    check_ledger(&scratch.0.join("ledger.db"), db_key, is_auto)?;
    if !verify_only {
        let final_dir = parent.join(Uuid::new_v4().to_string());
        fs::rename(&scratch.0, &final_dir)?;
        report.directory = Some(final_dir);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{LocalVault, SqliteStore, VaultUnlockMode};
    use std::sync::{Arc, RwLock};

    fn test_paths_and_store() -> (Scratch, DataPaths, StoreHandle) {
        let dir = Scratch::new(&std::env::temp_dir().join("animus-archive-tests")).unwrap();
        let paths = DataPaths::from_root(dir.0.clone());
        paths.ensure_dirs().unwrap();
        let key_file = dir.0.join("vault.key");
        let vault = LocalVault::unlock_or_init(
            &dir.0.join("vault.enc"),
            VaultUnlockMode::KeyFile(key_file),
        )
        .unwrap();
        let db_key = vault.db_key();
        let store =
            SqliteStore::open_encrypted(&paths.ledger_db, db_key, Arc::new(RwLock::new(vault)))
                .unwrap();
        (dir, paths, StoreHandle::spawn(store))
    }

    #[tokio::test]
    async fn portable_archive_create_verify_restore_and_reject_tamper() {
        let (_dir, paths, store) = test_paths_and_store();
        let db_key = store.db_key.clone();

        let cold = PathBuf::from("archives")
            .join(Uuid::new_v4().to_string())
            .join("compact-12.tar.zst.enc");
        fs::create_dir_all(paths.root.join(&cold).parent().unwrap()).unwrap();
        fs::write(paths.root.join(&cold), b"ciphertext").unwrap();
        // Short passphrase rejected.
        assert!(
            create(paths.clone(), store.clone(), Some("short".into()))
                .await
                .is_err()
        );

        let archive = create(
            paths.clone(),
            store.clone(),
            Some("correct-horse-battery".into()),
        )
        .await
        .expect("create portable archive");
        let name = archive.file_name().unwrap().to_str().unwrap().to_string();
        assert!(name.ends_with(".animus"));

        // Wrong password rejected.
        assert!(
            restore(
                &paths,
                Some(&**db_key),
                &name,
                Some("wrong-passphrase-123".into()),
                true,
            )
            .is_err()
        );

        // Verify-only succeeds and leaves no restored directory.
        let verified = restore(
            &paths,
            Some(&**db_key),
            &name,
            Some("correct-horse-battery".into()),
            true,
        )
        .expect("verify portable archive");
        assert!(verified.files >= 1);
        assert!(verified.directory.is_none());

        // Full restore creates a fresh directory containing ledger.db.
        let restored = restore(
            &paths,
            Some(&**db_key),
            &name,
            Some("correct-horse-battery".into()),
            false,
        )
        .expect("restore portable archive");
        let target = restored.directory.expect("restored directory");
        assert!(target.join("ledger.db").is_file());
        assert_eq!(fs::read(target.join(cold)).unwrap(), b"ciphertext");

        // Truncation (missing end sentinel) is rejected.
        let mut raw = fs::read(&archive).unwrap();
        raw.truncate(raw.len().saturating_sub(8));
        let truncated_name = "truncated.animus";
        fs::write(paths.backups_dir.join(truncated_name), raw).unwrap();
        assert!(
            restore(
                &paths,
                Some(&**db_key),
                truncated_name,
                Some("correct-horse-battery".into()),
                true,
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn auto_archive_uses_local_backup_key() {
        let (_dir, paths, store) = test_paths_and_store();
        let db_key = store.db_key.clone();

        let archive = create(paths.clone(), store.clone(), None)
            .await
            .expect("create auto archive");
        let name = archive.file_name().unwrap().to_str().unwrap().to_string();
        assert!(name.ends_with(".auto"));
        assert!(paths.root.join("backup.key").is_file());

        let report = restore(&paths, Some(&**db_key), &name, None, true).expect("verify auto");
        assert!(report.files >= 1);
        assert!(report.directory.is_none());
    }
}

// Only encrypted event records and the sealed snapshot enter the scratch directory.
// Require both codecs and verify the complete round trip before publishing a cutoff.
pub(super) fn cold_pack(
    root: &Path,
    key: &[u8; 32],
    binding: &[u8],
    records: &[u8],
) -> io::Result<Vec<u8>> {
    let scratch = Scratch::new(root)?;
    fs::write(scratch.0.join("ledger.json"), records)?;
    run_codec(&scratch, "tar", &["-cf", "archive.tar", "ledger.json"])?;
    let compressed = run_codec(&scratch, "zstd", &["-q", "-c", "archive.tar"])?;
    let mut nonce = [0; 24];
    getrandom::fill(&mut nonce).map_err(|_| invalid("RNG unavailable"))?;
    let cipher = XChaCha20Poly1305::new(key.into());
    let sealed = cipher
        .encrypt(
            (&nonce).into(),
            Payload {
                msg: &compressed,
                aad: binding,
            },
        )
        .map_err(|_| invalid("Archive encryption failed"))?;
    let bytes = [nonce.as_slice(), &sealed].concat();
    if cold_unpack(root, key, binding, &bytes)? != records {
        return Err(invalid("Cold copy mismatch"));
    }
    Ok(bytes)
}

fn run_codec(scratch: &Scratch, name: &str, args: &[&str]) -> io::Result<Vec<u8>> {
    let result = std::process::Command::new(name)
        .current_dir(&scratch.0)
        .env_remove("TAR_OPTIONS")
        .args(args)
        .output()?;
    if !result.status.success() {
        return Err(invalid("Cold archive codec failed"));
    }
    Ok(result.stdout)
}

pub(super) fn cold_unpack(
    root: &Path,
    key: &[u8; 32],
    binding: &[u8],
    bytes: &[u8],
) -> io::Result<Vec<u8>> {
    let scratch = Scratch::new(root)?;
    let (nonce, msg) = bytes
        .split_at_checked(24)
        .ok_or_else(|| invalid("Truncated cold archive"))?;
    let nonce: [u8; 24] = nonce.try_into().unwrap();
    let decoded = XChaCha20Poly1305::new(key.into())
        .decrypt((&nonce).into(), Payload { msg, aad: binding })
        .map_err(|_| invalid("Archive authentication failed"))?;
    fs::write(scratch.0.join("verify.zst"), decoded)?;
    run_codec(
        &scratch,
        "zstd",
        &["-q", "-d", "verify.zst", "-o", "verify.tar"],
    )?;
    run_codec(&scratch, "tar", &["-xOf", "verify.tar", "ledger.json"])
}

pub(super) fn persist_cold(root: &Path, cid: Uuid, name: &str, data: &[u8]) -> io::Result<()> {
    let dir = root.join("archives").join(cid.to_string());
    fs::create_dir_all(&dir)?;
    if !dir.symlink_metadata()?.is_dir() || !root.join("archives").symlink_metadata()?.is_dir() {
        return Err(invalid("Linked archive directory"));
    }
    let target = dir.join(name);
    if !target.try_exists()? {
        let tmp = dir.join(format!(".writing-{}", Uuid::new_v4()));
        let mut out = exclusive(&tmp)?;
        out.write_all(data)?;
        out.sync_all()?;
        drop(out);
        fs::hard_link(&tmp, &target)?;
        fs::remove_file(tmp)?;
        #[cfg(unix)]
        File::open(&dir)?.sync_all()?;
    }
    if !target.symlink_metadata()?.is_file() || fs::read(target)? != data {
        return Err(invalid("Archive readback mismatch"));
    }
    Ok(())
}
