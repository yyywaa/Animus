//! Debounced phone-message router. Watches committed channel messages, applies
//! per-character notification policies, batches per `(character, channel)`, and
//! wakes the owner-facing conversation through a mockable dispatcher.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::core::{
    ChannelKind, ChannelMessage, ChannelState, NotifyPolicy, PhoneState, participant_character,
};
use crate::runtime::plugin::BoxFuture;
use crate::storage::{StoreEventNotice, StoreHandle};

pub const DEFAULT_PHONE_DEBOUNCE_MS: u64 = 2_000;
pub const DEFAULT_PHONE_MAX_WAIT_MS: u64 = 5_000;
pub const DEFAULT_LONG_CHAT_REMINDER_THRESHOLD: usize = 8;
pub const DEFAULT_LONG_CHAT_RESET_GAP_MS: i64 = 30 * 60 * 1_000;
pub const PHONE_WAKE_LEASE_TTL_SECS: u64 = 30;

pub type LocalCharacterResolver = Arc<dyn Fn(&str) -> Option<Uuid> + Send + Sync>;

pub trait WakeLeaseAcquirer: Send + Sync {
    fn try_acquire<'a>(
        &'a self,
        character_uuid: Uuid,
        lease_key: &'a str,
        ttl_secs: u64,
    ) -> BoxFuture<'a, Result<bool, String>>;
}

pub trait PhoneWakeDispatcher: Send + Sync {
    fn dispatch_push<'a>(
        &'a self,
        character_id: &'a str,
        push_prompt: String,
    ) -> BoxFuture<'a, Result<(), String>>;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PhoneUiEvent {
    MessagePosted {
        channel_id: Uuid,
    },
    ChannelChanged {
        channel_id: Uuid,
    },
    ApprovalChanged {
        character_uuid: Uuid,
    },
    PhoneChanged {
        character_uuid: Uuid,
    },
}

#[derive(Clone, Debug)]
pub struct PhoneRouterConfig {
    pub debounce: Duration,
    pub max_wait: Duration,
    pub long_chat_reminder_threshold: usize,
    pub started_at_ms: Option<i64>,
}

impl Default for PhoneRouterConfig {
    fn default() -> Self {
        Self {
            debounce: Duration::from_millis(DEFAULT_PHONE_DEBOUNCE_MS),
            max_wait: Duration::from_millis(DEFAULT_PHONE_MAX_WAIT_MS),
            long_chat_reminder_threshold: DEFAULT_LONG_CHAT_REMINDER_THRESHOLD,
            started_at_ms: None,
        }
    }
}

struct PendingBatch {
    character_id: String,
    first_enqueued: Instant,
    last_enqueued: Instant,
    messages: Vec<ChannelMessage>,
}

struct PhoneRouterInner {
    store: StoreHandle,
    resolve_local_character: LocalCharacterResolver,
    lease: Arc<dyn WakeLeaseAcquirer>,
    dispatcher: Arc<dyn PhoneWakeDispatcher>,
    started_at_ms: i64,
    debounce: Duration,
    max_wait: Duration,
    long_chat_reminder_threshold: usize,
    pending: Mutex<BTreeMap<(Uuid, Uuid), PendingBatch>>,
    seen: Mutex<BTreeSet<Uuid>>,
    ui_tx: broadcast::Sender<PhoneUiEvent>,
}

/// Cloneable handle to the shared router state.
#[derive(Clone)]
pub struct PhoneRouter {
    inner: Arc<PhoneRouterInner>,
}

impl PhoneRouter {
    pub fn new(
        store: StoreHandle,
        resolve_local_character: LocalCharacterResolver,
        lease: Arc<dyn WakeLeaseAcquirer>,
        dispatcher: Arc<dyn PhoneWakeDispatcher>,
        config: PhoneRouterConfig,
    ) -> Self {
        let (ui_tx, _) = broadcast::channel(256);
        Self {
            inner: Arc::new(PhoneRouterInner {
                store,
                resolve_local_character,
                lease,
                dispatcher,
                started_at_ms: config.started_at_ms.unwrap_or_else(now_ms),
                debounce: config.debounce,
                max_wait: config.max_wait,
                long_chat_reminder_threshold: config.long_chat_reminder_threshold,
                pending: Mutex::new(BTreeMap::new()),
                seen: Mutex::new(BTreeSet::new()),
                ui_tx,
            }),
        }
    }

    pub fn started_at_ms(&self) -> i64 {
        self.inner.started_at_ms
    }

    pub fn subscribe_ui(&self) -> broadcast::Receiver<PhoneUiEvent> {
        self.inner.ui_tx.subscribe()
    }

    pub fn publish_ui(&self, event: PhoneUiEvent) {
        let _ = self.inner.ui_tx.send(event);
    }

    fn store(&self) -> &StoreHandle {
        &self.inner.store
    }

    /// Feeds one newly committed channel message into policy filtering and the
    /// per-channel debounce queues.
    pub async fn handle_message(
        &self,
        channel_id: Uuid,
        message: ChannelMessage,
    ) -> Result<(), String> {
        if message.occurred_at < self.inner.started_at_ms {
            return Ok(());
        }
        {
            let mut seen = self
                .inner
                .seen
                .lock()
                .map_err(|_| "phone router seen lock poisoned".to_string())?;
            if !seen.insert(message.event_id) {
                return Ok(());
            }
        }
        let Some(channel) = self
            .store()
            .load_channel_state(channel_id)
            .await
            .map_err(|e| format!("failed to load channel for phone router: {e}"))?
        else {
            return Ok(());
        };

        for member in &channel.members {
            if *member == message.sender {
                continue;
            }
            let Some(character_id) = member.strip_prefix("character:") else {
                continue;
            };
            let Some(character_uuid) = (self.inner.resolve_local_character)(character_id) else {
                continue;
            };
            let phone = self
                .store()
                .load_phone_state(character_uuid)
                .await
                .map_err(|e| format!("failed to load character phone state: {e}"))?;
            let policy = phone
                .tracked
                .get(&channel_id)
                .map(|tracked| tracked.policy)
                .unwrap_or_else(|| NotifyPolicy::default_for(channel.kind));
            let hits = match policy {
                NotifyPolicy::SpecialCare => true,
                NotifyPolicy::Normal => {
                    message.mentions.contains(member) || message.mention_all
                }
                NotifyPolicy::DoNotDisturb | NotifyPolicy::Muted => false,
            };
            if hits {
                self.enqueue(
                    character_uuid,
                    character_id.to_string(),
                    channel_id,
                    message.clone(),
                );
            }
        }
        Ok(())
    }

    /// Handles post-commit store notifications for local writes and synced
    /// remote events. This is the single production path that sees all sources.
    pub async fn handle_store_notice(&self, notice: StoreEventNotice) {
        match notice.event_type.as_str() {
            "channel" => {
                match self.store().load_channel_state(notice.character_uuid).await {
                    Ok(Some(channel)) => {
                        if let Some(message) = channel
                            .messages
                            .iter()
                            .find(|message| message.event_id == notice.event_id)
                            .cloned()
                        {
                            self.publish_ui(PhoneUiEvent::MessagePosted {
                                channel_id: notice.character_uuid,
                            });
                            let _ = self.handle_message(notice.character_uuid, message).await;
                        } else {
                            self.publish_ui(PhoneUiEvent::ChannelChanged {
                                channel_id: notice.character_uuid,
                            });
                        }
                    }
                    _ => {
                        self.publish_ui(PhoneUiEvent::ChannelChanged {
                            channel_id: notice.character_uuid,
                        });
                    }
                }
            }
            "phone" => {
                self.publish_ui(PhoneUiEvent::PhoneChanged {
                    character_uuid: notice.character_uuid,
                });
            }
            _ => {}
        }
    }

    pub async fn listen_store_events(&self, mut rx: broadcast::Receiver<StoreEventNotice>) {
        loop {
            match rx.recv().await {
                Ok(notice) => self.handle_store_notice(notice).await,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }

    /// Pushes an approval result back to the requesting character. A per-request
    /// lease prevents duplicate wakes when several nodes resolve the same request.
    pub async fn dispatch_approval_notice(
        &self,
        character_uuid: Uuid,
        character_id: &str,
        request_id: Uuid,
        prompt: String,
    ) {
        let lease_key = format!("phone-approval:{character_uuid}:{request_id}");
        match self
            .inner
            .lease
            .try_acquire(character_uuid, &lease_key, PHONE_WAKE_LEASE_TTL_SECS)
            .await
        {
            Ok(true) => {}
            Ok(false) => return,
            Err(err) => eprintln!("phone approval lease failed for {lease_key}: {err}"),
        }
        if let Err(err) = self
            .inner
            .dispatcher
            .dispatch_push(character_id, prompt)
            .await
        {
            eprintln!("phone approval dispatch failed for {character_id}: {err}");
        }
    }

    fn enqueue(
        &self,
        character_uuid: Uuid,
        character_id: String,
        channel_id: Uuid,
        message: ChannelMessage,
    ) {
        let now = Instant::now();
        let key = (character_uuid, channel_id);
        let mut pending = match self.inner.pending.lock() {
            Ok(guard) => guard,
            Err(_) => return,
        };
        if let Some(batch) = pending.get_mut(&key) {
            batch.last_enqueued = now;
            batch.messages.push(message);
            return;
        }
        pending.insert(
            key,
            PendingBatch {
                character_id,
                first_enqueued: now,
                last_enqueued: now,
                messages: vec![message],
            },
        );
        drop(pending);
        let router = self.clone();
        tokio::spawn(async move {
            router.run_debounce_timer(key).await;
        });
    }

    async fn run_debounce_timer(&self, key: (Uuid, Uuid)) {
        loop {
            let wait = {
                let Ok(pending) = self.inner.pending.lock() else {
                    return;
                };
                let Some(batch) = pending.get(&key) else {
                    return;
                };
                let now = Instant::now();
                let since_first = now.duration_since(batch.first_enqueued);
                if since_first >= self.inner.max_wait {
                    None
                } else {
                    let since_last = now.duration_since(batch.last_enqueued);
                    let debounce_remaining = self.inner.debounce.saturating_sub(since_last);
                    let max_remaining = self.inner.max_wait.saturating_sub(since_first);
                    let remaining = debounce_remaining.min(max_remaining);
                    if remaining.is_zero() {
                        None
                    } else {
                        Some(remaining)
                    }
                }
            };
            match wait {
                Some(duration) => tokio::time::sleep(duration).await,
                None => break,
            }
        }

        let batch = {
            let Ok(mut pending) = self.inner.pending.lock() else {
                return;
            };
            pending.remove(&key)
        };
        if let Some(batch) = batch {
            self.fire_batch(key, batch).await;
        }
    }

    async fn fire_batch(&self, key: (Uuid, Uuid), batch: PendingBatch) {
        let (character_uuid, channel_id) = key;
        let lease_key = format!("phone-wake:{character_uuid}:{channel_id}");
        match self
            .inner
            .lease
            .try_acquire(character_uuid, &lease_key, PHONE_WAKE_LEASE_TTL_SECS)
            .await
        {
            Ok(true) => {}
            Ok(false) => return,
            Err(err) => {
                eprintln!("phone wake lease failed for {lease_key}: {err}");
                return;
            }
        }

        let phone = match self.store().load_phone_state(character_uuid).await {
            Ok(phone) => phone,
            Err(err) => {
                eprintln!("phone router failed to reload phone state: {err}");
                return;
            }
        };
        let channel = match self.store().load_channel_state(channel_id).await {
            Ok(Some(channel)) => channel,
            Ok(None) => return,
            Err(err) => {
                eprintln!("phone router failed to reload channel state: {err}");
                return;
            }
        };
        let policy = phone
            .tracked
            .get(&channel_id)
            .map(|tracked| tracked.policy)
            .unwrap_or_else(|| NotifyPolicy::default_for(channel.kind));
        if !channel
            .members
            .contains(&participant_character(&batch.character_id))
        {
            return;
        }
        let messages = filter_unread(batch.messages, &phone, channel_id, &batch.character_id, policy);
        if messages.is_empty() {
            return;
        }
        let consecutive_agent_messages =
            count_consecutive_agent_messages(&channel.messages, DEFAULT_LONG_CHAT_RESET_GAP_MS);
        let owner_display_name = {
            let mut found = None;
            for member in &channel.members {
                if let Some(uid) = member.strip_prefix("user:") {
                    if let Ok(owner_phone) = self
                        .inner
                        .store
                        .load_phone_state(crate::core::owner_phone_uuid(uid))
                        .await
                    {
                        found = owner_phone.display_name;
                    }
                    break;
                }
            }
            found
        };
        let prompt = format_push_prompt(
            &channel,
            &batch.character_id,
            policy,
            &messages,
            consecutive_agent_messages >= self.inner.long_chat_reminder_threshold,
            owner_display_name.as_deref(),
        );
        if let Err(err) = self
            .inner
            .dispatcher
            .dispatch_push(&batch.character_id, prompt)
            .await
        {
            eprintln!("phone push dispatch failed for {}: {err}", batch.character_id);
        }
    }
}

fn filter_unread(
    messages: Vec<ChannelMessage>,
    phone: &PhoneState,
    channel_id: Uuid,
    character_id: &str,
    policy: NotifyPolicy,
) -> Vec<ChannelMessage> {
    if matches!(policy, NotifyPolicy::DoNotDisturb | NotifyPolicy::Muted) {
        return Vec::new();
    }
    let cursor = phone
        .tracked
        .get(&channel_id)
        .map(|tracked| {
            (
                tracked.last_read_at,
                tracked.last_read_event_id.unwrap_or_else(Uuid::nil),
            )
        })
        .unwrap_or((0, Uuid::nil()));
    let self_participant = participant_character(character_id);
    messages
        .into_iter()
        .filter(|message| (message.occurred_at, message.event_id) > cursor)
        .filter(|message| {
            policy != NotifyPolicy::Normal
                || message.mentions.contains(&self_participant)
                || message.mention_all
        })
        .collect()
}

fn format_push_prompt(
    channel: &ChannelState,
    character_id: &str,
    policy: NotifyPolicy,
    messages: &[ChannelMessage],
    long_chat_reminder: bool,
    owner_display_name: Option<&str>,
) -> String {
    let kind_label = match channel.kind {
        ChannelKind::Group => "群聊",
        ChannelKind::Direct => "私信",
    };
    let self_participant = participant_character(character_id);
    let name = match channel.kind {
        ChannelKind::Group => channel
            .name
            .clone()
            .unwrap_or_else(|| "未命名群聊".to_string()),
        ChannelKind::Direct => channel
            .members
            .iter()
            .find(|member| *member != &self_participant)
            .map(|member| short_participant(member, owner_display_name).to_string())
            .unwrap_or_else(|| "对方".to_string()),
    };
    let policy_label = match policy {
        NotifyPolicy::SpecialCare => "特别关心",
        NotifyPolicy::Normal => "普通",
        NotifyPolicy::DoNotDisturb => "免打扰",
        NotifyPolicy::Muted => "屏蔽",
    };
    let mut prompt = format!(
        "[手机消息提醒] {kind_label}「{name}」（channel_id: {}，你的推送设置：{policy_label}）收到 {} 条新消息：\n",
        channel.id,
        messages.len()
    );
    for message in messages {
        let sender = short_participant(&message.sender, owner_display_name);
        if message.attachments.is_empty() {
            prompt.push_str(&format!("- {sender}: {}\n", message.text));
        } else {
            let att_desc: Vec<String> = message
                .attachments
                .iter()
                .map(|att| {
                    let label = match att.kind {
                        crate::core::AttachmentKind::Image => "图片",
                        crate::core::AttachmentKind::Sticker => "表情包",
                        crate::core::AttachmentKind::File => "文件",
                    };
                    format!("[{label}: {}, {} B]", att.filename, att.size_bytes)
                })
                .collect();
            if message.text.trim().is_empty() {
                prompt.push_str(&format!("- {sender}: {}\n", att_desc.join(" ")));
            } else {
                prompt.push_str(&format!(
                    "- {sender}: {} {}\n",
                    message.text,
                    att_desc.join(" ")
                ));
            }
        }
    }
    if long_chat_reminder {
        prompt.push_str("提醒：你们聊了很多轮了，如果想说的已经说完了就道别吧。\n");
    }
    prompt.push_str(
        "\n提示：你可以用 phone 工具回复、翻看上下文或调整推送设置（若包含图片附件，调用 phone.read_messages 可查看图片；非多模态模型会自动降级为附件元信息）。如果处理完不需要转头向主人私聊汇报，请直接回复 [NO_REPLY] 结束本轮；只有当你确实想跟主人私聊说这件事时，才直接输出对主人说的话。",
    );
    prompt
}

fn count_consecutive_agent_messages(messages: &[ChannelMessage], reset_gap_ms: i64) -> usize {
    let mut count = 0usize;
    let mut newer_at: Option<i64> = None;
    for message in messages.iter().rev() {
        if !message.sender.starts_with("character:") {
            break;
        }
        if let Some(next_ts) = newer_at
            && next_ts.saturating_sub(message.occurred_at) > reset_gap_ms
        {
            break;
        }
        count += 1;
        newer_at = Some(message.occurred_at);
    }
    count
}

fn short_participant<'a>(participant: &'a str, owner_display_name: Option<&'a str>) -> &'a str {
    if let Some(rest) = participant.strip_prefix("user:") {
        if let Some(name) = owner_display_name.filter(|s| !s.trim().is_empty()) {
            return name;
        }
        if rest.starts_with("u1:") && rest.len() > 16 {
            return "主人";
        }
        return rest;
    }
    participant.strip_prefix("character:").unwrap_or(participant)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
