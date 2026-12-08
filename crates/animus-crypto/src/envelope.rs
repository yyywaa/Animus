use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{CryptoError, canonical};

/// Byte length of an XChaCha20-Poly1305 nonce.
pub const PAYLOAD_NONCE_LEN: usize = 24;
/// Byte length of a Poly1305 authentication tag.
pub const AEAD_TAG_LEN: usize = 16;

const EVENT_HEADER_AAD_PREFIX: &[u8] = b"animus-event-aad-v2:";

/// Replication priority lane for an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncChannel {
    Priority,
    Stream,
}

impl SyncChannel {
    /// Returns the wire string representation (`"priority"` or `"stream"`).
    pub fn as_str(self) -> &'static str {
        match self {
            SyncChannel::Priority => "priority",
            SyncChannel::Stream => "stream",
        }
    }

    fn canonical_tag(self) -> u8 {
        match self {
            SyncChannel::Priority => 0,
            SyncChannel::Stream => 1,
        }
    }
}

/// Plaintext event metadata header whose complete canonical encoding is bound as AEAD AAD.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventHeader {
    pub event_id: Uuid,
    pub character_uuid: Uuid,
    pub channel: SyncChannel,
    pub event_type: String,
    pub experience_id: Option<Uuid>,
    pub slot_key: Option<String>,
    pub base_revision: Option<u64>,
    pub resolves_conflict_id: Option<Uuid>,
    pub occurred_at: i64,
    pub source_device_id: String,
    pub dek_version: u32,
}

impl EventHeader {
    /// Produces the deterministic length-prefixed AAD bytes binding every sender-controlled field.
    pub fn aad_bytes(&self) -> Result<Vec<u8>, CryptoError> {
        let mut buf = Vec::with_capacity(
            EVENT_HEADER_AAD_PREFIX.len()
                + 16
                + 16
                + 1
                + 4
                + self.event_type.len()
                + 17
                + 5
                + self.slot_key.as_ref().map_or(0, String::len)
                + 9
                + 17
                + 8
                + 4
                + self.source_device_id.len()
                + 4,
        );
        canonical::push_raw(&mut buf, EVENT_HEADER_AAD_PREFIX);
        canonical::push_uuid(&mut buf, self.event_id);
        canonical::push_uuid(&mut buf, self.character_uuid);
        canonical::push_u8(&mut buf, self.channel.canonical_tag());
        canonical::push_str(&mut buf, &self.event_type)?;
        canonical::push_opt_uuid(&mut buf, self.experience_id);
        canonical::push_opt_str(&mut buf, self.slot_key.as_deref())?;
        canonical::push_opt_u64(&mut buf, self.base_revision);
        canonical::push_opt_uuid(&mut buf, self.resolves_conflict_id);
        canonical::push_i64(&mut buf, self.occurred_at);
        canonical::push_str(&mut buf, &self.source_device_id)?;
        canonical::push_u32(&mut buf, self.dek_version);
        Ok(buf)
    }
}

/// Encrypts `plaintext` under `dek` with a fresh random 24-byte nonce, binding all [`EventHeader`] fields as AAD.
///
/// Output wire format: `[24-byte XNonce || ciphertext || 16-byte Poly1305 tag]`.
#[cfg(feature = "rng")]
pub fn encrypt_payload(
    dek: &[u8; 32],
    header: &EventHeader,
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let mut nonce = [0u8; PAYLOAD_NONCE_LEN];
    crate::fill_random(&mut nonce)?;
    encrypt_payload_with_nonce(dek, header, &nonce, plaintext)
}

/// Encrypts `plaintext` using an explicit 24-byte nonce and full [`EventHeader`] AAD binding.
pub fn encrypt_payload_with_nonce(
    dek: &[u8; 32],
    header: &EventHeader,
    nonce: &[u8; PAYLOAD_NONCE_LEN],
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let aad = header.aad_bytes()?;
    let cipher = XChaCha20Poly1305::new(dek.into());
    let ct = cipher
        .encrypt(
            nonce.into(),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| CryptoError::AeadEncryptionFailed)?;
    let mut out = Vec::with_capacity(PAYLOAD_NONCE_LEN + ct.len());
    out.extend_from_slice(nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Decrypts an encrypted payload `[24-byte XNonce || ciphertext || tag]` and verifies full [`EventHeader`] AAD binding.
pub fn decrypt_payload(
    dek: &[u8; 32],
    header: &EventHeader,
    ciphertext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if ciphertext.len() < PAYLOAD_NONCE_LEN + AEAD_TAG_LEN {
        return Err(CryptoError::InvalidCiphertext(format!(
            "ciphertext too short: {} bytes",
            ciphertext.len()
        )));
    }
    let (nonce_slice, body) = ciphertext.split_at(PAYLOAD_NONCE_LEN);
    let nonce = XNonce::try_from(nonce_slice)
        .map_err(|_| CryptoError::InvalidCiphertext("invalid nonce length".to_owned()))?;
    let aad = header.aad_bytes()?;
    let cipher = XChaCha20Poly1305::new(dek.into());
    cipher
        .decrypt(
            &nonce,
            Payload {
                msg: body,
                aad: &aad,
            },
        )
        .map_err(|_| CryptoError::AeadDecryptionFailed)
}
