use animus_crypto::{CharacterAuthClaim, PeerScope, ServerHello};
use iroh::endpoint::{ReadExactError, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::{CharacterPolicy, EventEnvelope, GroupAccessRole};
use crate::runtime::RegisteredPluginInfo;

pub const ANIMUS_RPC_ALPN: &[u8] = b"animus/rpc/2";
pub const ANIMUS_PAIR_ALPN: &[u8] = b"animus/pair/1";
pub const MAX_RPC_BYTES: usize = 16 * 1024 * 1024; // 16 MiB (fits base64-encoded 10 MiB images)

/// Deterministic domain-separated bytes signed by the owner's root `user.key`
/// when updating a character's full [`CharacterPolicy`].
pub fn policy_update_signing_bytes(
    character_uuid: Uuid,
    base_revision: u64,
    policy: &CharacterPolicy,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(512);
    buf.extend_from_slice(b"animus-policy-update-v2:");
    buf.extend_from_slice(character_uuid.as_bytes());
    buf.extend_from_slice(&base_revision.to_be_bytes());
    push_len_str(&mut buf, &policy.owner_user_id);

    push_u32(&mut buf, policy.direct_chat_users.len());
    for uid in &policy.direct_chat_users {
        push_len_str(&mut buf, uid);
    }

    push_u32(&mut buf, policy.group_members.len());
    for (uid, role) in &policy.group_members {
        push_len_str(&mut buf, uid);
        buf.push(match role {
            GroupAccessRole::Chat => 1,
            GroupAccessRole::Observe => 0,
        });
    }

    buf.push(u8::from(policy.share_owner_private_memory_externally));

    push_u32(&mut buf, policy.sync_device_ids.len());
    for dev in &policy.sync_device_ids {
        push_len_str(&mut buf, dev);
    }

    push_u32(&mut buf, policy.territory_grants.len());
    for (dev, scopes) in &policy.territory_grants {
        push_len_str(&mut buf, dev);
        push_u32(&mut buf, scopes.len());
        for scope in scopes {
            push_len_str(&mut buf, scope.canonical_str());
        }
    }

    push_u32(&mut buf, policy.revoked_device_ids.len());
    for dev in &policy.revoked_device_ids {
        push_len_str(&mut buf, dev);
    }

    buf.extend_from_slice(&policy.active_dek_version.to_be_bytes());
    buf
}

/// Deterministic domain-separated bytes signed by the owner's root `user.key`
/// when modifying a `Group` experience's `participants`, bound to monotonic
/// `expected_seq`, `expected_previous_participants`, and freshness window to prevent replay.
pub fn participants_update_signing_bytes(
    character_uuid: Uuid,
    experience_id: Uuid,
    expected_seq: u64,
    expected_previous_participants: &std::collections::BTreeSet<String>,
    participants: &std::collections::BTreeSet<String>,
    issued_at: i64,
    expires_at: Option<i64>,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(320);
    buf.extend_from_slice(b"animus-participants-update-v2:");
    buf.extend_from_slice(character_uuid.as_bytes());
    buf.extend_from_slice(experience_id.as_bytes());
    buf.extend_from_slice(&expected_seq.to_be_bytes());
    push_u32(&mut buf, expected_previous_participants.len());
    for uid in expected_previous_participants {
        push_len_str(&mut buf, uid);
    }
    push_u32(&mut buf, participants.len());
    for uid in participants {
        push_len_str(&mut buf, uid);
    }
    buf.extend_from_slice(&issued_at.to_be_bytes());
    match expires_at {
        Some(ts) => {
            buf.push(1);
            buf.extend_from_slice(&ts.to_be_bytes());
        }
        None => buf.push(0),
    }
    buf
}

fn push_u32(buf: &mut Vec<u8>, n: usize) {
    let len = u32::try_from(n).unwrap_or(u32::MAX);
    buf.extend_from_slice(&len.to_be_bytes());
}

fn push_len_str(buf: &mut Vec<u8>, s: &str) {
    push_u32(buf, s.len());
    buf.extend_from_slice(s.as_bytes());
}

/// Server response to [`animus_crypto::ClientHello`] during the 3-message PQ-AKE handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerHandshakeMessage {
    ServerHello(ServerHello),
    Error { code: String, message: String },
}

/// Ephemeral pairing ceremony messages over `animus/pair/1`.
///
/// The caller's `device_id` is ALWAYS taken from the QUIC TLS-authenticated
/// `conn.remote_id()` and never trusted from the JSON payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PairRequest {
    Claim {
        token: Uuid,
        label: String,
        device_sig_pk: animus_crypto::HybridVerifyKey,
        device_kem_pk: animus_crypto::XWingPublicKey,
    },
    Poll {
        token: Uuid,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PairResponse {
    Pending,
    Confirmed {
        delegation: animus_crypto::DeviceDelegation,
        owner_public_key: animus_crypto::HybridVerifyKey,
        owner_user_id: String,
    },
    Rejected {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RpcRequest {
    GetMyGrants,
    GetCapabilities,
    SendFile {
        name: String,
        data: String,
    },
    PullExperienceTail {
        character_uuid: Uuid,
        experience_id: Uuid,
        #[serde(default)]
        after_event_id: Option<Uuid>,
    },
    Notify {
        character_uuid: Uuid,
        #[serde(default)]
        experience_id: Option<Uuid>,
        message: String,
    },
    InvokeTool {
        tool_name: String,
        arguments_json: String,
        character_uuid: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_claim: Option<CharacterAuthClaim>,
    },
    /// Lightweight peer client API call (characters, memory, policy, compact/dream).
    ClientCall {
        action: String,
        #[serde(default)]
        payload_json: String,
    },
    FileUploadStream { metadata: serde_json::Value },
    /// Streaming chat turn over an encrypted `animus/rpc/2` QUIC stream.
    #[serde(alias = "client_chat_stream_v2")]
    ClientChatStream {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<Uuid>,
        character_uuid: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        experience_id: Option<Uuid>,
        content: String,
    },
}

impl RpcRequest {
    pub fn required_scope(&self) -> PeerScope {
        match self {
            RpcRequest::GetMyGrants | RpcRequest::GetCapabilities => PeerScope::Capabilities,
            RpcRequest::FileUploadStream { .. } => PeerScope::FileReceive,
            RpcRequest::ClientChatStream { .. } => PeerScope::ClientChat,
            RpcRequest::ClientCall { action, .. } => match action.as_str() {
                "get_node_info" => PeerScope::Capabilities,
                "file_upload" => PeerScope::FileReceive,
                "file_offers" | "file_download" => PeerScope::FileCollect,
                "list_inbox" | "read_inbox" | "wait_inbox" => PeerScope::ClientInbox,
                "list_characters"
                | "get_memory"
                | "get_active_stream"
                | "get_experience_stream"
                | "list_experiences"
                | "accept_mobile_chat"
                | "phone_list_chats"
                | "phone_create_group"
                | "phone_get_chat"
                | "phone_send_message"
                | "phone_upload_attachment"
                | "phone_mark_read"
                | "phone_set_policy"
                | "phone_manage_group"
                | "phone_list_approvals"
                | "phone_resolve_approval"
                | "phone_wait_updates"
                | "phone_deliver_invite" => PeerScope::ClientChat,
                "put_memory"
                | "create_character"
                | "patch_character"
                | "delete_character"
                | "trigger_compact"
                | "trigger_dream"
                | "update_character_policy"
                | "update_policy"
                | "update_group_members"
                | "update_participants"
                | "rotate_dek" => PeerScope::ClientAdmin,
                // Fail closed: any unknown/future client action requires highest client scope.
                _ => PeerScope::ClientAdmin,
            },
            RpcRequest::PullExperienceTail { .. } => PeerScope::ExperiencePull,
            RpcRequest::SendFile { .. } => PeerScope::FileReceive,
            RpcRequest::Notify { .. } => PeerScope::Notify,
            RpcRequest::InvokeTool { .. } => PeerScope::RpcTool,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RpcResponse {
    MyGrants {
        scopes: std::collections::BTreeSet<PeerScope>,
    },
    Capabilities {
        device_id: String,
        endpoint_id: String,
        tools: Vec<String>,
        #[serde(default)]
        plugins: Vec<RegisteredPluginInfo>,
    },
    /// Stream events fetched directly from a peer before cloud sync completes.
    /// Explicitly marked `provisional: true` (AGENTS.md §5.2).
    ExperienceTail {
        character_uuid: Uuid,
        experience_id: Uuid,
        provisional: bool,
        events: Vec<EventEnvelope>,
    },
    Ack {
        ok: bool,
    },
    ToolOutput {
        output_json: String,
    },
    ClientJson {
        body_json: String,
    },
    Error {
        code: String,
        message: String,
    },
}

/// Writes one `[u32_be len || payload]` frame onto a QUIC `SendStream`.
pub async fn write_frame(send: &mut SendStream, bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("cannot write empty RPC frame".to_string());
    }
    if bytes.len() > MAX_RPC_BYTES {
        return Err(format!(
            "RPC frame exceeds MAX_RPC_BYTES ({} > {MAX_RPC_BYTES})",
            bytes.len()
        ));
    }
    let len = u32::try_from(bytes.len())
        .map_err(|_| "RPC frame length overflows u32".to_string())?;
    send.write_all(&len.to_be_bytes())
        .await
        .map_err(|e| format!("write frame length: {e}"))?;
    send.write_all(bytes)
        .await
        .map_err(|e| format!("write frame payload: {e}"))?;
    Ok(())
}

/// Reads one `[u32_be len || payload]` frame from a QUIC `RecvStream`, returning `Ok(None)` on clean EOF.
pub async fn read_frame_opt(
    recv: &mut RecvStream,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, String> {
    let mut len_buf = [0u8; 4];
    match recv.read_exact(&mut len_buf).await {
        Ok(()) => {}
        Err(ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(format!("read frame length: {e}")),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 {
        return Err("received empty RPC frame".to_string());
    }
    if len > max_bytes {
        return Err(format!(
            "RPC frame exceeds limit ({len} > {max_bytes})"
        ));
    }
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf)
        .await
        .map_err(|e| format!("read frame payload: {e}"))?;
    Ok(Some(buf))
}

/// Reads one required `[u32_be len || payload]` frame from a QUIC `RecvStream`.
pub async fn read_frame(recv: &mut RecvStream, max_bytes: usize) -> Result<Vec<u8>, String> {
    read_frame_opt(recv, max_bytes)
        .await?
        .ok_or_else(|| "unexpected EOF while reading RPC frame".to_string())
}
