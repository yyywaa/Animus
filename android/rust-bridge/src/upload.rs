//! One authenticated, bidirectional stream per file. Only the initial request
//! and receiver acknowledgements are JSON. Payload frames are raw file bytes.
use super::*;
use iroh::endpoint::RecvStream;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

const FRAME: usize = 64 * 1024;
const IDLE: Duration = Duration::from_secs(45);

async fn reply(
    recv: &mut RecvStream,
    rx: &mut animus_crypto::SessionRecvCipher,
) -> Result<Value, String> {
    let bytes = read_frame(recv, 64 * 1024).await?;
    let plain = rx.decrypt_frame(&bytes).map_err(|e| e.to_string())?;
    let value: Value = serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
    if value["type"] == "error" {
        let message = value["message"].as_str().unwrap_or("Upload rejected");
        if value["code"] == "bad_request"
            && message.contains("unknown variant `file_upload_stream`")
        {
            return Ok(json!({"type":"unsupported"}));
        }
        if message == "Upload busy" {
            return Err(message.into());
        }
        return Err(format!("Rejected: {message}"));
    }
    Ok(value)
}

async fn attempt(
    ep: &Endpoint,
    store: &BridgeIdentityStore,
    addr: EndpointAddr,
    file: &mut File,
    metadata: &Value,
    progress: &mut impl FnMut(u64, u64) -> bool,
) -> Result<Value, String> {
    let size = metadata["size"].as_u64().ok_or("Invalid size")?;
    let (_conn, mut send, mut recv, mut tx, mut rx, first) = tokio::time::timeout(IDLE, async {
        let conn = ep
            .connect(addr, ANIMUS_RPC_ALPN)
            .await
            .map_err(|e| format!("connect failed: {e}"))?;
        let (mut send, mut recv, cipher) = run_client_pq_ake(&conn, store).await?;
        let (mut tx, mut rx) = cipher.split();
        let req = json!({"type":"file_upload_stream","metadata":metadata});
        let frame = tx
            .encrypt_frame(req.to_string().as_bytes())
            .map_err(|e| e.to_string())?;
        write_frame(&mut send, &frame).await?;
        let first = reply(&mut recv, &mut rx).await?;
        Ok::<_, String>((conn, send, recv, tx, rx, first))
    })
    .await
    .map_err(|_| "Upload timed out")??;
    match first["type"].as_str() {
        Some("unsupported") => return Ok(json!({"legacy":true})),
        Some("complete") if first["data"]["next"] == size => return Ok(first["data"].clone()),
        Some("ready") => {}
        _ => return Err("Unexpected upload response".into()),
    }
    let offset = first["offset"]
        .as_u64()
        .filter(|n| *n <= size)
        .ok_or("Invalid offset")?;
    if !progress(offset, size) {
        return Err("Cancelled".into());
    }
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("File: {e}"))?;
    let writer = async {
        let mut buf = vec![0u8; FRAME];
        let mut remaining = size - offset;
        while remaining > 0 {
            let n = remaining.min(FRAME as u64) as usize;
            file.read_exact(&mut buf[..n])
                .map_err(|e| format!("File: {e}"))?;
            let frame = tx.encrypt_frame(&buf[..n]).map_err(|e| e.to_string())?;
            tokio::time::timeout(IDLE, write_frame(&mut send, &frame))
                .await
                .map_err(|_| "Upload timed out")??;
            remaining -= n as u64;
        }
        send.finish().map_err(|e| format!("finish failed: {e}"))
    };
    let reader = async {
        let mut confirmed = offset;
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(120), reply(&mut recv, &mut rx))
                .await
                .map_err(|_| "Upload timed out")??;
            match msg["type"].as_str() {
                Some("complete") if msg["data"]["next"] == size => {
                    return Ok::<_, String>(msg["data"].clone());
                }
                Some("progress") => {
                    confirmed = msg["offset"]
                        .as_u64()
                        .filter(|n| *n > confirmed && *n <= size)
                        .ok_or("Invalid progress")?;
                    if !progress(confirmed, size) {
                        return Err("Cancelled".into());
                    }
                }
                _ => return Err("Unexpected upload response".into()),
            }
        }
    };
    let (_, result) = tokio::try_join!(writer, reader)?;
    Ok(result)
}

pub async fn upload_file(
    ep: &Endpoint,
    store: &BridgeIdentityStore,
    addr: EndpointAddr,
    mut file: File,
    mut metadata: Value,
    mut progress: impl FnMut(u64, u64) -> bool,
) -> Result<Value, String> {
    if !metadata.is_object()
        || metadata["transfer_id"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .is_none()
    {
        return Err("Missing transfer ID".into());
    }
    let stat = file.metadata().map_err(|e| e.to_string())?;
    if !stat.is_file() || file.rewind().is_err() {
        return Ok(json!({"spool":true}));
    }
    let size = stat.len();
    if metadata["chat"] == true && !(1..=15 * 1024 * 1024).contains(&size) {
        return Err("附件大小需在 1 字节到 15 MiB 之间".into());
    }
    if size > 128 * 1024 * 1024 {
        return Err("Maximum file size is 128 MiB".into());
    }
    let mut hash = Sha256::new();
    let mut buf = vec![0; FRAME];
    let mut left = size;
    while left > 0 {
        let n = left.min(FRAME as u64) as usize;
        file.read_exact(&mut buf[..n]).map_err(|e| e.to_string())?;
        hash.update(&buf[..n]);
        left -= n as u64;
    }
    let digest = hash.finalize();
    metadata["size"] = json!(size);
    metadata["digest"] = json!(
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    // Bind the pending Android selection to the actual content even if the URI changed in place.
    let id = Sha256::digest(metadata.to_string().as_bytes());
    metadata["transfer_id"] = json!(Uuid::from_slice(&id[..16]).unwrap());
    for retry in 0..=2 {
        match attempt(ep, store, addr.clone(), &mut file, &metadata, &mut progress).await {
            Ok(result) => {
                if result["legacy"] != true {
                    progress(size, size);
                }
                return Ok(result);
            }
            Err(e)
                if retry < 2
                    && (e.starts_with("connect failed:")
                        || e.starts_with("read frame ")
                        || e.starts_with("write frame ")
                        || e.starts_with("finish failed:")
                        || e.starts_with("open_bi ")
                        || e == "ServerHello timed out"
                        || e == "Upload timed out"
                        || e == "Upload busy") =>
            {
                tokio::time::sleep(Duration::from_millis(400 * (retry + 1))).await;
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_animus_android_IrohBridge_nativeUpload(
    mut env: JNIEnv,
    _class: JClass,
    peer: JString,
    direct: JString,
    fd: jni::sys::jint,
    meta: JString,
    callback: JObject,
) -> jstring {
    use std::os::fd::BorrowedFd;
    let result = (|| -> Result<Value, String> {
        let addr = parse_endpoint_addr(
            &jstr_to_rust(&mut env, peer)?,
            &jstr_to_rust(&mut env, direct)?,
        )?;
        let metadata =
            serde_json::from_str(&jstr_to_rust(&mut env, meta)?).map_err(|e| e.to_string())?;
        if fd < 0 {
            return Err("Invalid file descriptor".into());
        }
        // SAFETY: ParcelFileDescriptor.use keeps the original open through this synchronous call.
        let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
        let file = File::from(borrowed.try_clone_to_owned().map_err(|e| e.to_string())?);
        let state = bridge()?;
        state.rt.block_on(async {
            let ep = state
                .endpoint
                .read()
                .await
                .clone()
                .ok_or("endpoint not started")?;
            let store = state
                .identity_store
                .read()
                .await
                .clone()
                .ok_or("identity store not started")?;
            upload_file(&ep, &store, addr, file, metadata, |sent, total| {
                env.call_method(
                    &callback,
                    "onProgress",
                    "(JJ)Z",
                    &[JValue::Long(sent as i64), JValue::Long(total as i64)],
                )
                .and_then(|v| v.z())
                .unwrap_or(false)
            })
            .await
        })
    })();
    let out = match result {
        Ok(data) => ok_json(data),
        Err(e) => err_json(e),
    };
    rust_to_jstr(&mut env, &out)
}
