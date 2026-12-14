mod vault;

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use animus_crypto::{
    CharacterAuthClaim, DeviceDelegation, EventHeader, HybridSignature, HybridVerifyKey,
    cloud_request_signing_bytes, policy_event_signing_bytes,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::core::{EventPayload, SyncChannel};

use super::handle::StoreHandle;
use super::types::{EncryptedEventRecord, StoredEvent, SyncBatch, SyncedAck};
use super::vault::LocalVault;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRoundReport {
    pub channel: SyncChannel,
    pub pushed_count: usize,
    pub acked_count: usize,
    pub rejected_count: usize,
    pub pulled_count: usize,
    pub next_cursor: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LeaseStatus {
    pub acquired: bool,
    pub lease_key: String,
    pub holder_device_id: String,
    pub expires_at: i64,
}

/// Encrypted event wire representation exchanged with Cloudflare Workers + D1.
/// Carries the plaintext [`EventHeader`] (bound as AEAD AAD), base64-encoded ciphertext,
/// and an optional owner-signed [`CharacterAuthClaim`] for `CharacterPolicyUpdated` events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedEventWire {
    #[serde(flatten)]
    pub header: EventHeader,
    pub payload_enc_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_claim: Option<CharacterAuthClaim>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_policy_signature: Option<HybridSignature>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_public_key: Option<HybridVerifyKey>,
}

impl EncryptedEventWire {
    pub fn from_stored(stored: &StoredEvent) -> Self {
        let auth_claim = match &stored.envelope.payload {
            EventPayload::CharacterPolicyUpdated { auth_claim, .. } => auth_claim.clone(),
            _ => None,
        };
        Self {
            header: stored.header.clone(),
            payload_enc_b64: B64.encode(&stored.payload_enc),
            auth_claim,
            owner_policy_signature: None,
            owner_public_key: None,
        }
    }

    pub fn from_stored_with_vault(
        stored: &StoredEvent,
        vault: Option<&Arc<RwLock<LocalVault>>>,
    ) -> Self {
        let mut wire = Self::from_stored(stored);
        if let (Some(claim), Some(v)) = (&wire.auth_claim, vault)
            && let Ok(guard) = v.read()
            && let Some(sk) = guard.user_signing_key()
            && sk.user_id() == claim.owner_user_id
            && let Ok(msg) = policy_event_signing_bytes(&stored.header, &stored.payload_enc, claim)
        {
            wire.owner_policy_signature = Some(sk.sign(&msg));
            wire.owner_public_key = Some(sk.verify_key().clone());
        }
        wire
    }

    pub fn into_record(self) -> Result<EncryptedEventRecord, String> {
        let payload_enc = B64
            .decode(&self.payload_enc_b64)
            .map_err(|e| format!("invalid base64 payload_enc: {e}"))?;
        Ok(EncryptedEventRecord {
            header: self.header,
            payload_enc,
        })
    }
}

#[derive(Debug, Serialize)]
struct SyncRequestWire<'a> {
    device_id: &'a str,
    channel: &'static str,
    since_cloud_seq: u64,
    limit: usize,
    pending_events: &'a [EncryptedEventWire],
}

#[derive(Debug, Deserialize)]
struct SyncedAckWire {
    event_id: Uuid,
    cloud_seq: u64,
}

#[derive(Debug, Deserialize)]
struct CloudEventRecordWire {
    cloud_seq: u64,
    event: EncryptedEventWire,
}

#[derive(Debug, Deserialize)]
struct SyncResponseWire {
    acked: Vec<SyncedAckWire>,
    rejected_event_ids: Vec<Uuid>,
    remote_events: Vec<CloudEventRecordWire>,
    next_cursor: u64,
}

#[derive(Debug, Deserialize)]
struct CloudExperienceStreamWire {
    events: Vec<CloudEventRecordWire>,
}

#[derive(Debug, Serialize)]
struct LeaseRequestWire<'a> {
    lease_key: &'a str,
    device_id: &'a str,
    ttl_ms: u64,
}

#[derive(Clone)]
struct CloudPqcAuth {
    vault: Arc<RwLock<LocalVault>>,
    delegation: DeviceDelegation,
}

/// HTTP client for the Cloudflare Workers + D1 authoritative encrypted ledger.
/// All sync mutations apply to local SQLite atomically via `StoreHandle`.
#[derive(Clone)]
pub struct CloudSyncClient {
    http: reqwest::Client,
    base_url: String,
    token: Option<String>,
    pqc_auth: Option<CloudPqcAuth>,
}

impl std::fmt::Debug for CloudSyncClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudSyncClient")
            .field("base_url", &self.base_url)
            .field(
                "token",
                &if self.token.is_some() {
                    "<redacted>"
                } else {
                    "<none>"
                },
            )
            .field("pqc_auth_enabled", &self.pqc_auth.is_some())
            .finish()
    }
}

impl CloudSyncClient {
    pub fn new(base_url: impl Into<String>, token: Option<String>) -> Self {
        let mut builder = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(30));
        if let Ok(ca_path) = std::env::var("SSL_CERT_FILE")
            && let Ok(pem) = std::fs::read(&ca_path)
            && let Ok(cert) = reqwest::Certificate::from_pem(&pem)
        {
            builder = builder.add_root_certificate(cert);
        }
        let http = builder.build().unwrap_or_else(|_| reqwest::Client::new());
        Self::with_http_client(http, base_url, token)
    }

    pub fn with_http_client(
        http: reqwest::Client,
        base_url: impl Into<String>,
        token: Option<String>,
    ) -> Self {
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            token: token.filter(|t| !t.trim().is_empty()),
            pqc_auth: None,
        }
    }

    pub fn with_pqc_auth(
        mut self,
        vault: Arc<RwLock<LocalVault>>,
        delegation: DeviceDelegation,
    ) -> Self {
        self.pqc_auth = Some(CloudPqcAuth { vault, delegation });
        self
    }

    fn apply_auth_headers(
        &self,
        mut req: reqwest::RequestBuilder,
        method: &str,
        path_and_query: &str,
        character_uuid: Option<Uuid>,
        body_bytes: &[u8],
    ) -> Result<reqwest::RequestBuilder, String> {
        if let Some(auth) = &self.pqc_auth {
            let char_uuid = character_uuid.unwrap_or_else(Uuid::nil);
            let ts_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let msg = cloud_request_signing_bytes(
                method,
                path_and_query,
                ts_ms,
                char_uuid,
                &auth.delegation.device_id,
                body_bytes,
            )
            .map_err(|e| format!("encode cloud request signing bytes: {e}"))?;
            let sig = {
                let guard = auth.vault.read().unwrap();
                guard.device_sig_key().sign(&msg)
            };
            let sig_b64 = B64.encode(
                serde_json::to_vec(&sig)
                    .map_err(|e| format!("serialize request signature: {e}"))?,
            );
            let del_b64 = B64.encode(
                serde_json::to_vec(&auth.delegation)
                    .map_err(|e| format!("serialize device delegation: {e}"))?,
            );
            req = req
                .header("x-animus-device-id", &auth.delegation.device_id)
                .header("x-animus-character-uuid", char_uuid.to_string())
                .header("x-animus-timestamp", ts_ms.to_string())
                .header("x-animus-signature", sig_b64)
                .header("x-animus-device-delegation", del_b64);
        } else if let Some(tok) = &self.token {
            req = req.bearer_auth(tok);
        }
        Ok(req)
    }

    /// Executes one full bidirectional encrypted sync round on a single channel:
    /// 1. Read local pending encrypted events and channel cursor.
    /// 2. POST encrypted records to `/api/v1/sync`.
    /// 3. Verify & apply acked/rejected/remote encrypted events and new cursor in one atomic SQLite tx.
    ///
    /// On any network or server failure, local SQLite is left untouched so pending
    /// events are never dropped.
    pub async fn sync_channel(
        &self,
        store: &StoreHandle,
        device_id: &str,
        channel: SyncChannel,
        batch_limit: usize,
    ) -> Result<SyncRoundReport, String> {
        self.sync_channel_for_characters(store, device_id, channel, batch_limit, &[])
            .await
    }

    pub async fn sync_channel_for_characters(
        &self,
        store: &StoreHandle,
        device_id: &str,
        channel: SyncChannel,
        batch_limit: usize,
        pull_character_uuids: &[Uuid],
    ) -> Result<SyncRoundReport, String> {
        let limit = batch_limit.clamp(1, 500);
        let pending = store
            .list_pending(channel, limit)
            .await
            .map_err(|e| format!("failed to list pending events: {e}"))?;
        let since_cloud_seq = store
            .get_cursor(channel)
            .await
            .map_err(|e| format!("failed to read sync cursor: {e}"))?;

        let vault_opt = store.vault().await.ok();
        let all_wire_events: Vec<EncryptedEventWire> = pending
            .iter()
            .map(|ev| EncryptedEventWire::from_stored_with_vault(ev, vault_opt.as_ref()))
            .collect();

        // When PQC auth is active, each `/api/v1/sync` request is scoped to one
        // `character_uuid` and requires any `character_policy_updated` events to
        // lead the priority batch so brand-new cloud ledgers bootstrap cleanly.
        let batches: Vec<(Option<Uuid>, Vec<EncryptedEventWire>)> =
            if self.pqc_auth.is_some() {
                let mut grouped: std::collections::BTreeMap<Uuid, Vec<EncryptedEventWire>> =
                    std::collections::BTreeMap::new();
                for &cid in pull_character_uuids {
                    grouped.entry(cid).or_default();
                }
                for ev in all_wire_events {
                    grouped
                        .entry(ev.header.character_uuid)
                        .or_default()
                        .push(ev);
                }
                if grouped.is_empty() {
                    vec![(None, Vec::new())]
                } else {
                    let mut out = Vec::with_capacity(grouped.len());
                    for (cid, mut evs) in grouped {
                        if channel == SyncChannel::Priority {
                            let (mut policies, others): (Vec<_>, Vec<_>) = evs
                                .into_iter()
                                .partition(|e| e.header.event_type == "character_policy_updated");
                            policies.sort_by_key(|e| e.header.base_revision.unwrap_or(0));
                            policies.extend(others);
                            evs = policies;
                        }
                        out.push((Some(cid), evs));
                    }
                    out
                }
            } else {
                let first_cid = all_wire_events.first().map(|ev| ev.header.character_uuid);
                vec![(first_cid, all_wire_events)]
            };

        let effective_device_id = self
            .pqc_auth
            .as_ref()
            .map(|a| a.delegation.device_id.as_str())
            .unwrap_or(device_id);
        let path = "/api/v1/sync";
        let url = format!("{}{}", self.base_url, path);

        let mut total_pushed = 0usize;
        let mut total_acked = 0usize;
        let mut total_rejected = 0usize;
        let mut total_pulled = 0usize;
        let mut last_cursor = since_cloud_seq;
        let mut last_err: Option<String> = None;
        let batch_count = batches.len();

        for (char_uuid, wire_events) in batches {
            let pushed_count = wire_events.len();
            let payload = SyncRequestWire {
                device_id: effective_device_id,
                channel: channel_wire_name(channel),
                since_cloud_seq: last_cursor,
                limit,
                pending_events: &wire_events,
            };
            let body_bytes =
                serde_json::to_vec(&payload).map_err(|e| format!("serialize sync payload: {e}"))?;

            let req = self
                .http
                .post(&url)
                .header("content-type", "application/json")
                .body(body_bytes.clone());
            let req = self.apply_auth_headers(req, "POST", path, char_uuid, &body_bytes)?;

            let resp = req
                .send()
                .await
                .map_err(|e| format!("cloud sync request failed: {e}"))?;

            let status = resp.status();
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                let err_msg = format!("cloud sync rejected with HTTP {status}: {body}");
                if batch_count > 1 {
                    last_err = Some(err_msg);
                    continue;
                }
                return Err(err_msg);
            }

            let wire: SyncResponseWire = resp
                .json()
                .await
                .map_err(|e| format!("invalid cloud sync response JSON: {e}"))?;

            let acked_count = wire.acked.len();
            let rejected_count = wire.rejected_event_ids.len();
            let pulled_count = wire.remote_events.len();
            let next_cursor = wire.next_cursor;

            let mut remote_events = Vec::with_capacity(wire.remote_events.len());
            for record in wire.remote_events {
                remote_events.push((record.cloud_seq, record.event.into_record()?));
            }

            let batch = SyncBatch {
                channel,
                acked: wire
                    .acked
                    .into_iter()
                    .map(|a| SyncedAck {
                        event_id: a.event_id,
                        cloud_seq: a.cloud_seq,
                    })
                    .collect(),
                rejected_event_ids: wire.rejected_event_ids,
                remote_events,
                new_cursor: (next_cursor > last_cursor).then_some(next_cursor),
            };

            store
                .apply_sync_batch(batch)
                .await
                .map_err(|e| format!("failed to apply sync batch locally: {e}"))?;

            total_pushed += pushed_count;
            total_acked += acked_count;
            total_rejected += rejected_count;
            total_pulled += pulled_count;
            if next_cursor > last_cursor {
                last_cursor = next_cursor;
            }
        }

        if total_pushed == 0 && total_pulled == 0 && let Some(err) = last_err {
            return Err(err);
        }

        Ok(SyncRoundReport {
            channel,
            pushed_count: total_pushed,
            acked_count: total_acked,
            rejected_count: total_rejected,
            pulled_count: total_pulled,
            next_cursor: last_cursor,
        })
    }

    /// Syncs `Priority` first (Memory + Experience Index + Policy + Conflicts), then `Stream`.
    pub async fn sync_all(
        &self,
        store: &StoreHandle,
        device_id: &str,
        batch_limit: usize,
    ) -> Result<(SyncRoundReport, SyncRoundReport), String> {
        let priority = self
            .sync_channel(store, device_id, SyncChannel::Priority, batch_limit)
            .await?;
        let stream = self
            .sync_channel(store, device_id, SyncChannel::Stream, batch_limit)
            .await?;
        Ok((priority, stream))
    }

    /// Uploads local pending `stream` events for ONLY the specified `experience_ids`
    /// without pushing other unrelated local experiences.
    pub async fn sync_selected_experiences(
        &self,
        store: &StoreHandle,
        device_id: &str,
        experience_ids: &[Uuid],
        batch_limit: usize,
    ) -> Result<SyncRoundReport, String> {
        let limit = batch_limit.clamp(1, 500);
        let pending = store
            .list_pending_stream_for_experiences(experience_ids.to_vec(), limit)
            .await
            .map_err(|e| format!("failed to list selected experience pending events: {e}"))?;
        // An exact multiple of the page size ends with an empty local query.
        // There is no character to authenticate a further upload against.
        if pending.is_empty() {
            return Ok(SyncRoundReport {
                channel: SyncChannel::Stream,
                pushed_count: 0,
                acked_count: 0,
                rejected_count: 0,
                pulled_count: 0,
                next_cursor: store.get_cursor(SyncChannel::Stream).await.map_err(|e| e.to_string())?,
            });
        }
        let since_cloud_seq = store
            .get_cursor(SyncChannel::Stream)
            .await
            .map_err(|e| format!("failed to read stream cursor: {e}"))?;

        let vault_opt = store.vault().await.ok();
        let wire_events: Vec<EncryptedEventWire> = pending
            .iter()
            .map(|ev| EncryptedEventWire::from_stored_with_vault(ev, vault_opt.as_ref()))
            .collect();
        let pushed_count = wire_events.len();
        let char_uuid = wire_events.first().map(|ev| ev.header.character_uuid);

        let effective_device_id = self
            .pqc_auth
            .as_ref()
            .map(|a| a.delegation.device_id.as_str())
            .unwrap_or(device_id);
        let payload = SyncRequestWire {
            device_id: effective_device_id,
            channel: channel_wire_name(SyncChannel::Stream),
            since_cloud_seq,
            limit,
            pending_events: &wire_events,
        };
        let body_bytes =
            serde_json::to_vec(&payload).map_err(|e| format!("serialize sync payload: {e}"))?;

        let path = "/api/v1/sync";
        let url = format!("{}{}", self.base_url, path);
        let req = self
            .http
            .post(&url)
            .header("content-type", "application/json")
            .body(body_bytes.clone());
        let req = self.apply_auth_headers(req, "POST", path, char_uuid, &body_bytes)?;

        let resp = req
            .send()
            .await
            .map_err(|e| format!("cloud sync request failed: {e}"))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("cloud sync rejected with HTTP {status}: {body}"));
        }

        let wire: SyncResponseWire = resp
            .json()
            .await
            .map_err(|e| format!("invalid cloud sync response JSON: {e}"))?;

        let acked_count = wire.acked.len();
        let rejected_count = wire.rejected_event_ids.len();
        let pulled_count = wire.remote_events.len();
        let next_cursor = wire.next_cursor;

        let mut remote_events = Vec::with_capacity(wire.remote_events.len());
        for record in wire.remote_events {
            remote_events.push((record.cloud_seq, record.event.into_record()?));
        }

        let batch = SyncBatch {
            channel: SyncChannel::Stream,
            acked: wire
                .acked
                .into_iter()
                .map(|a| SyncedAck {
                    event_id: a.event_id,
                    cloud_seq: a.cloud_seq,
                })
                .collect(),
            rejected_event_ids: wire.rejected_event_ids,
            remote_events,
            new_cursor: (next_cursor > since_cloud_seq).then_some(next_cursor),
        };

        store
            .apply_sync_batch(batch)
            .await
            .map_err(|e| format!("failed to apply sync batch locally: {e}"))?;

        Ok(SyncRoundReport {
            channel: SyncChannel::Stream,
            pushed_count,
            acked_count,
            rejected_count,
            pulled_count,
            next_cursor,
        })
    }

    /// Pulls a single experience's authoritative encrypted `stream` events on demand from
    /// Cloudflare D1 (paginating with `after_seq`) and caches them locally
    /// without advancing the global `stream` cursor.
    pub async fn pull_experience_stream(
        &self,
        store: &StoreHandle,
        character_id: &str,
        experience_id: Uuid,
        limit: usize,
    ) -> Result<usize, String> {
        let page_limit = limit.clamp(1, 1000);
        let encoded_cid = percent_encode_path_segment(character_id);
        let mut after_seq: u64 = 0;
        let mut total_pulled = 0usize;

        for _ in 0..20 {
            let path_and_query = format!(
                "/api/v1/characters/{}/experiences/{}/stream?limit={}&after_seq={}",
                encoded_cid, experience_id, page_limit, after_seq
            );
            let url = format!("{}{}", self.base_url, path_and_query);
            let char_uuid = Uuid::parse_str(character_id).ok();
            let req = self.http.get(&url);
            let req = self.apply_auth_headers(req, "GET", &path_and_query, char_uuid, &[])?;

            let resp = req
                .send()
                .await
                .map_err(|e| format!("cloud experience pull failed: {e}"))?;
            let status = resp.status();
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(format!("cloud experience pull HTTP {status}: {body}"));
            }

            let wire: CloudExperienceStreamWire = resp
                .json()
                .await
                .map_err(|e| format!("invalid cloud experience stream JSON: {e}"))?;
            let page_count = wire.events.len();
            if page_count == 0 {
                break;
            }

            let last_seq = wire
                .events
                .last()
                .map(|r| r.cloud_seq)
                .unwrap_or(after_seq);

            let mut remote_events = Vec::with_capacity(wire.events.len());
            for record in wire.events {
                remote_events.push((record.cloud_seq, record.event.into_record()?));
            }

            let batch = SyncBatch {
                channel: SyncChannel::Stream,
                acked: Vec::new(),
                rejected_event_ids: Vec::new(),
                remote_events,
                // Never advance global stream cursor on a targeted single-experience pull.
                new_cursor: None,
            };
            store
                .apply_sync_batch(batch)
                .await
                .map_err(|e| format!("failed to cache pulled experience stream: {e}"))?;

            total_pulled += page_count;
            if page_count < page_limit || last_seq <= after_seq {
                break;
            }
            after_seq = last_seq;
        }

        Ok(total_pulled)
    }

    /// Attempts to acquire or renew a global exclusive task lease (e.g. Dreaming, Heartbeat).
    pub async fn acquire_lease(
        &self,
        lease_key: &str,
        device_id: &str,
        ttl_ms: u64,
    ) -> Result<LeaseStatus, String> {
        let path = "/api/v1/leases/acquire";
        let url = format!("{}{}", self.base_url, path);
        let effective_device_id = self
            .pqc_auth
            .as_ref()
            .map(|a| a.delegation.device_id.as_str())
            .unwrap_or(device_id);
        let body_bytes = serde_json::to_vec(&LeaseRequestWire {
            lease_key,
            device_id: effective_device_id,
            ttl_ms,
        })
        .map_err(|e| format!("serialize lease payload: {e}"))?;
        let char_uuid = lease_key
            .split_once(':')
            .and_then(|(_, cid)| Uuid::parse_str(cid).ok());
        let req = self
            .http
            .post(&url)
            .header("content-type", "application/json")
            .body(body_bytes.clone());
        let req = self.apply_auth_headers(req, "POST", path, char_uuid, &body_bytes)?;

        let resp = req
            .send()
            .await
            .map_err(|e| format!("cloud lease request failed: {e}"))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("cloud lease rejected with HTTP {status}: {body}"));
        }

        resp.json::<LeaseStatus>()
            .await
            .map_err(|e| format!("invalid cloud lease response JSON: {e}"))
    }

    /// Acquires an exclusive lease and spawns a background watchdog that periodically
    /// renews it. If renewal fails because another device took over or local wall time
    /// reaches expiry without a successful renewal, the guard triggers cancellation.
    pub async fn acquire_lease_with_watchdog(
        &self,
        lease_key: impl Into<String>,
        device_id: impl Into<String>,
        ttl: Duration,
        renew_interval: Duration,
    ) -> Result<Option<LeaseGuard>, String> {
        let lease_key = lease_key.into();
        let device_id = device_id.into();
        let ttl_ms = ttl.as_millis().clamp(1_000, 3_600_000) as u64;
        let effective_ttl = Duration::from_millis(ttl_ms);

        // Count network latency against the grant. A delayed reply is never
        // permission to keep executing past the last known safe deadline.
        let acquired_at = Instant::now();
        let status = tokio::time::timeout(
            effective_ttl,
            self.acquire_lease(&lease_key, &device_id, ttl_ms),
        )
        .await
        .map_err(|_| "Lease acquisition timed out".to_string())??;
        if !status.acquired || acquired_at.elapsed() >= effective_ttl {
            return Ok(None);
        }

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let client = self.clone();
        let interval = renew_interval
            .min(effective_ttl / 2)
            .max(Duration::from_millis(50));

        let task = tokio::spawn(async move {
            let mut deadline = acquired_at + effective_ttl;
            let mut ticker = tokio::time::interval(interval);
            // Consume the immediate first tick so we wait one full interval before renewing.
            ticker.tick().await;

            loop {
                if tokio::time::timeout_at(deadline.into(), ticker.tick())
                    .await
                    .is_err()
                    || Instant::now() >= deadline
                {
                    let _ = cancel_tx.send(true);
                    break;
                }

                let started = Instant::now();
                let renewed = tokio::time::timeout_at(
                    deadline.into(),
                    client.acquire_lease(&lease_key, &device_id, ttl_ms),
                )
                .await;
                let Ok(result) = renewed else {
                    let _ = cancel_tx.send(true);
                    break;
                };
                match result {
                    Ok(resp) if resp.acquired && Instant::now() < deadline => {
                        deadline = started + effective_ttl;
                    }
                    Ok(_) => {
                        // Another device legitimately holds the lease now.
                        let _ = cancel_tx.send(true);
                        break;
                    }
                    Err(_) => {
                        // Cloud unreachable: if we're past the local safety deadline, stop work.
                        if Instant::now() >= deadline {
                            let _ = cancel_tx.send(true);
                            break;
                        }
                    }
                }
            }
        });

        Ok(Some(LeaseGuard { cancel_rx, task }))
    }
}

/// Active lease handle returned by `CloudSyncClient::acquire_lease_with_watchdog`.
/// Dropping the guard aborts the background renewal watchdog cleanly.
pub struct LeaseGuard {
    cancel_rx: watch::Receiver<bool>,
    task: JoinHandle<()>,
}

impl LeaseGuard {
    pub fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow()
    }

    /// Resolves as soon as the watchdog detects lease loss or expiry.
    pub async fn cancelled(&mut self) {
        if *self.cancel_rx.borrow() {
            return;
        }
        let _ = self.cancel_rx.wait_for(|v| *v).await;
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn channel_wire_name(channel: SyncChannel) -> &'static str {
    channel.as_str()
}

fn percent_encode_path_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
