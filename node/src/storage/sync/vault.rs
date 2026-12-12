//! Account-scoped R2 transfer over the authenticated sync origin. Uploads
//! are explicit; automatic local snapshots and key files never enter R2.
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use reqwest::{Method, RequestBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::CloudSyncClient;
use crate::storage::DataPaths;

const PART: u64 = 4 * 1024 * 1024;
const MAX: u64 = 4 * 1024 * 1024 * 1024;

#[derive(Serialize, Deserialize, Debug)]
pub struct Entry {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    pub size: u64,
    pub digest: String,
    pub received: u64,
    pub created: i64,
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 255 && !name.contains(['/', '\\', ':'])
        && !matches!(name, "." | "..") && !name.chars().any(char::is_control)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash_file(f: &mut File, size: u64) -> Result<String, String> {
    f.rewind().map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 65536];
    let mut left = size;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        f.read_exact(&mut buf[..n]).map_err(|e| e.to_string())?;
        hash.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(hex(&hash.finalize()))
}

impl CloudSyncClient {
    fn vault_request(&self, method: Method, suffix: &str) -> Result<RequestBuilder, String> {
        let url = reqwest::Url::parse(&format!("{}/api/v1/vault{suffix}", self.base_url))
            .map_err(|_| "Invalid sync URL")?;
        if url.scheme() != "https" && !matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")) {
            return Err("Remote transfers require HTTPS".into());
        }
        let token = self.token.as_deref().ok_or("Missing sync token")?;
        Ok(self.http.request(method, url).bearer_auth(token))
    }

    pub async fn vault_list(&self, page: u32) -> Result<Vec<Entry>, String> {
        send(self.vault_request(Method::GET, &format!("?page={page}"))?).await?
            .json().await.map_err(|e| e.to_string())
    }

    pub async fn vault_upload(&self, path: PathBuf, archive: bool) -> Result<Entry, String> {
        let name = path.file_name().and_then(|x| x.to_str()).filter(|n| valid_name(n))
            .ok_or("Invalid file name")?.to_owned();
        let (mut file, size, digest) = tokio::task::spawn_blocking(move || {
            let mut file = File::open(&path).map_err(|e| e.to_string())?;
            let meta = file.metadata().map_err(|e| e.to_string())?;
            if !meta.is_file() || meta.len() > MAX { return Err("Expected file up to 4 GiB".to_owned()); }
            if archive {
                let mut header = [0; 8];
                file.read_exact(&mut header).map_err(|e| e.to_string())?;
                if &header != b"ANIMUSB1" || path.extension().is_none_or(|ext| ext != "animus") {
                    return Err("Select an encrypted portable archive".into());
                }
            }
            let digest = hash_file(&mut file, meta.len())?;
            Ok((file, meta.len(), digest))
        }).await.map_err(|e| e.to_string())??;
        let kind = if archive { "backup" } else { "file" };
        let meta = serde_json::json!({"size":size, "name":name, "kind":kind, "digest":digest});
        let mut entry: Entry = send(self.vault_request(Method::POST, "")?.json(&meta)).await?
            .json().await.map_err(|e| e.to_string())?;
        if entry.digest != digest || entry.size != size || entry.name != name || entry.kind != kind
            || entry.received > size || (entry.received != size && entry.received % PART != 0)
        {
            return Err("Mismatched upload receipt".into());
        }
        #[derive(Deserialize)]
        struct Ack { next: u64 }
        while entry.received < size {
            let offset = entry.received;
            let len = PART.min(size - offset) as usize;
            let mut data = vec![0; len];
            file.seek(SeekFrom::Start(offset)).and_then(|_| file.read_exact(&mut data))
                .map_err(|e| e.to_string())?;
            let route = format!("/{}/{}", entry.id, offset / PART);
            let req = self.vault_request(Method::PUT, &route)?
                .header("X-Content-SHA256", hex(&Sha256::digest(&data))).body(data);
            let ack: Ack = send(req).await?.json().await.map_err(|e| e.to_string())?;
            if ack.next < offset + len as u64 || ack.next > size ||
                (ack.next != size && ack.next % PART != 0)
            { return Err("Invalid offset confirmation".into()); }
            entry.received = ack.next;
        }
        Ok(entry)
    }

    pub async fn vault_download(&self, paths: &DataPaths, id: Uuid) -> Result<PathBuf, String> {
        let entry: Entry = send(self.vault_request(Method::GET, &format!("/{id}"))?).await?
            .json().await.map_err(|e| e.to_string())?;
        if entry.id != id || entry.size != entry.received || entry.size > MAX || !valid_name(&entry.name)
            || !matches!(entry.kind.as_str(), "file" | "backup")
        { return Err("Invalid or incomplete transfer".into()); }
        let dir = paths.root.join("vault");
        secure_dir(&dir)?;
        let part = dir.join(format!(".{id}.part"));
        if part.symlink_metadata().is_ok_and(|m| !m.is_file()) { return Err("Invalid staging file".into()); }
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&part)
            .map_err(|e| e.to_string())?;
        let mut offset = file.metadata().map_err(|e| e.to_string())?.len();
        if offset > entry.size || (offset != entry.size && offset % PART != 0) {
            offset = 0;
            file.set_len(0).map_err(|e| e.to_string())?;
        }
        file.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
        while offset < entry.size {
            let route = format!("/{id}/{}", offset / PART);
            let mut resp = send(self.vault_request(Method::GET, &route)?).await?;
            let expected = resp.headers().get("X-Content-SHA256").and_then(|x| x.to_str().ok())
                .ok_or("Missing part digest")?.to_owned();
            let limit = PART.min(entry.size - offset) as usize;
            let mut data = Vec::with_capacity(limit);
            while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
                if data.len() + chunk.len() > limit { return Err("Oversized part".into()); }
                data.extend_from_slice(&chunk);
            }
            if data.len() != limit || hex(&Sha256::digest(&data)) != expected {
                return Err("Damaged part".into());
            }
            file.write_all(&data).and_then(|_| file.sync_data()).map_err(|e| e.to_string())?;
            offset += data.len() as u64;
        }
        let verified = tokio::task::spawn_blocking(move || hash_file(&mut file, offset))
            .await.map_err(|e| e.to_string())??;
        if verified != entry.digest {
            let _ = fs::remove_file(&part);
            return Err("File checksum mismatch".into());
        }
        let target = if entry.kind == "backup" {
            if !entry.name.ends_with(".animus") { return Err("Invalid archive name".into()); }
            secure_dir(&paths.backups_dir)?;
            paths.backups_dir.join(format!("r2-{id}.animus"))
        } else {
            let folder = dir.join(id.to_string());
            secure_dir(&folder)?;
            folder.join(entry.name)
        };
        // Never overwrite a local file on a repeated download.
        fs::hard_link(&part, &target).map_err(|e| format!("Cannot publish download: {e}"))?;
        fs::remove_file(part).map_err(|e| e.to_string())?;
        Ok(target)
    }
}

fn secure_dir(path: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    if !path.try_exists().map_err(|e| e.to_string())? {
        builder.create(path).map_err(|e| e.to_string())?;
    }
    if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) { return Err("Directory link rejected".into()); }
    Ok(())
}

async fn send(req: RequestBuilder) -> Result<reqwest::Response, String> {
    let response = req.send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("Vault HTTP {}. Check R2, the D1 migration and the ledger token.", response.status()));
    }
    Ok(response)
}
