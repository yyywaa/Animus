use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use animus_crypto::{CharacterAuthClaim, DeviceTrustTier, HybridSignature};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, broadcast, mpsc, watch};
use uuid::Uuid;

use crate::core::{
    CharacterPolicy, CompactTrigger, CoreState, EventEnvelope, EventPayload, ExperienceCategory,
    ExperienceKind, GroupAccessRole, InputOrigin, MemorySlot, MemoryUpdateSource, ModelOutputItem,
    SyncChannel, WakeTriggerKind,
};
use crate::network::p2p::{
    AuthResult, CallerIdentity, ClientRpcHandler, P2pNode, PeerScope, TerritoryPolicyStore,
    TrustedUserStore, participants_update_signing_bytes, policy_update_signing_bytes,
};
use crate::runtime::{
    BashCommandGuard, GuardDecision, LlmBashGuard, RiskMatch,
    BackgroundCoordinator, BoxFuture, CharacterConfig, CharacterRuntime, ConflictFixEngine,
    DreamOutcome, DreamRunConfig, DreamStopReason, DreamingEngine, JsSandbox,
    LocalCharacterResolver, LlmProvider, NodeConfig, OAuthManager, PendingInput,
    PendingMeteredPrompt, PhoneEventCallback, PhoneRouter, PhoneRouterConfig, PhoneRuntimeNotice,
    PhoneUiEvent, PhoneWakeDispatcher, PluginManager, PluginRecord, PluginRegistry, ResponsesClient,
    RuntimeStreamEvent, SecurityGuardrails, StreamUploadOutcome, TaskCompletionNotice, TurnControl,
    WakeLeaseAcquirer, execute_readonly_poll_command, register_memory_tools_for_uuid,
    register_phone_tools_for_uuid_with_display_names, register_plugin_reload_tool,
    register_skill_tools_for_uuid,
    register_wake_tools_for_uuid_with_scope_checker,
};
use crate::storage::{DataPaths, StoreHandle};

#[derive(Debug, Default, Clone)]
struct WakeEphemeralState {
    last_checked_ms: i64,
    last_fired_ms: i64,
    last_matched: bool,
    last_slot: Option<i64>,
}

fn due_interval_slot(anchor_ms: i64, period_ms: i64, started_ms: i64, now_ms: i64) -> Option<i64> {
    let elapsed = now_ms.saturating_sub(anchor_ms);
    if period_ms <= 0 || elapsed < period_ms {
        return None;
    }
    // A restart clears last_slot. Only handle ticks reached during this run.
    let tick_ms = now_ms - elapsed % period_ms;
    (tick_ms >= started_ms).then_some(elapsed / period_ms)
}

/// Server-pushed proactive events streamed to connected clients via
/// `GET /api/v1/events/stream`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerPushEvent {
    BackgroundTaskFinished {
        character_id: Option<String>,
        task_id: String,
        command: String,
        exit_code: Option<i32>,
        killed: bool,
    },
    CharacterStream {
        character_id: String,
        event: RuntimeStreamEvent,
    },
    /// Live stream events produced by a running Dream experience. Kept separate
    /// from `CharacterStream` so concurrent daytime chat and Dreaming never
    /// hijack or interleave each other's UI state.
    DreamStream {
        character_id: String,
        event: RuntimeStreamEvent,
    },
    MeteredPromptPending {
        prompt: PendingMeteredPrompt,
    },
    /// Broadcast whenever characters, memory layers, or streams change outside
    /// the desktop's own active HTTP request (e.g. mobile P2P peer, cloud sync,
    /// background wake/dreaming) so open desktop views refresh immediately.
    StateChanged {
        #[serde(skip_serializing_if = "Option::is_none")]
        character_id: Option<String>,
    },
    /// Broadcast when a character starts or finishes Dreaming on this node so
    /// desktop views can lock the trigger button and display live status.
    DreamingStateChanged {
        character_id: String,
        running: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        dream_experience_id: Option<Uuid>,
    },
}

/// Shared application state for the local HTTP/SSE API server.
#[derive(Clone)]
pub struct ApiState {
    pub paths: DataPaths,
    pub store: StoreHandle,
    pub plugins: PluginRegistry,
    pub plugin_manager: PluginManager,
    /// Last confirmed, sanitized plugin views keyed by owner and device. Used
    /// only to show the last known state of an offline device.
    pub(super) plugin_snapshots: Arc<Mutex<BTreeMap<String, Vec<PluginRecord>>>>,
    pub plugin_webhooks: Arc<super::plugin_webhooks::PluginWebhookStore>,
    pub oauth: OAuthManager,
    pub config: Arc<RwLock<NodeConfig>>,
    pub budget_gate: Arc<AsyncMutex<()>>,
    pub(super) character_creation: Arc<AsyncMutex<()>>,
    pub(crate) phone_approval_lock: Arc<AsyncMutex<()>>,
    pub vault_lock: Arc<AsyncMutex<()>>,
    pub health: crate::runtime::health::Monitor,
    pub shell_observer: crate::runtime::tools::tasks::ShellObserver,
    pub users: TrustedUserStore,
    pub territory: TerritoryPolicyStore,
    pub p2p: Option<P2pNode>,
    pub phone_router: PhoneRouter,
    pub phone_character_resolver: LocalCharacterResolver,
    pub task_manager: Option<crate::runtime::BackgroundTaskManager>,
    pub(crate) active_jobs: Arc<Mutex<HashSet<String>>>,
    pub(crate) active_dreams: Arc<Mutex<HashSet<Uuid>>>,
    pub coordinator: BackgroundCoordinator,
    fix_lock: Arc<AsyncMutex<()>>,
    /// Per-character cached live runtimes so append-only `LocalContext` (Prefix Cache)
    /// stays warm across turns and same-character messages/wakeups serialize cleanly.
    runtimes: Arc<Mutex<HashMap<String, Arc<AsyncMutex<CharacterRuntime>>>>>,
    /// Per-character lock-free control handles for mid-turn input queuing and cancellation.
    turn_controls: Arc<Mutex<HashMap<String, TurnControl>>>,
    /// Characters marked for reload on next serialized acquisition (never drops the mutex).
    stale_runtimes: Arc<Mutex<HashSet<String>>>,
    events_tx: broadcast::Sender<ServerPushEvent>,
    /// Optional custom provider (used by tests or custom backends).
    pub llm_override: Option<Arc<dyn LlmProvider>>,
    #[cfg(test)]
    pub(crate) test_upstream: Option<axum::Router>,
    /// Optional Bearer token required for local HTTP API requests (except `/health`).
    api_token: Option<String>,
    personal_node: bool,
    /// Ephemeral per-rule wake scheduler & cooldown state (in-memory only).
    wake_state: Arc<Mutex<HashMap<Uuid, WakeEphemeralState>>>,
    /// Startup timestamp for deciding which timer ticks were missed.
    started_at_ms: i64,
}

pub struct ConfigAwareBashGuard {
    pub state: ApiState,
    pub inner: LlmBashGuard,
}
impl BashCommandGuard for ConfigAwareBashGuard {
    fn review<'a>(
        &'a self,
        command: &'a str,
        cwd: &'a std::path::Path,
        risks: &'a [RiskMatch],
        character_id: Option<&'a str>,
    ) -> BoxFuture<'a, GuardDecision> {
        if !self.state.config_snapshot().bash.guard_enabled {
            return Box::pin(async {
                GuardDecision::Approved {
                    reason: "bash guard disabled by config".to_string(),
                }
            });
        }
        Box::pin(async move {
            let ledger = character_id
                .and_then(|id| self.state.load_character(id).ok().map(|cfg| cfg.resolved_uuid())
                    .or_else(|| Uuid::parse_str(id).ok()))
                .map(|uuid| uuid.to_string());
            self.inner.review(command, cwd, risks, ledger.as_deref()).await
        })
    }
}

/// Unified Dreaming entrypoint result for scheduler, HTTP, and P2P callers.
pub(crate) enum DreamEntryError {
    LeaseBusy,
    Cancelled,
    Conflict(String),
    Internal(String),
}

struct CloudWakeLeaseAcquirer {
    coordinator: BackgroundCoordinator,
    config: Arc<RwLock<NodeConfig>>,
}

impl WakeLeaseAcquirer for CloudWakeLeaseAcquirer {
    fn try_acquire<'a>(
        &'a self,
        character_uuid: Uuid,
        lease_key: &'a str,
        ttl_secs: u64,
    ) -> BoxFuture<'a, Result<bool, String>> {
        let coordinator = self.coordinator.clone();
        let config = self.config.clone();
        let lease_key = lease_key.to_string();
        Box::pin(async move {
            let Some(client) = coordinator.cloud_client() else {
                return Ok(true);
            };
            let device_id = config.read().unwrap().device_id.clone();
            let ttl = Duration::from_secs(ttl_secs.max(1));
            let renew = Duration::from_secs((ttl_secs / 3).max(1));
            match client
                .acquire_lease_with_watchdog(character_uuid, lease_key, device_id, ttl, renew)
                .await
            {
                Ok(Some(_guard)) => Ok(true),
                Ok(None) => Ok(false),
                Err(err) => {
                    // Cloud coordination is unavailable (offline or an
                    // unwhitelisted subordinate node): allow the local wake
                    // rather than silently dropping phone messages.
                    eprintln!("phone wake lease unavailable: {err}");
                    Ok(true)
                }
            }
        })
    }
}

struct ChannelPhoneDispatcher {
    tx: mpsc::UnboundedSender<(String, String)>,
}

impl PhoneWakeDispatcher for ChannelPhoneDispatcher {
    fn dispatch_push<'a>(
        &'a self,
        character_id: &'a str,
        push_prompt: String,
    ) -> BoxFuture<'a, Result<(), String>> {
        let tx = self.tx.clone();
        let character_id = character_id.to_string();
        Box::pin(async move {
            tx.send((character_id, push_prompt))
                .map_err(|_| "phone dispatch worker unavailable".to_string())
        })
    }
}

fn local_character_resolver(paths: DataPaths) -> LocalCharacterResolver {
    Arc::new(move |character_id: &str| {
        let dir = paths.root().join("characters");
        let entries = fs::read_dir(dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let Ok(config) = CharacterConfig::load_from_file(&path) else {
                continue;
            };
            if config.character_id == character_id
                || config.resolved_uuid().to_string() == character_id
            {
                return Some(config.resolved_uuid());
            }
        }
        None
    })
}

/// Sets the shared cancellation flag whenever the outer caller future is dropped.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn has_undigested_dream_scope_work(state: &CoreState, events: &[EventEnvelope]) -> bool {
    let digested = state.all_digested_event_ids();
    events.iter().any(|event| {
        event.payload.sync_channel() == SyncChannel::Stream
            && !digested.contains(&event.event_id)
            && !state.revoked_event_ids.contains(&event.event_id)
            && event.payload.experience_id().is_none_or(|experience_id| {
                state
                    .experiences
                    .get(&experience_id)
                    .is_none_or(|experience| experience.category != ExperienceCategory::Dream)
            })
    })
}

impl ApiState {
    pub fn new(
        paths: DataPaths,
        store: StoreHandle,
        plugins: PluginRegistry,
        config: NodeConfig,
    ) -> Self {
        Self::with_runtime_profile(paths, store, plugins, config, true)
    }

    #[cfg(unix)]
    pub(crate) fn shared_user(paths: DataPaths, store: StoreHandle, config: NodeConfig) -> Self {
        Self::with_runtime_profile(paths, store, PluginRegistry::new(), config, false)
    }

    fn with_runtime_profile(
        paths: DataPaths,
        store: StoreHandle,
        plugins: PluginRegistry,
        config: NodeConfig,
        personal_node: bool,
    ) -> Self {
        let users = TrustedUserStore::load_or_empty(paths.root().join("users.json"))
            .expect("load or initialize users.json");
        let territory =
            TerritoryPolicyStore::load_or_empty(paths.root().join("territory_policy.json"))
                .expect("load or initialize territory_policy.json");
        let guardrails = SecurityGuardrails::default_for_data_dir(
            Some(paths.root()),
            &config.bash.extra_denied_paths,
            None,
            config.bash.sandbox_enabled,
        );
        let oauth = OAuthManager::new(paths.root());
        let plugin_webhooks = Arc::new(super::plugin_webhooks::PluginWebhookStore::new(paths.root()));
        let plugin_manager =
            PluginManager::with_oauth(paths.root(), plugins.clone(), guardrails, oauth.clone());
        if personal_node {
            let _ = register_plugin_reload_tool(&plugins, plugin_manager.clone());
        }
        let config = Arc::new(RwLock::new(config));
        let coordinator = BackgroundCoordinator::new(paths.clone(), store.clone(), Arc::clone(&config));
        let phone_character_resolver = local_character_resolver(paths.clone());
        let (phone_dispatch_tx, phone_dispatch_rx) = mpsc::unbounded_channel::<(String, String)>();
        let phone_router = PhoneRouter::new(
            store.clone(),
            phone_character_resolver.clone(),
            Arc::new(CloudWakeLeaseAcquirer {
                coordinator: coordinator.clone(),
                config: Arc::clone(&config),
            }),
            Arc::new(ChannelPhoneDispatcher {
                tx: phone_dispatch_tx,
            }),
            PhoneRouterConfig::default(),
        );
        let (events_tx, _) = broadcast::channel(256);
        let started_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let state = Self {
            paths,
            store,
            plugins,
            plugin_manager,
            plugin_webhooks,
            oauth,
            plugin_snapshots: Arc::default(),
            budget_gate: Arc::default(),
            character_creation: Arc::default(),
            phone_approval_lock: Arc::default(),
            vault_lock: Arc::default(),
            health: Default::default(),
            shell_observer: Default::default(),
            config,
            users,
            territory,
            p2p: None,
            phone_router,
            phone_character_resolver,
            task_manager: None,
            active_jobs: Arc::default(),
            active_dreams: Arc::default(),
            coordinator,
            fix_lock: Arc::default(),
            runtimes: Arc::new(Mutex::new(HashMap::new())),
            turn_controls: Arc::new(Mutex::new(HashMap::new())),
            stale_runtimes: Arc::new(Mutex::new(HashSet::new())),
            events_tx,
            llm_override: None,
            #[cfg(test)]
            test_upstream: None,
            api_token: None,
            personal_node,
            wake_state: Arc::new(Mutex::new(HashMap::new())),
            started_at_ms,
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let worker_state = state.clone();
            handle.spawn(async move {
                let mut rx = phone_dispatch_rx;
                while let Some((character_id, prompt)) = rx.recv().await {
                    let dispatch_state = worker_state.clone();
                    tokio::spawn(async move {
                        let _ = dispatch_state
                            .dispatch_owner_push(&character_id, prompt)
                            .await;
                    });
                }
            });
            let router = state.phone_router.clone();
            let store_rx = state.store.subscribe_store_events();
            handle.spawn(async move {
                router.listen_store_events(store_rx).await;
            });
        }
        state
    }

    pub async fn list_inbox(&self) -> Result<Vec<crate::storage::sqlite::InboxItem>, String> {
        let mut rows = self.store.inbox().await.map_err(|e| e.to_string())?;
        let slug_map: HashMap<String, String> = self
            .list_characters()
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.resolved_uuid().to_string(), c.character_id))
            .collect();
        for row in &mut rows {
            if let Some(slug) = slug_map.get(&row.character_uuid) {
                row.character = slug.clone();
            }
        }
        Ok(rows)
    }

    pub async fn list_inbox_for_caller(
        &self,
        caller: &CallerIdentity,
    ) -> Result<Vec<crate::storage::sqlite::InboxItem>, String> {
        let mut allowed_uuids = HashSet::new();
        for ch in self.list_characters()? {
            let uuid = ch.resolved_uuid();
            let core = self.store.load_core_state(uuid).await.map_err(|e| e.to_string())?;
            if !core.policy.is_owner(&caller.user_id) {
                continue;
            }
            let owner_uid = (!core.policy.owner_user_id.is_empty())
                .then_some(core.policy.owner_user_id.as_str());
            if self.territory.check_character_scope(
                &caller.user_id,
                &caller.device_id,
                uuid,
                owner_uid,
                PeerScope::ClientInbox,
            ) == AuthResult::Allowed
            {
                allowed_uuids.insert(uuid.to_string());
            }
        }
        let rows = self.list_inbox().await?;
        Ok(rows
            .into_iter()
            .filter(|row| allowed_uuids.contains(&row.character_uuid))
            .collect())
    }

    pub async fn mark_read(&self, id: Uuid) -> Result<bool, String> {
        self.mark_read_inner(id, None).await
    }

    async fn mark_read_inner(
        &self,
        id: Uuid,
        caller: Option<&CallerIdentity>,
    ) -> Result<bool, String> {
        let rows = match caller {
            Some(c) => self.list_inbox_for_caller(c).await?,
            None => self.list_inbox().await?,
        };
        let Some(row) = rows.into_iter().find(|row| row.id == id.to_string()) else {
            return Ok(false);
        };
        if !row.read {
            let char_uuid = Uuid::parse_str(&row.character_uuid)
                .map_err(|e| format!("invalid character_uuid: {e}"))?;
            if let Ok(vault) = self.store.vault().await {
                vault
                    .write()
                    .unwrap()
                    .ensure_character_dek(char_uuid)
                    .map_err(|e| e.to_string())?;
            }
            let receipt = EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
                self.config_snapshot().device_id,
                EventPayload::InboxReceipt {
                    message_id: id,
                    read: true,
                },
            )
            .map_err(|e| e.to_string())?;
            self.store
                .append_local(receipt)
                .await
                .map_err(|e| e.to_string())?;
            self.coordinator.notify_priority_change();
            self.publish_event(ServerPushEvent::StateChanged {
                character_id: Some(row.character),
            });
        }
        Ok(true)
    }

    pub fn with_api_token(mut self, token: impl Into<String>) -> Self {
        let token = token.into();
        if !token.trim().is_empty() {
            self.api_token = Some(token);
        }
        self
    }

    pub fn api_token(&self) -> Option<&str> {
        self.api_token.as_deref()
    }

    pub fn with_cloud_http_client(mut self, client: reqwest::Client) -> Self {
        self.coordinator = self.coordinator.with_http_client(client);
        self
    }

    pub fn with_p2p(mut self, p2p: P2pNode) -> Self {
        self.users = p2p.users().clone();
        self.territory = p2p.territory().clone();
        self.p2p = Some(p2p.clone());
        p2p.set_client_handler(Arc::new(self.clone()));
        self
    }

    pub fn with_llm_override(mut self, llm: Arc<dyn LlmProvider>) -> Self {
        self.llm_override = Some(llm);
        self
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<ServerPushEvent> {
        self.events_tx.subscribe()
    }

    pub fn publish_event(&self, event: ServerPushEvent) {
        let _ = self.events_tx.send(event);
    }

    pub fn turn_control(&self, character_id: &str) -> TurnControl {
        self.turn_controls
            .lock()
            .unwrap()
            .entry(character_id.to_string())
            .or_default()
            .clone()
    }

    pub fn is_character_busy(&self, character_id: &str) -> bool {
        self.turn_controls
            .lock()
            .unwrap()
            .get(character_id)
            .is_some_and(TurnControl::is_active)
    }

    pub fn stop_character_turn(&self, character_id: &str) -> bool {
        self.turn_controls
            .lock()
            .unwrap()
            .get(character_id)
            .is_some_and(TurnControl::cancel)
    }

    pub fn try_enqueue_mid_turn_input(&self, character_id: &str, input: PendingInput) -> bool {
        self.turn_control(character_id).try_enqueue_if_active(input)
    }

    /// Returns the cached live `CharacterRuntime` for `character_id`, loading it
    /// once on first access. Different characters run concurrently; same-character
    /// turns and background wakeups serialize via the per-character `AsyncMutex`.
    /// If the character was marked stale via `evict_runtime`, reloads in place
    /// while holding the unique mutex so two instances can never run concurrently.
    pub async fn get_or_load_runtime(
        &self,
        character_id: &str,
    ) -> Result<Arc<AsyncMutex<CharacterRuntime>>, String> {
        let existing = self.runtimes.lock().unwrap().get(character_id).cloned();
        if let Some(rt_arc) = existing {
            let needs_reload = self
                .stale_runtimes
                .lock()
                .unwrap()
                .contains(character_id);
            if needs_reload {
                let mut guard = rt_arc.lock().await;
                if self.stale_runtimes.lock().unwrap().remove(character_id) {
                    match self.open_character_runtime(character_id).await {
                        Ok(loaded) => *guard = loaded,
                        Err(err) => {
                            self.evict_runtime(character_id);
                            return Err(err);
                        }
                    }
                }
            }
            return Ok(rt_arc);
        }

        let loaded = self.open_character_runtime(character_id).await?;
        let mut guard = self.runtimes.lock().unwrap();
        let entry = guard
            .entry(character_id.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(loaded)));
        Ok(Arc::clone(entry))
    }

    /// Marks a single character's cached runtime stale so the next turn reloads
    /// it in-place under the existing per-character mutex without breaking
    /// serialization for any in-flight turn.
    pub fn evict_runtime(&self, character_id: &str) {
        if self.runtimes.lock().unwrap().contains_key(character_id) {
            self.stale_runtimes
                .lock()
                .unwrap()
                .insert(character_id.to_string());
        }
    }

    /// Marks all cached runtimes stale (e.g. after hot-reloading global config).
    pub fn evict_all_runtimes(&self) {
        let keys: Vec<String> = self.runtimes.lock().unwrap().keys().cloned().collect();
        let mut stale = self.stale_runtimes.lock().unwrap();
        stale.extend(keys);
    }

    /// Appends a lightweight `RuntimeNotice` to the append-only tail of warm
    /// `CharacterRuntime` instances (filtered to `target_character` when set)
    /// so hot-plugging plugins never invalidates their existing Prefix Cache.
    pub async fn notify_cached_runtimes_plugin_change(
        &self,
        notice: &str,
        target_character: Option<&str>,
    ) {
        let runtimes: Vec<Arc<AsyncMutex<CharacterRuntime>>> = {
            let guard = self.runtimes.lock().unwrap();
            match target_character {
                Some(cid) => guard.get(cid).cloned().into_iter().collect(),
                None => guard.values().cloned().collect(),
            }
        };
        for rt_arc in runtimes {
            let mut rt = rt_arc.lock().await;
            let _ = rt.notify_plugin_change(notice).await;
        }
    }

    /// Spawns a background loop that receives completed `bash` task notices,
    /// publishes a server push event, and wakes the owning character's cached runtime.
    pub fn spawn_task_completion_worker(
        &self,
        mut rx: mpsc::Receiver<TaskCompletionNotice>,
    ) -> tokio::task::JoinHandle<()> {
        let state = self.clone();
        tokio::spawn(async move {
            while let Some(notice) = rx.recv().await {
                state.publish_event(ServerPushEvent::BackgroundTaskFinished {
                    character_id: notice.character_id.clone(),
                    task_id: notice.task_id.clone(),
                    command: notice.command.clone(),
                    exit_code: notice.exit_code,
                    killed: notice.killed,
                });

                let Some(cid) = notice.character_id.clone() else {
                    continue;
                };
                let task_state = state.clone();
                tokio::spawn(async move {
                    let Ok(rt_arc) = task_state.get_or_load_runtime(&cid).await else {
                        return;
                    };

                    let (stream_tx, mut stream_rx) = mpsc::channel::<RuntimeStreamEvent>(64);
                    let forward_state = task_state.clone();
                    let forward_cid = cid.clone();
                    let forward_task = tokio::spawn(async move {
                        while let Some(ev) = stream_rx.recv().await {
                            forward_state.publish_event(ServerPushEvent::CharacterStream {
                                character_id: forward_cid.clone(),
                                event: ev,
                            });
                        }
                    });

                    let mut rt = rt_arc.lock().await;
                    if let Err(err) = rt
                        .handle_task_completion_stream(&notice, true, stream_tx.clone())
                        .await
                    {
                        let _ = stream_tx
                            .send(RuntimeStreamEvent::Error { message: err })
                            .await;
                    }
                    drop(rt);
                    drop(stream_tx);
                    let _ = forward_task.await;
                });
            }
        })
    }

    /// Runs one Priority sync round and automatically resolves any open memory
    /// conflicts via isolated `ConflictFixEngine`, evicting affected cached runtimes
    /// and pushing the atomic resolution back to the cloud ledger.
    pub async fn sync_priority_and_fix_once(&self) -> Result<usize, String> {
        Ok(self.sync_and_refresh().await?.map_or(0, |(_, resolved)| resolved))
    }

    pub(super) async fn sync_and_refresh(
        &self,
    ) -> Result<Option<(crate::storage::SyncRoundReport, usize)>, String> {
        if self.coordinator.cloud_client().is_some()
            && let Err(err) = self.renew_expiring_auth_claims().await
        {
            eprintln!("warning: automatic auth claim renewal failed: {err}");
        }
        let Some(report) = self.coordinator.priority_report().await? else {
            return Ok(None);
        };
        // Successful characters already committed, even when a sibling was refused.
        let resolved = if report.rejected_count > 0 || report.pulled_count > 0 {
            self.run_post_sync_fix_and_refresh(report.pulled_count).await?
        } else {
            0
        };
        if !report.failures.is_empty() {
            return Err(report.failures.join("; "));
        }
        Ok(Some((report, resolved)))
    }

    /// Renews any owner-controlled character's `CharacterAuthClaim` when it has
    /// expired or is within 2 days of expiry, appending a fresh owner-signed
    /// `CharacterPolicyUpdated` event so the next priority sync pushes it as
    /// `pending_events[0]` and keeps `/sync`, `/stream`, and `/lease` valid.
    pub async fn renew_expiring_auth_claims(&self) -> Result<usize, String> {
        const RENEW_BEFORE_EXPIRY_MS: i64 = 2 * 24 * 60 * 60 * 1000;
        let vault = self.store.vault().await.map_err(|e| e.to_string())?;
        let owner_sk = {
            let guard = vault.read().unwrap();
            match guard.user_signing_key() {
                Some(sk) => sk.clone(),
                None => return Ok(0),
            }
        };
        let owner_uid = owner_sk.user_id();
        let characters = self.list_characters()?;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let node_device_id = self.config_snapshot().device_id;
        let env_device_id = self
            .p2p
            .as_ref()
            .map(|p| p.endpoint_id())
            .filter(|s| !s.is_empty())
            .unwrap_or(node_device_id);

        let mut renewed = 0usize;
        for ch in characters {
            let char_uuid = ch.resolved_uuid();
            let core = self
                .store
                .load_core_state(char_uuid)
                .await
                .map_err(|e| format!("load events for claim renewal: {e}"))?;
            if core.policy.owner_user_id != owner_uid {
                continue;
            }
            let Some(claim) = &core.latest_auth_claim else {
                continue;
            };
            let Some(expires_at) = claim.expires_at else {
                continue;
            };
            if expires_at > now_ms.saturating_add(RENEW_BEFORE_EXPIRY_MS) {
                continue;
            }
            let base_revision = core.policy_revision;
            let new_revision = base_revision.saturating_add(1);
            let fresh_claim = CharacterAuthClaim::sign(
                &owner_sk,
                char_uuid,
                new_revision,
                core.policy.active_dek_version,
                core.policy.sync_device_ids.clone(),
                core.policy.territory_grants.clone(),
                now_ms,
                None,
            )
            .map_err(|e| format!("renew CharacterAuthClaim for {char_uuid}: {e}"))?;
            let env = EventEnvelope::new(
                Uuid::now_v7(),
                char_uuid,
                now_ms,
                env_device_id.clone(),
                EventPayload::CharacterPolicyUpdated {
                    policy: core.policy.clone(),
                    base_revision,
                    auth_claim: Some(fresh_claim),
                },
            )
            .map_err(|e| format!("build renewal policy event for {char_uuid}: {e}"))?;
            self.store
                .append_local(env)
                .await
                .map_err(|e| format!("append renewal policy event for {char_uuid}: {e}"))?;
            renewed += 1;
        }
        Ok(renewed)
    }

    pub async fn run_post_sync_fix_and_refresh(&self, pulled: usize) -> Result<usize, String> {
        let _fix = self.fix_lock.lock().await;
        let characters = self.list_characters()?;
        let device_id = self.config_snapshot().device_id;
        let mut total_resolved = 0usize;
        let mut failed = false;

        for mut ch in characters {
            let llm = self.character_llm(&mut ch);
            match ConflictFixEngine::resolve_open_conflicts_for_uuid(
                ch.resolved_uuid(),
                &device_id,
                &ch.model,
                &self.store,
                &llm,
            )
            .await
            {
                Ok(outcome) => {
                    if !outcome.resolved_conflict_ids.is_empty() {
                        total_resolved += outcome.resolved_conflict_ids.len();
                        self.evict_runtime(&ch.character_id);
                    }
                }
                Err(err) => {
                    failed = true;
                    eprintln!(
                        "warning: conflict fix failed for character `{}`: {err}",
                        ch.character_id
                    );
                }
            }
        }

        self.health.service("fix", !failed);
        // Even if publishing the fix fails, the first pull is already committed.
        let follow_up = if total_resolved > 0 {
            self.coordinator.sync_priority_once().await
        } else {
            Ok(None)
        };
        let pulled = pulled + match &follow_up {
            Ok(Some((_, _, count))) => *count,
            _ => 0,
        };

        // Refresh warm cached runtimes so remote Memory updates rebuild context
        // and remote Experience updates append directory hints (AGENTS.md §6.3).
        if pulled > 0 {
            let cached: Vec<(String, Arc<AsyncMutex<CharacterRuntime>>)> = self
                .runtimes
                .lock()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), Arc::clone(v)))
                .collect();
            for (cid, rt_arc) in cached {
                if self.stale_runtimes.lock().unwrap().contains(&cid) {
                    continue;
                }
                let mut rt = rt_arc.lock().await;
                if let Err(err) = rt.refresh_from_ledger().await {
                    eprintln!("warning: failed to refresh runtime `{cid}` after sync: {err}");
                }
            }
        }
        if pulled > 0 || total_resolved > 0 {
            self.publish_event(ServerPushEvent::StateChanged { character_id: None });
        }
        follow_up?;
        Ok(total_resolved)
    }

pub const DREAMING_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;

    /// Sets the shared cancellation flag whenever the outer caller future is
    /// dropped (HTTP disconnect, task abort). The spawned Dreaming task keeps
    /// running long enough to observe the flag, persist nothing more, and
    /// refresh runtime/UI state for units already committed.
    async fn execute_character_dream_impl(
        &self,
        cfg: CharacterConfig,
    ) -> Result<DreamOutcome, DreamEntryError> {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_on_drop = CancelOnDrop(Arc::clone(&cancel));
        let state = self.clone();
        let handle = tokio::spawn(async move {
            state.run_character_dream_inner(cfg, cancel).await
        });
        let result = handle
            .await
            .map_err(|e| DreamEntryError::Internal(format!("dreaming task failed: {e}")))?;
        drop(cancel_on_drop);
        result
    }

    /// Unified Dreaming entrypoint shared by the scheduler, HTTP route, and P2P
    /// action. Acquires the global lease (when configured), hydrates missing
    /// streams, runs the engine with consistent cancellation, and refreshes
    /// runtime/UI state whenever at least one unit committed.
    pub(crate) async fn execute_character_dream(
        &self,
        cfg: CharacterConfig,
    ) -> Result<DreamOutcome, DreamEntryError> {
        self.execute_character_dream_impl(cfg).await
    }

    async fn run_character_dream_inner(
        &self,
        mut cfg: CharacterConfig,
        cancel: Arc<AtomicBool>,
    ) -> Result<DreamOutcome, DreamEntryError> {
        let uuid = cfg.resolved_uuid();
        let scope = cfg.scope_key();
        {
            let mut active = self.active_dreams.lock().unwrap();
            if !active.insert(uuid) {
                return Err(DreamEntryError::LeaseBusy);
            }
        }
        struct DreamActiveGuard {
            state: ApiState,
            uuid: Uuid,
            scope: String,
        }
        impl Drop for DreamActiveGuard {
            fn drop(&mut self) {
                self.state.active_dreams.lock().unwrap().remove(&self.uuid);
                self.state.publish_event(ServerPushEvent::DreamingStateChanged {
                    character_id: self.scope.clone(),
                    running: false,
                    dream_experience_id: None,
                });
            }
        }
        self.publish_event(ServerPushEvent::DreamingStateChanged {
            character_id: scope.clone(),
            running: true,
            dream_experience_id: None,
        });
        let _active_guard = DreamActiveGuard {
            state: self.clone(),
            uuid,
            scope: scope.clone(),
        };

        let device_id = self.config_snapshot().device_id;
        let llm = self.character_llm(&mut cfg);
        let peer = self.p2p.clone();
        let cloud = self.coordinator.cloud_client();

        let mut lease = if let Some(client) = &cloud {
            let guard = client
                .acquire_lease_with_watchdog(
                    uuid,
                    format!("dream:{uuid}"),
                    &device_id,
                    Duration::from_secs(60),
                    Duration::from_secs(15),
                )
                .await
                .map_err(DreamEntryError::Internal)?;
            match guard {
                Some(guard) => Some(guard),
                None => return Err(DreamEntryError::LeaseBusy),
            }
        } else {
            None
        };

        if cancel.load(Ordering::SeqCst) {
            return Err(DreamEntryError::Cancelled);
        }

        let pipeline = async {
            let folded = self
                .store
                .load_core_state(uuid)
                .await
                .map_err(|e| DreamEntryError::Internal(e.to_string()))?;
            if cancel.load(Ordering::SeqCst) {
                return Err(DreamEntryError::Cancelled);
            }
            match crate::runtime::dreaming::race_cancel(&cancel, self.hydrate_for_dream(&folded))
                .await
            {
                Some(Ok(())) => {}
                Some(Err(e)) => return Err(DreamEntryError::Internal(e)),
                None => return Err(DreamEntryError::Cancelled),
            }
            if cancel.load(Ordering::SeqCst) {
                return Err(DreamEntryError::Cancelled);
            }
            let stream_state = self.clone();
            let stream_scope = scope.clone();
            let state_state = self.clone();
            let state_scope = scope.clone();
            let run_config = DreamRunConfig {
                character_uuid: uuid,
                character_id: &scope,
                base_instructions: &cfg.base_instructions,
                device_id: &device_id,
                model: &cfg.model,
                reasoning_effort: cfg.reasoning_effort.as_deref(),
                emit_stream: Some(Arc::new(move |event: RuntimeStreamEvent| {
                    stream_state.publish_event(ServerPushEvent::DreamStream {
                        character_id: stream_scope.clone(),
                        event,
                    });
                })),
                emit_state: Some(Arc::new(move |running, dream_experience_id| {
                    state_state.publish_event(ServerPushEvent::DreamingStateChanged {
                        character_id: state_scope.clone(),
                        running,
                        dream_experience_id,
                    });
                })),
            };
            DreamingEngine::run(
                run_config,
                &self.store,
                &llm,
                peer,
                cloud,
                cancel.clone(),
            )
            .await
            .map_err(DreamEntryError::Internal)
        };

        tokio::pin!(pipeline);
        let result = loop {
            let lost = if let Some(guard) = lease.as_mut() {
                tokio::select! {
                    biased;
                    _ = guard.cancelled() => true,
                    result = &mut pipeline => break result,
                }
            } else {
                let result = (&mut pipeline).await;
                break result;
            };
            if lost {
                // Keep awaiting the pinned pipeline so an already-built batch
                // can still report its partial DreamRunResult.
                cancel.store(true, Ordering::SeqCst);
                break (&mut pipeline).await;
            }
        };

        let result = result?;
        if matches!(result.outcome, DreamOutcome::Updated { .. }) {
            self.evict_runtime(&scope);
            self.coordinator.notify_priority_change();
            self.publish_event(ServerPushEvent::StateChanged {
                character_id: Some(scope.clone()),
            });
        }
        match result.stop_reason {
            DreamStopReason::Completed => Ok(result.outcome),
            DreamStopReason::Cancelled => Err(DreamEntryError::Cancelled),
            DreamStopReason::ConflictOrStale(msg) => Err(DreamEntryError::Conflict(msg)),
            DreamStopReason::Failed(msg) => Err(DreamEntryError::Internal(msg)),
        }
    }

    /// Called under the Dreaming lease. Only fetch streams with a known gap.
    /// Provisional peer events cannot advance a persistent dream checkpoint.
    pub(super) async fn hydrate_for_dream(&self, state: &CoreState) -> Result<(), String> {
        let Some(cloud) = self.coordinator.cloud_client() else {
            return Ok(());
        };
        let key = state.character_uuid.to_string();
        for exp in state.experiences.values() {
            if exp
                .stream_tip
                .is_some_and(|id| !state.seen_event_ids.contains(&id))
            {
                cloud
                    .pull_experience_stream(&self.store, &key, exp.experience_id, 500)
                    .await?;
            }
        }
        Ok(())
    }

    /// Runs incremental Dreaming for all characters that have undigested Stream
    /// events and have not run Dreaming within the last 24 hours.
    /// When cloud sync is configured, acquires a global exclusive
    /// `LeaseGuard` (`dream:<character_uuid>`) so only one online device runs Dreaming.
    pub async fn run_scheduled_dreaming_once(&self) -> Result<usize, String> {
        let characters = self.list_characters()?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let mut updated_characters = 0usize;

        for ch in characters {
            let char_uuid = ch.resolved_uuid();
            // Fast local idle & 24h cooldown check: skip without touching cloud leases.
            let (folded, events) = self
                .store
                .load_state_and_events(char_uuid)
                .await
                .map_err(|e| format!("dream pre-check load failed: {e}"))?;
            if let Some(last_dreamed_at) = folded.last_dreamed_at
                && now_ms.saturating_sub(last_dreamed_at) < Self::DREAMING_INTERVAL_MS
            {
                continue;
            }
            let has_undigested = has_undigested_dream_scope_work(&folded, &events);
            let remote_gap = folded.experiences.values().any(|exp| {
                exp.stream_tip
                    .is_some_and(|id| !folded.seen_event_ids.contains(&id))
            });
            if !has_undigested && !remote_gap {
                continue;
            }

            let outcome = match self.execute_character_dream(ch).await {
                Ok(outcome) => outcome,
                // Another device holds the lease or local work was cancelled:
                // skip this character silently and let the next round retry.
                Err(DreamEntryError::LeaseBusy) | Err(DreamEntryError::Cancelled) => continue,
                Err(DreamEntryError::Conflict(msg)) => {
                    return Err(format!("dreaming conflict for {char_uuid}: {msg}"));
                }
                Err(DreamEntryError::Internal(msg)) => {
                    return Err(format!("dreaming failed for {char_uuid}: {msg}"));
                }
            };

            if matches!(outcome, DreamOutcome::Updated { .. }) {
                updated_characters += 1;
            }
        }

        Ok(updated_characters)
    }

    /// Spawns all long-running node background services:
    /// 1. Priority sync + automatic isolated conflict Fix loop.
    /// 2. 24h rolling local backup + metered cloud Stream upload watchdog.
    /// 3. Daily lease-guarded Dreaming loop (checked every 15 minutes, 24h cooldown).
    pub fn spawn_background_services(&self, shutdown: watch::Receiver<bool>) {
        // Loop 1: Priority real-time sync + automatic conflict Fix.
        let prio_state = self.clone();
        let mut prio_shutdown = shutdown.clone();
        let prio_notify = self.coordinator.priority_notifier();
        tokio::spawn(async move {
            let mut backoff_secs = 5u64;
            loop {
                tokio::select! {
                    _ = prio_shutdown.changed() => {
                        if *prio_shutdown.borrow() { break; }
                    }
                    _ = prio_notify.notified() => {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                }
                if *prio_shutdown.borrow() {
                    break;
                }
                match prio_state.sync_priority_and_fix_once().await {
                    Ok(_) => {
                        prio_state.health.service("sync", true);
                        backoff_secs = 5;
                    }
                    Err(err) => {
                        eprintln!("warning: priority sync failed: {err}");
                        prio_state.health.service("sync", false);
                        tokio::select! {
                            _ = prio_shutdown.changed() => break,
                            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                        }
                        backoff_secs = (backoff_secs * 2).min(300);
                    }
                }
            }
        });

        // An open conflict survives restart or a failed model call even when
        // all subsequent sync pages are empty. Only a new fix needs network I/O.
        let retry = self.clone();
        let mut fix_shutdown = shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = fix_shutdown.changed() => break,
                    _ = tokio::time::sleep(Duration::from_secs(15 * 60)) => {}
                }
                if retry.coordinator.cloud_client().is_some()
                    && let Err(err) = retry.run_post_sync_fix_and_refresh(0).await
                {
                    eprintln!("Conflict retry: {err}");
                }
            }
        });

        // Loop 2: 24h auto-backup watchdog (pushes metered prompt over SSE if confirmation needed).
        let bk_state = self.clone();
        let mut bk_shutdown = shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = bk_shutdown.changed() => {
                        if *bk_shutdown.borrow() { break; }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(15 * 60)) => {}
                }
                if *bk_shutdown.borrow() {
                    break;
                }
                if !bk_state.coordinator.is_full_backup_due() {
                    match bk_state.coordinator.retry_stream_upload().await {
                        Ok(Some(StreamUploadOutcome::AwaitingMeteredConfirmation { prompt })) => {
                            bk_state.publish_event(ServerPushEvent::MeteredPromptPending { prompt })
                        }
                        Err(err) => {
                            eprintln!("stream upload retry failed: {err}");
                            bk_state.health.service("sync", false);
                        }
                        _ => {}
                    }
                } else {
                    let result = bk_state.coordinator.run_full_backup(false, false).await;
                    bk_state.health.service("backup", result.is_ok());
                    if let Ok(out)=&result
                        && matches!(out.stream_upload, StreamUploadOutcome::Uploaded{..}|StreamUploadOutcome::SkippedCloudNotConfigured)
                        && let Err(e)=super::routes_sync::maintain_ledger(&bk_state).await {
                        eprintln!("ledger maintenance stopped: {e}");
                    }
                    if let Ok(out) = &result {
                        if let StreamUploadOutcome::Failed { error } = &out.stream_upload {
                            eprintln!("backup saved, stream upload failed: {error}");
                            bk_state.health.service("sync", false);
                        }
                    }
                    if let Ok(out) = result
                        && let StreamUploadOutcome::AwaitingMeteredConfirmation { prompt } =
                            out.stream_upload
                    {
                        bk_state.publish_event(ServerPushEvent::MeteredPromptPending { prompt });
                    }
                }
            }
        });

        // Loop 3: Daily lease-guarded Dreaming (checks every 15 minutes; runs once per 24h).
        let dream_state = self.clone();
        let mut dream_shutdown = shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = dream_shutdown.changed() => {
                        if *dream_shutdown.borrow() { break; }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(15 * 60)) => {}
                }
                if *dream_shutdown.borrow() {
                    break;
                }
                let result = dream_state.run_scheduled_dreaming_once().await;
                if let Err(err) = &result {
                    eprintln!("warning: scheduled dreaming failed: {err}");
                }
                dream_state.health.service("dreaming", result.is_ok());
            }
        });

        // Loop 4: Self-wakeup rule evaluator (every 5 seconds).
        let wake_state = self.clone();
        let mut wake_shutdown = shutdown;
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = wake_shutdown.changed() => {
                        if *wake_shutdown.borrow() { break; }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                }
                if *wake_shutdown.borrow() {
                    break;
                }
                if let Err(e) = wake_state.evaluate_wake_rules_once().await {
                    eprintln!("Wake scheduler: {e}");
                }
                wake_state.start_due_jobs();
            }
        });
    }

    pub(super) fn activity_notifier(
        &self,
    ) -> impl Fn(&CoreState, Uuid, Uuid, i64) + Send + Sync + 'static + use<> {
        let peer = self.p2p.clone();
        let activity = self.coordinator.clone();
        let source = self.config_snapshot().device_id;
        move |core, experience_id, tip, at| {
            if let Some(node) = &peer {
                node.announce_activity(core, experience_id, tip);
            }
            if let Ok(event) = EventEnvelope::new(
                Uuid::now_v7(),
                core.character_uuid,
                at,
                &source,
                EventPayload::ExperienceUpdated {
                    experience_id,
                    stream_tip: Some(tip),
                    source_endpoint: peer.as_ref().map(P2pNode::endpoint_id),
                    title: None,
                    summary: None,
                    status: None,
                    participants: None,
                    tags: None,
                },
            ) {
                activity.record_activity(event);
            }
        }
    }

    pub async fn receive_activity(&self, notice: super::IncomingNotification) {
        let Some(id) = notice.experience_id else {
            return;
        };
        let Some(tip) = notice
            .message
            .strip_prefix("activity:")
            .and_then(|s| Uuid::parse_str(s).ok())
        else {
            return;
        };
        let Ok(ch) = self.resolve_character_by_uuid(notice.character_uuid) else {
            return;
        };
        let cached = self.runtimes.lock().unwrap().get(&ch.scope_key()).cloned();
        if let Some(rt) = cached {
            let mut rt = rt.lock().await;
            if rt.character_uuid() == notice.character_uuid
                && rt.state().policy.owner_user_id == notice.from_user_id
            {
                rt.peer_activity(&notice.from_device_id, id, tip);
            }
        }
    }

    pub fn try_acquire_wake_cooldown(
        &self,
        rule_id: Uuid,
        cooldown_secs: u64,
        now_ms: i64,
    ) -> bool {
        let mut guard = self.wake_state.lock().unwrap();
        let entry = guard.entry(rule_id).or_default();
        let cooldown_ms = (cooldown_secs as i64).saturating_mul(1000);
        if entry.last_fired_ms > 0 && now_ms.saturating_sub(entry.last_fired_ms) < cooldown_ms {
            return false;
        }
        entry.last_fired_ms = now_ms;
        true
    }

    pub fn spawn_external_wake(&self, character_id: String, trigger_text: String) {
        let task_state = self.clone();
        tokio::spawn(async move {
            let _ = task_state
                .run_external_wake_sync(&character_id, trigger_text)
                .await;
        });
    }

    pub fn spawn_owner_push(&self, character_id: String, prompt: String) {
        let task_state = self.clone();
        tokio::spawn(async move {
            let _ = task_state.dispatch_owner_push(&character_id, prompt).await;
        });
    }

    pub(crate) async fn run_job_step(
        &self,
        character_id: &str,
        experience_id: Uuid,
        experience_title: String,
        prompt: String,
        allow_tools: bool,
        proactive: bool,
        effects: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<crate::runtime::TurnOutcome, String> {
        let rt_arc = self.get_or_load_runtime(character_id).await?;
        let (stream_tx, mut stream_rx) = mpsc::channel::<RuntimeStreamEvent>(64);
        // Job output belongs to its Experience and inbox, not the foreground SSE turn.
        let forward_task = tokio::spawn(async move {
            while let Some(ev) = stream_rx.recv().await {
                if matches!(ev, RuntimeStreamEvent::ToolStarted { .. }) {
                    effects.store(true, std::sync::atomic::Ordering::Release);
                }
            }
        });

        let mut rt = rt_arc.lock().await;
        let res = rt
            .handle_job_step_stream(
                experience_id,
                experience_title,
                prompt,
                allow_tools,
                proactive,
                stream_tx.clone(),
            )
            .await;
        if let Err(err) = &res {
            let _ = stream_tx
                .send(RuntimeStreamEvent::Error {
                    message: err.clone(),
                })
                .await;
        }
        drop(rt);
        drop(stream_tx);
        let _ = forward_task.await;
        res
    }

    pub async fn run_external_wake_sync(
        &self,
        character_id: &str,
        trigger_text: String,
    ) -> Result<(), String> {
        let rt_arc = self.get_or_load_runtime(character_id).await?;
        let (stream_tx, mut stream_rx) = mpsc::channel::<RuntimeStreamEvent>(64);
        let forward_state = self.clone();
        let forward_cid = character_id.to_string();
        let forward_task = tokio::spawn(async move {
            while let Some(ev) = stream_rx.recv().await {
                forward_state.publish_event(ServerPushEvent::CharacterStream {
                    character_id: forward_cid.clone(),
                    event: ev,
                });
            }
        });

        let mut rt = rt_arc.lock().await;
        let res = rt
            .handle_external_trigger_stream(trigger_text, stream_tx.clone())
            .await;
        if let Err(err) = &res {
            let _ = stream_tx
                .send(RuntimeStreamEvent::Error {
                    message: err.clone(),
                })
                .await;
        }
        drop(rt);
        drop(stream_tx);
        let _ = forward_task.await;
        res.map(|_| ())
    }

    pub async fn dispatch_owner_push(
        &self,
        character_id: &str,
        prompt: String,
    ) -> Result<(), String> {
        if self.try_enqueue_mid_turn_input(
            character_id,
            PendingInput {
                experience_id: None,
                speaker_user_id: String::new(),
                text: prompt.clone(),
                request_id: None,
            },
        ) {
            return Ok(());
        }
        let rt_arc = self.get_or_load_runtime(character_id).await?;
        let (stream_tx, mut stream_rx) = mpsc::channel::<RuntimeStreamEvent>(64);
        let forward_state = self.clone();
        let forward_cid = character_id.to_string();
        let forward_task = tokio::spawn(async move {
            while let Some(ev) = stream_rx.recv().await {
                forward_state.publish_event(ServerPushEvent::CharacterStream {
                    character_id: forward_cid.clone(),
                    event: ev,
                });
            }
        });

        let mut rt = rt_arc.lock().await;
        let res = rt.handle_phone_push_stream(prompt, stream_tx.clone()).await;
        if let Err(err) = &res {
            let _ = stream_tx
                .send(RuntimeStreamEvent::Error {
                    message: err.clone(),
                })
                .await;
        }
        drop(rt);
        drop(stream_tx);
        let _ = forward_task.await;
        res.map(|_| ())
    }

    /// Evaluates all characters' synced `wake_rules` once and spawns wakeups for
    /// any rules that are due or whose read-only bash condition transitioned to match.
    pub async fn evaluate_wake_rules_once(&self) -> Result<usize, String> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        self.evaluate_wake_rules_at(now_ms).await
    }

    pub async fn evaluate_wake_rules_at(&self, now_ms: i64) -> Result<usize, String> {
        let cfg = self.config_snapshot();
        let this_device = cfg.device_id.clone();
        let workspace_root = cfg.workspace_root.clone();
        let characters = self.list_characters()?;
        let mut fired_count = 0usize;

        for ch in characters {
            let char_uuid = ch.resolved_uuid();
            let Ok(core) = self.store.load_core_state(char_uuid).await else {
                continue;
            };
            for rule in core.wake_rules.values() {
                if !rule.enabled {
                    continue;
                }
                if let Some(target) = &rule.target_device
                    && target != &this_device
                {
                    continue;
                }

                match &rule.kind {
                    WakeTriggerKind::Webhook { .. } | WakeTriggerKind::PluginEvent { .. } => {
                        continue;
                    }
                    WakeTriggerKind::Once { fire_at_ms } => {
                        if now_ms < *fire_at_ms {
                            continue;
                        }
                        // Stale one-shot rule older than 5 minutes on cold start: do not retroactively fire.
                        const STALE_GRACE_MS: i64 = 5 * 60 * 1000;
                        let missed = *fire_at_ms < self.started_at_ms.saturating_sub(STALE_GRACE_MS);
                        if !self
                            .acquire_global_wake_lease(
                                char_uuid,
                                rule.rule_id,
                                *fire_at_ms,
                                rule.target_device.is_none(),
                                rule.cooldown_secs.max(60),
                                &this_device,
                            )
                            .await
                        {
                            continue;
                        }
                        let text = format!(
                            "[wake:once] rule=\"{}\" id={} device={}\nprompt: {}",
                            rule.name, rule.rule_id, this_device, rule.prompt
                        );
                        if self
                            .enqueue_timer(&ch.character_id, rule.rule_id, &rule.name, text, missed)
                            .await?
                            && !missed
                        {
                            fired_count += 1;
                            self.start_due_jobs();
                        }
                    }
                    WakeTriggerKind::Interval {
                        every_secs,
                        anchor_ms,
                    } => {
                        let period_ms = (*every_secs as i64).saturating_mul(1000);
                        let Some(slot) =
                            due_interval_slot(*anchor_ms, period_ms, self.started_at_ms, now_ms)
                        else {
                            continue;
                        };
                        let already_ran_slot = {
                            let guard = self.wake_state.lock().unwrap();
                            guard
                                .get(&rule.rule_id)
                                .and_then(|s| s.last_slot)
                                .is_some_and(|prev| prev >= slot)
                        };
                        if already_ran_slot {
                            continue;
                        }
                        if !self.try_acquire_wake_cooldown(rule.rule_id, rule.cooldown_secs, now_ms)
                        {
                            continue;
                        }
                        if !self
                            .acquire_global_wake_lease(
                                char_uuid,
                                rule.rule_id,
                                slot,
                                rule.target_device.is_none(),
                                (*every_secs).max(rule.cooldown_secs),
                                &this_device,
                            )
                            .await
                        {
                            continue;
                        }
                        {
                            let mut guard = self.wake_state.lock().unwrap();
                            guard.entry(rule.rule_id).or_default().last_slot = Some(slot);
                        }
                        let text = format!(
                            "[wake:interval] rule=\"{}\" id={} slot={} device={}\nprompt: {}",
                            rule.name, rule.rule_id, slot, this_device, rule.prompt
                        );
                        self.spawn_external_wake(ch.character_id.clone(), text);
                        fired_count += 1;
                    }
                    WakeTriggerKind::BashCondition {
                        command,
                        interval_secs,
                        match_mode,
                        pattern,
                        edge_triggered,
                    } => {
                        let poll_ms = (*interval_secs as i64).saturating_mul(1000);
                        let due = {
                            let guard = self.wake_state.lock().unwrap();
                            guard
                                .get(&rule.rule_id)
                                .map(|s| {
                                    s.last_checked_ms == 0
                                        || now_ms.saturating_sub(s.last_checked_ms) >= poll_ms
                                })
                                .unwrap_or(true)
                        };
                        if !due {
                            continue;
                        }
                        let Ok(stdout) = execute_readonly_poll_command(command, &workspace_root).await
                        else {
                            let mut guard = self.wake_state.lock().unwrap();
                            guard.entry(rule.rule_id).or_default().last_checked_ms = now_ms;
                            continue;
                        };
                        let matched = match_mode.matches(&stdout, pattern);
                        let should_fire = {
                            let mut guard = self.wake_state.lock().unwrap();
                            let entry = guard.entry(rule.rule_id).or_default();
                            entry.last_checked_ms = now_ms;
                            let prev = entry.last_matched;
                            entry.last_matched = matched;
                            if *edge_triggered {
                                matched && !prev
                            } else {
                                matched
                            }
                        };
                        if !should_fire {
                            continue;
                        }
                        if !self.try_acquire_wake_cooldown(rule.rule_id, rule.cooldown_secs, now_ms)
                        {
                            continue;
                        }
                        let slot = now_ms / (rule.cooldown_secs.max(1) as i64 * 1000);
                        if !self
                            .acquire_global_wake_lease(
                                char_uuid,
                                rule.rule_id,
                                slot,
                                rule.target_device.is_none(),
                                rule.cooldown_secs.max(60),
                                &this_device,
                            )
                            .await
                        {
                            continue;
                        }
                        let snippet: String = stdout.trim().chars().take(1000).collect();
                        let text = format!(
                            "[wake:bash_condition] rule=\"{}\" id={} device={}\nprompt: {}\nmatched_stdout:\n{}",
                            rule.name, rule.rule_id, this_device, rule.prompt, snippet
                        );
                        self.spawn_external_wake(ch.character_id.clone(), text);
                        fired_count += 1;
                    }
                }
            }
        }
        Ok(fired_count)
    }

    async fn acquire_global_wake_lease(
        &self,
        character_uuid: Uuid,
        rule_id: Uuid,
        slot: i64,
        is_global: bool,
        ttl_secs: u64,
        device_id: &str,
    ) -> bool {
        if !is_global {
            return true;
        }
        let Some(cloud) = self.coordinator.cloud_client() else {
            return true;
        };
        let key = format!("wake:{character_uuid}:{rule_id}:{slot}");
        matches!(
            cloud.acquire_lease(character_uuid, &key, device_id, ttl_secs.saturating_mul(1000)).await,
            Ok(resp) if resp.acquired
        )
    }

    pub fn config_file_path(&self) -> PathBuf {
        self.paths.root().join("config.json")
    }

    pub fn config_snapshot(&self) -> NodeConfig {
        self.config.read().unwrap().clone()
    }

    pub(super) fn character_llm(&self, ch: &mut CharacterConfig) -> Arc<dyn LlmProvider> {
        let mut cfg = self.config_snapshot();
        cfg.llm.select_for_character(ch);
        if let Some(custom) = &self.llm_override {
            return self.health.track(Arc::clone(custom));
        }
        self.health.track(self.configured_llm(cfg))
    }

    pub fn configured_llm(&self, mut cfg: NodeConfig) -> Arc<dyn LlmProvider> {
        let Some(conn) = cfg.llm.connections.remove(&cfg.llm.connection_id) else {
            return Arc::new(crate::runtime::llm::Unconfigured);
        };
        if conn.backend == crate::runtime::config::ModelBackend::Agy {
            return Arc::new(crate::runtime::llm::acp::Agy::new(
                self.paths.root().join("acp"), cfg.llm.policy, self.store.clone(), self.budget_gate.clone(),
            ));
        }
        let client = ResponsesClient::new(conn.base_url, conn.api_key)
            .with_backend(conn.backend, self.oauth.clone())
            .metered(cfg.llm.policy, self.store.clone(), self.budget_gate.clone());
        #[cfg(test)]
        let client = client.with_test_upstream(self.test_upstream.clone());
        Arc::new(client)
    }

    pub(super) fn stored_characters(&self) -> Result<Vec<CharacterConfig>, String> {
        let dir = self.paths.root().join("characters");
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let entries = fs::read_dir(&dir).map_err(|e| format!("read characters dir: {e}"))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("json")
                && let Ok(cfg) = CharacterConfig::load_from_file(&path)
            {
                out.push(cfg);
            }
        }
        out.sort_by(|a, b| a.character_id.cmp(&b.character_id));
        Ok(out)
    }

    pub fn list_characters(&self) -> Result<Vec<CharacterConfig>, String> {
        let mut chars = self.stored_characters()?;
        let config = self.config.read().unwrap();
        for ch in &mut chars { config.llm.resolve(ch); }
        Ok(chars)
    }

    pub fn load_character(&self, character_id: &str) -> Result<CharacterConfig, String> {
        CharacterConfig::validate_id(character_id)?;
        let path = CharacterConfig::default_config_path(self.paths.root(), character_id);
        let mut ch = CharacterConfig::load_from_file(&path)
            .map_err(|e| format!("character `{character_id}` not found: {e}"))?;
        self.config.read().unwrap().llm.resolve(&mut ch);
        Ok(ch)
    }

    pub async fn recover_character_creations(&self) -> Result<(), String> {
        let _creation = self.character_creation.lock().await;
        self.recover_pending_locked().await
    }

    /// Run before serving requests and under the creation lock before retries.
    /// Only publish a staged config if its exact initial policy was committed.
    pub(super) async fn recover_pending_locked(&self) -> Result<(), String> {
        let dir = self.paths.root().join("characters");
        if !dir.try_exists().map_err(|e| e.to_string())? {
            return Ok(());
        }
        for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.extension().and_then(|s| s.to_str()) != Some("pending") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str())
                .and_then(|s| Uuid::parse_str(s).ok()) else {
                continue;
            };
            let cfg = CharacterConfig::load_from_file(&path).map_err(|e| e.to_string())?;
            CharacterConfig::validate_id(&cfg.character_id)?;
            let dest = CharacterConfig::default_config_path(self.paths.root(), &cfg.character_id);
            let events = self.store.load_events(cfg.resolved_uuid()).await.map_err(|e| e.to_string())?;
            let committed = events.iter().any(|ev| {
                ev.event_id == id && matches!(ev.payload, EventPayload::CharacterPolicyUpdated {
                    base_revision: 0, auth_claim: Some(_), ..
                })
            });
            if committed && !dest.try_exists().map_err(|e| e.to_string())? {
                fs::rename(path, dest).map_err(|e| format!("recover character: {e}"))?;
            } else {
                fs::remove_file(path).map_err(|e| format!("discard staged character: {e}"))?;
            }
        }
        Ok(())
    }

    pub(super) async fn save_character_with_policy(
        &self,
        cfg: &CharacterConfig,
        caller: Option<&CallerIdentity>,
    ) -> Result<(), String> {
        CharacterConfig::validate_id(&cfg.character_id)?;
        let char_uuid = cfg.resolved_uuid();
        let folded = self
            .store
            .load_core_state(char_uuid)
            .await
            .map_err(|e| e.to_string())?;
        if folded.policy_revision > 0 {
            if caller.is_none() {
                return self.save_character(cfg);
            }
            return Err(format!(
                "forbidden: character `{char_uuid}` ledger policy already initialized"
            ));
        }

        let vault_arc = self
            .store
            .vault()
            .await
            .map_err(|e| format!("forbidden: node vault unavailable: {e}"))?;
        let owner_sk = {
            let guard = vault_arc
                .read()
                .map_err(|_| "vault lock poisoned".to_string())?;
            guard.user_signing_key().cloned().ok_or_else(|| {
                "forbidden: node vault has no owner user_signing_key".to_string()
            })?
        };
        if let Some(caller) = caller
            && owner_sk.user_id() != caller.user_id
        {
            return Err(format!(
                "forbidden: caller `{}` is not node owner `{}`",
                caller.user_id,
                owner_sk.user_id()
            ));
        }
        let (dek_version, _) = {
            let mut guard = vault_arc
                .write()
                .map_err(|_| "vault lock poisoned".to_string())?;
            guard
                .ensure_character_dek(char_uuid)
                .map_err(|e| format!("failed to provision CharacterDek: {e}"))?
        };

        let mut sync_device_ids = BTreeSet::new();
        if let Some(ref p2p) = self.p2p {
            sync_device_ids.insert(p2p.endpoint_id());
        }
        if let Some(caller) = caller
            && !caller.device_id.trim().is_empty()
        {
            sync_device_ids.insert(caller.device_id.clone());
        }
        let node_device_id = self.config_snapshot().device_id;
        if !node_device_id.trim().is_empty() {
            sync_device_ids.insert(node_device_id.clone());
        }

        let mut policy = CharacterPolicy::new(owner_sk.user_id());
        policy.sync_device_ids = sync_device_ids.clone();
        policy.active_dek_version = dek_version;

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let auth_claim = CharacterAuthClaim::sign(
            &owner_sk,
            char_uuid,
            1,
            dek_version,
            sync_device_ids,
            BTreeMap::new(),
            now_ms,
            None,
        )
        .map_err(|e| format!("sign initial CharacterAuthClaim: {e}"))?;

        let env_device_id = self
            .p2p
            .as_ref()
            .map(|p| p.endpoint_id())
            .filter(|s| !s.is_empty())
            .unwrap_or(node_device_id);
        let env = EventEnvelope::new(
            Uuid::now_v7(),
            char_uuid,
            now_ms,
            env_device_id,
            EventPayload::CharacterPolicyUpdated {
                policy,
                base_revision: 0,
                auth_claim: Some(auth_claim),
            },
        )
        .map_err(|e| e.to_string())?;
        let dest = CharacterConfig::default_config_path(self.paths.root(), &cfg.character_id);
        let pending = dest.with_file_name(format!("{}.pending", env.event_id));
        super::p2p::identity::save_json_atomic(&pending, cfg, "pending character")?;
        self.store.append_local(env).await.map_err(|e| e.to_string())?;
        fs::rename(pending, dest).map_err(|e| format!("publish character: {e}"))
    }

    pub fn save_character(&self, config: &CharacterConfig) -> Result<(), String> {
        CharacterConfig::validate_id(&config.character_id)?;
        let path = CharacterConfig::default_config_path(self.paths.root(), &config.character_id);
        super::p2p::identity::save_json_atomic(&path, config, "character")
    }

    pub fn delete_character(&self, character_id: &str) -> Result<bool, String> {
        CharacterConfig::validate_id(character_id)?;
        let path = CharacterConfig::default_config_path(self.paths.root(), character_id);
        if !path.is_file() {
            return Ok(false);
        }
        fs::remove_file(&path).map_err(|e| format!("failed to delete character: {e}"))?;
        Ok(true)
    }

    /// Instantiates a fresh `CharacterRuntime` backed by the character's
    /// persisted ledger, current node config, and hot-pluggable tools.
    pub async fn open_character_runtime(
        &self,
        character_id: &str,
    ) -> Result<CharacterRuntime, String> {
        let mut char_cfg = self.load_character(character_id)?;
        let node_cfg = self.config_snapshot();
        let sandbox = JsSandbox::new(node_cfg.sandbox.to_sandbox_config());
        let llm = self.character_llm(&mut char_cfg);

        // Ensure `get-tool-docs` and this character's memory + wake tools are registered.
        let plugins = self.plugins.clone();
        plugins.register_tool_docs_capability()?;
        register_memory_tools_for_uuid(
            &plugins,
            char_cfg.resolved_uuid(),
            char_cfg.scope_key(),
            &node_cfg.device_id,
            self.store.clone(),
            self.p2p.clone(),
            self.coordinator.cloud_client(),
        )?;
        let phone_router = self.phone_router.clone();
        let invite_state = self.clone();
        let invite_owner_char_uuid = char_cfg.resolved_uuid();
        let phone_callback: PhoneEventCallback = Arc::new(move |notice| match notice {
            PhoneRuntimeNotice::MessagePosted {
                channel_id,
                message,
            } => {
                let router = phone_router.clone();
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        let _ = router.handle_message(channel_id, message).await;
                    });
                }
            }
            PhoneRuntimeNotice::ChannelChanged { channel_id } => {
                phone_router.publish_ui(PhoneUiEvent::ChannelChanged { channel_id });
            }
            PhoneRuntimeNotice::ApprovalRequested { character_uuid, .. }
            | PhoneRuntimeNotice::ApprovalResolved { character_uuid, .. } => {
                phone_router.publish_ui(PhoneUiEvent::ApprovalChanged { character_uuid });
            }
            PhoneRuntimeNotice::RemoteInviteNeeded {
                peer_character_id,
                channel_id,
                channel_kind,
                dek_version,
                channel_dek,
            } => {
                let state = invite_state.clone();
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        let owner = state
                            .store
                            .load_core_state(invite_owner_char_uuid)
                            .await
                            .ok()
                            .map(|c| c.policy.owner_user_id)
                            .filter(|id| !id.is_empty());
                        if let Some(owner) = owner {
                            super::routes_phone::spawn_phone_invites(
                                &state,
                                &owner,
                                channel_id,
                                channel_kind,
                                dek_version,
                                channel_dek,
                                &[crate::core::participant_character(&peer_character_id)],
                            );
                        }
                    });
                }
            }
        });
        let display_state = self.clone();
        let display_names_provider: crate::runtime::tools::phone::DisplayNamesProvider =
            Arc::new(move || {
                display_state
                    .list_characters()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|c| {
                        (
                            crate::core::participant_character(&c.scope_key()),
                            c.display_name,
                        )
                    })
                    .collect()
            });
        register_phone_tools_for_uuid_with_display_names(
            &plugins,
            char_cfg.resolved_uuid(),
            char_cfg.scope_key(),
            &node_cfg.device_id,
            self.store.clone(),
            Some(phone_callback),
            Some(self.phone_character_resolver.clone()),
            Some(display_names_provider),
            Some(self.paths.root().join("phone_attachments")),
        )?;
        register_skill_tools_for_uuid(
            &plugins,
            char_cfg.resolved_uuid(),
            char_cfg.scope_key(),
            &node_cfg.device_id,
            self.store.clone(),
        )?;
        if self.personal_node {
            crate::runtime::tools::skills::habitat::register(
                &plugins,
                char_cfg.resolved_uuid(),
                char_cfg.scope_key(),
                &node_cfg.device_id,
                self.store.clone(),
                self.plugin_manager.plugins_dir().to_owned(),
            )?;
            super::routes_files::register_publish(
                &plugins,
                &char_cfg.scope_key(),
                self.territory.clone(),
                self.store.clone(),
                &node_cfg,
                &self.paths,
            )?;
            let wake_coord = self.coordinator.clone();
            let pm_scope = self.plugin_manager.clone();
            register_wake_tools_for_uuid_with_scope_checker(
                &plugins,
                char_cfg.resolved_uuid(),
                char_cfg.scope_key(),
                &node_cfg.device_id,
                self.store.clone(),
                Some(Arc::new(move || wake_coord.notify_priority_change())),
                Some(Arc::new(move |pid: &str| pm_scope.character_scope_for(pid))),
            )?;
        }

        let coordinator = self.coordinator.clone();
        let rt = CharacterRuntime::load(
            char_cfg,
            node_cfg.device_id,
            self.store.clone(),
            llm,
            plugins,
            sandbox,
        )
        .await?;
        Ok(rt
            .with_activity_notifier(self.activity_notifier())
            .with_priority_notifier(Arc::new(move || {
                coordinator.notify_priority_change();
            }))
            .with_turn_control(self.turn_control(character_id)))
    }
}

impl ApiState {
    fn resolve_character_from_payload(
        &self,
        payload: &serde_json::Value,
    ) -> Result<CharacterConfig, String> {
        let chars = self.list_characters()?;
        if let Some(raw_uuid) = payload.get("character_uuid").and_then(|v| v.as_str()) {
            let uuid = Uuid::parse_str(raw_uuid)
                .map_err(|e| format!("invalid character_uuid `{raw_uuid}`: {e}"))?;
            return chars
                .into_iter()
                .find(|c| c.resolved_uuid() == uuid)
                .ok_or_else(|| format!("forbidden: unknown character `{uuid}`"));
        }
        if let Some(id) = payload.get("character_id").and_then(|v| v.as_str())
            && !id.trim().is_empty()
        {
            if let Ok(uuid) = Uuid::parse_str(id)
                && let Some(found) = chars.iter().find(|c| c.resolved_uuid() == uuid)
            {
                return Ok(found.clone());
            }
            if let Some(found) = chars.into_iter().find(|c| c.character_id == id) {
                return Ok(found);
            }
            return Err(format!("forbidden: unknown character `{id}`"));
        }
        Err("missing character_uuid".to_string())
    }

    fn resolve_character_by_uuid(&self, character_uuid: Uuid) -> Result<CharacterConfig, String> {
        self.list_characters()?
            .into_iter()
            .find(|c| c.resolved_uuid() == character_uuid)
            .ok_or_else(|| format!("forbidden: unknown character `{character_uuid}`"))
    }
}

fn phone_payload_uuid(payload: &Value, key: &str) -> Result<Uuid, String> {
    let raw = payload
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing string `{key}`"))?;
    Uuid::parse_str(raw).map_err(|error| format!("invalid `{key}`: {error}"))
}

fn require_full_territory(caller: &CallerIdentity, action: &str) -> Result<(), String> {
    if caller.tier != DeviceTrustTier::FullTerritory {
        return Err(format!(
            "forbidden: StandardDevice delegation cannot invoke `{action}`"
        ));
    }
    Ok(())
}

fn require_owner_full_territory(
    caller: &CallerIdentity,
    core: &CoreState,
    action: &str,
) -> Result<(), String> {
    require_full_territory(caller, action)?;
    if !core.policy.is_owner(&caller.user_id) {
        return Err(format!(
            "forbidden: caller `{}` is not the owner of character `{}`",
            caller.user_id, core.character_uuid
        ));
    }
    Ok(())
}

impl ClientRpcHandler for ApiState {
    fn phone_subscription(&self, owner: String) -> Option<tokio::sync::mpsc::Receiver<String>> {
        let state = self.clone();
        let mut events = self.phone_router.subscribe_ui();
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        tokio::spawn(async move {
            // Register before asking for reconciliation so snapshots cannot miss a change.
            if tx.send(serde_json::json!({"updated": true}).to_string()).await.is_err() {
                return;
            }
            for _ in 1..32 {
                let next = super::routes_phone::next_phone_update(&state, &owner, &mut events);
                let Ok(update) = next.await else { break };
                if tx.send(update.to_string()).await.is_err() { break }
            }
        });
        Some(rx)
    }


    fn stream_attachment<'a>(
        &'a self, caller: &'a CallerIdentity, metadata: &'a serde_json::Value,
        staged: Option<(&'a str, Uuid)>,
    ) -> BoxFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move {
            let channel = super::routes_phone::attachment_channel(self, &caller.user_id, metadata).await?;
            let Some((sender, id)) = staged else { return Ok(serde_json::Value::Null) };
            let (_, bytes) = super::routes_files::staged_upload(
                &self.store, sender, metadata["name"].as_str().ok_or("Missing name")?,
                metadata["digest"].as_str().ok_or("Missing digest")?,
            ).await?;
            super::routes_phone::publish_mobile(self, channel, metadata, bytes, id)
        })
    }

    fn resolve_character_uuid(&self, character_id: &str) -> Option<Uuid> {
        if let Ok(uuid) = Uuid::parse_str(character_id) {
            return Some(uuid);
        }
        self.list_characters()
            .ok()?
            .into_iter()
            .find(|c| {
                c.character_id == character_id || c.resolved_uuid().to_string() == character_id
            })
            .map(|c| c.resolved_uuid())
    }

    fn handle_call<'a>(
        &'a self,
        caller: &'a CallerIdentity,
        action: &'a str,
        payload_json: &'a str,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let payload: serde_json::Value = if payload_json.trim().is_empty() {
                serde_json::json!({})
            } else {
                serde_json::from_str(payload_json)
                    .map_err(|e| format!("invalid payload_json: {e}"))?
            };

            let out = match action {
                "accept_mobile_chat" => {
                    #[derive(Deserialize)]
                    struct Submission {
                        #[serde(default)]
                        character_uuid: Option<Uuid>,
                        #[serde(default)]
                        character_id: Option<String>,
                        #[serde(default)]
                        experience_id: Option<Uuid>,
                        request_id: Uuid,
                        content: String,
                    }
                    let submission: Submission =
                        serde_json::from_value(payload).map_err(|e| e.to_string())?;
                    let char_uuid = if let Some(u) = submission.character_uuid {
                        u
                    } else if let Some(ref cid) = submission.character_id {
                        self.resolve_character_uuid(cid)
                            .ok_or_else(|| format!("forbidden: unknown character `{cid}`"))?
                    } else {
                        return Err("missing character_uuid".into());
                    };
                    let (tx, mut rx) = mpsc::channel(2);
                    let host = self.clone();
                    let caller_c = caller.clone();
                    tokio::spawn(async move {
                        if let Err(err) = host
                            .handle_chat_stream(
                                &caller_c,
                                char_uuid,
                                submission.experience_id,
                                &submission.content,
                                Some(submission.request_id),
                                tx.clone(),
                            )
                            .await
                        {
                            let _ = tx.send(RuntimeStreamEvent::Error { message: err }).await;
                        }
                    });
                    // Only wait for the durable input receipt. Dropping this receiver
                    // detaches delivery; the host still runs and records the turn.
                    let mut receipt = rx.recv().await;
                    if matches!(receipt, Some(RuntimeStreamEvent::InputQueued { .. })) {
                        receipt = rx.recv().await;
                    }
                    match receipt {
                        Some(RuntimeStreamEvent::TurnStarted { experience_id, .. })
                        | Some(RuntimeStreamEvent::InputAlreadyRecorded { experience_id }) => {
                            serde_json::json!({ "experience_id": experience_id })
                        }
                        Some(RuntimeStreamEvent::Error { message }) => return Err(message),
                        _ => return Err("host did not acknowledge this input".into()),
                    }
                }
                "plugin_center" => super::routes_plugins::manage_local(self, &caller.device_id, payload).await?,
                "plugin_route" => {
                    let actor = payload["character_uuid"]
                        .as_str()
                        .and_then(|raw| Uuid::parse_str(raw).ok())
                        .ok_or_else(|| "invalid character_uuid".to_string())?;
                    let tool_name = payload["tool_name"]
                        .as_str()
                        .ok_or_else(|| "missing tool_name".to_string())?;
                    let key = super::plugin_center::local_key(self);
                    let label = self.config_snapshot().device_id;
                    let rows = self.plugins.route_candidates(tool_name, actor, &key, &label, true);
                    serde_json::to_value(rows).map_err(|e| e.to_string())?
                }
                "plugin_qq_step" => {
                    let actor = payload["character_uuid"]
                        .as_str()
                        .and_then(|raw| Uuid::parse_str(raw).ok())
                        .ok_or_else(|| "invalid character_uuid".to_string())?;
                    let step: crate::runtime::QqStep = serde_json::from_value(
                        payload["step"].clone(),
                    )
                    .map_err(|_| "invalid QQ step".to_string())?;
                    let tool_name = payload["tool_name"]
                        .as_str()
                        .filter(|name| name.starts_with("qq."))
                        .ok_or_else(|| "invalid QQ tool".to_string())?;
                    let scope = crate::runtime::plugin_loader::access::CallScope {
                        actor,
                        account: None,
                        operation: tool_name.to_string(),
                    };
                    crate::runtime::execute_qq_step(
                        &self.plugins,
                        &scope,
                        step,
                        tool_name,
                        payload["args"].clone(),
                    )
                    .await?
                }
                "get_node_info" => {
                    let cfg = self.config_snapshot();
                    let endpoint_id = self
                        .p2p
                        .as_ref()
                        .map(|p| p.endpoint_id())
                        .unwrap_or_default();
                    let devices = self.territory.list_devices();
                    let now = super::p2p::identity::current_unix_ms();
                    let same_owner = self.p2p.as_ref().is_some_and(|p|
                        p.identity().delegation.user_id == caller.user_id
                    );
                    // Endpoint IDs are discovery hints, never transferable permissions.
                    let peers: Vec<_> = devices.iter().filter(|d|
                        same_owner && d.owner_user_id.as_deref() == Some(caller.user_id.as_str())
                            && d.device_id != caller.device_id && d.device_id != endpoint_id
                            && d.expires_at.is_none_or(|expires| expires > now)
                            && d.endpoint_addr.as_ref().is_some_and(|a| a.id.to_string() == d.device_id)
                    ).map(|d| &d.device_id).collect();
                    serde_json::json!({
                        "cluster_peers": peers,
                        "device_id": cfg.device_id,
                        "endpoint_id": endpoint_id,
                        "default_model": cfg.llm.default_model,
                        "peer_count": devices.len(),
                        "recoverable_chat": true,
                        "rpc_multiplex": true,
                        "phone_subscription": true,
                        "can_create_character": caller.tier == DeviceTrustTier::FullTerritory
                            && self.territory.check_user_device_scope(
                                &caller.user_id, &caller.device_id, PeerScope::ClientAdmin,
                            ) == AuthResult::Allowed,
                    })
                }
                "list_inbox" => {
                    let messages = self.list_inbox_for_caller(&caller).await?;
                    serde_json::json!({ "messages": messages })
                }
                "read_inbox" => {
                    let id: Uuid = serde_json::from_value(payload["id"].clone())
                        .map_err(|_| "Invalid message ID")?;
                    serde_json::json!({ "ok": self.mark_read_inner(id, Some(&caller)).await? })
                }
                "wait_inbox" => {
                    let mut changes = self.subscribe_events();
                    let known = payload["latest"].as_str().unwrap_or("");
                    let mut rows = self.list_inbox_for_caller(&caller).await?;
                    if rows.first().map(|r| r.id.as_str()).unwrap_or("") == known {
                        let _ = tokio::time::timeout(Duration::from_secs(14), async {
                            while let Ok(ev) = changes.recv().await {
                                if matches!(
                                    ev,
                                    ServerPushEvent::CharacterStream {
                                        event: RuntimeStreamEvent::TurnCompleted { .. },
                                        ..
                                    } | ServerPushEvent::StateChanged { .. }
                                ) {
                                    break;
                                }
                            }
                        })
                        .await;
                        rows = self.list_inbox_for_caller(&caller).await?;
                    }
                    let summaries: Vec<_> = rows
                        .iter()
                        .map(|row| {
                            serde_json::json!({
                                "id": row.id,
                                "character": row.character,
                                "read": row.read,
                                "time": row.time,
                            })
                        })
                        .collect();
                    serde_json::json!({ "messages": summaries })
                }
                "list_characters" => {
                    let chars = self.list_characters()?;
                    let mut items = Vec::with_capacity(chars.len());
                    for ch in chars {
                        let uuid = ch.resolved_uuid();
                        let core = self.store.load_core_state(uuid).await.map_err(|e| e.to_string())?;
                        if !core.policy.is_visible_user(&caller.user_id) {
                            continue;
                        }
                        let owner_uid = (!core.policy.owner_user_id.is_empty())
                            .then_some(core.policy.owner_user_id.as_str());
                        if self.territory.check_character_scope(
                            &caller.user_id,
                            &caller.device_id,
                            uuid,
                            owner_uid,
                            PeerScope::ClientChat,
                        ) != AuthResult::Allowed
                        {
                            continue;
                        }
                        let soul_preview =
                            core.soul().content.chars().take(120).collect::<String>();
                        items.push(serde_json::json!({
                            "character_uuid": uuid,
                            "character_id": ch.character_id,
                            "display_name": ch.display_name,
                            "model": ch.model,
                            "base_instructions": ch.base_instructions,
                            "soul_preview": soul_preview,
                            "access_role": if core.policy.is_owner(&caller.user_id) {
                                "owner"
                            } else if core.policy.can_direct_chat(&caller.user_id) {
                                "chat"
                            } else {
                                "observe"
                            },
                            "can_manage": caller.tier == DeviceTrustTier::FullTerritory
                                && core.policy.is_owner(&caller.user_id)
                                && self.territory.check_character_scope(
                                    &caller.user_id, &caller.device_id, uuid, owner_uid,
                                    PeerScope::ClientAdmin,
                                ) == AuthResult::Allowed,
                        }));
                    }
                    serde_json::json!({ "characters": items })
                }
                "install_character" => super::hosting::install(self, caller, payload).await?,
                "create_character" => {
                    require_full_territory(caller, action)?;
                    let char_uuid = match payload.get("character_uuid").and_then(|v| v.as_str()) {
                        Some(raw) => Uuid::parse_str(raw)
                            .map_err(|e| format!("invalid character_uuid `{raw}`: {e}"))?,
                        None => Uuid::now_v7(),
                    };
                    if char_uuid.is_nil() {
                        return Err("invalid character_uuid: must not be nil".to_string());
                    }
                    let display_name = payload
                        .get("display_name")
                        .and_then(|v| v.as_str())
                        .or_else(|| payload.get("character_id").and_then(|v| v.as_str()))
                        .unwrap_or("New Character");
                    let default_model = self.config_snapshot().llm.default_model;
                    let model = payload
                        .get("model")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(&default_model);
                    let base_instructions = payload
                        .get("base_instructions")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Be direct, logical, and concise.");
                    let mut cfg = CharacterConfig::new_with_uuid(
                        char_uuid,
                        display_name,
                        base_instructions,
                        model,
                    );
                    if let Some(custom_id) = payload
                        .get("character_id")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                    {
                        CharacterConfig::validate_id(custom_id)?;
                        cfg.character_id = custom_id.to_string();
                    }

                    if model == default_model { cfg.connection_id = Some("global".into()); }
                    let _creation = self.character_creation.lock().await;
                    self.recover_pending_locked().await?;
                    let existing = self.list_characters()?;
                    let dest = CharacterConfig::default_config_path(self.paths.root(), &cfg.character_id);
                    if dest.try_exists().map_err(|e| e.to_string())? || existing.iter().any(|c| {
                        c.resolved_uuid() == char_uuid || c.character_id == cfg.character_id
                    }) {
                        return Err(format!(
                            "character `{}` (`{char_uuid}`) already exists",
                            cfg.character_id
                        ));
                    }
                    self.save_character_with_policy(&cfg, Some(caller)).await?;
                    self.coordinator.notify_priority_change();
                    self.publish_event(ServerPushEvent::StateChanged {
                        character_id: Some(cfg.scope_key()),
                    });
                    serde_json::to_value(&cfg).map_err(|e| e.to_string())?
                }
                "patch_character" => {
                    require_full_territory(caller, action)?;
                    let mut cfg = self.resolve_character_from_payload(&payload)?;
                    let uuid = cfg.resolved_uuid();
                    let core = self.store.load_core_state(uuid).await.map_err(|e| e.to_string())?;
                    require_owner_full_territory(caller, &core, action)?;

                    if let Some(name) = payload.get("display_name").and_then(|v| v.as_str())
                        && !name.trim().is_empty()
                    {
                        cfg.display_name = name.trim().to_string();
                    }
                    if let Some(model) = payload.get("model").and_then(|v| v.as_str())
                        && !model.trim().is_empty()
                    {
                        if cfg.connection_id.as_deref() == Some("global") {
                            cfg.connection_id = self.config_snapshot().llm.active_id();
                        }
                        cfg.model = model.trim().to_string();
                    }
                    if let Some(instr) = payload.get("base_instructions").and_then(|v| v.as_str()) {
                        cfg.base_instructions = instr.to_string();
                    }
                    if let Some(effort_val) = payload.get("reasoning_effort") {
                        if cfg.connection_id.as_deref() == Some("global") {
                            cfg.connection_id = self.config_snapshot().llm.active_id();
                        }
                        if effort_val.is_null() {
                            cfg.reasoning_effort = None;
                        } else if let Some(effort_str) = effort_val.as_str() {
                            cfg.reasoning_effort =
                                CharacterConfig::normalize_reasoning_effort(effort_str)?;
                        }
                    }
                    self.save_character(&cfg)?;
                    self.evict_runtime(&cfg.scope_key());
                    self.publish_event(ServerPushEvent::StateChanged {
                        character_id: Some(cfg.scope_key()),
                    });
                    serde_json::to_value(&cfg).map_err(|e| e.to_string())?
                }
                "delete_character" => {
                    require_full_territory(caller, action)?;
                    let cfg = self.resolve_character_from_payload(&payload)?;
                    let uuid = cfg.resolved_uuid();
                    let core = self.store.load_core_state(uuid).await.map_err(|e| e.to_string())?;
                    require_owner_full_territory(caller, &core, action)?;

                    let scope = cfg.scope_key();
                    let deleted = self.delete_character(&scope)?;
                    self.evict_runtime(&scope);
                    self.publish_event(ServerPushEvent::StateChanged { character_id: None });
                    serde_json::json!({ "character_uuid": uuid, "character_id": scope, "deleted": deleted })
                }
                "get_memory" => {
                    let cfg = self.resolve_character_from_payload(&payload)?;
                    let uuid = cfg.resolved_uuid();
                    let core = self.store.load_core_state(uuid).await.map_err(|e| e.to_string())?;
                    if !core.policy.is_owner(&caller.user_id) {
                        return Err(format!(
                            "forbidden: caller `{}` is not the owner of character `{uuid}`",
                            caller.user_id
                        ));
                    }
                    let owner_uid = core.policy.owner_user_id.clone();
                    let lt_slot = MemorySlot::PrivateLongTerm {
                        user_id: owner_uid.clone(),
                    };
                    let rc_slot = MemorySlot::PrivateRecent { user_id: owner_uid };
                    serde_json::json!({
                        "character_uuid": uuid,
                        "character_id": cfg.scope_key(),
                        "soul": {
                            "content": core.memory_content(&MemorySlot::Soul),
                            "revision": core.memory_revision(&MemorySlot::Soul),
                        },
                        "user_long_term": {
                            "content": core.memory_content(&lt_slot),
                            "revision": core.memory_revision(&lt_slot),
                        },
                        "user_recent": {
                            "content": core.memory_content(&rc_slot),
                            "revision": core.memory_revision(&rc_slot),
                        },
                    })
                }
                "put_memory" => {
                    require_full_territory(caller, action)?;
                    let cfg = self.resolve_character_from_payload(&payload)?;
                    let uuid = cfg.resolved_uuid();
                    let layer_str = payload
                        .get("layer")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "missing layer".to_string())?;
                    let content = payload
                        .get("content")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "missing content".to_string())?
                        .to_string();
                    let core = self.store.load_core_state(uuid).await.map_err(|e| e.to_string())?;
                    require_owner_full_territory(caller, &core, action)?;

                    let owner_uid = core.policy.owner_user_id.clone();
                    let slot = match layer_str {
                        "soul" => MemorySlot::Soul,
                        "user_long_term" => MemorySlot::PrivateLongTerm { user_id: owner_uid },
                        "user_recent" => MemorySlot::PrivateRecent { user_id: owner_uid },
                        other => return Err(format!("unknown memory layer `{other}`")),
                    };
                    let base_revision = core.memory_revision(&slot);
                    let now_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    let device_id = self.config_snapshot().device_id;
                    let env = EventEnvelope::new(
                        Uuid::now_v7(),
                        uuid,
                        now_ms,
                        device_id,
                        EventPayload::MemoryUpdated {
                            slot,
                            source: MemoryUpdateSource::Manual,
                            content,
                            base_revision,
                            digested_event_ids: vec![],
                            locked: None,
                            resolves_conflict_id: None,
                        },
                    )
                    .map_err(|e| e.to_string())?;
                    self.store
                        .append_local(env)
                        .await
                        .map_err(|e| e.to_string())?;
                    self.evict_runtime(&cfg.scope_key());
                    self.coordinator.notify_priority_change();
                    self.publish_event(ServerPushEvent::StateChanged {
                        character_id: Some(cfg.scope_key()),
                    });
                    serde_json::json!({ "layer": layer_str, "revision": base_revision + 1 })
                }
                "update_character_policy" | "update_policy" => {
                    require_full_territory(caller, action)?;
                    let cfg = self.resolve_character_from_payload(&payload)?;
                    let uuid = cfg.resolved_uuid();
                    let core = self.store.load_core_state(uuid).await.map_err(|e| e.to_string())?;
                    require_owner_full_territory(caller, &core, action)?;

                    let policy: CharacterPolicy = serde_json::from_value(
                        payload
                            .get("policy")
                            .cloned()
                            .ok_or_else(|| "missing policy".to_string())?,
                    )
                    .map_err(|e| format!("invalid policy: {e}"))?;
                    let base_revision = payload
                        .get("base_revision")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "missing base_revision".to_string())?;
                    let auth_claim: CharacterAuthClaim = serde_json::from_value(
                        payload
                            .get("auth_claim")
                            .cloned()
                            .ok_or_else(|| "forbidden: missing root-signed auth_claim".to_string())?,
                    )
                    .map_err(|e| format!("forbidden: invalid auth_claim: {e}"))?;
                    let policy_signature: HybridSignature = serde_json::from_value(
                        payload
                            .get("policy_signature")
                            .cloned()
                            .ok_or_else(|| {
                                "forbidden: missing root-signed policy_signature".to_string()
                            })?,
                    )
                    .map_err(|e| format!("forbidden: invalid policy_signature: {e}"))?;

                    if base_revision != core.policy_revision {
                        return Err(format!(
                            "policy base_revision mismatch: expected {}, got {base_revision}",
                            core.policy_revision
                        ));
                    }
                    if policy.owner_user_id != core.policy.owner_user_id {
                        return Err(
                            "forbidden: policy updates cannot silently change owner_user_id"
                                .to_string(),
                        );
                    }
                    let owner_pk = self
                        .users
                        .lookup_verified_key(&core.policy.owner_user_id)
                        .or_else(|| core.owner_public_key.clone())
                        .ok_or_else(|| {
                            "forbidden: owner verifying key is not trusted".to_string()
                        })?;
                    let now_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    auth_claim
                        .verify(&owner_pk, now_ms)
                        .map_err(|e| format!("forbidden: invalid root auth_claim signature: {e}"))?;
                    let policy_bytes = policy_update_signing_bytes(uuid, base_revision, &policy);
                    owner_pk
                        .verify(&policy_bytes, &policy_signature)
                        .map_err(|e| {
                            format!("forbidden: invalid root policy_signature: {e}")
                        })?;

                    let device_id = self.config_snapshot().device_id;
                    let env = EventEnvelope::new(
                        Uuid::now_v7(),
                        uuid,
                        now_ms,
                        device_id,
                        EventPayload::CharacterPolicyUpdated {
                            policy,
                            base_revision,
                            auth_claim: Some(auth_claim),
                        },
                    )
                    .map_err(|e| format!("forbidden: {e}"))?;
                    core.validate_event(&env)
                        .map_err(|e| format!("forbidden: {e}"))?;
                    self.store
                        .append_local(env)
                        .await
                        .map_err(|e| e.to_string())?;
                    self.evict_runtime(&cfg.scope_key());
                    self.coordinator.notify_priority_change();
                    self.publish_event(ServerPushEvent::StateChanged {
                        character_id: Some(cfg.scope_key()),
                    });
                    serde_json::json!({
                        "character_uuid": uuid,
                        "policy_revision": base_revision + 1
                    })
                }
                "update_participants" => {
                    require_full_territory(caller, action)?;
                    let cfg = self.resolve_character_from_payload(&payload)?;
                    let uuid = cfg.resolved_uuid();
                    let (core, events) = self.store.load_state_and_events(uuid).await.map_err(|e| e.to_string())?;
                    require_owner_full_territory(caller, &core, action)?;

                    let experience_id: Uuid = serde_json::from_value(
                        payload
                            .get("experience_id")
                            .cloned()
                            .ok_or_else(|| "missing experience_id".to_string())?,
                    )
                    .map_err(|e| format!("invalid experience_id: {e}"))?;
                    let base_seq = payload
                        .get("base_seq")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "forbidden: missing participants base_seq".to_string())?;
                    let issued_at = payload
                        .get("issued_at")
                        .and_then(|v| v.as_i64())
                        .ok_or_else(|| "forbidden: missing participants issued_at".to_string())?;
                    let expires_at = match payload.get("expires_at") {
                        None | Some(serde_json::Value::Null) => None,
                        Some(v) => Some(
                            v.as_i64()
                                .ok_or_else(|| "invalid expires_at".to_string())?,
                        ),
                    };
                    let participants: BTreeSet<String> = serde_json::from_value(
                        payload
                            .get("participants")
                            .cloned()
                            .ok_or_else(|| "missing participants".to_string())?,
                    )
                    .map_err(|e| format!("invalid participants: {e}"))?;
                    let participants_signature: HybridSignature = serde_json::from_value(
                        payload
                            .get("participants_signature")
                            .cloned()
                            .ok_or_else(|| {
                                "forbidden: missing root-signed participants_signature".to_string()
                            })?,
                    )
                    .map_err(|e| format!("forbidden: invalid participants_signature: {e}"))?;

                    let exp = core
                        .experiences
                        .get(&experience_id)
                        .ok_or_else(|| format!("experience `{experience_id}` not found"))?;
                    if !matches!(exp.kind, ExperienceKind::Group) {
                        return Err(format!(
                            "forbidden: cannot modify participants of non-group experience `{experience_id}`"
                        ));
                    }

                    let current_seq = events
                        .iter()
                        .filter(|ev| {
                            !core.revoked_event_ids.contains(&ev.event_id)
                                && matches!(
                                    &ev.payload,
                                    EventPayload::ExperienceUpdated {
                                        experience_id: eid,
                                        participants: Some(_),
                                        ..
                                    } if *eid == experience_id
                                )
                        })
                        .count() as u64;
                    if base_seq != current_seq {
                        return Err(format!(
                            "forbidden: participants base_seq mismatch (expected {current_seq}, got {base_seq})"
                        ));
                    }

                    let now_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    if issued_at > now_ms + 300_000 {
                        return Err(
                            "forbidden: participants_signature issued_at is in the future"
                                .to_string(),
                        );
                    }
                    if let Some(exp_ts) = expires_at {
                        if exp_ts <= issued_at {
                            return Err(
                                "forbidden: participants_signature expires_at <= issued_at"
                                    .to_string(),
                            );
                        }
                        if now_ms >= exp_ts {
                            return Err("forbidden: participants_signature has expired".to_string());
                        }
                    }

                    let owner_pk = self
                        .users
                        .lookup_verified_key(&core.policy.owner_user_id)
                        .or_else(|| core.owner_public_key.clone())
                        .ok_or_else(|| {
                            "forbidden: owner verifying key is not trusted".to_string()
                        })?;
                    let sig_bytes = participants_update_signing_bytes(
                        uuid,
                        experience_id,
                        current_seq,
                        &exp.participants,
                        &participants,
                        issued_at,
                        expires_at,
                    );
                    owner_pk
                        .verify(&sig_bytes, &participants_signature)
                        .map_err(|e| {
                            format!("forbidden: invalid root participants_signature: {e}")
                        })?;

                    let device_id = self.config_snapshot().device_id;
                    let env = EventEnvelope::new(
                        Uuid::now_v7(),
                        uuid,
                        now_ms,
                        device_id,
                        EventPayload::ExperienceUpdated {
                            stream_tip: None,
                            source_endpoint: None,
                            experience_id,
                            title: None,
                            summary: None,
                            status: None,
                            participants: Some(participants),
                            tags: None,
                        },
                    )
                    .map_err(|e| format!("forbidden: {e}"))?;
                    core.validate_event(&env)
                        .map_err(|e| format!("forbidden: {e}"))?;
                    self.store
                        .append_local(env)
                        .await
                        .map_err(|e| e.to_string())?;
                    self.evict_runtime(&cfg.scope_key());
                    self.publish_event(ServerPushEvent::StateChanged {
                        character_id: Some(cfg.scope_key()),
                    });
                    serde_json::json!({
                        "experience_id": experience_id,
                        "participants_seq": current_seq + 1,
                        "updated": true
                    })
                }
                "get_active_stream" | "get_experience_stream" => {
                    let cfg = self.resolve_character_from_payload(&payload)?;
                    let uuid = cfg.resolved_uuid();
                    let core = self.store.load_core_state(uuid).await.map_err(|e| e.to_string())?;
                    if !core.policy.is_visible_user(&caller.user_id) {
                        return Err(format!(
                            "forbidden: character `{uuid}` is not visible to `{}`",
                            caller.user_id
                        ));
                    }
                    let device_id = self.config_snapshot().device_id;
                    let exp_id = match payload.get("experience_id").and_then(|v| v.as_str()) {
                        Some(raw) => {
                            let eid = Uuid::parse_str(raw).map_err(|e| e.to_string())?;
                            let visible = core
                                .experiences
                                .get(&eid)
                                .is_some_and(|exp| exp.is_visible_to(&caller.user_id, &core.policy));
                            if !visible {
                                return Err(format!(
                                    "forbidden: experience `{eid}` is not visible to `{}`",
                                    caller.user_id
                                ));
                            }
                            Some(eid)
                        }
                        None => {
                            if core.policy.is_owner(&caller.user_id) {
                                core.resolve_active_experience_for_device(&device_id)
                                    .filter(|eid| {
                                        core.experiences.get(eid).is_some_and(|exp| {
                                            exp.is_visible_to(&caller.user_id, &core.policy)
                                        })
                                    })
                            } else {
                                core.experiences
                                    .values()
                                    .filter(|exp| exp.is_visible_to(&caller.user_id, &core.policy))
                                    .max_by_key(|exp| (exp.last_active_at, exp.experience_id))
                                    .map(|exp| exp.experience_id)
                            }
                        }
                    };
                    let mut messages = Vec::new();
                    let mut revoked_event_ids = Vec::new();
                    if let Some(eid) = exp_id {
                        let stream = self
                            .store
                            .load_experience_stream(&uuid.to_string(), eid)
                            .await
                            .map_err(|e| e.to_string())?;
                        for ev in stream {
                            if core.revoked_event_ids.contains(&ev.event_id) {
                                revoked_event_ids.push(ev.event_id);
                                continue;
                            }
                            match ev.payload {
                                EventPayload::InputRecorded {
                                    origin: InputOrigin::UserClient,
                                    content,
                                    speaker_user_id,
                                    ..
                                } => {
                                    messages.push(serde_json::json!({
                                        "id": ev.event_id,
                                        "role": "user",
                                        "content": content,
                                        "speaker_user_id": speaker_user_id,
                                        "occurred_at": ev.occurred_at,
                                    }));
                                }
                                EventPayload::InputRecorded {
                                    origin: InputOrigin::ExternalTrigger,
                                    content,
                                    ..
                                } => {
                                    messages.push(serde_json::json!({
                                        "id": ev.event_id,
                                        "role": "trigger",
                                        "content": content,
                                        "occurred_at": ev.occurred_at,
                                    }));
                                }
                                EventPayload::AgentStepCompleted { outputs, .. } => {
                                    let mut reasoning = String::new();
                                    let mut text = String::new();
                                    for item in outputs {
                                        match item {
                                            ModelOutputItem::Reasoning { summary, .. } => {
                                                for s in summary {
                                                    if !reasoning.is_empty() {
                                                        reasoning.push('\n');
                                                    }
                                                    reasoning.push_str(&s);
                                                }
                                            }
                                            ModelOutputItem::Message { text: t } => {
                                                text.push_str(&t);
                                            }
                                            ModelOutputItem::ToolCall { .. } => {}
                                        }
                                    }
                                    if !text.is_empty() || !reasoning.is_empty() {
                                        messages.push(serde_json::json!({
                                            "id": ev.event_id,
                                            "role": "assistant",
                                            "content": text,
                                            "reasoning": reasoning,
                                            "occurred_at": ev.occurred_at,
                                        }));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    let limit = payload
                        .get("limit")
                        .and_then(|v| v.as_u64())
                        .map(|n| (n as usize).clamp(1, 200));
                    let before_id = payload
                        .get("before_id")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty());
                    let after_id = payload
                        .get("after_id")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty());

                    let total_count = messages.len();
                    let (page, has_more, incremental) = if let Some(after) = after_id {
                        if let Some(pos) = messages
                            .iter()
                            .rposition(|m| m.get("id").and_then(|v| v.as_str()) == Some(after))
                        {
                            let tail = messages[(pos + 1)..].to_vec();
                            (tail, pos > 0, true)
                        } else if let Some(lim) = limit {
                            let start = total_count.saturating_sub(lim);
                            (messages[start..].to_vec(), start > 0, false)
                        } else {
                            (messages, false, false)
                        }
                    } else if let Some(before) = before_id {
                        let end = messages
                            .iter()
                            .position(|m| m.get("id").and_then(|v| v.as_str()) == Some(before))
                            .unwrap_or(0);
                        let lim = limit.unwrap_or(40);
                        let start = end.saturating_sub(lim);
                        (messages[start..end].to_vec(), start > 0, false)
                    } else if let Some(lim) = limit {
                        let start = total_count.saturating_sub(lim);
                        (messages[start..].to_vec(), start > 0, false)
                    } else {
                        (messages, false, false)
                    };

                    serde_json::json!({
                        "character_uuid": uuid,
                        "character_id": cfg.scope_key(),
                        "experience_id": exp_id,
                        "messages": page,
                        "has_more": has_more,
                        "incremental": incremental,
                        "revoked_event_ids": revoked_event_ids,
                        "total_count": total_count,
                    })
                }
                "trigger_compact" => {
                    require_full_territory(caller, action)?;
                    let cfg = self.resolve_character_from_payload(&payload)?;
                    let uuid = cfg.resolved_uuid();
                    let core = self.store.load_core_state(uuid).await.map_err(|e| e.to_string())?;
                    require_owner_full_territory(caller, &core, action)?;

                    let scope = cfg.scope_key();
                    let rt_arc = self.get_or_load_runtime(&scope).await?;
                    let mut rt = rt_arc.lock().await;
                    let outcome = rt.compact_now(CompactTrigger::Manual, vec![]).await?;
                    self.publish_event(ServerPushEvent::StateChanged {
                        character_id: Some(scope),
                    });
                    serde_json::json!({ "outcome": format!("{outcome:?}") })
                }
                "trigger_dream" => {
                    require_full_territory(caller, action)?;
                    let cfg = self.resolve_character_from_payload(&payload)?;
                    let uuid = cfg.resolved_uuid();
                    let core = self.store.load_core_state(uuid).await.map_err(|e| e.to_string())?;
                    require_owner_full_territory(caller, &core, action)?;

                    let outcome = self.execute_character_dream(cfg).await.map_err(|err| {
                        match err {
                            DreamEntryError::LeaseBusy => {
                                "another device currently holds the Dreaming lease".to_string()
                            }
                            DreamEntryError::Cancelled => "dreaming was cancelled".to_string(),
                            DreamEntryError::Conflict(msg) => {
                                format!("dreaming conflict: {msg}")
                            }
                            DreamEntryError::Internal(msg) => msg,
                        }
                    })?;
                    serde_json::json!({ "outcome": format!("{outcome:?}") })
                }
                "phone_list_chats" => {
                    let chats = super::routes_phone::phone_list_chats(self, &caller.user_id)
                        .await
                        .map_err(|error| error.message)?;
                    serde_json::json!({ "chats": chats })
                }
                "phone_create_group" => {
                    super::routes_phone::phone_create_group(self, &caller.user_id, &payload)
                        .await
                        .map_err(|error| error.message)?
                }
                "phone_get_chat" => {
                    let channel_id = phone_payload_uuid(&payload, "channel_id")?;
                    let before = payload.get("before").and_then(Value::as_str);
                    let limit = match payload.get("limit") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(value)) => Some(value.clone()),
                        Some(Value::Number(value)) => Some(value.to_string()),
                        Some(_) => return Err("invalid `limit`".into()),
                    };
                    super::routes_phone::phone_get_chat(
                        self,
                        &caller.user_id,
                        channel_id,
                        before,
                        limit.as_deref(),
                    )
                    .await
                    .map_err(|error| error.message)?
                }
                "phone_upload_attachment" => {
                    super::routes_phone::upload_mobile_attachment(
                        self, &caller.user_id, &caller.device_id, payload,
                    ).await?
                }
                "phone_send_message" => {
                    let channel_id = phone_payload_uuid(&payload, "channel_id")?;
                    super::routes_phone::phone_send_message(
                        self,
                        &caller.user_id,
                        channel_id,
                        &payload,
                    )
                    .await
                    .map_err(|error| error.message)?
                }
                "phone_mark_read" => {
                    let channel_id = phone_payload_uuid(&payload, "channel_id")?;
                    super::routes_phone::phone_mark_read(
                        self,
                        &caller.user_id,
                        channel_id,
                        &payload,
                    )
                    .await
                    .map_err(|error| error.message)?
                }
                "phone_set_policy" => {
                    let channel_id = phone_payload_uuid(&payload, "channel_id")?;
                    super::routes_phone::phone_set_policy(
                        self,
                        &caller.user_id,
                        channel_id,
                        &payload,
                    )
                    .await
                    .map_err(|error| error.message)?
                }
                "phone_manage_group" => {
                    super::routes_phone::phone_manage_group(self, &caller.user_id, &payload)
                        .await
                        .map_err(|error| error.message)?
                }
                "phone_list_approvals" => {
                    let filter = payload.get("character_id").and_then(Value::as_str);
                    let approvals = super::routes_phone::phone_list_approvals(
                        self,
                        &caller.user_id,
                        filter,
                    )
                    .await
                    .map_err(|error| error.message)?;
                    serde_json::json!({ "approvals": approvals })
                }
                "phone_resolve_approval" => {
                    let request_id = phone_payload_uuid(&payload, "request_id")?;
                    super::routes_phone::phone_resolve_approval(
                        self,
                        &caller.user_id,
                        request_id,
                        &payload,
                    )
                    .await
                    .map_err(|error| error.message)?
                }
                "phone_wait_updates" => {
                    super::routes_phone::phone_wait_updates(self, &caller.user_id)
                        .await
                        .map_err(|error| error.message)?
                }
                "phone_deliver_invite" => {
                    super::routes_phone::phone_deliver_invite(self, caller, &payload)
                        .await
                        .map_err(|error| error.message)?
                }
                other => {
                    require_full_territory(caller, other)?;
                    return Err(format!("unknown client action `{other}`"));
                }
            };

            Ok(out.to_string())
        })
    }

    fn handle_chat_stream<'a>(
        &'a self,
        caller: &'a CallerIdentity,
        character_uuid: Uuid,
        experience_id: Option<Uuid>,
        content: &'a str,
        request_id: Option<Uuid>,
        event_tx: mpsc::Sender<RuntimeStreamEvent>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let cfg = self.resolve_character_by_uuid(character_uuid)?;
            let scope_key = cfg.scope_key();
            let core = self
                .store
                .load_core_state(character_uuid)
                .await
                .map_err(|e| e.to_string())?;

            if core.policy.owner_user_id.is_empty() {
                return Err(format!(
                    "forbidden: character `{character_uuid}` has no configured owner policy"
                ));
            }

            let target_exp_id = match experience_id {
                Some(exp_id) => {
                    let exp = core.experiences.get(&exp_id).ok_or_else(|| {
                        format!("forbidden: unknown experience `{exp_id}`")
                    })?;
                    let allowed = match &exp.kind {
                        ExperienceKind::Direct { peer_user_id } => {
                            core.policy.is_owner(&caller.user_id)
                                || (caller.user_id == *peer_user_id
                                    && core.policy.direct_chat_users.contains(&caller.user_id))
                        }
                        ExperienceKind::Group => {
                            core.policy.is_owner(&caller.user_id)
                                || (exp.participants.contains(&caller.user_id)
                                    && core.policy.group_members.get(&caller.user_id)
                                        == Some(&GroupAccessRole::Chat))
                        }
                    };
                    if !allowed {
                        return Err(format!(
                            "forbidden: user `{}` is not authorized to speak in experience `{exp_id}`",
                            caller.user_id
                        ));
                    }
                    Some(exp_id)
                }
                None => {
                    if !core.policy.can_direct_chat(&caller.user_id) {
                        return Err(format!(
                            "forbidden: user `{}` is not authorized for direct chat with character `{character_uuid}`",
                            caller.user_id
                        ));
                    }
                    if core.policy.is_owner(&caller.user_id) {
                        None
                    } else {
                        let existing_direct = core
                            .experiences
                            .values()
                            .filter(|exp| {
                                matches!(
                                    &exp.kind,
                                    ExperienceKind::Direct { peer_user_id }
                                        if peer_user_id == &caller.user_id
                                )
                            })
                            .max_by_key(|exp| (exp.last_active_at, exp.experience_id))
                            .map(|exp| exp.experience_id);
                        match existing_direct {
                            Some(id) => Some(id),
                            None => {
                                let new_id = Uuid::now_v7();
                                let now_ms = SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .map(|d| d.as_millis() as i64)
                                    .unwrap_or(0);
                                let device_id = self.config_snapshot().device_id;
                                let created = EventEnvelope::new(
                                    Uuid::now_v7(),
                                    character_uuid,
                                    now_ms,
                                    device_id,
                                    EventPayload::ExperienceCreated {
                                        category: crate::core::ExperienceCategory::Conversation,
                                        experience_id: new_id,
                                        title: None,
                                        summary: None,
                                        kind: ExperienceKind::Direct {
                                            peer_user_id: caller.user_id.clone(),
                                        },
                                        participants: BTreeSet::from([caller.user_id.clone()]),
                                        tags: BTreeSet::new(),
                                    },
                                )
                                .map_err(|e| e.to_string())?;
                                self.store
                                    .append_local(created)
                                    .await
                                    .map_err(|e| e.to_string())?;
                                Some(new_id)
                            }
                        }
                    }
                }
            };

            // Never inject an unscoped mobile message into another user's active turn.
            let direct = target_exp_id.or_else(|| {
                core.resolve_active_experience_for_device(&self.config_snapshot().device_id)
            });
            if let (Some(id), Some(exp_id)) = (request_id, direct)
                && self.try_enqueue_mid_turn_input(&scope_key, PendingInput {
                    experience_id: Some(exp_id),
                    speaker_user_id: caller.user_id.clone(),
                    text: content.to_owned(),
                    request_id: Some(id),
                })
            {
                let _ = event_tx.send(RuntimeStreamEvent::InputQueued {
                    text: content.to_owned(),
                }).await;
                // Queueing is not a durable receipt. After the running turn releases
                // the lock, the same request ID recovers the committed input or
                // delivers it normally if that turn stopped before injection.
            }

            let rt_arc = self.get_or_load_runtime(&scope_key).await?;
            let (tee_tx, mut tee_rx) = mpsc::channel::<RuntimeStreamEvent>(64);
            let forward_state = self.clone();
            let forward_cid = scope_key.clone();
            let forward_task = tokio::spawn(async move {
                while let Some(ev) = tee_rx.recv().await {
                    forward_state.publish_event(ServerPushEvent::CharacterStream {
                        character_id: forward_cid.clone(),
                        event: ev.clone(),
                    });
                    let _ = event_tx.send(ev).await;
                }
            });

            let mut rt = rt_arc.lock().await;
            let _ = rt.refresh_from_ledger().await;
            let res = match target_exp_id {
                Some(exp_id) => rt
                    .handle_experience_input_stream(
                        exp_id,
                        &caller.user_id,
                        content,
                        tee_tx,
                        request_id,
                    )
                    .await
                    .map(|_| ()),
                None => match request_id {
                    Some(id) => rt.handle_mobile_input(content.to_owned(), tee_tx, id).await,
                    None => rt.handle_user_input_stream(content, tee_tx).await.map(|_| ()),
                },
            };
            drop(rt);
            let _ = forward_task.await;
            self.publish_event(ServerPushEvent::StateChanged {
                character_id: Some(scope_key),
            });
            res
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        CharacterPolicy, ExperienceCategory, InputOrigin, ModelOutputItem,
    };
    use std::collections::BTreeSet;

    fn make(cid: Uuid, ts: i64, payload: EventPayload) -> EventEnvelope {
        EventEnvelope::new(Uuid::now_v7(), cid, ts, "mac", payload).unwrap()
    }

    #[test]
    fn interval_restart_skips_previous_tick_and_keeps_original_schedule() {
        let due = |now| due_interval_slot(5_000, 60_000, 90_000, now);
        assert_eq!(due(91_000), None);
        assert_eq!(due(124_999), None);
        assert_eq!(due(125_000), Some(2));
        assert_eq!(due_interval_slot(5_000, 60_000, 124_999, 127_000), Some(2));
    }

    #[test]
    fn dream_step_stream_events_do_not_keep_scheduler_awake() {
        let cid = Uuid::now_v7();
        let dream = Uuid::now_v7();
        let events = vec![
            make(
                cid,
                1,
                EventPayload::CharacterPolicyUpdated {
                    policy: CharacterPolicy::new("owner"),
                    base_revision: 0,
                    auth_claim: None,
                },
            ),
            make(
                cid,
                2,
                EventPayload::ExperienceCreated {
                    experience_id: dream,
                    title: Some("Dream".into()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: "owner".into(),
                    },
                    participants: BTreeSet::from(["owner".to_string()]),
                    tags: BTreeSet::new(),
                    category: ExperienceCategory::Dream,
                },
            ),
            make(
                cid,
                3,
                EventPayload::agent_step_completed(
                    dream,
                    "mock",
                    vec![ModelOutputItem::Message {
                        text: "dream trace".into(),
                    }],
                    vec![],
                )
                .unwrap(),
            ),
        ];
        let state = CoreState::fold(cid, &events);
        assert!(
            !has_undigested_dream_scope_work(&state, &events),
            "Dream-internal stream events must never schedule another Dreaming pass"
        );

        let chat = Uuid::now_v7();
        let mut with_chat = events;
        with_chat.push(make(
            cid,
            4,
            EventPayload::ExperienceCreated {
                experience_id: chat,
                title: Some("Chat".into()),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: "owner".into(),
                },
                participants: BTreeSet::from(["owner".to_string()]),
                tags: BTreeSet::new(),
                category: ExperienceCategory::Conversation,
            },
        ));
        with_chat.push(make(
            cid,
            5,
            EventPayload::InputRecorded {
                experience_id: chat,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some("owner".into()),
                content: "new conversation message".into(),
            },
        ));
        let state = CoreState::fold(cid, &with_chat);
        assert!(
            has_undigested_dream_scope_work(&state, &with_chat),
            "new Conversation stream events must still schedule Dreaming"
        );
    }
}
