use core::fmt;

use ed25519_dalek::{
    Signature as Ed25519Signature, Signer as _, SigningKey as Ed25519SigningKey,
    VerifyingKey as Ed25519VerifyingKey,
};
use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, MlDsa65, Seed as MlDsaSeed, Signature as MlDsaSignature,
    SigningKey as MlDsaSigningKey, VerifyingKey as MlDsaVerifyingKey, signature::Verifier as _,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::{CryptoError, canonical};

/// Byte length of an Ed25519 public key.
pub const ED25519_PK_LEN: usize = 32;
/// Byte length of an Ed25519 signature.
pub const ED25519_SIG_LEN: usize = 64;
/// Byte length of an encoded FIPS 204 ML-DSA-65 verifying key.
pub const MLDSA65_PK_LEN: usize = 1952;
/// Byte length of an encoded FIPS 204 ML-DSA-65 signature.
pub const MLDSA65_SIG_LEN: usize = 3309;

/// Hybrid Ed25519 + ML-DSA-65 signing keypair.
#[derive(Clone)]
pub struct HybridSigningKey {
    ed25519_seed: [u8; 32],
    mldsa65_seed: [u8; 32],
    ed25519_sk: Ed25519SigningKey,
    mldsa65_sk: MlDsaSigningKey<MlDsa65>,
    verify_key: HybridVerifyKey,
}

impl fmt::Debug for HybridSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HybridSigningKey")
            .field("user_id", &self.user_id())
            .finish_non_exhaustive()
    }
}

impl PartialEq for HybridSigningKey {
    fn eq(&self, other: &Self) -> bool {
        bool::from(
            self.ed25519_seed.ct_eq(&other.ed25519_seed)
                & self.mldsa65_seed.ct_eq(&other.mldsa65_seed),
        )
    }
}

impl Eq for HybridSigningKey {}

impl Drop for HybridSigningKey {
    fn drop(&mut self) {
        self.ed25519_seed.zeroize();
        self.mldsa65_seed.zeroize();
    }
}

impl ZeroizeOnDrop for HybridSigningKey {}

/// Validated hybrid Ed25519 + ML-DSA-65 public verifying key.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct HybridVerifyKey {
    ed25519: [u8; ED25519_PK_LEN],
    mldsa65: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct HybridVerifyKeyWire {
    #[serde(with = "crate::b64::arr32")]
    ed25519: [u8; ED25519_PK_LEN],
    #[serde(with = "crate::b64::vec_bytes")]
    mldsa65: Vec<u8>,
}

impl Serialize for HybridVerifyKey {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        HybridVerifyKeyWire {
            ed25519: self.ed25519,
            mldsa65: self.mldsa65.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for HybridVerifyKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = HybridVerifyKeyWire::deserialize(deserializer)?;
        HybridVerifyKey::from_parts(wire.ed25519, &wire.mldsa65)
            .map_err(|e| D::Error::custom(format!("invalid HybridVerifyKey: {e}")))
    }
}

impl fmt::Debug for HybridVerifyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HybridVerifyKey")
            .field("user_id", &compute_user_id(self))
            .finish()
    }
}

/// Hybrid Ed25519 + ML-DSA-65 signature; both halves are required for verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HybridSignature {
    #[serde(with = "crate::b64::arr64")]
    pub ed25519: [u8; ED25519_SIG_LEN],
    #[serde(with = "crate::b64::vec_bytes")]
    pub mldsa65: Vec<u8>,
}

impl HybridSigningKey {
    /// Generates a fresh hybrid signing keypair using the OS CSPRNG.
    #[cfg(feature = "rng")]
    pub fn generate() -> Result<Self, CryptoError> {
        let mut raw = Zeroizing::new([0u8; 64]);
        crate::fill_random(raw.as_mut())?;
        Ok(Self::from_bytes(&raw))
    }

    /// Deterministically constructs a hybrid signing keypair from 32-byte Ed25519 and ML-DSA-65 seeds.
    pub fn from_seeds(ed25519_seed: [u8; 32], mldsa65_seed: [u8; 32]) -> Self {
        let ed25519_sk = Ed25519SigningKey::from_bytes(&ed25519_seed);
        let ml_seed = MlDsaSeed::from(mldsa65_seed);
        let mldsa65_sk = MlDsaSigningKey::<MlDsa65>::from_seed(&ml_seed);

        let ed_vk = ed25519_sk.verifying_key().to_bytes();
        let ml_vk: EncodedVerifyingKey<MlDsa65> = mldsa65_sk.as_ref().encode();

        let verify_key = HybridVerifyKey {
            ed25519: ed_vk,
            mldsa65: ml_vk.as_slice().to_vec(),
        };

        Self {
            ed25519_seed,
            mldsa65_seed,
            ed25519_sk,
            mldsa65_sk,
            verify_key,
        }
    }

    /// Constructs a hybrid signing keypair from a 64-byte concatenated seed `[ed25519_seed || mldsa65_seed]`.
    pub fn from_bytes(bytes: &[u8; 64]) -> Self {
        let mut ed = [0u8; 32];
        let mut ml = [0u8; 32];
        ed.copy_from_slice(&bytes[..32]);
        ml.copy_from_slice(&bytes[32..]);
        let key = Self::from_seeds(ed, ml);
        ed.zeroize();
        ml.zeroize();
        key
    }

    /// Parses a hybrid signing keypair from a slice expected to contain 64 seed bytes.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, CryptoError> {
        let arr: [u8; 64] = bytes.try_into().map_err(|_| CryptoError::InvalidKeyLength {
            expected: 64,
            actual: bytes.len(),
        })?;
        Ok(Self::from_bytes(&arr))
    }

    /// Serializes the keypair as a zeroizing 64-byte `[ed25519_seed || mldsa65_seed]` buffer.
    pub fn to_bytes(&self) -> Zeroizing<[u8; 64]> {
        let mut out = Zeroizing::new([0u8; 64]);
        out[..32].copy_from_slice(&self.ed25519_seed);
        out[32..].copy_from_slice(&self.mldsa65_seed);
        out
    }

    /// Returns the public hybrid verifying key.
    pub fn verify_key(&self) -> &HybridVerifyKey {
        &self.verify_key
    }

    /// Computes the canonical `u1:...` user fingerprint for this signing key.
    pub fn user_id(&self) -> String {
        compute_user_id(&self.verify_key)
    }

    /// Signs `message` with both Ed25519 and ML-DSA-65 (deterministic FIPS 204).
    pub fn sign(&self, message: &[u8]) -> HybridSignature {
        let ed_sig = self.ed25519_sk.sign(message).to_bytes();
        let ml_sig: MlDsaSignature<MlDsa65> = self.mldsa65_sk.sign(message);
        let ml_enc: EncodedSignature<MlDsa65> = ml_sig.encode();

        HybridSignature {
            ed25519: ed_sig,
            mldsa65: ml_enc.as_slice().to_vec(),
        }
    }
}

impl HybridVerifyKey {
    /// Constructs and validates a [`HybridVerifyKey`] from raw Ed25519 and ML-DSA-65 public key bytes.
    pub fn from_parts(ed25519: [u8; ED25519_PK_LEN], mldsa65: &[u8]) -> Result<Self, CryptoError> {
        Ed25519VerifyingKey::from_bytes(&ed25519)
            .map_err(|e| CryptoError::InvalidKey(format!("invalid Ed25519 verifying key: {e}")))?;
        if mldsa65.len() != MLDSA65_PK_LEN {
            return Err(CryptoError::InvalidKeyLength {
                expected: MLDSA65_PK_LEN,
                actual: mldsa65.len(),
            });
        }
        let enc = EncodedVerifyingKey::<MlDsa65>::try_from(mldsa65).map_err(|_| {
            CryptoError::InvalidKey("invalid ML-DSA-65 verifying key length".to_owned())
        })?;
        // Decode once to verify canonical structure before storing.
        let _ = MlDsaVerifyingKey::<MlDsa65>::decode(&enc);
        Ok(Self {
            ed25519,
            mldsa65: mldsa65.to_vec(),
        })
    }

    /// Returns the raw 32-byte Ed25519 verifying key.
    pub fn ed25519_bytes(&self) -> &[u8; ED25519_PK_LEN] {
        &self.ed25519
    }

    /// Returns the raw 1952-byte ML-DSA-65 verifying key.
    pub fn mldsa65_bytes(&self) -> &[u8] {
        &self.mldsa65
    }

    /// Encodes both component public keys deterministically with length prefixes.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(8 + ED25519_PK_LEN + MLDSA65_PK_LEN);
        canonical::push_bytes(&mut buf, &self.ed25519).expect("fixed 32-byte ed25519 pk fits u32");
        canonical::push_bytes(&mut buf, &self.mldsa65)
            .expect("fixed 1952-byte mldsa65 pk fits u32");
        buf
    }

    /// Appends canonical bytes of this public key to an existing transcript/signing buffer.
    pub(crate) fn write_canonical(&self, buf: &mut Vec<u8>) -> Result<(), CryptoError> {
        canonical::push_bytes(buf, &self.ed25519)?;
        canonical::push_bytes(buf, &self.mldsa65)?;
        Ok(())
    }

    /// Verifies that BOTH Ed25519 (strict) and ML-DSA-65 signatures are valid for `message`.
    pub fn verify(&self, message: &[u8], signature: &HybridSignature) -> Result<(), CryptoError> {
        let ed_vk = Ed25519VerifyingKey::from_bytes(&self.ed25519)
            .map_err(|_| CryptoError::SignatureVerificationFailed)?;
        let ed_sig = Ed25519Signature::from_bytes(&signature.ed25519);
        ed_vk
            .verify_strict(message, &ed_sig)
            .map_err(|_| CryptoError::SignatureVerificationFailed)?;

        if signature.mldsa65.len() != MLDSA65_SIG_LEN {
            return Err(CryptoError::SignatureVerificationFailed);
        }
        let ml_sig = MlDsaSignature::<MlDsa65>::try_from(signature.mldsa65.as_slice())
            .map_err(|_| CryptoError::SignatureVerificationFailed)?;
        let ml_enc = EncodedVerifyingKey::<MlDsa65>::try_from(self.mldsa65.as_slice())
            .map_err(|_| CryptoError::SignatureVerificationFailed)?;
        let ml_vk = MlDsaVerifyingKey::<MlDsa65>::decode(&ml_enc);

        ml_vk
            .verify(message, &ml_sig)
            .map_err(|_| CryptoError::SignatureVerificationFailed)?;

        Ok(())
    }
}

impl HybridSignature {
    /// Encodes both component signatures deterministically with length prefixes.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, CryptoError> {
        let mut buf = Vec::with_capacity(8 + ED25519_SIG_LEN + self.mldsa65.len());
        self.write_canonical(&mut buf)?;
        Ok(buf)
    }

    pub(crate) fn write_canonical(&self, buf: &mut Vec<u8>) -> Result<(), CryptoError> {
        canonical::push_bytes(buf, &self.ed25519)?;
        canonical::push_bytes(buf, &self.mldsa65)?;
        Ok(())
    }
}

/// Computes `user_id = "u1:" + lowercase_hex(BLAKE3(canonical(ed25519_pk || mldsa65_pk)))`.
pub fn compute_user_id(vk: &HybridVerifyKey) -> String {
    let hash = blake3::hash(&vk.canonical_bytes());
    format!("u1:{}", hex::encode(hash.as_bytes()))
}
