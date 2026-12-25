mod ledger;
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

use crate::core::{EventEnvelope, EventPayload, SyncChannel};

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
    pub failures: Vec<String>,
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
    snapshot_version:u32,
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
struct SyncConflictWire {
    rejected_event_id: Uuid,
    cloud_revision: u64,
}

#[derive(Debug, Deserialize)]
struct SyncResponseWire {
    #[serde(default)]
    size_after: Option<u64>,
    #[serde(default)]
    latest_cutoff_cloud_seq:u64,
    #[serde(default)]
    conflicts: Vec<SyncConflictWire>,
    acked: Vec<SyncedAckWire>,
    rejected_event_ids: Vec<Uuid>,
    remote_events: Vec<CloudEventRecordWire>,
    next_cursor: u64,
}

impl SyncResponseWire {
    fn into_batch(
        self,
        channel: SyncChannel,
        cid: Uuid,
        since: u64,
        device_id: &str,
        pending: &[StoredEvent],
    ) -> Result<SyncBatch, String> {
        // Only this node has the plaintext of the rejected update. Never
        // reconstruct memory from unencrypted slot/content supplied by a peer.
        let mut conflicts = std::collections::BTreeMap::new();
        for conflict in self.conflicts {
            let id = conflict.rejected_event_id;
            let local = pending
                .iter()
                .find(|ev| ev.header.event_id == id)
                .ok_or_else(|| format!("missing pending update for conflict {id}"))?;
            let EventPayload::MemoryUpdated {
                slot,
                content,
                base_revision,
                ..
            } = &local.envelope.payload
            else {
                return Err(format!("conflict {id} does not refer to a memory update"));
            };
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let event = EventEnvelope::new(
                Uuid::now_v7(),
                local.envelope.character_uuid,
                now.as_millis() as i64,
                device_id,
                EventPayload::ConflictRecorded {
                    slot: slot.clone(),
                    rejected_event_id: id,
                    base_revision: *base_revision,
                    cloud_revision: conflict.cloud_revision,
                    local_content: content.clone(),
                },
            )
            .map_err(|e| e.to_string())?;
            conflicts.insert(id, event);
        }

        let mut remote_events = Vec::with_capacity(self.remote_events.len());
        for record in self.remote_events {
            remote_events.push((record.cloud_seq, record.event.into_record()?));
        }
        Ok(SyncBatch {
            channel,
            acked: self
                .acked
                .into_iter()
                .map(|a| SyncedAck {
                    event_id: a.event_id,
                    cloud_seq: a.cloud_seq,
                })
                .collect(),
            rejected_event_ids: self.rejected_event_ids,
            conflicts,
            remote_events,
            new_cursor: (self.next_cursor > since).then_some((cid, self.next_cursor)),
        })
    }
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
    /// A failed character keeps its pending events. Other characters commit independently.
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
        self.sync_pending(store, device_id, channel, limit, pull_character_uuids, None)
            .await
    }

    async fn sync_pending(
        &self,
        store: &StoreHandle,
        device_id: &str,
        channel: SyncChannel,
        limit: usize,
        pull_character_uuids: &[Uuid],
        experiences: Option<&[Uuid]>,
    ) -> Result<SyncRoundReport, String> {
        // Pick the character before applying LIMIT, including upload-only
        // rounds where the caller has supplied no pull targets.
        let batches: Vec<Option<Uuid>> = if self.pqc_auth.is_some() {
            let mut ids = store
                .pending_characters(channel, experiences.map(|ids| ids.to_vec()))
                .await
                .map_err(|e| format!("failed to list pending characters: {e}"))?;
            ids.extend_from_slice(pull_character_uuids);
            ids.sort_unstable();
            ids.dedup();
            ids.into_iter().map(Some).collect()
        } else {
            vec![None]
        };
        let mut report = SyncRoundReport {
            channel,
            pushed_count: 0,
            acked_count: 0,
            rejected_count: 0,
            pulled_count: 0,
            next_cursor: 0,
            failures: Vec::new(),
        };
        let batch_count = batches.len();
        for character in batches {
            if let Err(err) = self
                .sync_page(store, device_id, character, limit, experiences, &mut report)
                .await
            {
                report.failures.push(format!(
                    "character {}: {err}",
                    character.unwrap_or_default()
                ));
            }
        }
        if !report.failures.is_empty()
            && (report.failures.len() == batch_count || channel == SyncChannel::Stream)
        {
            return Err(report.failures.join("; "));
        }
        Ok(report)
    }

    // A page is the unit of failure. Update totals only after the SQLite commit.
    async fn sync_page(
        &self,
        store: &StoreHandle,
        device_id: &str,
        char_uuid: Option<Uuid>,
        limit: usize,
        experiences: Option<&[Uuid]>,
        report: &mut SyncRoundReport,
    ) -> Result<(), String> {
        let channel = report.channel;
        let vault = store.vault().await.ok();
        let effective_device_id = self
            .pqc_auth
            .as_ref()
            .map(|a| a.delegation.device_id.as_str())
            .unwrap_or(device_id);
        let path = "/api/v1/sync";
        let url = format!("{}{}", self.base_url, path);

        let local_cutoff=store.ledger_cutoff(char_uuid.unwrap_or_default()).await.map_err(|e|e.to_string())?;
        let pending = store
            .pending_page(
                channel,
                limit,
                char_uuid,
                experiences.map(|ids| ids.to_vec()),
            )
            .await
            .map_err(|e| format!("failed to list pending events: {e}"))?;
        if experiences.is_some() && pending.is_empty() {
            return Ok(());
        }
        let mut wire_events: Vec<_> = pending
            .iter()
            .map(|ev| EncryptedEventWire::from_stored_with_vault(ev, vault.as_ref()))
            .collect();
        if char_uuid.is_some() && channel == SyncChannel::Priority {
            // The Worker bootstraps a new ledger from the leading policy.
            wire_events.sort_by_key(|ev| match ev.header.event_type.as_str() {
                "character_policy_updated" => (false, ev.header.base_revision.unwrap_or(0)),
                _ => (true, 0),
            });
        }
        // Only the unscoped transport uses the nil namespace.
        let cid = char_uuid.unwrap_or_default();
        let since_cloud_seq = store
            .get_cursor(cid, channel)
            .await
            .map_err(|e| format!("failed to read sync cursor: {e}"))?;
        let pushed_count = wire_events.len();
        let payload = SyncRequestWire {
            snapshot_version:1,
            device_id: effective_device_id,
            channel: channel_wire_name(channel),
            since_cloud_seq,
            limit,
            pending_events: &wire_events,
        };
        let body_bytes =
            serde_json::to_vec(&payload).map_err(|e| format!("serialize sync payload: {e}"))?;

        let mut req = self
            .http
            .post(&url)
            .header("content-type", "application/json")
            .body(body_bytes.clone());
        if char_uuid.is_some() && channel == SyncChannel::Priority && wire_events.is_empty() {
            let has_character_policy = store
                .load_core_state(cid)
                .await
                .map(|c| !c.policy.owner_user_id.is_empty())
                .unwrap_or(false);
            if !has_character_policy {
                req = req.header("x-animus-ledger-scope", "channel");
            }
        }
        let req = self.apply_auth_headers(req, "POST", path, char_uuid, &body_bytes)?;

        let resp = req
            .send()
            .await
            .map_err(|e| format!("cloud sync request failed: {e}"))?;
        let status = resp.status();
        if !status.is_success() {
            // Only log the Worker's error code, never an arbitrary response body.
            let body = resp.json::<serde_json::Value>().await.unwrap_or_default();
            let code = body["error"]
                .as_str()
                .filter(|s| {
                    s.len() <= 96 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                })
                .unwrap_or("unknown");
            return Err(format!("cloud sync rejected with HTTP {status}: {code}"));
        }

        let wire: SyncResponseWire = resp
            .json()
            .await
            .map_err(|e| format!("invalid cloud sync response JSON: {e}"))?;

        if let Some(size)=wire.size_after {
            store.d1_bytes.store(size,std::sync::atomic::Ordering::Relaxed);
        }
        if wire.latest_cutoff_cloud_seq<local_cutoff{return Err("cloud snapshot rollback".into())}
        if wire.latest_cutoff_cloud_seq>local_cutoff{
            self.fetch_ledger(store,cid,wire.latest_cutoff_cloud_seq).await?;
        }
        let acked_count = wire.acked.len();
        let rejected_count = wire.rejected_event_ids.len();
        let pulled_count = wire.remote_events.len();
        let next_cursor = wire.next_cursor;

        let batch =
            wire.into_batch(channel, cid, since_cloud_seq, effective_device_id, &pending)?;
        store
            .apply_sync_batch(batch)
            .await
            .map_err(|e| format!("failed to apply sync batch locally: {e}"))?;

        report.pushed_count += pushed_count;
        report.acked_count += acked_count;
        report.rejected_count += rejected_count;
        report.pulled_count += pulled_count;
        report.next_cursor = report.next_cursor.max(next_cursor);
        Ok(())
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
        self.sync_pending(
            store,
            device_id,
            SyncChannel::Stream,
            limit,
            &[],
            Some(experience_ids),
        )
        .await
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

        loop {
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
                conflicts: Default::default(),
                remote_events,
                // Never advance global stream cursor on a targeted single-experience pull.
                new_cursor: None,
            };
            store
                .apply_sync_batch(batch)
                .await
                .map_err(|e| format!("failed to cache pulled experience stream: {e}"))?;

            total_pulled += page_count;
            if page_count < page_limit {
                break;
            }
            if last_seq <= after_seq {
                return Err("cloud stream cursor did not advance".into());
            }
            after_seq = last_seq;
        }

        Ok(total_pulled)
    }

    fn lease_request(
        &self,
        character_uuid: Uuid,
        lease_key: &str,
        device_id: &str,
        ttl_ms: u64,
    ) -> Result<reqwest::RequestBuilder, String> {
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
        let req = self
            .http
            .post(&url)
            .header("content-type", "application/json")
            .body(body_bytes.clone());
        self.apply_auth_headers(req, "POST", path, Some(character_uuid), &body_bytes)
    }

    /// Attempts to acquire or renew a global exclusive task lease (e.g. Dreaming, Heartbeat).
    pub async fn acquire_lease(
        &self,
        character_uuid: Uuid,
        lease_key: &str,
        device_id: &str,
        ttl_ms: u64,
    ) -> Result<LeaseStatus, String> {
        let req = self.lease_request(character_uuid, lease_key, device_id, ttl_ms)?;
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
        character_uuid: Uuid,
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
            self.acquire_lease(character_uuid, &lease_key, &device_id, ttl_ms),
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
                    client.acquire_lease(character_uuid, &lease_key, &device_id, ttl_ms),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{CoreState, MemorySlot, MemoryUpdateSource};
    use crate::storage::{SqliteStore, VaultUnlockMode};

    struct TempDir(std::path::PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn store() -> (TempDir, SqliteStore) {
        let dir = std::env::temp_dir().join(format!("sync-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let vault =
            LocalVault::unlock_or_init(&dir.join("vault.enc"), VaultUnlockMode::HexKey([7; 32]))
                .unwrap();
        let store = SqliteStore::open_encrypted(
            &dir.join("ledger.db"),
            vault.db_key(),
            Arc::new(RwLock::new(vault)),
        )
        .unwrap();
        (TempDir(dir), store)
    }

    #[test]
    fn composite_lease_signs_the_character_and_uses_the_delegated_holder() {
        let (dir, store) = store();
        let vault = store.vault();
        let (_, identity) = crate::network::load_or_create_node_identity(
            &dir.0.join("device.key"),
            &dir.0.join("delegation.json"),
            &vault.read().unwrap(),
        )
        .unwrap();
        let holder = identity.delegation.device_id.clone();
        let client = CloudSyncClient::new("https://example.invalid", None)
            .with_pqc_auth(vault, identity.delegation);
        let cid = Uuid::now_v7();
        for key in [
            format!("job:{cid}:abc:step:1"),
            format!("wake:{cid}:abc:123"),
        ] {
            let req = client
                .lease_request(cid, &key, "display-name", 60_000)
                .unwrap()
                .build()
                .unwrap();
            assert_eq!(req.headers()["x-animus-character-uuid"], cid.to_string());
            let body: serde_json::Value =
                serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
            assert_eq!(body["device_id"], holder);
            assert_eq!(body["lease_key"], key);
            assert_eq!(body["ttl_ms"], 60_000);
        }
    }

    fn edit(cid: Uuid, content: &str) -> EventEnvelope {
        EventEnvelope::new(
            Uuid::now_v7(),
            cid,
            100,
            "mac",
            EventPayload::MemoryUpdated {
                slot: MemorySlot::Soul,
                source: MemoryUpdateSource::AgentTool,
                content: content.into(),
                base_revision: 0,
                digested_event_ids: vec![],
                locked: None,
                resolves_conflict_id: None,
            },
        )
        .unwrap()
    }

    #[tokio::test]
    async fn worker_conflict_replaces_pending_edit_once_even_on_replayed_response() {
        let (_dir, mut db) = store();
        let cid = Uuid::now_v7();
        db.vault()
            .write()
            .unwrap()
            .ensure_character_dek(cid)
            .unwrap();
        let local = edit(cid, "offline edit");
        db.append_local(&local).unwrap();
        let channel = SyncChannel::Priority;
        let pending = db.list_pending(channel, 1).unwrap();
        let response = serde_json::json!({
            "channel": "priority", "acked": [], "rejected_event_ids": [local.event_id],
            "remote_events": [], "next_cursor": 0,
            "conflicts": [{
                "character_uuid": cid, "slot_key": "soul", "rejected_event_id": local.event_id,
                "base_revision": 0, "cloud_revision": 1,
            }]
        });
        for _ in 0..2 {
            let wire: SyncResponseWire = serde_json::from_value(response.clone()).unwrap();
            let batch = wire.into_batch(channel, cid, 0, "mac", &pending).unwrap();
            db.apply_sync_batch(&batch).unwrap();
        }
        let events = db.load_events(cid).unwrap();
        assert_eq!(events.len(), 1);
        let state = CoreState::fold(cid, &events);
        let conflict = &state.open_conflicts[&events[0].event_id];
        assert_eq!(conflict.local_content, "offline edit");
        assert_eq!(conflict.rejected_event_id, local.event_id);
        assert_eq!(conflict.cloud_revision, 1);
        assert_eq!(db.list_pending(channel, 1).unwrap()[0].envelope, events[0]);

        use crate::core::{ContextItem, ModelOutputItem};
        use crate::runtime::{BoxFuture, ConflictFixEngine, LlmProvider, ModelRequest};
        struct Merger;
        impl LlmProvider for Merger {
            fn complete<'a>(
                &'a self,
                req: ModelRequest<'a>,
            ) -> BoxFuture<'a, Result<Vec<ModelOutputItem>, String>> {
                let Some(ContextItem::Message { content, .. }) = req.input.last() else {
                    panic!()
                };
                assert!(content.contains("offline edit") && content.contains("winning edit"));
                Box::pin(async {
                    Ok(vec![ModelOutputItem::Message {
                        text: "merged".into(),
                    }])
                })
            }
        }
        let store = StoreHandle::spawn(db);
        let llm: Arc<dyn LlmProvider> = Arc::new(Merger);
        let fix =
            || ConflictFixEngine::resolve_open_conflicts_for_uuid(cid, "mac", "test", &store, &llm);
        assert!(fix().await.unwrap().emitted_event_ids.is_empty());

        // The winning memory arrives on the next page.
        let winner = edit(cid, "winning edit");
        let header = crate::storage::event_header_for_envelope(&winner, 1);
        let key = store
            .vault()
            .await
            .unwrap()
            .read()
            .unwrap()
            .get_dek(cid, 1)
            .unwrap();
        let payload_enc = animus_crypto::encrypt_payload(
            &key,
            &header,
            &serde_json::to_vec(&winner.payload).unwrap(),
        )
        .unwrap();
        store
            .apply_sync_batch(SyncBatch {
                channel,
                acked: vec![],
                rejected_event_ids: vec![],
                conflicts: Default::default(),
                remote_events: vec![(
                    1,
                    EncryptedEventRecord {
                        header,
                        payload_enc,
                    },
                )],
                new_cursor: Some((cid, 1)),
            })
            .await
            .unwrap();
        assert_eq!(
            fix().await.unwrap().resolved_conflict_ids,
            [events[0].event_id]
        );
        let folded = CoreState::fold(cid, &store.load_events(cid).await.unwrap());
        assert_eq!(folded.memory_content(&MemorySlot::Soul), "merged");
        assert!(folded.open_conflicts.is_empty());
    }

    #[test]
    fn selected_stream_filters_before_paging() {
        let (_dir, mut db) = store();
        let cid = Uuid::now_v7();
        db.vault()
            .write()
            .unwrap()
            .ensure_character_dek(cid)
            .unwrap();
        let wanted = Uuid::now_v7();
        for experience_id in [Uuid::now_v7(), wanted] {
            db.append_local(
                &EventEnvelope::new(
                    Uuid::now_v7(),
                    cid,
                    100,
                    "mac",
                    EventPayload::InputRecorded {
                        experience_id,
                        origin: crate::core::InputOrigin::UserClient,
                        speaker_user_id: Some("owner".into()),
                        content: "hello".into(),
                    },
                )
                .unwrap(),
            )
            .unwrap();
        }
        let channel = SyncChannel::Stream;
        assert!(
            db.pending_characters(channel, Some(&[]))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            db.pending_characters(channel, Some(&[wanted])).unwrap(),
            [cid]
        );
        let page = db
            .pending_page(channel, 1, Some(cid), Some(&[wanted]))
            .unwrap();
        assert_eq!(page[0].header.experience_id, Some(wanted));
    }

    #[tokio::test]
    async fn scoped_pages_keep_progress_when_first_character_stays_pending() {
        let (_dir, mut db) = store();
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        for cid in [a, b] {
            db.vault()
                .write()
                .unwrap()
                .ensure_character_dek(cid)
                .unwrap();
        }
        for cid in [a, a, b, b] {
            db.append_local(&edit(cid, "pending")).unwrap();
        }
        let store = StoreHandle::spawn(db);
        let channel = SyncChannel::Priority;
        for seq in 1..=2 {
            let mut ids = store.pending_characters(channel, None).await.unwrap();
            ids.sort();
            assert_eq!(ids, [a, b]);
            let page = store.pending_page(channel, 1, Some(b), None).await.unwrap();
            assert_eq!(page.len(), 1);
            assert_eq!(page[0].header.character_uuid, b);
            let wire: SyncResponseWire = serde_json::from_value(serde_json::json!({
                "acked": [{"event_id": page[0].header.event_id, "cloud_seq": seq}],
                "rejected_event_ids": [], "remote_events": [], "next_cursor": 0
            }))
            .unwrap();
            store
                .apply_sync_batch(wire.into_batch(channel, b, 0, "mac", &page).unwrap())
                .await
                .unwrap();
        }
        assert_eq!(store.pending_characters(channel, None).await.unwrap(), [a]);
        assert_eq!(
            store
                .pending_page(channel, 10, Some(a), None)
                .await
                .unwrap()
                .len(),
            2
        );
    }
}
