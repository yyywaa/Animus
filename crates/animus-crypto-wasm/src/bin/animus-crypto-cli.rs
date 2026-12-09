use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;

use animus_crypto::{
    CharacterAuthClaim, DeviceDelegation, DeviceTrustTier, EventHeader, HybridSigningKey,
    PeerScope, XWingSecretKey, cloud_request_signing_bytes, decrypt_payload, encrypt_payload,
    policy_event_signing_bytes, wasm,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum CliRequest {
    VerifyClaim {
        claim_json: String,
        owner_pk_json: String,
        now_ms: i64,
    },
    VerifyDelegation {
        delegation_json: String,
        user_pk_json: String,
        now_ms: i64,
    },
    VerifyHybridSig {
        pk_json: String,
        message_b64: String,
        sig_json: String,
    },
    ComputeUserId {
        pk_json: String,
    },
    Blake3 {
        data_b64: String,
    },
    VerifyPolicyEvent {
        header_json: String,
        payload_enc_b64: String,
        auth_claim_json: String,
        owner_pk_json: String,
        owner_event_sig_json: String,
        now_ms: i64,
    },
    VerifyCloudRequest {
        meta_json: String,
        body_b64: String,
        delegation_json: String,
        owner_pk_json: String,
        sig_json: String,
    },
    KeygenUser {
        seed_b64: Option<String>,
    },
    SignDelegation {
        user_sk_b64: String,
        device_id: String,
        device_sig_sk_b64: String,
        tier: DeviceTrustTier,
        issued_at: i64,
        expires_at: Option<i64>,
    },
    SignClaim {
        owner_sk_b64: String,
        character_uuid: Uuid,
        policy_revision: u64,
        active_dek_version: u32,
        sync_device_ids: BTreeSet<String>,
        territory_grants: BTreeMap<String, BTreeSet<PeerScope>>,
        issued_at: i64,
        expires_at: Option<i64>,
    },
    SignCloudRequest {
        device_sig_sk_b64: String,
        method: String,
        path_and_query: String,
        timestamp_ms: i64,
        character_uuid: Uuid,
        device_id: String,
        body_b64: String,
    },
    EncryptEvent {
        dek_b64: String,
        header: EventHeader,
        plaintext_json: String,
        owner_sk_b64: Option<String>,
        auth_claim: Option<Box<CharacterAuthClaim>>,
    },
    DecryptEvent {
        dek_b64: String,
        header: EventHeader,
        payload_enc_b64: String,
    },
}

#[derive(Serialize)]
struct CliResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<serde_json::Value>,
}

fn ok_resp(result: serde_json::Value) -> CliResponse {
    CliResponse {
        ok: true,
        error: None,
        result: Some(result),
    }
}

fn err_resp(err: impl Into<String>) -> CliResponse {
    CliResponse {
        ok: false,
        error: Some(err.into()),
        result: None,
    }
}

fn parse_signing_key(sk_b64: &str) -> Result<HybridSigningKey, String> {
    let raw = B64
        .decode(sk_b64)
        .map_err(|e| format!("invalid base64 signing key: {e}"))?;
    HybridSigningKey::from_slice(&raw).map_err(|e| e.to_string())
}

fn parse_dek(dek_b64: &str) -> Result<[u8; 32], String> {
    let raw = B64
        .decode(dek_b64)
        .map_err(|e| format!("invalid base64 dek: {e}"))?;
    raw.try_into()
        .map_err(|v: Vec<u8>| format!("expected 32-byte dek, got {}", v.len()))
}

fn handle(req: CliRequest) -> CliResponse {
    match req {
        CliRequest::VerifyClaim {
            claim_json,
            owner_pk_json,
            now_ms,
        } => match wasm::verify_character_auth_claim_json(&claim_json, &owner_pk_json, now_ms) {
            Ok(claim) => ok_resp(serde_json::to_value(claim).unwrap()),
            Err(e) => err_resp(e.to_string()),
        },
        CliRequest::VerifyDelegation {
            delegation_json,
            user_pk_json,
            now_ms,
        } => match wasm::verify_device_delegation_json(&delegation_json, &user_pk_json, now_ms) {
            Ok(del) => ok_resp(serde_json::to_value(del).unwrap()),
            Err(e) => err_resp(e.to_string()),
        },
        CliRequest::VerifyHybridSig {
            pk_json,
            message_b64,
            sig_json,
        } => {
            let msg = match B64.decode(&message_b64) {
                Ok(b) => b,
                Err(e) => return err_resp(format!("invalid message_b64: {e}")),
            };
            match wasm::verify_hybrid_signature_json(&pk_json, &msg, &sig_json) {
                Ok(()) => ok_resp(serde_json::json!({ "verified": true })),
                Err(e) => err_resp(e.to_string()),
            }
        }
        CliRequest::ComputeUserId { pk_json } => match wasm::compute_user_id_from_json(&pk_json) {
            Ok(user_id) => ok_resp(serde_json::json!({ "user_id": user_id })),
            Err(e) => err_resp(e.to_string()),
        },
        CliRequest::Blake3 { data_b64 } => {
            let data = match B64.decode(&data_b64) {
                Ok(b) => b,
                Err(e) => return err_resp(format!("invalid data_b64: {e}")),
            };
            let digest = wasm::blake3_hash(&data);
            ok_resp(serde_json::json!({ "digest_b64": B64.encode(digest) }))
        }
        CliRequest::VerifyPolicyEvent {
            header_json,
            payload_enc_b64,
            auth_claim_json,
            owner_pk_json,
            owner_event_sig_json,
            now_ms,
        } => {
            let payload_enc = match B64.decode(&payload_enc_b64) {
                Ok(b) => b,
                Err(e) => return err_resp(format!("invalid payload_enc_b64: {e}")),
            };
            match wasm::verify_policy_event_json(
                &header_json,
                &payload_enc,
                &auth_claim_json,
                &owner_pk_json,
                &owner_event_sig_json,
                now_ms,
            ) {
                Ok(claim) => ok_resp(serde_json::to_value(claim).unwrap()),
                Err(e) => err_resp(e.to_string()),
            }
        }
        CliRequest::VerifyCloudRequest {
            meta_json,
            body_b64,
            delegation_json,
            owner_pk_json,
            sig_json,
        } => {
            let body = match B64.decode(&body_b64) {
                Ok(b) => b,
                Err(e) => return err_resp(format!("invalid body_b64: {e}")),
            };
            match wasm::verify_cloud_request_json(
                &meta_json,
                &body,
                &delegation_json,
                &owner_pk_json,
                &sig_json,
            ) {
                Ok(del) => ok_resp(serde_json::to_value(del).unwrap()),
                Err(e) => err_resp(e.to_string()),
            }
        }
        CliRequest::KeygenUser { seed_b64 } => {
            let sk = match seed_b64 {
                Some(s) => match parse_signing_key(&s) {
                    Ok(k) => k,
                    Err(e) => return err_resp(e),
                },
                None => match HybridSigningKey::generate() {
                    Ok(k) => k,
                    Err(e) => return err_resp(e.to_string()),
                },
            };
            ok_resp(serde_json::json!({
                "user_id": sk.user_id(),
                "sk_b64": B64.encode(*sk.to_bytes()),
                "pk": sk.verify_key(),
            }))
        }
        CliRequest::SignDelegation {
            user_sk_b64,
            device_id,
            device_sig_sk_b64,
            tier,
            issued_at,
            expires_at,
        } => {
            let user_sk = match parse_signing_key(&user_sk_b64) {
                Ok(k) => k,
                Err(e) => return err_resp(e),
            };
            let dev_sig_sk = match parse_signing_key(&device_sig_sk_b64) {
                Ok(k) => k,
                Err(e) => return err_resp(e),
            };
            let dev_kem_sk = match XWingSecretKey::generate() {
                Ok(k) => k,
                Err(e) => return err_resp(e.to_string()),
            };
            match DeviceDelegation::sign(
                &user_sk,
                device_id,
                dev_sig_sk.verify_key().clone(),
                dev_kem_sk.public_key(),
                tier,
                issued_at,
                expires_at,
            ) {
                Ok(del) => ok_resp(serde_json::to_value(del).unwrap()),
                Err(e) => err_resp(e.to_string()),
            }
        }
        CliRequest::SignClaim {
            owner_sk_b64,
            character_uuid,
            policy_revision,
            active_dek_version,
            sync_device_ids,
            territory_grants,
            issued_at,
            expires_at,
        } => {
            let owner_sk = match parse_signing_key(&owner_sk_b64) {
                Ok(k) => k,
                Err(e) => return err_resp(e),
            };
            match CharacterAuthClaim::sign(
                &owner_sk,
                character_uuid,
                policy_revision,
                active_dek_version,
                sync_device_ids,
                territory_grants,
                issued_at,
                expires_at,
            ) {
                Ok(claim) => ok_resp(serde_json::to_value(claim).unwrap()),
                Err(e) => err_resp(e.to_string()),
            }
        }
        CliRequest::SignCloudRequest {
            device_sig_sk_b64,
            method,
            path_and_query,
            timestamp_ms,
            character_uuid,
            device_id,
            body_b64,
        } => {
            let dev_sk = match parse_signing_key(&device_sig_sk_b64) {
                Ok(k) => k,
                Err(e) => return err_resp(e),
            };
            let body = match B64.decode(&body_b64) {
                Ok(b) => b,
                Err(e) => return err_resp(format!("invalid body_b64: {e}")),
            };
            let msg = match cloud_request_signing_bytes(
                &method,
                &path_and_query,
                timestamp_ms,
                character_uuid,
                &device_id,
                &body,
            ) {
                Ok(m) => m,
                Err(e) => return err_resp(e.to_string()),
            };
            let sig = dev_sk.sign(&msg);
            ok_resp(serde_json::json!({ "signature": sig }))
        }
        CliRequest::EncryptEvent {
            dek_b64,
            header,
            plaintext_json,
            owner_sk_b64,
            auth_claim,
        } => {
            let dek = match parse_dek(&dek_b64) {
                Ok(k) => k,
                Err(e) => return err_resp(e),
            };
            let payload_enc = match encrypt_payload(&dek, &header, plaintext_json.as_bytes()) {
                Ok(ct) => ct,
                Err(e) => return err_resp(e.to_string()),
            };
            let owner_policy_signature = match (owner_sk_b64, auth_claim) {
                (Some(sk_b64), Some(claim)) => {
                    let owner_sk = match parse_signing_key(&sk_b64) {
                        Ok(k) => k,
                        Err(e) => return err_resp(e),
                    };
                    let msg = match policy_event_signing_bytes(&header, &payload_enc, &claim) {
                        Ok(m) => m,
                        Err(e) => return err_resp(e.to_string()),
                    };
                    Some(owner_sk.sign(&msg))
                }
                _ => None,
            };
            ok_resp(serde_json::json!({
                "payload_enc_b64": B64.encode(payload_enc),
                "owner_policy_signature": owner_policy_signature,
            }))
        }
        CliRequest::DecryptEvent {
            dek_b64,
            header,
            payload_enc_b64,
        } => {
            let dek = match parse_dek(&dek_b64) {
                Ok(k) => k,
                Err(e) => return err_resp(e),
            };
            let payload_enc = match B64.decode(&payload_enc_b64) {
                Ok(b) => b,
                Err(e) => return err_resp(format!("invalid payload_enc_b64: {e}")),
            };
            let pt = match decrypt_payload(&dek, &header, &payload_enc) {
                Ok(p) => p,
                Err(e) => return err_resp(e.to_string()),
            };
            let text = match String::from_utf8(pt) {
                Ok(s) => s,
                Err(e) => return err_resp(format!("decrypted payload not utf8: {e}")),
            };
            ok_resp(serde_json::json!({ "plaintext_json": text }))
        }
    }
}

fn main() {
    let mut input = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut input) {
        println!("{}", serde_json::to_string(&err_resp(e.to_string())).unwrap());
        return;
    }
    let resp = match serde_json::from_str::<CliRequest>(&input) {
        Ok(req) => handle(req),
        Err(e) => err_resp(format!("invalid request json: {e}")),
    };
    println!("{}", serde_json::to_string(&resp).unwrap());
}
