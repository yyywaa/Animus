use core::fmt;

use chacha20poly1305::{
    XChaCha20Poly1305,
    aead::{Aead, KeyInit as AeadKeyInit, Payload},
};
use hkdf::Hkdf;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use sha2::Sha256;
use uuid::Uuid;
use x_wing::{
    CIPHERTEXT_SIZE, Ciphertext, DECAPSULATION_KEY_SIZE, DecapsulationKeyRejectNonContrib,
    ENCAPSULATION_KEY_SIZE, EncapsulationKey, KeyExport, TryDecapsulate,
};
#[cfg(feature = "rng")]
use x_wing::Encapsulate;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::{CryptoError, canonical};

/// Byte length of an X-Wing encapsulation (public) key.
pub const XWING_PK_LEN: usize = ENCAPSULATION_KEY_SIZE;
/// Byte length of an X-Wing decapsulation (seed) key.
pub const XWING_SK_LEN: usize = DECAPSULATION_KEY_SIZE;
/// Byte length of an X-Wing ciphertext.
pub const XWING_CT_LEN: usize = CIPHERTEXT_SIZE;

const DEK_WRAP_HKDF_INFO: &[u8] = b"animus-dek-wrap-v2";
const DEK_WRAP_AAD_PREFIX: &[u8] = b"animus-dek-wrap-v2:";

/// Device static or ephemeral X-Wing decapsulation key (rejects non-contributory X25519 shares).
#[derive(Clone)]
pub struct XWingSecretKey {
    seed: [u8; XWING_SK_LEN],
    inner: DecapsulationKeyRejectNonContrib,
}

impl fmt::Debug for XWingSecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XWingSecretKey")
            .field("public_key", &self.public_key())
            .finish_non_exhaustive()
    }
}

impl Drop for XWingSecretKey {
    fn drop(&mut self) {
        self.seed.zeroize();
    }
}

impl ZeroizeOnDrop for XWingSecretKey {}

/// Validated X-Wing encapsulation (public) key (ML-KEM-768 + X25519).
#[derive(Clone, PartialEq, Eq)]
pub struct XWingPublicKey {
    inner: EncapsulationKey,
}

impl fmt::Debug for XWingPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bytes = self.to_bytes();
        f.debug_struct("XWingPublicKey")
            .field("fp", &hex::encode(&bytes[..8]))
            .finish()
    }
}

impl Serialize for XWingPublicKey {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&crate::b64::encode(&self.to_bytes()))
    }
}

impl<'de> Deserialize<'de> for XWingPublicKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        let raw = crate::b64::decode(&s)
            .map_err(|e| D::Error::custom(format!("invalid XWingPublicKey base64: {e}")))?;
        XWingPublicKey::from_slice(&raw)
            .map_err(|e| D::Error::custom(format!("invalid XWingPublicKey: {e}")))
    }
}

/// Fixed-length 1120-byte X-Wing ciphertext.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XWingCiphertext(#[serde(with = "crate::b64::arr1120")] pub [u8; XWING_CT_LEN]);

impl fmt::Debug for XWingCiphertext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XWingCiphertext")
            .field("len", &XWING_CT_LEN)
            .finish()
    }
}

/// X-Wing + XChaCha20-Poly1305 wrapped 256-bit `CharacterDek`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrappedDek {
    pub xwing_ct: XWingCiphertext,
    #[serde(with = "crate::b64::arr24")]
    pub nonce: [u8; 24],
    #[serde(with = "crate::b64::vec_bytes")]
    pub encrypted_dek_tag: Vec<u8>,
}

impl XWingSecretKey {
    /// Generates a fresh X-Wing secret key using the OS CSPRNG.
    #[cfg(feature = "rng")]
    pub fn generate() -> Result<Self, CryptoError> {
        let mut seed = Zeroizing::new([0u8; XWING_SK_LEN]);
        crate::fill_random(seed.as_mut())?;
        Ok(Self::from_bytes(&seed))
    }

    /// Reconstructs an X-Wing secret key from its 32-byte seed.
    pub fn from_bytes(seed: &[u8; XWING_SK_LEN]) -> Self {
        let inner = DecapsulationKeyRejectNonContrib::from(*seed);
        Self { seed: *seed, inner }
    }

    /// Parses an X-Wing secret key from a 32-byte slice.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, CryptoError> {
        let seed: [u8; XWING_SK_LEN] =
            bytes.try_into().map_err(|_| CryptoError::InvalidKeyLength {
                expected: XWING_SK_LEN,
                actual: bytes.len(),
            })?;
        Ok(Self::from_bytes(&seed))
    }

    /// Exports the 32-byte X-Wing seed in a zeroizing buffer.
    pub fn to_bytes(&self) -> Zeroizing<[u8; XWING_SK_LEN]> {
        Zeroizing::new(self.seed)
    }

    /// Derives the corresponding X-Wing public key.
    pub fn public_key(&self) -> XWingPublicKey {
        use x_wing::Decapsulator as _;
        XWingPublicKey {
            inner: self.inner.encapsulation_key().clone(),
        }
    }

    /// Decapsulates an X-Wing ciphertext, returning the 32-byte shared secret.
    pub fn decapsulate(&self, ct: &XWingCiphertext) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
        let ct_arr = Ciphertext::from(ct.0);
        let ss = self
            .inner
            .try_decapsulate(&ct_arr)
            .map_err(|_| CryptoError::DecapsulationFailed)?;
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(ss.as_slice());
        Ok(out)
    }
}

impl XWingPublicKey {
    /// Parses and validates an X-Wing public key from 1216 raw bytes.
    pub fn from_bytes(bytes: &[u8; XWING_PK_LEN]) -> Result<Self, CryptoError> {
        Self::from_slice(bytes)
    }

    /// Parses and validates an X-Wing public key from a byte slice.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, CryptoError> {
        if bytes.len() != XWING_PK_LEN {
            return Err(CryptoError::InvalidKeyLength {
                expected: XWING_PK_LEN,
                actual: bytes.len(),
            });
        }
        let inner = EncapsulationKey::try_from(bytes)
            .map_err(|_| CryptoError::InvalidKey("invalid X-Wing encapsulation key".to_owned()))?;
        Ok(Self { inner })
    }

    /// Serializes the X-Wing public key to 1216 bytes.
    pub fn to_bytes(&self) -> [u8; XWING_PK_LEN] {
        let arr = self.inner.to_bytes();
        let mut out = [0u8; XWING_PK_LEN];
        out.copy_from_slice(arr.as_slice());
        out
    }

    /// Encapsulates a fresh 32-byte shared secret to this public key.
    #[cfg(feature = "rng")]
    pub fn encapsulate(&self) -> Result<(XWingCiphertext, Zeroizing<[u8; 32]>), CryptoError> {
        let mut rng = crate::csprng();
        let (ct, ss) = self.inner.encapsulate_with_rng(&mut rng);
        let mut ct_bytes = [0u8; XWING_CT_LEN];
        ct_bytes.copy_from_slice(ct.as_slice());
        let mut ss_bytes = Zeroizing::new([0u8; 32]);
        ss_bytes.copy_from_slice(ss.as_slice());
        Ok((XWingCiphertext(ct_bytes), ss_bytes))
    }
}

impl XWingCiphertext {
    pub fn from_bytes(bytes: [u8; XWING_CT_LEN]) -> Self {
        Self(bytes)
    }

    pub fn from_slice(bytes: &[u8]) -> Result<Self, CryptoError> {
        let arr: [u8; XWING_CT_LEN] =
            bytes
                .try_into()
                .map_err(|_| CryptoError::InvalidCiphertext(format!(
                    "expected {XWING_CT_LEN}-byte X-Wing ciphertext, got {}",
                    bytes.len()
                )))?;
        Ok(Self(arr))
    }

    pub fn as_bytes(&self) -> &[u8; XWING_CT_LEN] {
        &self.0
    }
}

fn dek_wrap_aad(
    character_uuid: Uuid,
    target_device_id: &str,
    dek_version: u32,
) -> Result<Vec<u8>, CryptoError> {
    let mut aad = Vec::with_capacity(DEK_WRAP_AAD_PREFIX.len() + 16 + 4 + target_device_id.len() + 4);
    canonical::push_raw(&mut aad, DEK_WRAP_AAD_PREFIX);
    canonical::push_uuid(&mut aad, character_uuid);
    canonical::push_str(&mut aad, target_device_id)?;
    canonical::push_u32(&mut aad, dek_version);
    Ok(aad)
}

fn derive_wrap_key(shared_secret: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
    let hk = Hkdf::<Sha256>::new(None, shared_secret);
    let mut wrap_key = Zeroizing::new([0u8; 32]);
    hk.expand(DEK_WRAP_HKDF_INFO, wrap_key.as_mut())
        .map_err(|e| CryptoError::KdfFailed(format!("HKDF-SHA-256 expand failed: {e}")))?;
    Ok(wrap_key)
}

/// Wraps a 256-bit `CharacterDek` for `target_device_id` using X-Wing + HKDF-SHA-256 + XChaCha20-Poly1305.
#[cfg(feature = "rng")]
pub fn wrap_dek(
    recipient_pk: &XWingPublicKey,
    dek: &[u8; 32],
    character_uuid: Uuid,
    target_device_id: &str,
    dek_version: u32,
) -> Result<WrappedDek, CryptoError> {
    if target_device_id.trim().is_empty() {
        return Err(CryptoError::ClaimValidationFailed(
            "target_device_id must not be empty".to_owned(),
        ));
    }
    let (xwing_ct, ss) = recipient_pk.encapsulate()?;
    let wrap_key = derive_wrap_key(&ss)?;
    let aad = dek_wrap_aad(character_uuid, target_device_id, dek_version)?;

    let mut nonce = [0u8; 24];
    crate::fill_random(&mut nonce)?;

    let cipher = XChaCha20Poly1305::new((&*wrap_key).into());
    let encrypted_dek_tag = cipher
        .encrypt(
            (&nonce).into(),
            Payload {
                msg: dek.as_slice(),
                aad: &aad,
            },
        )
        .map_err(|_| CryptoError::AeadEncryptionFailed)?;

    Ok(WrappedDek {
        xwing_ct,
        nonce,
        encrypted_dek_tag,
    })
}

/// Unwraps a [`WrappedDek`], verifying X-Wing decapsulation and AAD binding to `(character_uuid, target_device_id, dek_version)`.
pub fn unwrap_dek(
    recipient_sk: &XWingSecretKey,
    wrapped: &WrappedDek,
    character_uuid: Uuid,
    target_device_id: &str,
    dek_version: u32,
) -> Result<[u8; 32], CryptoError> {
    let ss = recipient_sk.decapsulate(&wrapped.xwing_ct)?;
    let wrap_key = derive_wrap_key(&ss)?;
    let aad = dek_wrap_aad(character_uuid, target_device_id, dek_version)?;

    let cipher = XChaCha20Poly1305::new((&*wrap_key).into());
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                (&wrapped.nonce).into(),
                Payload {
                    msg: &wrapped.encrypted_dek_tag,
                    aad: &aad,
                },
            )
            .map_err(|_| CryptoError::AeadDecryptionFailed)?,
    );

    if plaintext.len() != 32 {
        return Err(CryptoError::InvalidCiphertext(format!(
            "unwrapped DEK length mismatch: expected 32, got {}",
            plaintext.len()
        )));
    }
    let mut dek = [0u8; 32];
    dek.copy_from_slice(&plaintext);
    Ok(dek)
}
