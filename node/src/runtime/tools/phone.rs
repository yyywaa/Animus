//! Built-in `core.phone` toolset for group channels and character direct messages.
//! Tools are thin I/O shells; all channel/phone state folds live in `core::phone`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::core::{
    AttachmentKind, ChannelAction, ChannelAttachment, ChannelKind, ChannelMessage, ChannelState,
    EventEnvelope, EventPayload, MemberApprovalKind, NotifyPolicy, PhoneAction, PhoneState,
    direct_channel_uuid, owner_phone_uuid, parse_mentions, participant_character,
    valid_group_name, valid_message_text,
};
use crate::runtime::plugin::{BoxFuture, CapabilitySpec, HostCapability, PluginRegistry};
use crate::storage::{StoreHandle, count_unread};

pub const CORE_PHONE_PLUGIN_ID: &str = "core.phone";

pub type PhoneEventCallback = Arc<dyn Fn(PhoneRuntimeNotice) + Send + Sync>;
pub type CharacterUuidResolver = Arc<dyn Fn(&str) -> Option<Uuid> + Send + Sync>;
pub type DisplayNamesProvider = Arc<dyn Fn() -> BTreeMap<String, String> + Send + Sync>;

#[derive(Clone, Debug)]
pub enum PhoneRuntimeNotice {
    MessagePosted {
        channel_id: Uuid,
        message: ChannelMessage,
    },
    ChannelChanged {
        channel_id: Uuid,
    },
    ApprovalRequested {
        character_uuid: Uuid,
        request_id: Uuid,
    },
    ApprovalResolved {
        character_uuid: Uuid,
        request_id: Uuid,
    },
    RemoteInviteNeeded {
        peer_character_id: String,
        channel_id: Uuid,
        channel_kind: ChannelKind,
        dek_version: u32,
        channel_dek: [u8; 32],
    },
}

#[derive(Clone)]
struct PhoneToolContext {
    character_uuid: Uuid,
    character_id: String,
    device_id: String,
    store: StoreHandle,
    callback: Option<PhoneEventCallback>,
    resolve_character_uuid: Option<CharacterUuidResolver>,
    display_names: Option<DisplayNamesProvider>,
    attachments_root: Option<PathBuf>,
}

impl PhoneToolContext {
    fn self_participant(&self) -> String {
        participant_character(&self.character_id)
    }

    fn notify(&self, notice: PhoneRuntimeNotice) {
        if let Some(callback) = &self.callback {
            callback(notice);
        }
    }

    fn resolve_peer_uuid(&self, character_id: &str) -> Uuid {
        self.resolve_character_uuid
            .as_ref()
            .and_then(|resolve| resolve(character_id))
            .unwrap_or_else(|| crate::legacy_character_uuid(character_id))
    }

    async fn phone_state(&self) -> Result<PhoneState, String> {
        self.store
            .load_phone_state(self.character_uuid)
            .await
            .map_err(|e| format!("failed to load phone state: {e}"))
    }

    async fn channel_state(&self, channel_id: Uuid) -> Result<ChannelState, String> {
        self.store
            .load_channel_state(channel_id)
            .await
            .map_err(|e| format!("failed to load channel: {e}"))?
            .ok_or_else(|| format!("unknown channel `{channel_id}`"))
    }

    async fn append_event(
        &self,
        stream_uuid: Uuid,
        payload: EventPayload,
    ) -> Result<(Uuid, i64), String> {
        let occurred_at = now_ms();
        let event = EventEnvelope::new(
            Uuid::now_v7(),
            stream_uuid,
            occurred_at,
            &self.device_id,
            payload,
        )
        .map_err(|e| e.to_string())?;
        let event_id = event.event_id;
        self.store
            .append_local(event)
            .await
            .map_err(|e| format!("failed to append phone event: {e}"))?;
        Ok((event_id, occurred_at))
    }

    async fn active_dek(&self, channel_id: Uuid) -> Result<(u32, [u8; 32]), String> {
        let vault = self
            .store
            .vault()
            .await
            .map_err(|e| format!("failed to access vault: {e}"))?;
        let guard = vault
            .read()
            .map_err(|_| "vault lock poisoned".to_string())?;
        guard
            .active_dek(channel_id)
            .map_err(|e| format!("channel key unavailable: {e}"))
    }

    async fn ensure_dek(&self, channel_id: Uuid) -> Result<(u32, [u8; 32]), String> {
        let vault = self
            .store
            .vault()
            .await
            .map_err(|e| format!("failed to access vault: {e}"))?;
        let mut guard = vault
            .write()
            .map_err(|_| "vault lock poisoned".to_string())?;
        guard
            .ensure_character_dek(channel_id)
            .map_err(|e| format!("failed to create channel key: {e}"))
    }

    async fn advance_read(
        &self,
        channel_id: Uuid,
        event_id: Uuid,
        occurred_at: i64,
    ) -> Result<(), String> {
        self.append_event(
            self.character_uuid,
            EventPayload::Phone {
                action: PhoneAction::ReadAdvanced {
                    channel_id,
                    last_read_event_id: event_id,
                    last_read_at: occurred_at,
                },
            },
        )
        .await?;
        Ok(())
    }

    async fn list_chats(&self, args: &Value) -> Result<Value, String> {
        let kind = args.get("kind").and_then(Value::as_str).unwrap_or("all");
        if !matches!(kind, "all" | "group" | "direct") {
            return Err("`kind` must be one of all, group, direct".into());
        }
        let unread_only = bool_arg(args, "unread_only", false)?;
        let include_members = bool_arg(args, "include_members", false)?;
        let include_muted = bool_arg(args, "include_muted", false)?;
        let phone = self.phone_state().await?;
        let self_participant = self.self_participant();
        let mut chats = Vec::new();
        for (&channel_id, tracked) in &phone.tracked {
            if !include_muted && tracked.policy == NotifyPolicy::Muted {
                continue;
            }
            if (kind == "group" && tracked.channel_kind != ChannelKind::Group)
                || (kind == "direct" && tracked.channel_kind != ChannelKind::Direct)
            {
                continue;
            }
            let Some(channel) = self
                .store
                .load_channel_state(channel_id)
                .await
                .map_err(|e| format!("failed to load channel: {e}"))?
            else {
                continue;
            };
            let unread_count = count_unread(&channel, tracked, &self_participant);
            if unread_only && unread_count == 0 {
                continue;
            }
            let last_message = channel.messages.last().map(|message| {
                json!({
                    "sender": message.sender,
                    "text": message.text,
                    "occurred_at": message.occurred_at,
                })
            });
            let sort_time = channel
                .messages
                .last()
                .map(|message| message.occurred_at)
                .unwrap_or(channel.updated_at);
            let mut chat = json!({
                "channel_id": channel_id,
                "kind": channel.kind,
                "policy": tracked.policy,
                "unread_count": unread_count,
            });
            if let Some(name) = channel.name {
                chat["name"] = json!(name);
            }
            if let Some(last) = last_message {
                chat["last_message"] = last;
            }
            if include_members || channel.kind == ChannelKind::Direct {
                chat["members"] = json!(channel.members);
            }
            if include_members {
                chat["admin"] = json!(channel.admin);
            }
            chats.push((sort_time, channel.updated_at, chat));
        }
        chats.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
        let chats: Vec<Value> = chats.into_iter().map(|(_, _, value)| value).collect();
        Ok(json!({ "chats": chats }))
    }

    async fn read_messages(&self, args: &Value) -> Result<Value, String> {
        let channel_id = uuid_arg(args, "channel_id")?;
        let channel = self.channel_state(channel_id).await?;
        let self_participant = self.self_participant();
        if !channel.members.contains(&self_participant) {
            return Err("you are not a member of this channel".into());
        }
        let phone = self.phone_state().await?;
        let tracked = phone
            .tracked
            .get(&channel_id)
            .ok_or_else(|| "channel is not tracked in your phone".to_string())?;
        let mode = args.get("mode").and_then(Value::as_str).unwrap_or("unread");
        if !matches!(mode, "unread" | "recent" | "before") {
            return Err("`mode` must be one of unread, recent, before".into());
        }
        let limit = match args.get("limit") {
            None | Some(Value::Null) => 20usize,
            Some(value) => value
                .as_u64()
                .ok_or_else(|| "`limit` must be an integer".to_string())? as usize,
        };
        if !(1..=50).contains(&limit) {
            return Err("`limit` must be between 1 and 50".into());
        }
        let mark_read = bool_arg(args, "mark_read", true)?;

        let (page, has_more): (Vec<ChannelMessage>, bool) = match mode {
            "unread" => {
                let cursor = (
                    tracked.last_read_at,
                    tracked.last_read_event_id.unwrap_or_else(Uuid::nil),
                );
                let matching: Vec<ChannelMessage> = channel
                    .messages
                    .iter()
                    .filter(|message| {
                        message.sender != self_participant
                            && (message.occurred_at, message.event_id) > cursor
                    })
                    .cloned()
                    .collect();
                let has_more = matching.len() > limit;
                (matching.into_iter().take(limit).collect(), has_more)
            }
            "recent" => {
                let start = channel.messages.len().saturating_sub(limit);
                (channel.messages[start..].to_vec(), start > 0)
            }
            _ => {
                let before_id = uuid_arg(args, "before_event_id")?;
                let index = channel
                    .messages
                    .iter()
                    .position(|message| message.event_id == before_id)
                    .ok_or_else(|| "`before_event_id` is not a message in this channel".to_string())?;
                let start = index.saturating_sub(limit);
                (channel.messages[start..index].to_vec(), start > 0)
            }
        };

        if mark_read
            && let Some(last) = page.last()
        {
            self.advance_read(channel_id, last.event_id, last.occurred_at)
                .await?;
            self.notify(PhoneRuntimeNotice::ChannelChanged { channel_id });
        }
        let mut owner_display_name: Option<String> = None;
        for member in &channel.members {
            if let Some(uid) = member.strip_prefix("user:") {
                if let Ok(owner_phone) = self.store.load_phone_state(owner_phone_uuid(uid)).await {
                    owner_display_name = owner_phone.display_name;
                }
                break;
            }
        }
        let mut messages = Vec::new();
        let mut media_items = Vec::new();
        // Prefer recent images, then restore message order before attaching them.
        for msg in page.iter().rev() {
            let mut item = message_json(
                msg,
                owner_display_name.as_deref(),
                self.attachments_root.as_deref(),
                channel_id,
            );
            let mut images = Vec::new();
            for (i, attachment) in msg.attachments.iter().enumerate() {
                if !matches!(
                    attachment.kind,
                    AttachmentKind::Image | AttachmentKind::Sticker
                ) {
                    continue;
                }
                let att = &mut item["attachments"][i];
                att["attached"] = json!(false);
                if media_items.len() + images.len() >= 4 {
                    continue;
                }
                let Some(path) = att["local_path"].as_str() else {
                    continue;
                };
                let Ok(bytes) = std::fs::read(path) else {
                    continue;
                };
                if bytes.len() > 4 * 1024 * 1024 {
                    continue;
                }
                let mime = &attachment.mime_type;
                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                images.push(json!({
                    "kind": "image", "mime_type": mime, "bytes": bytes.len(),
                    "source_path": path, "data_url": format!("data:{mime};base64,{b64}"),
                }));
                att["attached"] = json!(true);
            }
            media_items.extend(images.into_iter().rev());
            messages.push(item);
        }
        messages.reverse();
        media_items.reverse();
        let mut out = json!({ "messages": messages, "has_more": has_more });
        if !media_items.is_empty() {
            out["__animus_media"] = Value::Array(media_items);
        }
        Ok(out)
    }

    async fn send_message(&self, args: &Value) -> Result<Value, String> {
        let channel_id = uuid_arg(args, "channel_id")?;
        let text = args
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let explicit_mentions = string_array_arg(args, "mentions")?;
        let explicit_all = bool_arg(args, "mention_all", false)?;
        let file_paths = string_array_arg(args, "file_paths")?;
        let mut attachments = Vec::new();
        if !file_paths.is_empty() {
            let root = self
                .attachments_root
                .as_ref()
                .ok_or_else(|| "attachments storage not configured".to_string())?;
            let dir = root.join(channel_id.to_string());
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("failed to prepare attachments dir: {e}"))?;
            for raw_path in file_paths.into_iter().take(8) {
                let src = PathBuf::from(&raw_path);
                let bytes = std::fs::read(&src)
                    .map_err(|e| format!("failed to read `{raw_path}`: {e}"))?;
                if bytes.len() > 15 * 1024 * 1024 {
                    return Err(format!("file `{raw_path}` exceeds 15 MiB limit"));
                }
                let filename = src
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("attachment")
                    .to_string();
                let (kind, mime_type) = guess_attachment_kind_and_mime(&filename);
                let attachment_id = Uuid::now_v7();
                let safe_name: String = filename
                    .chars()
                    .map(|c| if c.is_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' })
                    .collect();
                let storage_key = format!("{attachment_id}_{safe_name}");
                std::fs::write(dir.join(&storage_key), &bytes)
                    .map_err(|e| format!("failed to store attachment: {e}"))?;
                attachments.push(ChannelAttachment {
                    attachment_id,
                    kind,
                    filename,
                    mime_type: mime_type.to_string(),
                    size_bytes: bytes.len() as u64,
                    storage_key: Some(storage_key),
                });
            }
        }
        let message = self
            .send_message_inner(channel_id, text, &explicit_mentions, explicit_all, attachments)
            .await?;
        Ok(json!({
            "event_id": message.event_id,
            "accepted": true,
        }))
    }

    async fn send_message_inner(
        &self,
        channel_id: Uuid,
        text: String,
        explicit_mentions: &[String],
        explicit_all: bool,
        attachments: Vec<ChannelAttachment>,
    ) -> Result<ChannelMessage, String> {
        let channel = self.channel_state(channel_id).await?;
        let self_participant = self.self_participant();
        if channel.dissolved {
            return Err("channel is dissolved".into());
        }
        if !channel.members.contains(&self_participant) {
            return Err("you are not a member of this channel".into());
        }
        if attachments.is_empty() && !valid_message_text(&text) {
            return Err("message text must be non-blank and at most 12000 bytes".into());
        }
        let mut display_names = self
            .display_names
            .as_ref()
            .map(|f| f())
            .unwrap_or_default();
        for member in &channel.members {
            if let Some(uid) = member.strip_prefix("user:")
                && let Ok(owner_phone) = self.store.load_phone_state(owner_phone_uuid(uid)).await
                && let Some(name) = owner_phone.display_name
            {
                display_names.insert(member.clone(), name);
            }
        }
        let (parsed_mentions, parsed_all) =
            parse_mentions(&text, &channel.members, &display_names);
        let mut matched: BTreeSet<String> = parsed_mentions.into_iter().collect();
        for raw in explicit_mentions {
            let candidate = normalize_participant(raw);
            if !channel.members.contains(&candidate) {
                return Err(format!("mention `{raw}` is not a member of this channel"));
            }
            matched.insert(candidate);
        }
        let mentions: Vec<String> = channel
            .members
            .iter()
            .filter(|member| matched.contains(member.as_str()))
            .cloned()
            .collect();
        let mention_all = parsed_all || explicit_all;

        let (event_id, occurred_at) = self
            .append_event(
                channel_id,
                EventPayload::Channel {
                    action: ChannelAction::MessagePosted {
                        sender: self_participant.clone(),
                        text: text.clone(),
                        mentions: mentions.clone(),
                        mention_all,
                        attachments: attachments.clone(),
                    },
                },
            )
            .await?;
        self.advance_read(channel_id, event_id, occurred_at).await?;
        let message = ChannelMessage {
            event_id,
            occurred_at,
            sender: self_participant,
            text,
            mentions,
            mention_all,
            attachments,
        };
        self.notify(PhoneRuntimeNotice::MessagePosted {
            channel_id,
            message: message.clone(),
        });
        Ok(message)
    }

    async fn start_direct(&self, args: &Value) -> Result<Value, String> {
        let raw_peer = args
            .get("peer_character_id")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing string `peer_character_id`".to_string())?;
        let peer_id = raw_peer.strip_prefix("character:").unwrap_or(raw_peer);
        if peer_id.trim().is_empty() {
            return Err("`peer_character_id` must not be empty".into());
        }
        if peer_id == self.character_id {
            return Err("cannot start a direct chat with yourself".into());
        }
        let initial_text = args
            .get("initial_text")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(text) = &initial_text
            && !valid_message_text(text)
        {
            return Err("initial_text must be non-blank and at most 12000 bytes".into());
        }

        let self_participant = self.self_participant();
        let peer_participant = participant_character(peer_id);
        let channel_id = direct_channel_uuid(&self_participant, &peer_participant);
        let existing = self.store.load_channel_state(channel_id).await.map_err(|e| e.to_string())?;
        let created = existing.is_none();
        let (dek_version, channel_dek) = if created {
            self.ensure_dek(channel_id).await?
        } else {
            self.active_dek(channel_id).await?
        };
        if let Some(channel) = &existing
            && !channel.members.contains(&self_participant)
        {
            return Err("you are not a member of this direct channel".into());
        }
        if created {
            self.append_event(
                channel_id,
                EventPayload::Channel {
                    action: ChannelAction::Created {
                        channel_kind: ChannelKind::Direct,
                        name: None,
                        creator: self_participant.clone(),
                        members: vec![self_participant.clone(), peer_participant.clone()],
                    },
                },
            )
            .await?;
        }

        let self_phone = self.phone_state().await?;
        if !self_phone.tracked.contains_key(&channel_id) {
            self.append_event(
                self.character_uuid,
                EventPayload::Phone {
                    action: PhoneAction::ChannelTracked {
                        channel_id,
                        channel_kind: ChannelKind::Direct,
                        dek_version,
                        channel_dek,
                    },
                },
            )
            .await?;
        }
        let peer_uuid = self.resolve_peer_uuid(peer_id);
        let mut peer_tracked = false;
        let peer_has_dek = {
            let vault = self
                .store
                .vault()
                .await
                .map_err(|e| format!("failed to access vault: {e}"))?;
            let guard = vault
                .read()
                .map_err(|_| "vault lock poisoned".to_string())?;
            guard.active_dek(peer_uuid).is_ok()
        };
        if peer_has_dek {
            let peer_phone = self
                .store
                .load_phone_state(peer_uuid)
                .await
                .map_err(|e| format!("failed to load peer phone state: {e}"))?;
            if !peer_phone.tracked.contains_key(&channel_id) {
                self.append_event(
                    peer_uuid,
                    EventPayload::Phone {
                        action: PhoneAction::ChannelTracked {
                            channel_id,
                            channel_kind: ChannelKind::Direct,
                            dek_version,
                            channel_dek,
                        },
                    },
                )
                .await?;
            }
            peer_tracked = true;
        } else {
            self.notify(PhoneRuntimeNotice::RemoteInviteNeeded {
                peer_character_id: peer_id.to_string(),
                channel_id,
                channel_kind: ChannelKind::Direct,
                dek_version,
                channel_dek,
            });
        }
        if created {
            self.notify(PhoneRuntimeNotice::ChannelChanged { channel_id });
        }
        if let Some(text) = initial_text {
            self.send_message_inner(channel_id, text, &[], false, Vec::new())
                .await?;
        }
        Ok(json!({
            "channel_id": channel_id,
            "created": created,
            "peer_tracked": peer_tracked,
        }))
    }

    async fn set_notify_policy(&self, args: &Value) -> Result<Value, String> {
        let channel_id = uuid_arg(args, "channel_id")?;
        let policy = match args
            .get("policy")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing string `policy`".to_string())?
        {
            "special_care" => NotifyPolicy::SpecialCare,
            "normal" => NotifyPolicy::Normal,
            "dnd" | "do_not_disturb" => NotifyPolicy::DoNotDisturb,
            "muted" => NotifyPolicy::Muted,
            other => {
                return Err(format!(
                    "invalid policy `{other}`: expected special_care, normal, dnd, or muted"
                ));
            }
        };
        let phone = self.phone_state().await?;
        if !phone.tracked.contains_key(&channel_id) {
            return Err("channel is not tracked in your phone".into());
        }
        self.append_event(
            self.character_uuid,
            EventPayload::Phone {
                action: PhoneAction::PolicyUpdated { channel_id, policy },
            },
        )
        .await?;
        self.notify(PhoneRuntimeNotice::ChannelChanged { channel_id });
        Ok(json!({ "ok": true }))
    }

    async fn manage_group(&self, args: &Value) -> Result<Value, String> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing string `action`".to_string())?;
        let reason = args
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_string);
        let self_participant = self.self_participant();

        if action == "create" {
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| "`create` requires string `name`".to_string())?
                .to_string();
            if !valid_group_name(&name) {
                return Err("group name must be non-blank and at most 128 bytes".into());
            }
            let mut targets = Vec::new();
            let mut seen = BTreeSet::new();
            for raw in string_array_arg(args, "members")? {
                let normalized = normalize_participant(&raw);
                if normalized != self_participant && seen.insert(normalized.clone()) {
                    targets.push(normalized);
                }
            }
            if targets.is_empty() {
                return Err("`create` requires at least one target member".into());
            }
            let request_id = Uuid::now_v7();
            self.append_event(
                self.character_uuid,
                EventPayload::Phone {
                    action: PhoneAction::MemberApprovalRequested {
                        request_id,
                        action: MemberApprovalKind::CreateGroup,
                        channel_id: None,
                        group_name: name,
                        target_members: targets,
                        reason,
                    },
                },
            )
            .await?;
            self.notify(PhoneRuntimeNotice::ApprovalRequested {
                character_uuid: self.character_uuid,
                request_id,
            });
            return Ok(pending_approval_json(request_id));
        }

        let channel_id = uuid_arg(args, "channel_id")?;
        let channel = self.channel_state(channel_id).await?;
        if channel.kind != ChannelKind::Group {
            return Err("group management requires a group channel".into());
        }
        if action == "add_member" {
            if channel.dissolved {
                return Err("channel is dissolved".into());
            }
            if channel.admin.as_deref() != Some(self_participant.as_str()) {
                return Err("only the group admin can add members".into());
            }
            let group_name = channel
                .name
                .clone()
                .filter(|name| valid_group_name(name))
                .ok_or_else(|| "group has no valid name".to_string())?;
            let mut raw_members = string_array_arg(args, "members")?;
            if let Some(member) = args.get("member").and_then(Value::as_str) {
                raw_members.push(member.to_string());
            }
            let mut targets = Vec::new();
            let mut seen = BTreeSet::new();
            for raw in raw_members {
                let normalized = normalize_participant(&raw);
                if channel.members.contains(&normalized) || normalized == self_participant {
                    continue;
                }
                if seen.insert(normalized.clone()) {
                    targets.push(normalized);
                }
            }
            if targets.is_empty() {
                return Err("no new target members to add".into());
            }
            let request_id = Uuid::now_v7();
            self.append_event(
                self.character_uuid,
                EventPayload::Phone {
                    action: PhoneAction::MemberApprovalRequested {
                        request_id,
                        action: MemberApprovalKind::AddMember,
                        channel_id: Some(channel_id),
                        group_name,
                        target_members: targets,
                        reason,
                    },
                },
            )
            .await?;
            self.notify(PhoneRuntimeNotice::ApprovalRequested {
                character_uuid: self.character_uuid,
                request_id,
            });
            return Ok(pending_approval_json(request_id));
        }

        if channel.dissolved {
            return Err("channel is dissolved".into());
        }
        let option_participant = |key: &str| -> Result<Option<String>, String> {
            match args.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(raw)) => Ok(Some(normalize_participant(raw))),
                Some(_) => Err(format!("`{key}` must be a string")),
            }
        };
        match action {
            "remove_member" => {
                if channel.admin.as_deref() != Some(self_participant.as_str()) {
                    return Err("only the group admin can remove members".into());
                }
                let member = args
                    .get("member")
                    .and_then(Value::as_str)
                    .map(normalize_participant)
                    .ok_or_else(|| "`remove_member` requires string `member`".to_string())?;
                if member == self_participant {
                    return Err("use `leave` to leave the group".into());
                }
                if !channel.members.contains(&member) {
                    return Err("member is not in this group".into());
                }
                self.append_event(
                    channel_id,
                    EventPayload::Channel {
                        action: ChannelAction::MemberRemoved {
                            actor: self_participant,
                            member,
                            next_admin: option_participant("next_admin")?,
                        },
                    },
                )
                .await?;
            }
            "leave" => {
                if !channel.members.contains(&self_participant) {
                    return Err("you are not a member of this group".into());
                }
                let next_admin = option_participant("next_admin")?;
                if channel.admin.as_deref() == Some(self_participant.as_str())
                    && channel.members.len() > 1
                {
                    let remaining: Vec<&String> = channel
                        .members
                        .iter()
                        .filter(|member| *member != &self_participant)
                        .collect();
                    let Some(next) = next_admin.as_ref() else {
                        return Err("admin must specify `next_admin` before leaving".into());
                    };
                    if !remaining.iter().any(|member| *member == next) {
                        return Err("`next_admin` must be a remaining member".into());
                    }
                }
                self.append_event(
                    channel_id,
                    EventPayload::Channel {
                        action: ChannelAction::MemberRemoved {
                            actor: self_participant.clone(),
                            member: self_participant,
                            next_admin,
                        },
                    },
                )
                .await?;
                self.append_event(
                    self.character_uuid,
                    EventPayload::Phone {
                        action: PhoneAction::ChannelUntracked { channel_id },
                    },
                )
                .await?;
            }
            "rename" => {
                if channel.admin.as_deref() != Some(self_participant.as_str()) {
                    return Err("only the group admin can rename the group".into());
                }
                let name = args
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "`rename` requires string `name`".to_string())?
                    .to_string();
                if !valid_group_name(&name) {
                    return Err("group name must be non-blank and at most 128 bytes".into());
                }
                self.append_event(
                    channel_id,
                    EventPayload::Channel {
                        action: ChannelAction::Renamed {
                            actor: self_participant,
                            name,
                        },
                    },
                )
                .await?;
            }
            "transfer_admin" => {
                if channel.admin.as_deref() != Some(self_participant.as_str()) {
                    return Err("only the group admin can transfer admin".into());
                }
                let new_admin = args
                    .get("new_admin")
                    .and_then(Value::as_str)
                    .map(normalize_participant)
                    .ok_or_else(|| "`transfer_admin` requires string `new_admin`".to_string())?;
                if !channel.members.contains(&new_admin) {
                    return Err("`new_admin` must be a member of this group".into());
                }
                self.append_event(
                    channel_id,
                    EventPayload::Channel {
                        action: ChannelAction::AdminTransferred {
                            actor: self_participant,
                            new_admin,
                        },
                    },
                )
                .await?;
            }
            "dissolve" => {
                if channel.admin.as_deref() != Some(self_participant.as_str()) {
                    return Err("only the group admin can dissolve the group".into());
                }
                self.append_event(
                    channel_id,
                    EventPayload::Channel {
                        action: ChannelAction::Dissolved {
                            actor: self_participant,
                        },
                    },
                )
                .await?;
            }
            other => return Err(format!("unknown group action `{other}`")),
        }
        self.notify(PhoneRuntimeNotice::ChannelChanged { channel_id });
        Ok(json!({ "ok": true }))
    }
}

fn pending_approval_json(request_id: Uuid) -> Value {
    json!({
        "status": "pending_owner_approval",
        "request_id": request_id,
        "message": "群聊属于开放上下文环境，已向主人发送确认卡片，等待主人点击确认后生效。",
    })
}

fn guess_attachment_kind_and_mime(filename: &str) -> (AttachmentKind, &'static str) {
    let ext = filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => (AttachmentKind::Image, "image/png"),
        "jpg" | "jpeg" => (AttachmentKind::Image, "image/jpeg"),
        "gif" => (AttachmentKind::Image, "image/gif"),
        "webp" => (AttachmentKind::Image, "image/webp"),
        "pdf" => (AttachmentKind::File, "application/pdf"),
        "txt" | "md" => (AttachmentKind::File, "text/plain"),
        "json" => (AttachmentKind::File, "application/json"),
        _ => (AttachmentKind::File, "application/octet-stream"),
    }
}

fn message_json(
    message: &ChannelMessage,
    owner_display_name: Option<&str>,
    attachments_root: Option<&std::path::Path>,
    channel_id: Uuid,
) -> Value {
    let attachments: Vec<Value> = message
        .attachments
        .iter()
        .map(|att| {
            let local_path = attachments_root.and_then(|root| {
                att.storage_key
                    .as_ref()
                    .map(|k| root.join(channel_id.to_string()).join(k))
                    .filter(|path| path.is_file())
            });
            json!({
                "attachment_id": att.attachment_id,
                "kind": att.kind,
                "filename": att.filename,
                "mime_type": att.mime_type,
                "size_bytes": att.size_bytes,
                "local_path": local_path,
            })
        })
        .collect();
    let mut result = json!({
        "event_id": message.event_id,
        "sender": message.sender,
        "text": message.text,
        "occurred_at": message.occurred_at,
    });
    if !attachments.is_empty() {
        result["attachments"] = Value::Array(attachments);
    }
    if message.sender.starts_with("user:") {
        result["sender_name"] = json!(owner_display_name.unwrap_or("主人"));
    }
    if !message.mentions.is_empty() {
        result["mentions"] = json!(message.mentions);
    }
    if message.mention_all {
        result["mention_all"] = json!(true);
    }
    result
}

fn normalize_participant(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("character:") || trimmed.starts_with("user:") {
        trimmed.to_string()
    } else {
        participant_character(trimmed)
    }
}

fn uuid_arg(args: &Value, key: &str) -> Result<Uuid, String> {
    let raw = args
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing string `{key}`"))?;
    Uuid::parse_str(raw).map_err(|e| format!("invalid `{key}`: {e}"))
}

fn bool_arg(args: &Value, key: &str, default: bool) -> Result<bool, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(format!("`{key}` must be a boolean")),
    }
}

fn string_array_arg(args: &Value, key: &str) -> Result<Vec<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("`{key}` must contain only strings"))
            })
            .collect(),
        Some(_) => Err(format!("`{key}` must be an array of strings")),
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[derive(Clone, Copy)]
enum PhoneToolKind {
    ListChats,
    ReadMessages,
    SendMessage,
    StartDirect,
    SetNotifyPolicy,
    ManageGroup,
}

struct PhoneTool {
    ctx: PhoneToolContext,
    kind: PhoneToolKind,
}

impl HostCapability for PhoneTool {
    fn spec(&self) -> CapabilitySpec {
        let (name, signature, description) = match self.kind {
            PhoneToolKind::ListChats => (
                "phone.list_chats",
                "{ kind?: 'all'|'group'|'direct', unread_only?: boolean, include_muted?: boolean, include_members?: boolean } -> { chats: [...] }",
                "List your tracked group chats and character DMs with policy and unread count. Set include_members for group rosters and admins.",
            ),
            PhoneToolKind::ReadMessages => (
                "phone.read_messages",
                "{ channel_id: string, mode?: 'unread'|'recent'|'before', before_event_id?: string, limit?: number, mark_read?: boolean } -> { ... }",
                "Read messages from a tracked channel. image_index identifies the 1-based image in this tool run. attached=false means unavailable. Unread is the default and advances your read cursor.",
            ),
            PhoneToolKind::SendMessage => (
                "phone.send_message",
                "{ channel_id: string, text: string, mentions?: string[], mention_all?: boolean } -> { event_id, accepted }",
                "Post a message to a group or direct channel you belong to, merging @mentions in the text.",
            ),
            PhoneToolKind::StartDirect => (
                "phone.start_direct",
                "{ peer_character_id: string, initial_text?: string } -> { channel_id }",
                "Open or create the deterministic 1:1 channel with another character, optionally sending the first message.",
            ),
            PhoneToolKind::SetNotifyPolicy => (
                "phone.set_notify_policy",
                "{ channel_id: string, policy: 'special_care'|'normal'|'dnd'|'muted' } -> { ok: true }",
                "Change how new messages in one channel notify you.",
            ),
            PhoneToolKind::ManageGroup => (
                "phone.manage_group",
                "{ action: 'create'|'add_member'|'remove_member'|'rename'|'transfer_admin'|'leave'|'dissolve', ... }",
                "Manage groups. Creating a group or adding a member requests owner approval and does not change the group yet.",
            ),
        };
        CapabilitySpec {
            name: name.into(),
            signature: signature.into(),
            description: description.into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.ctx.clone();
        let kind = self.kind;
        Box::pin(async move {
            match kind {
                PhoneToolKind::ListChats => ctx.list_chats(&args).await,
                PhoneToolKind::ReadMessages => ctx.read_messages(&args).await,
                PhoneToolKind::SendMessage => ctx.send_message(&args).await,
                PhoneToolKind::StartDirect => ctx.start_direct(&args).await,
                PhoneToolKind::SetNotifyPolicy => ctx.set_notify_policy(&args).await,
                PhoneToolKind::ManageGroup => ctx.manage_group(&args).await,
            }
        })
    }
}

/// Registers the six `core.phone` tools for a character whose ledger UUID is
/// derived from its legacy scope key.
pub fn register_phone_tools(
    registry: &PluginRegistry,
    character_id: impl Into<String>,
    device_id: impl Into<String>,
    store: StoreHandle,
    callback: Option<PhoneEventCallback>,
    resolve_character_uuid: Option<CharacterUuidResolver>,
) -> Result<(), String> {
    let character_id = character_id.into();
    let character_uuid = crate::legacy_character_uuid(&character_id);
    register_phone_tools_for_uuid(
        registry,
        character_uuid,
        character_id,
        device_id,
        store,
        callback,
        resolve_character_uuid,
    )
}

/// Registers the built-in `core.phone` plugin scoped to an explicit character
/// ledger UUID and plugin scope key.
pub fn register_phone_tools_for_uuid(
    registry: &PluginRegistry,
    character_uuid: Uuid,
    scope_key: impl Into<String>,
    device_id: impl Into<String>,
    store: StoreHandle,
    callback: Option<PhoneEventCallback>,
    resolve_character_uuid: Option<CharacterUuidResolver>,
) -> Result<(), String> {
    register_phone_tools_for_uuid_with_display_names(
        registry,
        character_uuid,
        scope_key,
        device_id,
        store,
        callback,
        resolve_character_uuid,
        None,
        None,
    )
}

pub fn register_phone_tools_for_uuid_with_display_names(
    registry: &PluginRegistry,
    character_uuid: Uuid,
    scope_key: impl Into<String>,
    device_id: impl Into<String>,
    store: StoreHandle,
    callback: Option<PhoneEventCallback>,
    resolve_character_uuid: Option<CharacterUuidResolver>,
    display_names: Option<DisplayNamesProvider>,
    attachments_root: Option<PathBuf>,
) -> Result<(), String> {
    let scope_key = scope_key.into();
    let ctx = PhoneToolContext {
        character_uuid,
        character_id: scope_key.clone(),
        device_id: device_id.into(),
        store,
        callback,
        resolve_character_uuid,
        display_names,
        attachments_root,
    };
    let capabilities: Vec<Arc<dyn HostCapability>> = vec![
        Arc::new(PhoneTool {
            ctx: ctx.clone(),
            kind: PhoneToolKind::ListChats,
        }),
        Arc::new(PhoneTool {
            ctx: ctx.clone(),
            kind: PhoneToolKind::ReadMessages,
        }),
        Arc::new(PhoneTool {
            ctx: ctx.clone(),
            kind: PhoneToolKind::SendMessage,
        }),
        Arc::new(PhoneTool {
            ctx: ctx.clone(),
            kind: PhoneToolKind::StartDirect,
        }),
        Arc::new(PhoneTool {
            ctx: ctx.clone(),
            kind: PhoneToolKind::SetNotifyPolicy,
        }),
        Arc::new(PhoneTool {
            ctx,
            kind: PhoneToolKind::ManageGroup,
        }),
    ];
    registry.register_plugin(CORE_PHONE_PLUGIN_ID, Some(scope_key), capabilities)?;
    Ok(())
}
