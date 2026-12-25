use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use animus_crypto::DeviceDelegation;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};
use uuid::Uuid;

use crate::core::{EventEnvelope, EventPayload, SyncChannel, owner_phone_uuid};
use crate::storage::{
    CloudSyncClient, DataPaths, LocalVault, PendingExperienceSummary, StoreHandle, SyncRoundReport,
};

use super::config::{MeteredStreamPolicy, NodeConfig};

pub const BACKUP_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeteredDecision {
    Allow,
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeteredPromptScope {
    FullBackup,
    SelectedExperiences { experience_ids: Vec<Uuid> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingMeteredPrompt {
    pub created_at_ms: i64,
    pub scope: MeteredPromptScope,
    pub pending_event_count: usize,
    pub approx_bytes: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedBackupMeta {
    pub last_full_backup_at_ms: Option<i64>,
    pub last_backup_path: Option<String>,
    #[serde(default)]
    retry_stream_upload: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupSyncStatus {
    pub cloud_configured: bool,
    pub is_metered_network: bool,
    pub metered_network_override: Option<bool>,
    pub metered_stream_policy: MeteredStreamPolicy,
    pub last_full_backup_at_ms: Option<i64>,
    pub next_auto_backup_at_ms: Option<i64>,
    pub last_backup_path: Option<String>,
    pub pending_metered_prompt: Option<PendingMeteredPrompt>,
    pub pending_experiences: Vec<PendingExperienceSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum StreamUploadOutcome {
    Failed {
        error: String,
    },
    Uploaded {
        pushed_count: usize,
        acked_count: usize,
        pulled_count: usize,
    },
    SkippedCloudNotConfigured,
    SkippedMeteredBlocked,
    AwaitingMeteredConfirmation {
        prompt: PendingMeteredPrompt,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FullBackupOutcome {
    pub backup_path: String,
    pub completed_at_ms: i64,
    pub pruned_old_backups: usize,
    pub stream_upload: StreamUploadOutcome,
}

/// Coordinates Priority real-time sync, per-experience manual Stream uploads,
/// 24h rolling local SQLite backups, and metered-network user confirmation.
#[derive(Clone)]
pub struct BackgroundCoordinator {
    paths: DataPaths,
    store: StoreHandle,
    config: Arc<RwLock<NodeConfig>>,
    http_override: Option<reqwest::Client>,
    pqc_auth: Arc<RwLock<Option<(Arc<RwLock<LocalVault>>, DeviceDelegation)>>>,
    priority_notify: Arc<Notify>,
    activity: Arc<Mutex<std::collections::BTreeMap<(Uuid, Uuid), EventEnvelope>>>,
    pending_prompt: Arc<Mutex<Option<PendingMeteredPrompt>>>,
}

impl BackgroundCoordinator {
    pub fn new(paths: DataPaths, store: StoreHandle, config: Arc<RwLock<NodeConfig>>) -> Self {
        Self {
            paths,
            store,
            config,
            http_override: None,
            pqc_auth: Arc::new(RwLock::new(None)),
            priority_notify: Arc::new(Notify::new()),
            activity: Arc::default(),
            pending_prompt: Arc::new(Mutex::new(None)),
        }
    }

    /// Attaches the node's local vault and active PQC `DeviceDelegation` so
    /// outbound cloud sync, lease, and R2 vault requests include signed PQC headers.
    pub fn set_pqc_auth(&self, vault: Arc<RwLock<LocalVault>>, delegation: DeviceDelegation) {
        if let Ok(mut guard) = self.pqc_auth.write() {
            *guard = Some((vault, delegation));
        }
    }

    /// Optional custom `reqwest::Client` (used by loopback integration tests with `no_proxy()`).
    pub fn with_http_client(mut self, client: reqwest::Client) -> Self {
        self.http_override = Some(client);
        self
    }

    /// Coalesce completed turns until the next scheduled Priority round.
    /// Recording activity never initiates a cloud request.
    pub(crate) fn record_activity(&self, event: EventEnvelope) {
        if self
            .config
            .read()
            .unwrap()
            .cloud
            .sync_url
            .as_deref()
            .is_none_or(|url| url.trim().is_empty())
        {
            return;
        }
        if let EventPayload::ExperienceUpdated { experience_id, .. } = event.payload {
            self.activity
                .lock()
                .unwrap()
                .insert((event.character_uuid, experience_id), event);
        }
    }

    async fn flush_activity(&self) -> Result<(), String> {
        let pending = std::mem::take(&mut *self.activity.lock().unwrap());
        if !pending.is_empty()
            && let Err(err) = self
                .store
                .append_local_batch(pending.values().cloned().collect())
                .await
        {
            let mut activity = self.activity.lock().unwrap();
            for (key, event) in pending {
                activity.entry(key).or_insert(event);
            }
            return Err(err.to_string());
        }
        Ok(())
    }

    pub fn notify_priority_change(&self) {
        self.priority_notify.notify_one();
    }

    pub fn cloud_client(&self) -> Option<CloudSyncClient> {
        let cfg = self.config.read().unwrap().clone();
        self.build_cloud_client(&cfg)
    }

    pub fn priority_notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.priority_notify)
    }

    pub fn is_full_backup_due(&self) -> bool {
        let meta = load_backup_meta(&self.backup_meta_path());
        match meta.last_full_backup_at_ms {
            None => true,
            Some(last) => now_ms().saturating_sub(last) >= BACKUP_INTERVAL_MS,
        }
    }

    pub async fn status(&self) -> Result<BackupSyncStatus, String> {
        let cfg = self.config.read().unwrap().clone();
        let meta = load_backup_meta(&self.backup_meta_path());
        let is_metered = detect_metered_network(cfg.cloud.metered_network_override);
        let pending_experiences = self
            .store
            .list_pending_experiences()
            .await
            .map_err(|e| format!("failed to list pending experiences: {e}"))?;
        let prompt = self.pending_prompt.lock().unwrap().clone();
        let next_auto = meta
            .last_full_backup_at_ms
            .map(|ts| ts.saturating_add(BACKUP_INTERVAL_MS));

        Ok(BackupSyncStatus {
            cloud_configured: cfg
                .cloud
                .sync_url
                .as_deref()
                .is_some_and(|u| !u.trim().is_empty()),
            is_metered_network: is_metered,
            metered_network_override: cfg.cloud.metered_network_override,
            metered_stream_policy: cfg.cloud.metered_stream_policy,
            last_full_backup_at_ms: meta.last_full_backup_at_ms,
            next_auto_backup_at_ms: next_auto,
            last_backup_path: meta.last_backup_path,
            pending_metered_prompt: prompt,
            pending_experiences,
        })
    }

    /// Runs one immediate Priority channel sync (Memory + Experience Index + Conflicts).
    pub async fn sync_priority_once(&self) -> Result<Option<(usize, usize, usize)>, String> {
        let Some(report) = self.priority_report().await? else {
            return Ok(None);
        };
        if !report.failures.is_empty() {
            return Err(report.failures.join("; "));
        }
        Ok(Some((report.acked_count, report.rejected_count, report.pulled_count)))
    }

    pub(crate) async fn priority_report(&self) -> Result<Option<SyncRoundReport>, String> {
        let cfg = self.config.read().unwrap().clone();
        let Some(client) = self.build_cloud_client(&cfg) else {
            return Ok(None);
        };
        self.flush_activity().await?;
        let char_uuids =
            sync_uuids_with_phone(&self.store, &self.local_character_uuids()).await;
        let report = client
            .sync_channel_for_characters(
                &self.store,
                &cfg.device_id,
                SyncChannel::Priority,
                200,
                &char_uuids,
            )
            .await?;
        Ok(Some(report))
    }

    /// Uploads local pending `stream` events for the selected `experience_ids` only.
    /// Intentionally does NOT reset the 24h full-backup timer.
    pub async fn upload_experiences(
        &self,
        experience_ids: Vec<Uuid>,
        force_on_metered: bool,
    ) -> Result<StreamUploadOutcome, String> {
        let cfg = self.config.read().unwrap().clone();
        let Some(client) = self.build_cloud_client(&cfg) else {
            return Ok(StreamUploadOutcome::SkippedCloudNotConfigured);
        };
        if experience_ids.is_empty() {
            return Ok(StreamUploadOutcome::Uploaded {
                pushed_count: 0,
                acked_count: 0,
                pulled_count: 0,
            });
        }

        if let Some(blocked_or_prompt) = self
            .check_metered_gate(
                &cfg,
                force_on_metered,
                MeteredPromptScope::SelectedExperiences {
                    experience_ids: experience_ids.clone(),
                },
            )
            .await?
        {
            return Ok(blocked_or_prompt);
        }

        const PAGE_SIZE: usize = 50;
        let mut total_pushed = 0usize;
        let mut total_acked = 0usize;
        let mut total_pulled = 0usize;
        let mut bootstrapped_priority = false;
        loop {
            let report = match client
                .sync_selected_experiences(&self.store, &cfg.device_id, &experience_ids, PAGE_SIZE)
                .await
            {
                Ok(r) => r,
                Err(e)
                    if !bootstrapped_priority
                        && e.contains("policy_head") =>
                {
                    bootstrapped_priority = true;
                    let char_uuids =
                        sync_uuids_with_phone(&self.store, &self.local_character_uuids()).await;
                    let _ = client
                        .sync_channel_for_characters(
                            &self.store,
                            &cfg.device_id,
                            SyncChannel::Priority,
                            200,
                            &char_uuids,
                        )
                        .await;
                    client
                        .sync_selected_experiences(
                            &self.store,
                            &cfg.device_id,
                            &experience_ids,
                            PAGE_SIZE,
                        )
                        .await?
                }
                Err(e) => return Err(e),
            };
            total_pushed += report.pushed_count;
            total_acked += report.acked_count;
            total_pulled += report.pulled_count;
            if report.pushed_count < PAGE_SIZE
                || (report.acked_count == 0 && report.rejected_count == 0)
            {
                break;
            }
        }

        Ok(StreamUploadOutcome::Uploaded {
            pushed_count: total_pushed,
            acked_count: total_acked,
            pulled_count: total_pulled,
        })
    }

    /// Performs a full local SQLite online backup snapshot (rolling retention),
    /// resets the 24h auto-backup timer on snapshot success, and optionally uploads
    /// all pending `stream` events to Cloudflare D1 subject to the metered policy.
    pub async fn run_full_backup(
        &self,
        local_only: bool,
        force_on_metered: bool,
    ) -> Result<FullBackupOutcome, String> {
        let cfg = self.config.read().unwrap().clone();
        let now = now_ms();

        fs::create_dir_all(&self.paths.backups_dir)
            .map_err(|e| format!("failed to create backups dir: {e}"))?;
        let dest_path = crate::storage::archive::create(
            self.paths.clone(),
            self.store.clone(),
            None,
        )
        .await?;

        let pruned = prune_old_backups(&self.paths.backups_dir, cfg.cloud.backup_retention_count);

        let meta = PersistedBackupMeta {
            last_full_backup_at_ms: Some(now),
            last_backup_path: Some(dest_path.display().to_string()),
            retry_stream_upload: !local_only
                || load_backup_meta(&self.backup_meta_path()).retry_stream_upload,
        };
        save_backup_meta(&self.backup_meta_path(), &meta)?;

        let stream_upload = if local_only {
            StreamUploadOutcome::Uploaded {
                pushed_count: 0,
                acked_count: 0,
                pulled_count: 0,
            }
        } else {
            self.finish_stream_upload(&cfg, force_on_metered, meta)
                .await
                .unwrap_or_else(|error| StreamUploadOutcome::Failed { error })
        };

        Ok(FullBackupOutcome {
            backup_path: dest_path.display().to_string(),
            completed_at_ms: now,
            pruned_old_backups: pruned,
            stream_upload,
        })
    }

    /// Handles the user's response to a pending metered-network upload prompt.
    /// When `remember == true`, persists the user's choice into `config.json`
    /// (`metered_stream_policy = allow | block`) so they are not prompted again.
    pub async fn respond_metered_prompt(
        &self,
        decision: MeteredDecision,
        remember: bool,
    ) -> Result<StreamUploadOutcome, String> {
        let prompt = self.pending_prompt.lock().unwrap().take();

        if remember {
            let new_policy = match decision {
                MeteredDecision::Allow => MeteredStreamPolicy::Allow,
                MeteredDecision::Skip => MeteredStreamPolicy::Block,
            };
            let mut guard = self.config.write().unwrap();
            guard.cloud.metered_stream_policy = new_policy;
            let cfg_path = self.paths.root().join("config.json");
            guard.save_atomic(&cfg_path)?;
        }

        if decision == MeteredDecision::Skip {
            return Ok(StreamUploadOutcome::SkippedMeteredBlocked);
        }

        let Some(prompt) = prompt else {
            return Ok(StreamUploadOutcome::Uploaded {
                pushed_count: 0,
                acked_count: 0,
                pulled_count: 0,
            });
        };

        match prompt.scope {
            MeteredPromptScope::FullBackup => {
                let cfg = self.config.read().unwrap().clone();
                self.upload_all_pending_streams(&cfg, true).await
            }
            MeteredPromptScope::SelectedExperiences { experience_ids } => {
                self.upload_experiences(experience_ids, true).await
            }
        }
    }

    /// Spawns the lightweight background loops:
    /// 1. Priority real-time sync (debounced on local change + 60s low-frequency fallback).
    /// 2. 24h auto-backup watchdog (checks every 15 minutes).
    pub fn spawn_background_loops(&self, mut shutdown: watch::Receiver<bool>) {
        // Loop 1: Priority real-time sync.
        let prio_coord = self.clone();
        let mut prio_shutdown = shutdown.clone();
        tokio::spawn(async move {
            let mut backoff_secs = 5u64;
            loop {
                tokio::select! {
                    _ = prio_shutdown.changed() => {
                        if *prio_shutdown.borrow() {
                            break;
                        }
                    }
                    _ = prio_coord.priority_notify.notified() => {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                }

                if *prio_shutdown.borrow() {
                    break;
                }

                match prio_coord.sync_priority_once().await {
                    Ok(_) => backoff_secs = 5,
                    Err(_) => {
                        tokio::select! {
                            _ = prio_shutdown.changed() => break,
                            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                        }
                        backoff_secs = (backoff_secs * 2).min(300);
                    }
                }
            }
        });

        // Loop 2: 24h auto-backup watchdog.
        let bk_coord = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(15 * 60)) => {}
                }

                if *shutdown.borrow() {
                    break;
                }

                let meta = load_backup_meta(&bk_coord.backup_meta_path());
                let due = match meta.last_full_backup_at_ms {
                    None => true,
                    Some(last) => now_ms().saturating_sub(last) >= BACKUP_INTERVAL_MS,
                };
                if due {
                    let _ = bk_coord.run_full_backup(false, false).await;
                } else {
                    let _ = bk_coord.retry_stream_upload().await;
                }
            }
        });
    }

    pub(crate) async fn retry_stream_upload(&self) -> Result<Option<StreamUploadOutcome>, String> {
        let meta = load_backup_meta(&self.backup_meta_path());
        if !meta.retry_stream_upload {
            return Ok(None);
        }
        let cfg = self.config.read().unwrap().clone();
        self.finish_stream_upload(&cfg, false, meta).await.map(Some)
    }

    async fn finish_stream_upload(
        &self,
        cfg: &NodeConfig,
        force: bool,
        mut meta: PersistedBackupMeta,
    ) -> Result<StreamUploadOutcome, String> {
        let outcome = self.upload_all_pending_streams(cfg, force).await?;
        let path = self.backup_meta_path();
        if load_backup_meta(&path).last_backup_path == meta.last_backup_path {
            meta.retry_stream_upload = false;
            save_backup_meta(&path, &meta)?;
        }
        Ok(outcome)
    }

    async fn upload_all_pending_streams(
        &self,
        cfg: &NodeConfig,
        force_on_metered: bool,
    ) -> Result<StreamUploadOutcome, String> {
        let Some(client) = self.build_cloud_client(cfg) else {
            return Ok(StreamUploadOutcome::SkippedCloudNotConfigured);
        };

        if let Some(blocked_or_prompt) = self
            .check_metered_gate(cfg, force_on_metered, MeteredPromptScope::FullBackup)
            .await?
        {
            return Ok(blocked_or_prompt);
        }

        let mut total_pushed = 0usize;
        let mut total_acked = 0usize;
        let mut total_pulled = 0usize;
        loop {
            let report = client
                .sync_channel(&self.store, &cfg.device_id, SyncChannel::Stream, 200)
                .await?;
            total_pushed += report.pushed_count;
            total_acked += report.acked_count;
            total_pulled += report.pulled_count;
            if report.pushed_count < 200 || (report.acked_count == 0 && report.rejected_count == 0) {
                break;
            }
        }

        Ok(StreamUploadOutcome::Uploaded {
            pushed_count: total_pushed,
            acked_count: total_acked,
            pulled_count: total_pulled,
        })
    }

    async fn check_metered_gate(
        &self,
        cfg: &NodeConfig,
        force_on_metered: bool,
        scope: MeteredPromptScope,
    ) -> Result<Option<StreamUploadOutcome>, String> {
        if force_on_metered || !detect_metered_network(cfg.cloud.metered_network_override) {
            return Ok(None);
        }

        match cfg.cloud.metered_stream_policy {
            MeteredStreamPolicy::Allow => Ok(None),
            MeteredStreamPolicy::Block => Ok(Some(StreamUploadOutcome::SkippedMeteredBlocked)),
            MeteredStreamPolicy::Ask => {
                let summaries = self
                    .store
                    .list_pending_experiences()
                    .await
                    .map_err(|e| format!("failed to summarize pending streams: {e}"))?;

                let (count, bytes) = match &scope {
                    MeteredPromptScope::FullBackup => summaries
                        .iter()
                        .fold((0usize, 0usize), |(c, b), s| (c + s.pending_count, b + s.approx_bytes)),
                    MeteredPromptScope::SelectedExperiences { experience_ids } => {
                        let set: std::collections::HashSet<Uuid> =
                            experience_ids.iter().copied().collect();
                        summaries
                            .iter()
                            .filter(|s| set.contains(&s.experience_id))
                            .fold((0usize, 0usize), |(c, b), s| {
                                (c + s.pending_count, b + s.approx_bytes)
                            })
                    }
                };

                // Nothing pending to upload -> don't bother prompting the user.
                if count == 0 {
                    return Ok(None);
                }

                let prompt = PendingMeteredPrompt {
                    created_at_ms: now_ms(),
                    scope,
                    pending_event_count: count,
                    approx_bytes: bytes,
                };
                *self.pending_prompt.lock().unwrap() = Some(prompt.clone());
                Ok(Some(StreamUploadOutcome::AwaitingMeteredConfirmation {
                    prompt,
                }))
            }
        }
    }

    fn build_cloud_client(&self, cfg: &NodeConfig) -> Option<CloudSyncClient> {
        let url = cfg.cloud.sync_url.as_deref()?.trim();
        if url.is_empty() {
            return None;
        }
        let token = cfg.cloud.sync_token.clone();
        let mut client = match &self.http_override {
            Some(http) => CloudSyncClient::with_http_client(http.clone(), url, token),
            None => CloudSyncClient::new(url, token),
        };
        if let Ok(guard) = self.pqc_auth.read()
            && let Some((vault, delegation)) = guard.as_ref()
        {
            client = client.with_pqc_auth(Arc::clone(vault), delegation.clone());
        }
        Some(client)
    }

    fn backup_meta_path(&self) -> PathBuf {
        self.paths.root().join("backup_state.json")
    }

    fn local_character_uuids(&self) -> Vec<Uuid> {
        let mut out = Vec::new();
        let Ok(entries) = fs::read_dir(self.paths.root().join("characters")) else {
            return out;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&path)
                && let Ok(ch) = serde_json::from_str::<super::character::CharacterConfig>(&raw)
            {
                out.push(ch.resolved_uuid());
            }
        }
        out
    }
}

/// Extends the character sync set with the owner phone stream and every
/// phone-tracked channel stream, but only when their DEK is available locally.
pub async fn sync_uuids_with_phone(store: &StoreHandle, base: &[Uuid]) -> Vec<Uuid> {
    let mut out: Vec<Uuid> = base.to_vec();
    let mut owner_uid: Option<String> = None;
    let mut owner_phone_has_dek = false;
    if let Ok(vault) = store.vault().await
        && let Ok(guard) = vault.read()
    {
        owner_uid = guard.user_signing_key().map(|key| key.user_id());
        if let Some(owner) = &owner_uid {
            owner_phone_has_dek = guard.active_dek(owner_phone_uuid(owner)).is_ok();
        }
    }
    if owner_uid.is_none() {
        for &character_uuid in base {
            if let Ok(core) = store.load_core_state(character_uuid).await
                && !core.policy.owner_user_id.is_empty()
            {
                owner_uid = Some(core.policy.owner_user_id);
                break;
            }
        }
        if let Some(owner) = &owner_uid
            && let Ok(vault) = store.vault().await
            && let Ok(guard) = vault.read()
        {
            owner_phone_has_dek = guard.active_dek(owner_phone_uuid(owner)).is_ok();
        }
    }
    let mut streams = base.to_vec();
    if let Some(owner) = &owner_uid {
        let owner_phone = owner_phone_uuid(owner);
        if owner_phone_has_dek {
            out.push(owner_phone);
            streams.push(owner_phone);
        }
    }
    if let Ok(channels) = store.active_phone_channel_uuids(&streams).await {
        out.extend(channels);
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Detects whether the current host network is metered (e.g. cellular hotspot).
/// Honors `manual_override` when set; otherwise queries lightweight OS signals
/// and falls back to `false` on VPS/Linux or when undetermined.
pub fn detect_metered_network(manual_override: Option<bool>) -> bool {
    if let Some(v) = manual_override {
        return v;
    }

    #[cfg(target_os = "macos")]
    {
        // Check macOS `scutil --nwi` for active cellular/expensive hotspot flags.
        if let Ok(out) = std::process::Command::new("scutil").arg("--nwi").output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            if text.contains("expensive") || text.contains("pdp_ip") {
                return true;
            }
        }
        false
    }

    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn load_backup_meta(path: &Path) -> PersistedBackupMeta {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn save_backup_meta(path: &Path, meta: &PersistedBackupMeta) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("create backup meta dir: {e}"))?;
    }
    let body = serde_json::to_string_pretty(meta)
        .map_err(|e| format!("serialize backup meta: {e}"))?;
    let tmp = path.with_file_name(format!(".backup_state.tmp-{}", Uuid::now_v7()));
    let mut f = File::create(&tmp).map_err(|e| format!("create tmp backup meta: {e}"))?;
    f.write_all(body.as_bytes())
        .map_err(|e| format!("write tmp backup meta: {e}"))?;
    f.sync_all().map_err(|e| format!("fsync tmp backup meta: {e}"))?;
    drop(f);
    fs::rename(&tmp, path).map_err(|e| format!("rename tmp backup meta: {e}"))?;
    Ok(())
}

fn prune_old_backups(backups_dir: &Path, keep: usize) -> usize {
    let keep = keep.max(1);
    let Ok(entries) = fs::read_dir(backups_dir) else {
        return 0;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("animus-") && n.ends_with(".auto"))
        })
        .collect();
    if files.len() <= keep {
        return 0;
    }
    // Filenames contain `animus-<unix_ms>-<uuidv7>.auto`, so lexical sort == chronological order.
    files.sort();
    let to_remove = files.len() - keep;
    let mut removed = 0usize;
    for path in files.into_iter().take(to_remove) {
        if fs::remove_file(path).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::SqliteStore;

    #[tokio::test]
    async fn turns_coalesce_into_one_directory_update_before_sync() {
        let dir = std::env::temp_dir().join(format!("activity-{}", Uuid::now_v7()));
        let paths = DataPaths::from_root(&dir);
        paths.ensure_dirs().unwrap();
        let mut cfg = NodeConfig::load_or_create(&dir.join("config.json"), dir.clone()).unwrap();
        cfg.cloud.sync_url = Some("invalid-url".into());
        let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
        let cid = Uuid::now_v7();
        store
            .vault()
            .await
            .unwrap()
            .write()
            .unwrap()
            .ensure_character_dek(cid)
            .unwrap();
        let coordinator =
            BackgroundCoordinator::new(paths, store.clone(), Arc::new(RwLock::new(cfg)));
        let exp = Uuid::now_v7();
        let latest = Uuid::now_v7();
        for tip in [Uuid::now_v7(), latest] {
            coordinator.record_activity(
                EventEnvelope::new(
                    Uuid::now_v7(),
                    cid,
                    100,
                    "mac",
                    EventPayload::ExperienceUpdated {
                        experience_id: exp,
                        stream_tip: Some(tip),
                        source_endpoint: None,
                        title: None,
                        summary: None,
                        status: None,
                        participants: None,
                        tags: None,
                    },
                )
                .unwrap(),
            );
        }
        assert!(store.load_events(cid).await.unwrap().is_empty());
        coordinator.flush_activity().await.unwrap();
        coordinator.flush_activity().await.unwrap();
        let events = store.load_events(cid).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(
            crate::core::CoreState::fold(cid, &events).experiences[&exp].stream_tip,
            Some(latest)
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn failed_stream_upload_retries_after_restart_without_repeating_backup() {
        let dir = std::env::temp_dir().join(format!("backup-retry-{}", Uuid::now_v7()));
        let paths = DataPaths::from_root(&dir);
        paths.ensure_dirs().unwrap();
        let mut cfg = NodeConfig::load_or_create(&dir.join("config.json"), dir.clone()).unwrap();
        cfg.cloud.sync_url = Some("invalid-url".into());
        cfg.cloud.metered_network_override = Some(false);
        let cfg = Arc::new(RwLock::new(cfg));
        let store = StoreHandle::spawn(SqliteStore::open_in_data_dir(&paths).unwrap());
        let first = BackgroundCoordinator::new(paths.clone(), store.clone(), cfg.clone());
        let result = first.run_full_backup(false, false).await.unwrap();
        assert!(matches!(
            result.stream_upload,
            StreamUploadOutcome::Failed { .. }
        ));
        assert!(Path::new(&result.backup_path).is_file());
        let restarted = BackgroundCoordinator::new(paths, store, cfg.clone());
        assert!(!restarted.is_full_backup_due());
        assert!(restarted.retry_stream_upload().await.is_err());
        assert_eq!(
            restarted.status().await.unwrap().last_full_backup_at_ms,
            Some(result.completed_at_ms)
        );
        cfg.write().unwrap().cloud.sync_url = None;
        assert!(matches!(
            restarted.retry_stream_upload().await.unwrap(),
            Some(StreamUploadOutcome::SkippedCloudNotConfigured)
        ));
        assert!(restarted.retry_stream_upload().await.unwrap().is_none());
        let _ = fs::remove_dir_all(dir);
    }
}
