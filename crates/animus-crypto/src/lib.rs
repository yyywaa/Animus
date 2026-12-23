//! Shared pure-Rust hybrid post-quantum cryptography, AAD-bound ledger envelopes,
//! authorization claims, and 3-message PQ-AKE handshake primitives for Animus.

pub mod claims;
pub mod envelope;
pub mod handshake;
pub mod hybrid_sig;
pub mod xwing_wrap;

pub use claims::{
    CHARACTER_AUTH_CLAIM_VERSION, CharacterAuthClaim, CompactionManifest, DEFAULT_AUTH_CLAIM_TTL_MS,
    DEVICE_DELEGATION_VERSION, DeviceDelegation, DeviceTrustTier, PeerScope,
};
#[cfg(feature = "rng")]
pub use envelope::encrypt_payload;
pub use envelope::{
    AEAD_TAG_LEN, EventHeader, PAYLOAD_NONCE_LEN, SyncChannel, decrypt_payload,
    encrypt_payload_with_nonce,
};
#[cfg(feature = "rng")]
pub use handshake::{PqAkeClient, PqAkeServer};
pub use handshake::{
    ClientFinish, ClientHello, PQ_AKE_VERSION, ServerHello, SessionCipher, SessionRecvCipher,
    SessionSendCipher, VerifiedPeer,
};
pub use hybrid_sig::{
    ED25519_PK_LEN, ED25519_SIG_LEN, HybridSignature, HybridSigningKey, HybridVerifyKey,
    MLDSA65_PK_LEN, MLDSA65_SIG_LEN, compute_user_id,
};
#[cfg(feature = "rng")]
pub use xwing_wrap::wrap_dek;
pub use xwing_wrap::{
    WrappedDek, XWING_CT_LEN, XWING_PK_LEN, XWING_SK_LEN, XWingCiphertext, XWingPublicKey,
    XWingSecretKey, unwrap_dek,
};

use argon2::{Algorithm, Argon2, Params, Version};
use zeroize::Zeroizing;

/// Errors returned by Animus cryptographic operations.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CryptoError {
    #[error("invalid key length: expected {expected} bytes, got {actual}")]
    InvalidKeyLength { expected: usize, actual: usize },
    #[error("invalid key encoding: {0}")]
    InvalidKey(String),
    #[error("invalid signature encoding: {0}")]
    InvalidSignature(String),
    #[error("hybrid signature verification failed")]
    SignatureVerificationFailed,
    #[error("X-Wing decapsulation failed")]
    DecapsulationFailed,
    #[error("AEAD encryption failed")]
    AeadEncryptionFailed,
    #[error("AEAD decryption failed")]
    AeadDecryptionFailed,
    #[error("invalid ciphertext: {0}")]
    InvalidCiphertext(String),
    #[error("claim expired at {expires_at} ms (current time {now_ms} ms)")]
    ExpiredClaim { expires_at: i64, now_ms: i64 },
    #[error("claim validation failed: {0}")]
    ClaimValidationFailed(String),
    #[error("handshake verification failed: {0}")]
    HandshakeVerificationFailed(String),
    #[error("handshake key-confirmation MAC verification failed")]
    KeyConfirmationFailed,
    #[error("invalid or out-of-order session frame: {0}")]
    InvalidFrame(String),
    #[error("session frame sequence counter overflow")]
    SequenceOverflow,
    #[error("random number generator failed: {0}")]
    RngFailed(String),
    #[error("key derivation failed: {0}")]
    KdfFailed(String),
    #[error("canonical encoding failed: {0}")]
    EncodingFailed(String),
}

/// Derives a 32-byte key from a passphrase and salt using Argon2id (v19) with default parameters.
pub fn derive_key_argon2id(passphrase: &[u8], salt: &[u8]) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
    derive_key_argon2id_with_params(
        passphrase,
        salt,
        Params::DEFAULT_M_COST,
        Params::DEFAULT_T_COST,
        Params::DEFAULT_P_COST,
    )
}

/// Derives a 32-byte key from a passphrase and salt using Argon2id (v19) with explicit cost parameters.
pub fn derive_key_argon2id_with_params(
    passphrase: &[u8],
    salt: &[u8],
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
    if salt.len() < 8 {
        return Err(CryptoError::KdfFailed(
            "Argon2id salt must be at least 8 bytes".to_owned(),
        ));
    }
    let params = Params::new(m_cost, t_cost, p_cost, Some(32))
        .map_err(|e| CryptoError::KdfFailed(format!("invalid Argon2id params: {e}")))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(passphrase, salt, out.as_mut())
        .map_err(|e| CryptoError::KdfFailed(format!("Argon2id hashing failed: {e}")))?;
    Ok(out)
}

#[cfg(feature = "rng")]
pub(crate) fn fill_random(dest: &mut [u8]) -> Result<(), CryptoError> {
    getrandom::fill(dest).map_err(|e| CryptoError::RngFailed(e.to_string()))
}

#[cfg(feature = "rng")]
pub(crate) fn csprng() -> getrandom::rand_core::UnwrapErr<getrandom::SysRng> {
    getrandom::rand_core::UnwrapErr(getrandom::SysRng)
}

/// Length-prefixed canonical byte encoding helpers shared across signatures, AAD, and transcripts.
pub(crate) mod canonical {
    use uuid::Uuid;

    use crate::CryptoError;

    pub(crate) fn push_raw(buf: &mut Vec<u8>, bytes: &[u8]) {
        buf.extend_from_slice(bytes);
    }

    pub(crate) fn push_bytes(buf: &mut Vec<u8>, bytes: &[u8]) -> Result<(), CryptoError> {
        let len = u32::try_from(bytes.len()).map_err(|_| {
            CryptoError::EncodingFailed("byte slice exceeds u32 canonical length limit".to_owned())
        })?;
        buf.extend_from_slice(&len.to_be_bytes());
        buf.extend_from_slice(bytes);
        Ok(())
    }

    pub(crate) fn push_str(buf: &mut Vec<u8>, s: &str) -> Result<(), CryptoError> {
        push_bytes(buf, s.as_bytes())
    }

    pub(crate) fn push_u8(buf: &mut Vec<u8>, v: u8) {
        buf.push(v);
    }

    pub(crate) fn push_u32(buf: &mut Vec<u8>, v: u32) {
        buf.extend_from_slice(&v.to_be_bytes());
    }

    pub(crate) fn push_u64(buf: &mut Vec<u8>, v: u64) {
        buf.extend_from_slice(&v.to_be_bytes());
    }

    pub(crate) fn push_i64(buf: &mut Vec<u8>, v: i64) {
        buf.extend_from_slice(&v.to_be_bytes());
    }

    pub(crate) fn push_uuid(buf: &mut Vec<u8>, id: Uuid) {
        buf.extend_from_slice(id.as_bytes());
    }

    pub(crate) fn push_opt_uuid(buf: &mut Vec<u8>, id: Option<Uuid>) {
        match id {
            Some(v) => {
                buf.push(1);
                push_uuid(buf, v);
            }
            None => buf.push(0),
        }
    }

    pub(crate) fn push_opt_str(buf: &mut Vec<u8>, s: Option<&str>) -> Result<(), CryptoError> {
        match s {
            Some(v) => {
                buf.push(1);
                push_str(buf, v)
            }
            None => {
                buf.push(0);
                Ok(())
            }
        }
    }

    pub(crate) fn push_opt_u64(buf: &mut Vec<u8>, v: Option<u64>) {
        match v {
            Some(n) => {
                buf.push(1);
                push_u64(buf, n);
            }
            None => buf.push(0),
        }
    }

    pub(crate) fn push_opt_i64(buf: &mut Vec<u8>, v: Option<i64>) {
        match v {
            Some(n) => {
                buf.push(1);
                push_i64(buf, n);
            }
            None => buf.push(0),
        }
    }
}

/// Compact standard-base64 serde helpers for binary fields and fixed arrays.
pub(crate) mod b64 {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserialize, Deserializer, Serializer, de::Error as _};

    pub(crate) fn encode(bytes: &[u8]) -> String {
        STANDARD.encode(bytes)
    }

    pub(crate) fn decode(s: &str) -> Result<Vec<u8>, base64::DecodeError> {
        STANDARD.decode(s)
    }

    pub(crate) fn serialize_fixed<S, const N: usize>(
        bytes: &[u8; N],
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&encode(bytes))
    }

    pub(crate) fn deserialize_fixed<'de, D, const N: usize>(
        deserializer: D,
    ) -> Result<[u8; N], D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        let decoded = decode(&s).map_err(|e| D::Error::custom(format!("invalid base64: {e}")))?;
        decoded.try_into().map_err(|v: Vec<u8>| {
            D::Error::custom(format!("expected {N} bytes, got {}", v.len()))
        })
    }

    pub(crate) mod vec_bytes {
        use super::*;

        pub(crate) fn serialize<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
        where
            S: Serializer,
        {
            serializer.serialize_str(&encode(bytes))
        }

        pub(crate) fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
        where
            D: Deserializer<'de>,
        {
            let s = String::deserialize(deserializer)?;
            decode(&s).map_err(|e| D::Error::custom(format!("invalid base64: {e}")))
        }
    }

    macro_rules! fixed_array_serde {
        ($mod_name:ident, $len:expr) => {
            pub(crate) mod $mod_name {
                use super::*;

                pub(crate) fn serialize<S>(
                    bytes: &[u8; $len],
                    serializer: S,
                ) -> Result<S::Ok, S::Error>
                where
                    S: Serializer,
                {
                    serialize_fixed(bytes, serializer)
                }

                pub(crate) fn deserialize<'de, D>(
                    deserializer: D,
                ) -> Result<[u8; $len], D::Error>
                where
                    D: Deserializer<'de>,
                {
                    deserialize_fixed(deserializer)
                }
            }
        };
    }

    fixed_array_serde!(arr24, 24);
    fixed_array_serde!(arr32, 32);
    fixed_array_serde!(arr64, 64);
    fixed_array_serde!(arr1120, 1120);
}

/// Pure-Rust verification entrypoints suitable for native and `wasm32-unknown-unknown` consumers.
pub const CLOUD_HTTP_AUTH_DOMAIN: &[u8] = b"animus-cloud-http-auth-v2:";
pub const POLICY_EVENT_DOMAIN: &[u8] = b"animus-policy-event-v2:";

/// Produces deterministic domain-separated signing bytes for Cloudflare Worker HTTP authentication.
///
/// Format: `"animus-cloud-http-auth-v2:" || len_str(method) || len_str(path_and_query) ||
/// i64_be(timestamp_ms) || uuid(character_uuid) || len_str(device_id) || blake3(body)`.
pub fn cloud_request_signing_bytes(
    method: &str,
    path_and_query: &str,
    timestamp_ms: i64,
    character_uuid: uuid::Uuid,
    device_id: &str,
    body: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if method.trim().is_empty() {
        return Err(CryptoError::ClaimValidationFailed(
            "HTTP method must not be empty".to_owned(),
        ));
    }
    if path_and_query.trim().is_empty() {
        return Err(CryptoError::ClaimValidationFailed(
            "HTTP path_and_query must not be empty".to_owned(),
        ));
    }
    if device_id.trim().is_empty() {
        return Err(CryptoError::ClaimValidationFailed(
            "device_id must not be empty".to_owned(),
        ));
    }

    let body_hash = blake3::hash(body);
    let mut buf = Vec::with_capacity(
        CLOUD_HTTP_AUTH_DOMAIN.len()
            + 4
            + method.len()
            + 4
            + path_and_query.len()
            + 8
            + 16
            + 4
            + device_id.len()
            + 32,
    );
    canonical::push_raw(&mut buf, CLOUD_HTTP_AUTH_DOMAIN);
    canonical::push_str(&mut buf, method)?;
    canonical::push_str(&mut buf, path_and_query)?;
    canonical::push_i64(&mut buf, timestamp_ms);
    canonical::push_uuid(&mut buf, character_uuid);
    canonical::push_str(&mut buf, device_id)?;
    canonical::push_raw(&mut buf, body_hash.as_bytes());
    Ok(buf)
}

/// Produces deterministic domain-separated signing bytes signed by the character owner
/// for `CharacterPolicyUpdated` events without requiring the Worker to decrypt `payload_enc`.
///
/// Format: `"animus-policy-event-v2:" || len_bytes(header.aad_bytes()) || blake3(payload_enc) ||
/// len_bytes(auth_claim.signing_bytes()) || len_bytes(auth_claim.owner_signature.canonical_bytes())`.
pub fn policy_event_signing_bytes(
    header: &EventHeader,
    payload_enc: &[u8],
    auth_claim: &CharacterAuthClaim,
) -> Result<Vec<u8>, CryptoError> {
    let header_aad = header.aad_bytes()?;
    let payload_hash = blake3::hash(payload_enc);
    let claim_body = auth_claim.signing_bytes()?;
    let claim_sig = auth_claim.owner_signature.canonical_bytes()?;

    let mut buf = Vec::with_capacity(
        POLICY_EVENT_DOMAIN.len()
            + 4
            + header_aad.len()
            + 32
            + 4
            + claim_body.len()
            + 4
            + claim_sig.len(),
    );
    canonical::push_raw(&mut buf, POLICY_EVENT_DOMAIN);
    canonical::push_bytes(&mut buf, &header_aad)?;
    canonical::push_raw(&mut buf, payload_hash.as_bytes());
    canonical::push_bytes(&mut buf, &claim_body)?;
    canonical::push_bytes(&mut buf, &claim_sig)?;
    Ok(buf)
}

pub mod wasm {
    use serde::Deserialize;
    use uuid::Uuid;

    use crate::{
        CharacterAuthClaim, CryptoError, DeviceDelegation, EventHeader, HybridSignature,
        HybridVerifyKey, SyncChannel, cloud_request_signing_bytes, compute_user_id,
        policy_event_signing_bytes,
    };

    #[derive(Deserialize)]
    struct CloudRequestMeta {
        method: String,
        path_and_query: String,
        timestamp_ms: i64,
        character_uuid: Uuid,
        device_id: String,
        now_ms: i64,
        max_skew_ms: i64,
    }

    /// Computes the 32-byte BLAKE3 digest of `data`.
    pub fn blake3_hash(data: &[u8]) -> [u8; 32] {
        *blake3::hash(data).as_bytes()
    }

    /// Parses and verifies a JSON-encoded [`CharacterAuthClaim`] against a JSON-encoded owner [`HybridVerifyKey`].
    pub fn verify_character_auth_claim_json(
        claim_json: &str,
        owner_pk_json: &str,
        now_ms: i64,
    ) -> Result<CharacterAuthClaim, CryptoError> {
        let owner_pk: HybridVerifyKey = serde_json::from_str(owner_pk_json)
            .map_err(|e| CryptoError::InvalidKey(format!("invalid owner public key json: {e}")))?;
        let claim: CharacterAuthClaim = serde_json::from_str(claim_json).map_err(|e| {
            CryptoError::ClaimValidationFailed(format!("invalid CharacterAuthClaim json: {e}"))
        })?;
        claim.verify(&owner_pk, now_ms)?;
        Ok(claim)
    }

    /// Parses and verifies a JSON-encoded [`DeviceDelegation`] against a JSON-encoded user [`HybridVerifyKey`].
    pub fn verify_device_delegation_json(
        delegation_json: &str,
        user_pk_json: &str,
        now_ms: i64,
    ) -> Result<DeviceDelegation, CryptoError> {
        let user_pk: HybridVerifyKey = serde_json::from_str(user_pk_json)
            .map_err(|e| CryptoError::InvalidKey(format!("invalid user public key json: {e}")))?;
        let delegation: DeviceDelegation = serde_json::from_str(delegation_json).map_err(|e| {
            CryptoError::ClaimValidationFailed(format!("invalid DeviceDelegation json: {e}"))
        })?;
        delegation.verify(&user_pk, now_ms)?;
        Ok(delegation)
    }

    /// Parses JSON public key and signature and verifies a message using hybrid Ed25519 + ML-DSA-65.
    pub fn verify_hybrid_signature_json(
        pk_json: &str,
        message: &[u8],
        sig_json: &str,
    ) -> Result<(), CryptoError> {
        let pk: HybridVerifyKey = serde_json::from_str(pk_json)
            .map_err(|e| CryptoError::InvalidKey(format!("invalid public key json: {e}")))?;
        let sig: HybridSignature = serde_json::from_str(sig_json)
            .map_err(|e| CryptoError::InvalidSignature(format!("invalid signature json: {e}")))?;
        pk.verify(message, &sig)
    }

    /// Computes the canonical `u1:...` user ID from a JSON-encoded [`HybridVerifyKey`].
    pub fn compute_user_id_from_json(pk_json: &str) -> Result<String, CryptoError> {
        let pk: HybridVerifyKey = serde_json::from_str(pk_json)
            .map_err(|e| CryptoError::InvalidKey(format!("invalid public key json: {e}")))?;
        Ok(compute_user_id(&pk))
    }

    /// Verifies a `CharacterPolicyUpdated` event (`CharacterAuthClaim` + owner signature over
    /// `CharacterAuthClaim` + `EventHeader || BLAKE3(payload_enc)`) without decrypting `payload_enc`.
    pub fn verify_policy_event_json(
        header_json: &str,
        payload_enc: &[u8],
        auth_claim_json: &str,
        owner_pk_json: &str,
        owner_event_sig_json: &str,
        now_ms: i64,
    ) -> Result<CharacterAuthClaim, CryptoError> {
        let header: EventHeader = serde_json::from_str(header_json).map_err(|e| {
            CryptoError::ClaimValidationFailed(format!("invalid EventHeader json: {e}"))
        })?;
        if header.event_type != "character_policy_updated" {
            return Err(CryptoError::ClaimValidationFailed(format!(
                "expected character_policy_updated event_type, got `{}`",
                header.event_type
            )));
        }
        if header.channel != SyncChannel::Priority {
            return Err(CryptoError::ClaimValidationFailed(
                "character_policy_updated must be on priority channel".to_owned(),
            ));
        }
        if header.experience_id.is_some()
            || header.slot_key.is_some()
            || header.resolves_conflict_id.is_some()
        {
            return Err(CryptoError::ClaimValidationFailed(
                "character_policy_updated must not carry experience_id, slot_key, or resolves_conflict_id".to_owned(),
            ));
        }
        let base_revision = header.base_revision.ok_or_else(|| {
            CryptoError::ClaimValidationFailed(
                "character_policy_updated requires base_revision".to_owned(),
            )
        })?;
        if payload_enc.len() < crate::PAYLOAD_NONCE_LEN + crate::AEAD_TAG_LEN {
            return Err(CryptoError::InvalidCiphertext(
                "encrypted policy payload is truncated".to_owned(),
            ));
        }

        let owner_pk: HybridVerifyKey = serde_json::from_str(owner_pk_json)
            .map_err(|e| CryptoError::InvalidKey(format!("invalid owner public key json: {e}")))?;
        let auth_claim: CharacterAuthClaim = serde_json::from_str(auth_claim_json).map_err(|e| {
            CryptoError::ClaimValidationFailed(format!("invalid CharacterAuthClaim json: {e}"))
        })?;
        let owner_event_sig: HybridSignature =
            serde_json::from_str(owner_event_sig_json).map_err(|e| {
                CryptoError::InvalidSignature(format!("invalid owner event signature json: {e}"))
            })?;

        auth_claim.verify(&owner_pk, now_ms)?;
        if auth_claim.character_uuid != header.character_uuid {
            return Err(CryptoError::ClaimValidationFailed(
                "CharacterAuthClaim character_uuid does not match EventHeader".to_owned(),
            ));
        }
        let expected_rev = base_revision.checked_add(1).ok_or_else(|| {
            CryptoError::ClaimValidationFailed("policy_revision overflow".to_owned())
        })?;
        if auth_claim.policy_revision != expected_rev {
            return Err(CryptoError::ClaimValidationFailed(format!(
                "CharacterAuthClaim policy_revision {} does not match base_revision + 1 ({expected_rev})",
                auth_claim.policy_revision
            )));
        }
        if header.dek_version < 1 || header.dek_version > auth_claim.active_dek_version {
            return Err(CryptoError::ClaimValidationFailed(format!(
                "invalid dek_version {} for active_dek_version {}",
                header.dek_version, auth_claim.active_dek_version
            )));
        }

        let signing_bytes = policy_event_signing_bytes(&header, payload_enc, &auth_claim)?;
        owner_pk.verify(&signing_bytes, &owner_event_sig)?;
        Ok(auth_claim)
    }

    /// Verifies an authenticated Cloudflare Worker HTTP request:
    /// 1. Validates timestamp window (`|now_ms - timestamp_ms| <= max_skew_ms`).
    /// 2. Verifies `DeviceDelegation` against `owner_pk_json`, `device_id`, and `now_ms`.
    /// 3. Verifies device hybrid signature over `cloud_request_signing_bytes(...)`.
    pub fn verify_cloud_request_json(
        meta_json: &str,
        body: &[u8],
        delegation_json: &str,
        owner_pk_json: &str,
        sig_json: &str,
    ) -> Result<DeviceDelegation, CryptoError> {
        let meta: CloudRequestMeta = serde_json::from_str(meta_json).map_err(|e| {
            CryptoError::ClaimValidationFailed(format!("invalid request metadata json: {e}"))
        })?;
        if meta.max_skew_ms < 0 {
            return Err(CryptoError::ClaimValidationFailed(
                "max_skew_ms must be non-negative".to_owned(),
            ));
        }
        let delta = meta.now_ms.abs_diff(meta.timestamp_ms);
        if delta > meta.max_skew_ms.cast_unsigned() {
            return Err(CryptoError::ExpiredClaim {
                expires_at: meta.timestamp_ms.saturating_add(meta.max_skew_ms),
                now_ms: meta.now_ms,
            });
        }

        let owner_pk: HybridVerifyKey = serde_json::from_str(owner_pk_json)
            .map_err(|e| CryptoError::InvalidKey(format!("invalid owner public key json: {e}")))?;
        let delegation: DeviceDelegation = serde_json::from_str(delegation_json).map_err(|e| {
            CryptoError::ClaimValidationFailed(format!("invalid DeviceDelegation json: {e}"))
        })?;
        delegation.verify_for_device(&owner_pk, &meta.device_id, meta.now_ms)?;

        let sig: HybridSignature = serde_json::from_str(sig_json).map_err(|e| {
            CryptoError::InvalidSignature(format!("invalid request signature json: {e}"))
        })?;
        let msg = cloud_request_signing_bytes(
            &meta.method,
            &meta.path_and_query,
            meta.timestamp_ms,
            meta.character_uuid,
            &meta.device_id,
            body,
        )?;
        delegation.device_sig_pk.verify(&msg, &sig)?;
        Ok(delegation)
    }

    #[cfg(all(feature = "wasm", target_arch = "wasm32"))]
    pub mod wasm32_abi {
        use super::*;
        use core::slice;

        unsafe fn read_str<'a>(ptr: *const u8, len: usize) -> Result<&'a str, i32> {
            if ptr.is_null() {
                return Err(-1);
            }
            let bytes = unsafe { slice::from_raw_parts(ptr, len) };
            core::str::from_utf8(bytes).map_err(|_| -2)
        }

        unsafe fn read_bytes<'a>(ptr: *const u8, len: usize) -> Result<&'a [u8], i32> {
            if ptr.is_null() && len > 0 {
                return Err(-1);
            }
            if len == 0 {
                return Ok(&[]);
            }
            Ok(unsafe { slice::from_raw_parts(ptr, len) })
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn animus_alloc(len: usize) -> *mut u8 {
            let mut buf = Vec::<u8>::with_capacity(len);
            let ptr = buf.as_mut_ptr();
            core::mem::forget(buf);
            ptr
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn animus_dealloc(ptr: *mut u8, cap: usize) {
            if !ptr.is_null() {
                drop(unsafe { Vec::from_raw_parts(ptr, 0, cap) });
            }
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn animus_verify_character_auth_claim(
            claim_ptr: *const u8,
            claim_len: usize,
            pk_ptr: *const u8,
            pk_len: usize,
            now_ms: i64,
        ) -> i32 {
            let claim_json = match unsafe { read_str(claim_ptr, claim_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            let pk_json = match unsafe { read_str(pk_ptr, pk_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            match verify_character_auth_claim_json(claim_json, pk_json, now_ms) {
                Ok(_) => 0,
                Err(CryptoError::ExpiredClaim { .. }) => 2,
                Err(CryptoError::SignatureVerificationFailed) => 3,
                Err(_) => 1,
            }
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn animus_verify_device_delegation(
            del_ptr: *const u8,
            del_len: usize,
            pk_ptr: *const u8,
            pk_len: usize,
            now_ms: i64,
        ) -> i32 {
            let del_json = match unsafe { read_str(del_ptr, del_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            let pk_json = match unsafe { read_str(pk_ptr, pk_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            match verify_device_delegation_json(del_json, pk_json, now_ms) {
                Ok(_) => 0,
                Err(CryptoError::ExpiredClaim { .. }) => 2,
                Err(CryptoError::SignatureVerificationFailed) => 3,
                Err(_) => 1,
            }
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn animus_verify_hybrid_signature(
            pk_ptr: *const u8,
            pk_len: usize,
            msg_ptr: *const u8,
            msg_len: usize,
            sig_ptr: *const u8,
            sig_len: usize,
        ) -> i32 {
            let pk_json = match unsafe { read_str(pk_ptr, pk_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            let msg = match unsafe { read_bytes(msg_ptr, msg_len) } {
                Ok(b) => b,
                Err(code) => return code,
            };
            let sig_json = match unsafe { read_str(sig_ptr, sig_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            match verify_hybrid_signature_json(pk_json, msg, sig_json) {
                Ok(()) => 0,
                Err(CryptoError::SignatureVerificationFailed) => 3,
                Err(_) => 1,
            }
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn animus_compute_user_id(
            pk_ptr: *const u8,
            pk_len: usize,
            out_ptr: *mut u8,
            out_cap: usize,
        ) -> i32 {
            let pk_json = match unsafe { read_str(pk_ptr, pk_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            if out_ptr.is_null() {
                return -1;
            }
            let Ok(uid) = compute_user_id_from_json(pk_json) else {
                return -4;
            };
            let bytes = uid.as_bytes();
            if bytes.len() > out_cap {
                return -3;
            }
            let out = unsafe { slice::from_raw_parts_mut(out_ptr, bytes.len()) };
            out.copy_from_slice(bytes);
            i32::try_from(bytes.len()).unwrap_or(-3)
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn animus_blake3(
            data_ptr: *const u8,
            data_len: usize,
            out_ptr: *mut u8,
        ) -> i32 {
            let data = match unsafe { read_bytes(data_ptr, data_len) } {
                Ok(b) => b,
                Err(code) => return code,
            };
            if out_ptr.is_null() {
                return -1;
            }
            let digest = blake3_hash(data);
            let out = unsafe { slice::from_raw_parts_mut(out_ptr, 32) };
            out.copy_from_slice(&digest);
            0
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn animus_verify_policy_event(
            header_ptr: *const u8,
            header_len: usize,
            enc_ptr: *const u8,
            enc_len: usize,
            claim_ptr: *const u8,
            claim_len: usize,
            pk_ptr: *const u8,
            pk_len: usize,
            sig_ptr: *const u8,
            sig_len: usize,
            now_ms: i64,
        ) -> i32 {
            let header_json = match unsafe { read_str(header_ptr, header_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            let payload_enc = match unsafe { read_bytes(enc_ptr, enc_len) } {
                Ok(b) => b,
                Err(code) => return code,
            };
            let claim_json = match unsafe { read_str(claim_ptr, claim_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            let pk_json = match unsafe { read_str(pk_ptr, pk_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            let sig_json = match unsafe { read_str(sig_ptr, sig_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            match verify_policy_event_json(
                header_json,
                payload_enc,
                claim_json,
                pk_json,
                sig_json,
                now_ms,
            ) {
                Ok(_) => 0,
                Err(CryptoError::ExpiredClaim { .. }) => 2,
                Err(CryptoError::SignatureVerificationFailed) => 3,
                Err(_) => 1,
            }
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn animus_verify_cloud_request(
            meta_ptr: *const u8,
            meta_len: usize,
            body_ptr: *const u8,
            body_len: usize,
            del_ptr: *const u8,
            del_len: usize,
            owner_pk_ptr: *const u8,
            owner_pk_len: usize,
            sig_ptr: *const u8,
            sig_len: usize,
        ) -> i32 {
            let meta_json = match unsafe { read_str(meta_ptr, meta_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            let body = match unsafe { read_bytes(body_ptr, body_len) } {
                Ok(b) => b,
                Err(code) => return code,
            };
            let del_json = match unsafe { read_str(del_ptr, del_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            let owner_pk_json = match unsafe { read_str(owner_pk_ptr, owner_pk_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            let sig_json = match unsafe { read_str(sig_ptr, sig_len) } {
                Ok(s) => s,
                Err(code) => return code,
            };
            match verify_cloud_request_json(meta_json, body, del_json, owner_pk_json, sig_json) {
                Ok(_) => 0,
                Err(CryptoError::ExpiredClaim { .. }) => 2,
                Err(CryptoError::SignatureVerificationFailed) => 3,
                Err(_) => 1,
            }
        }
    }
}
