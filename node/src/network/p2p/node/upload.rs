use super::*;
use crate::storage::sqlite::{FileChunk, uploads::Upload};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Mutex;

const IDLE: Duration = Duration::from_secs(45);
const FRAME: usize = 64 * 1024;
const FLUSH: usize = 512 * 1024;

#[derive(Default, Clone)]
pub(super) struct Active(Arc<Mutex<HashSet<String>>>);
struct Lease<'a>(&'a Active, String);

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.0.lock() {
            active.remove(&self.1);
        }
    }
}

fn authorized(
    ctx: &ServerAcceptContext,
    caller: &CallerIdentity,
    chat: bool,
) -> Result<(), String> {
    let allowed = |scope| {
        ctx.territory
            .check_user_device_scope(&caller.user_id, &caller.device_id, scope)
            == AuthResult::Allowed
    };
    if !allowed(PeerScope::FileReceive) {
        return Err("forbidden: file_receive required".into());
    }
    if chat && !allowed(PeerScope::ClientChat) {
        return Err("forbidden: client_chat required".into());
    }
    Ok(())
}

fn parse(caller: &CallerIdentity, body: &Value) -> Result<Arc<Upload>, String> {
    let metadata = body.to_string();
    if metadata.len() > 4096 {
        return Err("Metadata too large".into());
    }
    let transfer: Uuid =
        serde_json::from_value(body["transfer_id"].clone()).map_err(|_| "Invalid transfer ID")?;
    let name = body["name"].as_str().ok_or("Missing name")?;
    crate::network::routes_files::decode_file(name, "").ok_or("Invalid name")?;
    let digest = body["digest"].as_str().ok_or("Missing digest")?;
    let size = body["size"].as_i64().ok_or("Missing size")?;
    let chat = body["chat"].as_bool().ok_or("Missing destination")?;
    if !(0..=128 * 1024 * 1024).contains(&size)
        || (chat && !(1..=15 * 1024 * 1024).contains(&size))
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("Invalid upload size or digest".into());
    }
    let key = json!([caller.user_id, caller.device_id, transfer]).to_string();
    let sender = if chat {
        format!("stream:{key}")
    } else {
        caller.device_id.clone()
    };
    Ok(Arc::new(Upload {
        key,
        metadata,
        sender,
        name: name.into(),
        digest: digest.into(),
        size,
        chat,
    }))
}

struct Replies<'a>(&'a mut SendStream, SessionSendCipher);
impl Replies<'_> {
    async fn send(&mut self, body: Value) -> Result<(), String> {
        let bytes = self
            .1
            .encrypt_frame(body.to_string().as_bytes())
            .map_err(|e| e.to_string())?;
        tokio::time::timeout(IDLE, write_frame(self.0, &bytes))
            .await
            .map_err(|_| "Response timeout")?
    }
}

pub(super) async fn receive(
    ctx: &ServerAcceptContext,
    caller: &CallerIdentity,
    body: Value,
    recv: &mut RecvStream,
    send: &mut SendStream,
    mut rx: SessionRecvCipher,
    tx: SessionSendCipher,
) {
    let mut replies = Replies(send, tx);
    let result = run(ctx, caller, body, recv, &mut rx, &mut replies).await;
    let reply = match result {
        Ok(data) => json!({"type":"complete","data":data}),
        Err(message) => json!({"type":"error","message":message}),
    };
    let _ = replies.send(reply).await;
}

async fn run(
    ctx: &ServerAcceptContext,
    caller: &CallerIdentity,
    body: Value,
    recv: &mut RecvStream,
    rx: &mut SessionRecvCipher,
    replies: &mut Replies<'_>,
) -> Result<Value, String> {
    let u = parse(caller, &body)?;
    authorized(ctx, caller, u.chat)?;
    let store = ctx.store.as_ref().ok_or("Storage unavailable")?;
    let handler = ctx.client_handler.read().ok().and_then(|g| g.clone());
    let attachment = || handler.as_ref().ok_or("Attachment handler unavailable");
    if u.chat {
        attachment()?.stream_attachment(caller, &body, None).await?;
    }
    // Serialize concurrent reconnects without holding a mutex across I/O.
    if !ctx
        .uploads
        .0
        .lock()
        .map_err(|_| "Upload lock unavailable")?
        .insert(u.key.clone())
    {
        return Err("Upload busy".into());
    }
    let _lease = Lease(&ctx.uploads, u.key.clone());
    let state = store
        .upload_state(u.clone(), None)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(receipt) = state.receipt {
        return serde_json::from_str(&receipt).map_err(|e| e.to_string());
    }
    let mut offset = state.offset.unwrap_or(0);
    replies
        .send(json!({"type":"ready","offset":offset}))
        .await?;
    // Coalesce small wire frames into bounded SQLite transactions. The sender
    // may keep writing while progress acknowledgements travel in reverse.
    while offset < u.size || (state.offset.is_none() && u.size == 0) {
        let target = (u.size - offset).min(FLUSH as i64) as usize;
        let mut bytes = Vec::with_capacity(target);
        while bytes.len() < target {
            let frame = tokio::time::timeout(IDLE, read_frame(recv, FRAME + 24))
                .await
                .map_err(|_| "Upload idle")??;
            let data = rx.decrypt_frame(&frame).map_err(|e| e.to_string())?;
            if data.len() != FRAME.min(target - bytes.len()) {
                return Err("Invalid upload frame size".into());
            }
            bytes.extend(data);
        }
        authorized(ctx, caller, u.chat)?;
        let next = store
            .append_file(FileChunk {
                sender: u.sender.clone(),
                name: u.name.clone(),
                digest: u.digest.clone(),
                size: u.size,
                offset,
                bytes,
            })
            .await
            .map_err(|e| e.to_string())?;
        if next != offset + target as i64 {
            return Err("Upload cursor changed".into());
        }
        offset = next;
        if offset == u.size {
            break;
        }
        replies
            .send(json!({"type":"progress","offset":offset}))
            .await?;
    }
    if tokio::time::timeout(IDLE, recv.read_to_end(0))
        .await
        .map_err(|_| "Missing upload FIN")?
        .is_err()
    {
        return Err("Unexpected data after upload".into());
    }
    authorized(ctx, caller, u.chat)?;
    let result = if u.chat {
        attachment()?
            .stream_attachment(caller, &body, Some((&u.sender, state.id)))
            .await?
    } else {
        json!({"next":u.size})
    };
    store
        .upload_state(u, Some(result.to_string()))
        .await
        .map_err(|e| e.to_string())?;
    Ok(result)
}
