//! WebAssembly `cdylib` ABI wrapper over `animus_crypto::wasm` for Cloudflare Workers.

pub use animus_crypto::wasm::*;

#[cfg(target_arch = "wasm32")]
pub mod abi {
    use core::slice;

    use animus_crypto::CryptoError;
    use animus_crypto::wasm::{
        blake3_hash, compute_user_id_from_json, verify_character_auth_claim_json,
        verify_cloud_request_json, verify_device_delegation_json, verify_hybrid_signature_json,
        verify_policy_event_json,
    };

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
