//! Self-contained, authenticated snapshots. SQLite supplies a consistent ledger;
//! every entry has an encrypted descriptor and bounded, ordered byte records.
//! Extraction is limited to a new private directory, never a live data root.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ring::{aead, pbkdf2, rand::{SecureRandom, SystemRandom}};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{DataPaths, StoreHandle};
use crate::runtime::{CharacterConfig, NodeConfig};

const MAGIC: &[u8; 8] = b"ANIMUSB1";
const CHUNK: usize = 1024 * 1024;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn random() -> io::Result<[u8; 32]> {
    let mut bytes = [0; 32];
    SystemRandom::new().fill(&mut bytes).map_err(|_| invalid("Random source unavailable"))?;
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

fn local_key(root: &Path, create: bool) -> io::Result<Vec<u8>> {
    let path = root.join("backup.key");
    if create && !path.exists() {
        let mut f = exclusive(&path)?;
        f.write_all(&random()?)?;
        f.sync_all()?;
    }
    if !path.symlink_metadata()?.is_file() { return Err(invalid("Invalid key file")); }
    let key = fs::read(path)?;
    if key.len() != 32 { return Err(invalid("Invalid local backup key")); }
    Ok(key)
}

struct Records {
    key: aead::LessSafeKey,
    sequence: u64,
}

impl Records {
    fn new(secret: &[u8], salt: &[u8; 32]) -> io::Result<Self> {
        let mut derived = [0; 32];
        pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, NonZeroU32::new(600_000).unwrap(),
            salt, secret, &mut derived);
        let key = aead::UnboundKey::new(&aead::AES_256_GCM, &derived)
            .map_err(|_| invalid("Invalid archive key"))?;
        Ok(Self { key: aead::LessSafeKey::new(key), sequence: 0 })
    }

    fn nonce(&mut self) -> io::Result<aead::Nonce> {
        self.sequence = self.sequence.checked_add(1).ok_or_else(|| invalid("Archive too large"))?;
        let mut nonce = [0; 12];
        nonce[4..].copy_from_slice(&self.sequence.to_be_bytes());
        Ok(aead::Nonce::assume_unique_for_key(nonce))
    }

    fn write(&mut self, file: &mut File, mut bytes: Vec<u8>) -> io::Result<()> {
        let nonce = self.nonce()?;
        self.key.seal_in_place_append_tag(nonce, aead::Aad::from(MAGIC), &mut bytes)
            .map_err(|_| invalid("Archive encryption failed"))?;
        file.write_all(&(bytes.len() as u32).to_le_bytes())?;
        file.write_all(&bytes)
    }

    fn read(&mut self, file: &mut File, limit: usize) -> io::Result<Vec<u8>> {
        let mut len = [0; 4];
        file.read_exact(&mut len)?;
        let len = u32::from_le_bytes(len) as usize;
        if len < 16 || len > limit + 16 { return Err(invalid("Invalid archive record size")); }
        let mut bytes = vec![0; len];
        file.read_exact(&mut bytes)?;
        let nonce = self.nonce()?;
        let n = self.key.open_in_place(nonce, aead::Aad::from(MAGIC), &mut bytes)
            .map_err(|_| invalid("Incorrect password or damaged archive"))?.len();
        bytes.truncate(n);
        Ok(bytes)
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
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

fn simple_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 255 && name != "." && name != ".."
        && !name.contains(['/', '\\', ':']) && !name.chars().any(char::is_control)
}

#[derive(Serialize, Deserialize)]
struct Entry {
    folder: String,
    name: String,
    bytes: u64,
}

impl Entry {
    fn validate(&self) -> io::Result<()> {
        if !simple_name(&self.name) || !match self.folder.as_str() {
            "" => matches!(self.name.as_str(), "ledger.db" | "config.json"),
            "characters" => self.name.ends_with(".json"),
            "media" | "blobs" => true,
            _ => false,
        } { return Err(invalid("Unexpected archive entry")); }
        Ok(())
    }
}

fn add(records: &mut Records, out: &mut File, source: &Path, folder: &str) -> io::Result<()> {
    if !source.symlink_metadata()?.is_file() { return Err(invalid("Expected regular file")); }
    let mut input = File::open(source)?;
    let name = source.file_name().and_then(|s| s.to_str()).ok_or_else(|| invalid("Invalid filename"))?;
    let mut left = input.metadata()?.len();
    let descriptor = Entry { folder: folder.into(), name: name.into(), bytes: left };
    descriptor.validate()?;
    records.write(out, serde_json::to_vec(&descriptor)?)?;
    while left > 0 {
        let n = left.min(CHUNK as u64) as usize;
        let mut buf = vec![0; n];
        input.read_exact(&mut buf)?;
        records.write(out, buf)?;
        left -= n as u64;
    }
    Ok(())
}

/// Only collect local workspace images that are still readable at snapshot
/// time. Never follow a remote device's attachment path or materialize deleted
/// images in the live node. Restored copies stay under the new private root.
fn collect_media(paths: &DataPaths, cfg: &NodeConfig, db: &Path, scratch: &Path) -> io::Result<()> {
    use crate::core::EventPayload;
    use crate::runtime::SecurityGuardrails;
    use crate::runtime::tools::fs::{MAX_IMAGE_BYTES, detect_image_mime};

    let Ok(workspace) = cfg.workspace_root.canonicalize() else { return Ok(()) };
    let guard = SecurityGuardrails::default_for_data_dir(
        Some(&paths.root), &cfg.bash.extra_denied_paths, None, true,
    );
    let connection = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(io::Error::other)?;
    let mut stmt = connection.prepare(
        "SELECT event_id,payload_json FROM events e WHERE source_device_id=?1
         AND sync_state!='rejected' AND json_extract(payload_json,'$.type')='agent_step_completed'
         AND NOT EXISTS (
           SELECT 1 FROM events r,json_each(r.payload_json,'$.target_event_ids') t
           WHERE r.character_id=e.character_id AND r.experience_id=e.experience_id
             AND json_extract(r.payload_json,'$.type')='event_revoked'
             AND r.sync_state!='rejected' AND t.value=e.event_id
         )",
    ).map_err(io::Error::other)?;
    let mut rows = stmt.query([&cfg.device_id]).map_err(io::Error::other)?;
    while let Some(row) = rows.next().map_err(io::Error::other)? {
        let id = Uuid::parse_str(&row.get::<_, String>(0).map_err(io::Error::other)?)
            .map_err(io::Error::other)?;
        let payload = row.get::<_, String>(1).map_err(io::Error::other)?;
        let EventPayload::AgentStepCompleted { tool_results, .. } = serde_json::from_str(&payload)?
            else { continue };
        for (i, result) in tool_results.iter().enumerate() {
            for (j, att) in result.attachments.iter().enumerate() {
                if att.source_device_id.as_ref().is_some_and(|d| d != &cfg.device_id) { continue; }
                let name = format!("{id}-{i}-{j}");
                if paths.root.join("media").join(&name).exists() { continue; }
                let Ok(source) = Path::new(&att.source_path).canonicalize() else { continue };
                if !source.starts_with(&workspace) || guard.is_denied(&source) || !source.is_file() {
                    continue;
                }
                let mut bytes = Vec::new();
                File::open(source)?.take(MAX_IMAGE_BYTES as u64 + 1).read_to_end(&mut bytes)?;
                if bytes.len() > MAX_IMAGE_BYTES || bytes.len() as u64 != att.bytes
                    || detect_image_mime(&bytes) != Some(att.mime_type.as_str()) { continue; }
                fs::create_dir_all(scratch.join("media"))?;
                fs::write(scratch.join("media").join(name), bytes)?;
            }
        }
    }
    Ok(())
}

fn pack(paths: &DataPaths, scratch: &Path, secret: Option<String>) -> io::Result<PathBuf> {
    let ext = if secret.is_some() { "animus" } else { "auto" };
    let key = match secret {
        Some(pass) if pass.chars().count() >= 12 => pass.into_bytes(),
        Some(_) => return Err(invalid("Use at least 12 characters")),
        None => local_key(&paths.root, true)?,
    };
    let salt = random()?;
    let mut records = Records::new(&key, &salt)?;
    let tmp = scratch.join("snapshot");
    let mut out = exclusive(&tmp)?;
    out.write_all(MAGIC)?;
    out.write_all(&salt)?;
    let db = scratch.join("ledger.db");
    check_ledger(&db)?;
    add(&mut records, &mut out, &db, "")?;
    let cfg_path = paths.root.join("config.json");
    if cfg_path.is_file() {
        let mut cfg: NodeConfig = serde_json::from_slice(&fs::read(cfg_path)?)?;
        collect_media(paths, &cfg, &db, scratch)?;
        cfg.llm.api_key.clear();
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
        if !source.try_exists()? { continue; }
        if !source.symlink_metadata()?.is_dir() { return Err(invalid("Unexpected directory link")); }
        for entry in fs::read_dir(source)? {
            let file = entry?;
            if !file.file_type()?.is_file() { continue; }
            if sub == "characters" && file.path().extension().is_none_or(|s| s != "json") { continue; }
            add(&mut records, &mut out, &file.path(), sub)?;
        }
    }
    // Authenticated empty descriptor seals the final entry. EOF alone is never accepted.
    records.write(&mut out, Vec::new())?;
    out.sync_all()?;
    drop(out);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    let dest = paths.backups_dir.join(format!("animus-{now}-{}.{ext}", Uuid::now_v7()));
    fs::rename(tmp, &dest)?;
    Ok(dest)
}

fn check_ledger(path: &Path) -> io::Result<()> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(io::Error::other)?;
    let integrity: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(io::Error::other)?;
    if integrity != "ok" { return Err(invalid("SQLite integrity check failed")); }
    conn.prepare("SELECT event_id,payload_json,sync_state FROM events LIMIT 0")
        .map_err(io::Error::other)?;
    conn.prepare("SELECT channel,last_cloud_seq FROM sync_cursors LIMIT 0")
        .map_err(io::Error::other)?;
    Ok(())
}

pub async fn create(paths: DataPaths, store: StoreHandle, pass: Option<String>) -> Result<PathBuf, String> {
    let scratch = Scratch::new(&paths.backups_dir).map_err(|e| e.to_string())?;
    store.backup_to(scratch.0.join("ledger.db")).await.map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || pack(&paths, &scratch.0, pass))
        .await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub files: usize,
    pub bytes: u64,
    pub directory: Option<PathBuf>,
}

pub fn restore(paths: &DataPaths, name: &str, pass: Option<String>, verify_only: bool) -> io::Result<Report> {
    if !simple_name(name) { return Err(invalid("Invalid backup name")); }
    let path = paths.backups_dir.join(name);
    if !path.symlink_metadata()?.is_file() { return Err(invalid("Invalid archive")); }
    if name.starts_with("animus-") && name.ends_with(".db") {
        // Older releases exported an unencrypted, ledger-only SQLite file.
        let scratch = Scratch::new(&paths.root.join("restores"))?;
        let ledger = scratch.0.join("ledger.db");
        let bytes = io::copy(&mut File::open(&path)?, &mut exclusive(&ledger)?)?;
        check_ledger(&ledger)?;
        let directory = if verify_only { None } else {
            let target = paths.root.join("restores").join(Uuid::new_v4().to_string());
            fs::rename(&scratch.0, &target)?;
            Some(target)
        };
        return Ok(Report { files: 1, bytes, directory });
    }
    let secret = if name.ends_with(".auto") {
        local_key(&paths.root, false)?
    } else if name.ends_with(".animus") {
        pass.ok_or_else(|| invalid("Password required"))?.into_bytes()
    } else { return Err(invalid("Unknown backup type")); };
    let mut input = File::open(path)?;
    let mut magic = [0; 8];
    input.read_exact(&mut magic)?;
    if &magic != MAGIC { return Err(invalid("Invalid archive header")); }
    let mut salt = [0; 32];
    input.read_exact(&mut salt)?;
    let mut records = Records::new(&secret, &salt)?;
    let parent = paths.root.join("restores");
    let scratch = Scratch::new(&parent)?;
    let mut report = Report { files: 0, bytes: 0, directory: None };
    loop {
        let header = records.read(&mut input, 4096)?;
        if header.is_empty() { break; }
        let entry: Entry = serde_json::from_slice(&header)?;
        entry.validate()?;
        let dir = scratch.0.join(&entry.folder);
        fs::create_dir_all(&dir)?;
        let path = dir.join(&entry.name);
        let mut output = exclusive(&path)?;
        let mut left = entry.bytes;
        while left > 0 {
            let data = records.read(&mut input, CHUNK)?;
            if data.len() as u64 != left.min(CHUNK as u64) { return Err(invalid("Incomplete entry")); }
            output.write_all(&data)?;
            left -= data.len() as u64;
        }
        output.sync_all()?;
        if entry.folder == "characters" {
            let cfg = CharacterConfig::load_from_file(&path)?;
            CharacterConfig::validate_id(&cfg.character_id).map_err(io::Error::other)?;
            if entry.name != format!("{}.json", cfg.character_id) { return Err(invalid("Role mismatch")); }
        } else if entry.folder.is_empty() && entry.name == "config.json" {
            let _: NodeConfig = serde_json::from_slice(&fs::read(path)?)?;
        }
        report.files += 1;
        report.bytes += entry.bytes;
    }
    if input.read(&mut [0])? != 0 { return Err(invalid("Trailing archive data")); }
    check_ledger(&scratch.0.join("ledger.db"))?;
    if !verify_only {
        let final_dir = parent.join(Uuid::new_v4().to_string());
        fs::rename(&scratch.0, &final_dir)?;
        report.directory = Some(final_dir);
    }
    Ok(report)
}
