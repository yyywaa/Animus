use chacha20poly1305::{
    XChaCha20Poly1305,
    aead::{Aead, KeyInit as AeadKeyInit, Payload},
};
#[cfg(feature = "rng")]
use hkdf::Hkdf;
#[cfg(feature = "rng")]
use hmac::{Hmac, KeyInit as HmacKeyInit, Mac};
use serde::{Deserialize, Serialize};
#[cfg(feature = "rng")]
use sha2::Sha256;
#[cfg(feature = "rng")]
use subtle::ConstantTimeEq;
#[cfg(feature = "rng")]
use zeroize::Zeroizing;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::CryptoError;
#[cfg(feature = "rng")]
use crate::canonical;
use crate::claims::{DeviceDelegation, DeviceTrustTier};
use crate::envelope::AEAD_TAG_LEN;
#[cfg(feature = "rng")]
use crate::hybrid_sig::HybridSigningKey;
use crate::hybrid_sig::{HybridSignature, HybridVerifyKey};
#[cfg(feature = "rng")]
use crate::xwing_wrap::XWingSecretKey;
use crate::xwing_wrap::{XWingCiphertext, XWingPublicKey};

/// Protocol version embedded in `animus/rpc/2` PQ-AKE handshake messages.
pub const PQ_AKE_VERSION: u8 = 2;

#[cfg(feature = "rng")]
const PQ_AKE_DOMAIN_T1: &[u8] = b"animus-pq-ake-v2:transcript1:";
#[cfg(feature = "rng")]
const PQ_AKE_DOMAIN_T2: &[u8] = b"animus-pq-ake-v2:transcript2:";
#[cfg(feature = "rng")]
const PQ_AKE_DOMAIN_SIG_C: &[u8] = b"animus-pq-ake-v2:client-sig:";
#[cfg(feature = "rng")]
const PQ_AKE_DOMAIN_MAC_C: &[u8] = b"animus-pq-ake-v2:client-mac:";
#[cfg(feature = "rng")]
const PQ_AKE_INFO_C2S: &[u8] = b"animus-pq-ake-v2:c2s-key";
#[cfg(feature = "rng")]
const PQ_AKE_INFO_S2C: &[u8] = b"animus-pq-ake-v2:s2c-key";
#[cfg(feature = "rng")]
const PQ_AKE_INFO_CONFIRM: &[u8] = b"animus-pq-ake-v2:confirm-mac";
const FRAME_AAD_PREFIX: &[u8] = b"animus-pq-ake-v2:frame:";

/// Message 1 (Client -> Server) of the 3-message PQ-AKE handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientHello {
    pub version: u8,
    pub delegation: DeviceDelegation,
    pub epk_c: XWingPublicKey,
    #[serde(with = "crate::b64::arr32")]
    pub nonce_c: [u8; 32],
}

/// Message 2 (Server -> Client) of the 3-message PQ-AKE handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerHello {
    pub version: u8,
    pub delegation: DeviceDelegation,
    pub ct_s: XWingCiphertext,
    pub epk_s: XWingPublicKey,
    #[serde(with = "crate::b64::arr32")]
    pub nonce_s: [u8; 32],
    pub sig_s: HybridSignature,
}

/// Message 3 (Client -> Server) carrying the second X-Wing encapsulation, client transcript signature, and MAC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientFinish {
    pub ct_c: XWingCiphertext,
    pub sig_c: HybridSignature,
    #[serde(with = "crate::b64::arr32")]
    pub mac_c: [u8; 32],
}

/// Authenticated peer identity produced upon successful completion of the 3-message PQ-AKE handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPeer {
    pub user_id: String,
    pub device_id: String,
    pub tier: DeviceTrustTier,
    pub device_sig_pk: HybridVerifyKey,
    pub device_kem_pk: XWingPublicKey,
}

impl From<&DeviceDelegation> for VerifiedPeer {
    fn from(d: &DeviceDelegation) -> Self {
        Self {
            user_id: d.user_id.clone(),
            device_id: d.device_id.clone(),
            tier: d.tier,
            device_sig_pk: d.device_sig_pk.clone(),
            device_kem_pk: d.device_kem_pk.clone(),
        }
    }
}

/// Client-side state between sending [`ClientHello`] and processing [`ServerHello`].
#[cfg(feature = "rng")]
pub struct PqAkeClient {
    esk_c: XWingSecretKey,
    client_hello: ClientHello,
}

/// Server-side state between sending [`ServerHello`] and verifying [`ClientFinish`].
#[cfg(feature = "rng")]
pub struct PqAkeServer {
    esk_s: XWingSecretKey,
    ss_1: Zeroizing<[u8; 32]>,
    transcript_1: Vec<u8>,
    sig_s: HybridSignature,
    client_delegation: DeviceDelegation,
}

/// Directional XChaCha20-Poly1305 session cipher established by PQ-AKE.
pub struct SessionCipher {
    send: SessionSendCipher,
    recv: SessionRecvCipher,
}

/// Send half of a split [`SessionCipher`].
#[derive(Clone)]
pub struct SessionSendCipher {
    key: [u8; 32],
    dir_tag: [u8; 4],
    next_seq: u64,
}

/// Receive half of a split [`SessionCipher`].
#[derive(Clone)]
pub struct SessionRecvCipher {
    key: [u8; 32],
    dir_tag: [u8; 4],
    expected_seq: u64,
}

impl Drop for SessionSendCipher {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl ZeroizeOnDrop for SessionSendCipher {}

impl Drop for SessionRecvCipher {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl ZeroizeOnDrop for SessionRecvCipher {}

#[cfg(feature = "rng")]
impl PqAkeClient {
    /// Initiates a 3-message PQ-AKE handshake by generating an ephemeral X-Wing keypair and [`ClientHello`].
    #[cfg(feature = "rng")]
    pub fn initiate(delegation: DeviceDelegation) -> Result<(Self, ClientHello), CryptoError> {
        if delegation.version != crate::claims::DEVICE_DELEGATION_VERSION {
            return Err(CryptoError::HandshakeVerificationFailed(
                "invalid local delegation version".to_owned(),
            ));
        }
        let esk_c = XWingSecretKey::generate()?;
        let epk_c = esk_c.public_key();
        let mut nonce_c = [0u8; 32];
        crate::fill_random(&mut nonce_c)?;

        let client_hello = ClientHello {
            version: PQ_AKE_VERSION,
            delegation,
            epk_c,
            nonce_c,
        };
        Ok((
            Self {
                esk_c,
                client_hello: client_hello.clone(),
            },
            client_hello,
        ))
    }

    /// Verifies [`ServerHello`], derives directional session keys + confirmation MAC, and emits [`ClientFinish`].
    #[cfg(feature = "rng")]
    pub fn finish<F>(
        self,
        client_sig_key: &HybridSigningKey,
        expected_remote_device_id: &str,
        server_hello: &ServerHello,
        now_ms: i64,
        lookup_trusted_user: F,
    ) -> Result<(ClientFinish, SessionCipher, VerifiedPeer), CryptoError>
    where
        F: FnOnce(&str) -> Option<HybridVerifyKey>,
    {
        if server_hello.version != PQ_AKE_VERSION {
            return Err(CryptoError::HandshakeVerificationFailed(format!(
                "unsupported ServerHello version {}",
                server_hello.version
            )));
        }
        if &self.client_hello.delegation.device_sig_pk != client_sig_key.verify_key() {
            return Err(CryptoError::HandshakeVerificationFailed(
                "local client_sig_key does not match ClientHello delegation".to_owned(),
            ));
        }
        let server_user_pk = lookup_trusted_user(&server_hello.delegation.user_id).ok_or_else(|| {
            CryptoError::HandshakeVerificationFailed(format!(
                "untrusted server user_id `{}`",
                server_hello.delegation.user_id
            ))
        })?;
        server_hello
            .delegation
            .verify_for_device(&server_user_pk, expected_remote_device_id, now_ms)
            .map_err(|e| CryptoError::HandshakeVerificationFailed(e.to_string()))?;

        let transcript_1 = encode_transcript_1(
            &self.client_hello,
            &server_hello.delegation,
            &server_hello.ct_s,
            &server_hello.epk_s,
            &server_hello.nonce_s,
        )?;
        server_hello
            .delegation
            .device_sig_pk
            .verify(&transcript_1, &server_hello.sig_s)
            .map_err(|_| {
                CryptoError::HandshakeVerificationFailed(
                    "invalid ServerHello transcript signature".to_owned(),
                )
            })?;

        let ss_1 = self.esk_c.decapsulate(&server_hello.ct_s)?;
        let (ct_c, ss_2) = server_hello.epk_s.encapsulate()?;

        let transcript_hash_2 = compute_transcript_hash_2(&transcript_1, &server_hello.sig_s, &ct_c)?;
        let keys = derive_session_keys(&ss_1, &ss_2, &transcript_hash_2)?;
        let mac_c = compute_client_mac(&keys.confirm_key, &transcript_hash_2)?;

        let sig_c_msg = encode_client_sig_message(&transcript_hash_2);
        let sig_c = client_sig_key.sign(&sig_c_msg);

        let client_finish = ClientFinish { ct_c, sig_c, mac_c };
        let cipher = SessionCipher::new_client(*keys.c2s_key, *keys.s2c_key);
        let peer = VerifiedPeer::from(&server_hello.delegation);
        Ok((client_finish, cipher, peer))
    }
}

#[cfg(feature = "rng")]
impl PqAkeServer {
    /// Verifies [`ClientHello`] against `expected_remote_device_id` and `lookup_trusted_user`, then emits [`ServerHello`].
    #[cfg(feature = "rng")]
    pub fn respond<F>(
        delegation: DeviceDelegation,
        server_sig_key: &HybridSigningKey,
        expected_remote_device_id: &str,
        client_hello: &ClientHello,
        now_ms: i64,
        lookup_trusted_user: F,
    ) -> Result<(Self, ServerHello), CryptoError>
    where
        F: FnOnce(&str) -> Option<HybridVerifyKey>,
    {
        if client_hello.version != PQ_AKE_VERSION {
            return Err(CryptoError::HandshakeVerificationFailed(format!(
                "unsupported ClientHello version {}",
                client_hello.version
            )));
        }
        if delegation.version != crate::claims::DEVICE_DELEGATION_VERSION {
            return Err(CryptoError::HandshakeVerificationFailed(
                "invalid local delegation version".to_owned(),
            ));
        }
        if &delegation.device_sig_pk != server_sig_key.verify_key() {
            return Err(CryptoError::HandshakeVerificationFailed(
                "local server_sig_key does not match ServerHello delegation".to_owned(),
            ));
        }

        let client_user_pk = lookup_trusted_user(&client_hello.delegation.user_id).ok_or_else(|| {
            CryptoError::HandshakeVerificationFailed(format!(
                "untrusted client user_id `{}`",
                client_hello.delegation.user_id
            ))
        })?;
        client_hello
            .delegation
            .verify_for_device(&client_user_pk, expected_remote_device_id, now_ms)
            .map_err(|e| CryptoError::HandshakeVerificationFailed(e.to_string()))?;

        let (ct_s, ss_1) = client_hello.epk_c.encapsulate()?;
        let esk_s = XWingSecretKey::generate()?;
        let epk_s = esk_s.public_key();
        let mut nonce_s = [0u8; 32];
        crate::fill_random(&mut nonce_s)?;

        let transcript_1 =
            encode_transcript_1(client_hello, &delegation, &ct_s, &epk_s, &nonce_s)?;
        let sig_s = server_sig_key.sign(&transcript_1);

        let server_hello = ServerHello {
            version: PQ_AKE_VERSION,
            delegation,
            ct_s,
            epk_s,
            nonce_s,
            sig_s: sig_s.clone(),
        };

        Ok((
            Self {
                esk_s,
                ss_1,
                transcript_1,
                sig_s,
                client_delegation: client_hello.delegation.clone(),
            },
            server_hello,
        ))
    }

    /// Verifies [`ClientFinish`] (key-confirmation MAC and client signature) and yields [`SessionCipher`].
    pub fn complete(
        self,
        client_finish: &ClientFinish,
    ) -> Result<(SessionCipher, VerifiedPeer), CryptoError> {
        let ss_2 = self.esk_s.decapsulate(&client_finish.ct_c)?;
        let transcript_hash_2 =
            compute_transcript_hash_2(&self.transcript_1, &self.sig_s, &client_finish.ct_c)?;
        let keys = derive_session_keys(&self.ss_1, &ss_2, &transcript_hash_2)?;

        let expected_mac_c = compute_client_mac(&keys.confirm_key, &transcript_hash_2)?;
        if !bool::from(expected_mac_c.ct_eq(&client_finish.mac_c)) {
            return Err(CryptoError::KeyConfirmationFailed);
        }

        let sig_c_msg = encode_client_sig_message(&transcript_hash_2);
        self.client_delegation
            .device_sig_pk
            .verify(&sig_c_msg, &client_finish.sig_c)
            .map_err(|_| {
                CryptoError::HandshakeVerificationFailed(
                    "invalid ClientFinish transcript signature".to_owned(),
                )
            })?;

        let cipher = SessionCipher::new_server(*keys.c2s_key, *keys.s2c_key);
        let peer = VerifiedPeer::from(&self.client_delegation);
        Ok((cipher, peer))
    }
}

#[cfg(feature = "rng")]
impl SessionCipher {
    fn new_client(c2s_key: [u8; 32], s2c_key: [u8; 32]) -> Self {
        Self {
            send: SessionSendCipher {
                key: c2s_key,
                dir_tag: *b"c2s\0",
                next_seq: 0,
            },
            recv: SessionRecvCipher {
                key: s2c_key,
                dir_tag: *b"s2c\0",
                expected_seq: 0,
            },
        }
    }

    fn new_server(c2s_key: [u8; 32], s2c_key: [u8; 32]) -> Self {
        Self {
            send: SessionSendCipher {
                key: s2c_key,
                dir_tag: *b"s2c\0",
                next_seq: 0,
            },
            recv: SessionRecvCipher {
                key: c2s_key,
                dir_tag: *b"c2s\0",
                expected_seq: 0,
            },
        }
    }
}

impl SessionCipher {

    /// Encrypts an outbound application frame with strict monotonic sequence numbering.
    pub fn encrypt_frame(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        self.send.encrypt_frame(plaintext)
    }

    /// Decrypts and authenticates an inbound application frame, rejecting replays or out-of-order frames.
    pub fn decrypt_frame(&mut self, frame: &[u8]) -> Result<Vec<u8>, CryptoError> {
        self.recv.decrypt_frame(frame)
    }

    /// Splits the bidirectional cipher into independent send and receive halves for full-duplex streams.
    pub fn split(self) -> (SessionSendCipher, SessionRecvCipher) {
        (self.send, self.recv)
    }
}

impl SessionSendCipher {
    /// Encrypts an outbound application frame `[seq_u64_be || aead_ciphertext_and_tag]`.
    pub fn encrypt_frame(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let seq = self.next_seq;
        let next = seq.checked_add(1).ok_or(CryptoError::SequenceOverflow)?;
        let nonce = frame_nonce(self.dir_tag, seq);
        let aad = frame_aad(self.dir_tag, seq);

        let cipher = XChaCha20Poly1305::new((&self.key).into());
        let ct = cipher
            .encrypt(
                (&nonce).into(),
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| CryptoError::AeadEncryptionFailed)?;

        self.next_seq = next;
        let mut out = Vec::with_capacity(8 + ct.len());
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&ct);
        Ok(out)
    }
}

impl SessionRecvCipher {
    /// Decrypts an inbound application frame `[seq_u64_be || aead_ciphertext_and_tag]`.
    pub fn decrypt_frame(&mut self, frame: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if frame.len() < 8 + AEAD_TAG_LEN {
            return Err(CryptoError::InvalidFrame(format!(
                "frame too short: {} bytes",
                frame.len()
            )));
        }
        let (seq_bytes, body) = frame.split_at(8);
        let seq = u64::from_be_bytes(seq_bytes.try_into().expect("8 bytes"));
        if seq != self.expected_seq {
            return Err(CryptoError::InvalidFrame(format!(
                "unexpected frame sequence {seq}, expected {}",
                self.expected_seq
            )));
        }
        let next = seq.checked_add(1).ok_or(CryptoError::SequenceOverflow)?;

        let nonce = frame_nonce(self.dir_tag, seq);
        let aad = frame_aad(self.dir_tag, seq);
        let cipher = XChaCha20Poly1305::new((&self.key).into());
        let pt = cipher
            .decrypt(
                (&nonce).into(),
                Payload {
                    msg: body,
                    aad: &aad,
                },
            )
            .map_err(|_| CryptoError::AeadDecryptionFailed)?;

        self.expected_seq = next;
        Ok(pt)
    }
}

fn frame_nonce(dir_tag: [u8; 4], seq: u64) -> [u8; 24] {
    let mut nonce = [0u8; 24];
    nonce[..4].copy_from_slice(&dir_tag);
    nonce[16..24].copy_from_slice(&seq.to_be_bytes());
    nonce
}

const FRAME_AAD_LEN: usize = FRAME_AAD_PREFIX.len() + 4 + 8;

fn frame_aad(dir_tag: [u8; 4], seq: u64) -> [u8; FRAME_AAD_LEN] {
    let mut aad = [0u8; FRAME_AAD_LEN];
    let prefix_len = FRAME_AAD_PREFIX.len();
    aad[..prefix_len].copy_from_slice(FRAME_AAD_PREFIX);
    aad[prefix_len..prefix_len + 4].copy_from_slice(&dir_tag);
    aad[prefix_len + 4..].copy_from_slice(&seq.to_be_bytes());
    aad
}

#[cfg(feature = "rng")]
struct DerivedSessionKeys {
    c2s_key: Zeroizing<[u8; 32]>,
    s2c_key: Zeroizing<[u8; 32]>,
    confirm_key: Zeroizing<[u8; 32]>,
}

#[cfg(feature = "rng")]
fn encode_transcript_1(
    client_hello: &ClientHello,
    server_delegation: &DeviceDelegation,
    ct_s: &XWingCiphertext,
    epk_s: &XWingPublicKey,
    nonce_s: &[u8; 32],
) -> Result<Vec<u8>, CryptoError> {
    let mut buf = Vec::with_capacity(8192);
    canonical::push_raw(&mut buf, PQ_AKE_DOMAIN_T1);
    canonical::push_u8(&mut buf, client_hello.version);
    canonical::push_bytes(&mut buf, &client_hello.delegation.signing_bytes()?)?;
    client_hello.delegation.signature.write_canonical(&mut buf)?;
    canonical::push_bytes(&mut buf, &client_hello.epk_c.to_bytes())?;
    canonical::push_raw(&mut buf, &client_hello.nonce_c);

    canonical::push_bytes(&mut buf, &server_delegation.signing_bytes()?)?;
    server_delegation.signature.write_canonical(&mut buf)?;
    canonical::push_raw(&mut buf, ct_s.as_bytes());
    canonical::push_bytes(&mut buf, &epk_s.to_bytes())?;
    canonical::push_raw(&mut buf, nonce_s);
    Ok(buf)
}

#[cfg(feature = "rng")]
fn compute_transcript_hash_2(
    transcript_1: &[u8],
    sig_s: &HybridSignature,
    ct_c: &XWingCiphertext,
) -> Result<[u8; 32], CryptoError> {
    let mut buf = Vec::with_capacity(PQ_AKE_DOMAIN_T2.len() + transcript_1.len() + 4600);
    canonical::push_raw(&mut buf, PQ_AKE_DOMAIN_T2);
    canonical::push_bytes(&mut buf, transcript_1)?;
    sig_s.write_canonical(&mut buf)?;
    canonical::push_raw(&mut buf, ct_c.as_bytes());
    Ok(*blake3::hash(&buf).as_bytes())
}

#[cfg(feature = "rng")]
fn encode_client_sig_message(transcript_hash_2: &[u8; 32]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(PQ_AKE_DOMAIN_SIG_C.len() + 32);
    canonical::push_raw(&mut buf, PQ_AKE_DOMAIN_SIG_C);
    canonical::push_raw(&mut buf, transcript_hash_2);
    buf
}

#[cfg(feature = "rng")]
fn derive_session_keys(
    ss_1: &[u8; 32],
    ss_2: &[u8; 32],
    transcript_hash_2: &[u8; 32],
) -> Result<DerivedSessionKeys, CryptoError> {
    let mut ikm = Zeroizing::new([0u8; 64]);
    ikm[..32].copy_from_slice(ss_1);
    ikm[32..].copy_from_slice(ss_2);

    let hk = Hkdf::<Sha256>::new(Some(transcript_hash_2), ikm.as_ref());
    let mut c2s_key = Zeroizing::new([0u8; 32]);
    let mut s2c_key = Zeroizing::new([0u8; 32]);
    let mut confirm_key = Zeroizing::new([0u8; 32]);

    hk.expand(PQ_AKE_INFO_C2S, c2s_key.as_mut())
        .map_err(|e| CryptoError::KdfFailed(format!("HKDF c2s expand failed: {e}")))?;
    hk.expand(PQ_AKE_INFO_S2C, s2c_key.as_mut())
        .map_err(|e| CryptoError::KdfFailed(format!("HKDF s2c expand failed: {e}")))?;
    hk.expand(PQ_AKE_INFO_CONFIRM, confirm_key.as_mut())
        .map_err(|e| CryptoError::KdfFailed(format!("HKDF confirm expand failed: {e}")))?;

    Ok(DerivedSessionKeys {
        c2s_key,
        s2c_key,
        confirm_key,
    })
}

#[cfg(feature = "rng")]
fn compute_client_mac(
    confirm_key: &[u8; 32],
    transcript_hash_2: &[u8; 32],
) -> Result<[u8; 32], CryptoError> {
    let mut mac = <Hmac<Sha256> as HmacKeyInit>::new_from_slice(confirm_key)
        .map_err(|e| CryptoError::KdfFailed(format!("HMAC key init failed: {e}")))?;
    mac.update(PQ_AKE_DOMAIN_MAC_C);
    mac.update(transcript_hash_2);
    let out = mac.finalize().into_bytes();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    Ok(arr)
}
