use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::{Engine, engine::general_purpose::STANDARD};
use iroh::EndpointAddr;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::p2p::{AuthResult, KnownDeviceRecord, TerritoryPolicyStore};
use super::{ApiState, PeerScope, RpcRequest, RpcResponse};
use crate::storage::{
    StoreHandle,
    sqlite::{FileChunk, PeerFile},
};

pub(super) fn router() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/files", get(list))
        .route("/api/v1/files/{id}", get(download).delete(remove))
        .route("/api/v1/files/send", post(send))
        .route("/api/v1/files/chunk", post(transfer_chunk))
}

// The name is display metadata only. Never interpret a peer's string as a path.
pub(super) fn decode_file(name: &str, data: &str) -> Option<Vec<u8>> {
    const MAX: usize = 1024 * 1024;
    if name.trim().is_empty()
        || name.len() > 255
        || matches!(name, "." | "..")
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
        || data.len() > MAX.div_ceil(3) * 4
    {
        return None;
    }
    STANDARD
        .decode(data)
        .ok()
        .filter(|bytes| bytes.len() <= MAX)
}

fn device_has_scope(
    territory: &TerritoryPolicyStore,
    dev: &KnownDeviceRecord,
    scope: PeerScope,
) -> bool {
    if let Some(owner_uid) = dev.owner_user_id.as_deref()
        && territory.check_user_device_scope(owner_uid, &dev.device_id, scope)
            == AuthResult::Allowed
    {
        return true;
    }
    territory.list_inbound_rules().into_iter().any(|rule| {
        rule.enabled
            && rule.scopes.contains(&scope)
            && rule
                .device_id
                .as_deref()
                .is_none_or(|d| d == dev.device_id)
    })
}

#[derive(Deserialize)]
struct Transfer {
    peer_id: String,
    name: String,
    data: String,
}

async fn send(
    State(state): State<ApiState>,
    Json(file): Json<Transfer>,
) -> Result<Json<bool>, (StatusCode, String)> {
    let p2p = state
        .p2p
        .ok_or((StatusCode::SERVICE_UNAVAILABLE, "P2P offline".into()))?;
    let peer = state
        .territory
        .resolve_device(&file.peer_id)
        .filter(|p| p.device_id == file.peer_id)
        .ok_or((StatusCode::NOT_FOUND, "Unknown peer".into()))?;
    let id: iroh::EndpointId = peer
        .device_id
        .parse()
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid endpoint ID".to_owned()))?;
    let target = peer.endpoint_addr.unwrap_or_else(|| EndpointAddr::from(id));
    if target.id != id || decode_file(&file.name, &file.data).is_none() {
        return Err((StatusCode::BAD_REQUEST, "Invalid destination or file".into()));
    }
    let request = RpcRequest::SendFile {
        name: file.name,
        data: file.data,
    };
    match p2p.call_peer(target, request).await {
        Ok(RpcResponse::Ack { ok: true }) => Ok(Json(true)),
        Ok(RpcResponse::Error { code, .. }) => Err((StatusCode::BAD_GATEWAY, code)),
        _ => Err((StatusCode::BAD_GATEWAY, "Transfer not confirmed".into())),
    }
}

async fn list(State(state): State<ApiState>) -> Result<Json<Vec<PeerFile>>, StatusCode> {
    state
        .store
        .files()
        .await
        .map(Json)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

#[derive(Deserialize, Default)]
struct Offset {
    #[serde(default)]
    offset: i64,
}

async fn download(
    State(state): State<ApiState>,
    Path(id): Path<i64>,
    Query(query): Query<Offset>,
) -> Result<Json<String>, StatusCode> {
    let bytes = state
        .store
        .file_part(id, query.offset, None)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    bytes
        .map(|b| Json(STANDARD.encode(b)))
        .ok_or(StatusCode::NOT_FOUND)
}

async fn remove(
    State(state): State<ApiState>,
    Path(id): Path<i64>,
) -> Result<Json<bool>, StatusCode> {
    state
        .store
        .delete_file(id)
        .await
        .map(Json)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

#[derive(Serialize, Deserialize)]
struct Piece {
    name: String,
    digest: String,
    size: i64,
    offset: i64,
    data: String,
}

impl Piece {
    fn into_part(self, sender: String) -> Result<FileChunk, String> {
        let bytes = decode_file(&self.name, &self.data).ok_or("Invalid file or chunk")?;
        Ok(FileChunk {
            sender,
            name: self.name,
            bytes,
            digest: self.digest,
            size: self.size,
            offset: self.offset,
        })
    }
}

#[derive(Deserialize)]
struct Delivery {
    peer_id: String,
    offer: bool,
    part: Piece,
}

async fn transfer_chunk(
    State(state): State<ApiState>,
    Json(body): Json<Delivery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let peer = state
        .territory
        .resolve_device(&body.peer_id)
        .filter(|p| p.device_id == body.peer_id)
        .ok_or((StatusCode::NOT_FOUND, "Unknown peer".into()))?;
    if body.offer {
        if !device_has_scope(&state.territory, &peer, PeerScope::FileCollect) {
            return Err((
                StatusCode::FORBIDDEN,
                "Enable file_collect for this peer".into(),
            ));
        }
        let part = body
            .part
            .into_part(format!("out:{}", peer.device_id))
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        let next = state
            .store
            .append_file(part)
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        return Ok(Json(json!({ "next": next })));
    }
    let p2p = state
        .p2p
        .ok_or((StatusCode::SERVICE_UNAVAILABLE, "P2P offline".into()))?;
    let id: iroh::EndpointId = peer
        .device_id
        .parse()
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid endpoint ID".to_owned()))?;
    let target = peer.endpoint_addr.unwrap_or_else(|| EndpointAddr::from(id));
    if target.id != id || decode_file(&body.part.name, &body.part.data).is_none() {
        return Err((StatusCode::BAD_REQUEST, "Invalid destination or file".into()));
    }
    let payload_json = serde_json::to_string(&body.part)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let request = RpcRequest::ClientCall {
        action: "file_upload".into(),
        payload_json,
    };
    match p2p.call_peer(target, request).await {
        Ok(RpcResponse::ClientJson { body_json }) => {
            let val: Value = serde_json::from_str(&body_json)
                .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
            Ok(Json(val))
        }
        Ok(RpcResponse::Error { message, .. }) => Err((StatusCode::BAD_GATEWAY, message)),
        _ => Err((StatusCode::BAD_GATEWAY, "Transfer not confirmed".into())),
    }
}

pub(crate) async fn remote(
    store: &StoreHandle,
    peer_id: &str,
    action: &str,
    raw: &str,
) -> Result<Value, String> {
    match action {
        "file_upload" => {
            let piece: Piece = serde_json::from_str(raw).map_err(|e| e.to_string())?;
            let part = piece.into_part(peer_id.to_owned())?;
            let next = store.append_file(part).await.map_err(|e| e.to_string())?;
            Ok(json!({ "next": next }))
        }
        "file_offers" => {
            let prefix = format!("out:{peer_id}");
            let offers: Vec<PeerFile> = store
                .files()
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter(|f| f.sender == prefix)
                .collect();
            Ok(json!({ "files": offers }))
        }
        "file_download" => {
            #[derive(Deserialize)]
            struct Read {
                id: i64,
                #[serde(default)]
                offset: i64,
            }
            let req: Read = serde_json::from_str(raw).map_err(|e| e.to_string())?;
            let bytes = store
                .file_part(req.id, req.offset, Some(peer_id.to_owned()))
                .await
                .map_err(|_| "Cannot read file")?
                .ok_or("No file for this device")?;
            Ok(json!({ "data": STANDARD.encode(bytes) }))
        }
        _ => Err("Unknown file action".into()),
    }
}

struct Publish {
    store: StoreHandle,
    territory: TerritoryPolicyStore,
    workspace: std::path::PathBuf,
    guard: crate::runtime::SecurityGuardrails,
}

pub(super) fn register_publish(
    plugins: &crate::runtime::PluginRegistry,
    character: &str,
    territory: TerritoryPolicyStore,
    store: StoreHandle,
    cfg: &crate::runtime::NodeConfig,
    paths: &crate::storage::DataPaths,
) -> Result<(), String> {
    let tool = Publish {
        store,
        territory,
        workspace: cfg.workspace_root.clone(),
        guard: crate::runtime::SecurityGuardrails::default_for_data_dir(
            Some(paths.root()),
            &cfg.bash.extra_denied_paths,
            None,
            true,
        ),
    };
    plugins.register_plugin(
        "core.artifacts",
        Some(character.to_owned()),
        vec![std::sync::Arc::new(tool)],
    )?;
    Ok(())
}

impl crate::runtime::HostCapability for Publish {
    fn spec(&self) -> crate::runtime::CapabilitySpec {
        crate::runtime::CapabilitySpec {
            name: "artifact.publish".into(),
            signature: "{ path: string, recipient: string } -> { name, size, digest }".into(),
            description: "Publish a completed workspace file for one paired device by exact ID or unique label. Requires file_collect on that device. Do not publish files without the user's instruction.".into(),
        }
    }

    fn invoke(&self, args: Value) -> crate::runtime::BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            let recipient = args["recipient"].as_str().ok_or("Missing recipient")?;
            let devices = self.territory.list_devices();
            let matches: Vec<_> = devices
                .iter()
                .filter(|d| d.device_id == recipient || d.label == recipient)
                .collect();
            if matches.len() != 1 {
                return Err("Unknown or ambiguous recipient".into());
            }
            let dev = matches[0];
            if !device_has_scope(&self.territory, dev, PeerScope::FileCollect) {
                return Err("Recipient lacks file_collect".into());
            }
            let source = crate::runtime::tools::guardrails::resolve_guarded_path(
                &self.workspace,
                args["path"].as_str().ok_or("Missing path")?,
                &self.guard,
            )?
            .canonicalize()
            .map_err(|e| e.to_string())?;
            if !source.starts_with(self.workspace.canonicalize().map_err(|e| e.to_string())?)
                || self.guard.is_denied(&source)
                || !source.is_file()
            {
                return Err("Expected an allowed file in the workspace".into());
            }
            let name = source
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or("Invalid name")?
                .to_string();
            decode_file(&name, "").ok_or("Invalid name")?;
            let (mut file, size, digest) = tokio::task::spawn_blocking(move || {
                use sha2::{Digest, Sha256};
                use std::io::{Read, Seek};
                let mut file = std::fs::File::open(source)?;
                let size = file.metadata()?.len();
                if size > 134_217_728 {
                    return Err(std::io::Error::other("File exceeds 128 MiB"));
                }
                let mut hash = Sha256::new();
                let mut buf = vec![0; 65_536];
                let mut limited = (&mut file).take(size);
                loop {
                    let n = limited.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    hash.update(&buf[..n]);
                }
                file.rewind()?;
                let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
                Ok((file, size as i64, digest))
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
            let id = dev.device_id.clone();
            let mut offset = 0i64;
            loop {
                use std::io::{Read, Seek, SeekFrom};
                if !device_has_scope(&self.territory, dev, PeerScope::FileCollect) {
                    return Err("Recipient no longer authorized".into());
                }
                let mut bytes = vec![0; (size - offset).min(1_048_576) as usize];
                file.seek(SeekFrom::Start(offset as u64))
                    .and_then(|_| file.read_exact(&mut bytes))
                    .map_err(|e| e.to_string())?;
                offset = self
                    .store
                    .append_file(FileChunk {
                        sender: format!("out:{id}"),
                        name: name.clone(),
                        digest: digest.clone(),
                        size,
                        offset,
                        bytes,
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                if offset == size {
                    break;
                }
            }
            Ok(json!({ "name": name, "size": size, "digest": digest }))
        })
    }
}

pub(super) async fn read_upload(
    store: &StoreHandle,
    sender: &str,
    name: &str,
    digest: &str,
) -> Result<Vec<u8>, String> {
    let (id, bytes) = staged_upload(store, sender, name, digest).await?;
    store.delete_file(id).await.map_err(|e| e.to_string())?;
    Ok(bytes)
}

pub(super) async fn staged_upload(
    store: &StoreHandle, sender: &str, name: &str, digest: &str,
) -> Result<(i64, Vec<u8>), String> {
    let file = store.files().await.map_err(|e| e.to_string())?
        .into_iter()
        .find(|f| f.sender == sender && f.name == name && f.digest == digest)
        .ok_or("Attachment unavailable")?;
    let mut bytes = Vec::with_capacity(file.size as usize);
    while bytes.len() < file.size as usize {
        let chunk = store.file_part(file.id, bytes.len() as i64, None)
            .await.map_err(|e| e.to_string())?
            .filter(|part| !part.is_empty())
            .ok_or("Incomplete attachment")?;
        bytes.extend(chunk);
    }
    Ok((file.id, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_paths_bad_encoding_and_oversized_input() {
        assert!(decode_file("../test", "YQ==").is_none());
        assert!(decode_file("a", "***").is_none());
        assert!(decode_file("a", &STANDARD.encode(vec![0; 1024 * 1024 + 1])).is_none());
        assert!(decode_file("a", &STANDARD.encode(vec![0; 1024 * 1024])).is_some());
    }

    #[tokio::test]
    async fn chunked_resume_sha256_and_recipient_isolation() {
        use sha2::{Digest, Sha256};

        let dir = std::env::temp_dir().join(format!("animus-files-test-{}", uuid::Uuid::new_v4()));
        let paths = crate::storage::DataPaths::from_root(&dir);
        paths.ensure_dirs().unwrap();
        let store = StoreHandle::spawn(crate::storage::SqliteStore::open_in_data_dir(&paths).unwrap());

        let payload = b"hello chunked animus file transfer!".to_vec();
        let digest: String = Sha256::digest(&payload)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let size = payload.len() as i64;
        let split = 12usize;

        // First chunk (offset 0) -> partial, not yet visible in completed list.
        let p1 = json!({
            "name": "report.txt",
            "digest": digest,
            "size": size,
            "offset": 0,
            "data": STANDARD.encode(&payload[..split]),
        });
        let r1 = remote(&store, "dev-alice", "file_upload", &p1.to_string())
            .await
            .unwrap();
        assert_eq!(r1["next"], split as i64);
        assert!(store.files().await.unwrap().is_empty());

        // Second chunk completes the file and verifies SHA-256.
        let p2 = json!({
            "name": "report.txt",
            "digest": digest,
            "size": size,
            "offset": split as i64,
            "data": STANDARD.encode(&payload[split..]),
        });
        let r2 = remote(&store, "dev-alice", "file_upload", &p2.to_string())
            .await
            .unwrap();
        assert_eq!(r2["next"], size);
        let listed = store.files().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "report.txt");

        assert!(read_upload(&store, "dev-bob", "report.txt", &digest).await.is_err());
        assert_eq!(read_upload(&store, "dev-alice", "report.txt", &digest).await.unwrap(), payload);

        // Directed offer for dev-phone is visible ONLY to dev-phone, never to dev-other.
        store
            .append_file(FileChunk {
                sender: "out:dev-phone".into(),
                name: "artifact.bin".into(),
                digest: digest.clone(),
                size,
                offset: 0,
                bytes: payload.clone(),
            })
            .await
            .unwrap();
        let phone_offers = remote(&store, "dev-phone", "file_offers", "{}")
            .await
            .unwrap();
        assert_eq!(phone_offers["files"].as_array().unwrap().len(), 1);
        let offer_id = phone_offers["files"][0]["id"].as_i64().unwrap();

        let other_offers = remote(&store, "dev-other", "file_offers", "{}")
            .await
            .unwrap();
        assert!(other_offers["files"].as_array().unwrap().is_empty());
        assert!(
            remote(
                &store,
                "dev-other",
                "file_download",
                &json!({"id": offer_id, "offset": 0}).to_string()
            )
            .await
            .is_err()
        );
        let dl = remote(
            &store,
            "dev-phone",
            "file_download",
            &json!({"id": offer_id, "offset": 0}).to_string(),
        )
        .await
        .unwrap();
        assert_eq!(STANDARD.decode(dl["data"].as_str().unwrap()).unwrap(), payload);

        let _ = std::fs::remove_dir_all(dir);
    }
}
