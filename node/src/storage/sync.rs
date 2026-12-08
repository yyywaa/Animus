use std::time::{Duration, Instant};

use animus_crypto::{CharacterAuthClaim, EventHeader};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::core::{EventPayload, SyncChannel};

use super::handle::StoreHandle;
use super::types::{EncryptedEventRecord, StoredEvent, SyncBatch, SyncedAck};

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
        }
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

/// HTTP client for the Cloudflare Workers + D1 authoritative encrypted ledger.
/// All sync mutations apply to local SQLite atomically via `StoreHandle`.
#[derive(Clone)]
pub struct CloudSyncClient {
    http: reqwest::Client,
    base_url: String,
    token: Option<String>,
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
        }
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
        let limit = batch_limit.clamp(1, 500);
        let pending = store
            .list_pending(channel, limit)
            .await
            .map_err(|e| format!("failed to list pending events: {e}"))?;
        let since_cloud_seq = store
            .get_cursor(channel)
            .await
            .map_err(|e| format!("failed to read sync cursor: {e}"))?;

        let wire_events: Vec<EncryptedEventWire> = pending
            .iter()
            .map(EncryptedEventWire::from_stored)
            .collect();
        let pushed_count = wire_events.len();

        let payload = SyncRequestWire {
            device_id,
            channel: channel_wire_name(channel),
            since_cloud_seq,
            limit,
            pending_events: &wire_events,
        };

        let url = format!("{}/api/v1/sync", self.base_url);
        let mut req = self.http.post(&url).json(&payload);
        if let Some(tok) = &self.token {
            req = req.bearer_auth(tok);
        }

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
            new_cursor: (next_cursor > since_cloud_seq).then_some(next_cursor),
        };

        store
            .apply_sync_batch(batch)
            .await
            .map_err(|e| format!("failed to apply sync batch locally: {e}"))?;

        Ok(SyncRoundReport {
            channel,
            pushed_count,
            acked_count,
            rejected_count,
            pulled_count,
            next_cursor,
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
        let since_cloud_seq = store
            .get_cursor(SyncChannel::Stream)
            .await
            .map_err(|e| format!("failed to read stream cursor: {e}"))?;

        let wire_events: Vec<EncryptedEventWire> = pending
            .iter()
            .map(EncryptedEventWire::from_stored)
            .collect();
        let pushed_count = wire_events.len();

        let payload = SyncRequestWire {
            device_id,
            channel: channel_wire_name(SyncChannel::Stream),
            since_cloud_seq,
            limit,
            pending_events: &wire_events,
        };

        let url = format!("{}/api/v1/sync", self.base_url);
        let mut req = self.http.post(&url).json(&payload);
        if let Some(tok) = &self.token {
            req = req.bearer_auth(tok);
        }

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
            let url = format!(
                "{}/api/v1/characters/{}/experiences/{}/stream?limit={}&after_seq={}",
                self.base_url, encoded_cid, experience_id, page_limit, after_seq
            );
            let mut req = self.http.get(&url);
            if let Some(tok) = &self.token {
                req = req.bearer_auth(tok);
            }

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
        let url = format!("{}/api/v1/leases/acquire", self.base_url);
        let mut req = self.http.post(&url).json(&LeaseRequestWire {
            lease_key,
            device_id,
            ttl_ms,
        });
        if let Some(tok) = &self.token {
            req = req.bearer_auth(tok);
        }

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

        let status = self.acquire_lease(&lease_key, &device_id, ttl_ms).await?;
        if !status.acquired {
            return Ok(None);
        }

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let client = self.clone();
        let interval = renew_interval
            .min(effective_ttl / 2)
            .max(Duration::from_millis(50));

        let task = tokio::spawn(async move {
            let mut deadline = Instant::now() + effective_ttl;
            let mut ticker = tokio::time::interval(interval);
            // Consume the immediate first tick so we wait one full interval before renewing.
            ticker.tick().await;

            loop {
                ticker.tick().await;
                if Instant::now() >= deadline {
                    let _ = cancel_tx.send(true);
                    break;
                }

                match client.acquire_lease(&lease_key, &device_id, ttl_ms).await {
                    Ok(resp) if resp.acquired => {
                        deadline = Instant::now() + effective_ttl;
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
