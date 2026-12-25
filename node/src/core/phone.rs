//! Agent Phone domain: independent encrypted channel streams, per-character
//! subjective phone state, and pure event folds. No I/O belongs in this module.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{CoreError, EventEnvelope, EventPayload};

/// UUIDv5 namespace for deterministic `owner_phone_uuid` derivation.
const OWNER_PHONE_NS: Uuid = Uuid::from_u128(0x9f3b_72a1_4c5e_4d8b_a102_3f9c_81e4_0001);
/// UUIDv5 namespace for deterministic character-to-character direct channels.
const DIRECT_CHANNEL_NS: Uuid = Uuid::from_u128(0x9f3b_72a1_4c5e_4d8b_a102_3f9c_81e4_0002);

pub const MAX_GROUP_NAME_BYTES: usize = 128;
pub const MAX_MESSAGE_BYTES: usize = 12_000;

pub fn participant_user(user_id: &str) -> String {
    format!("user:{user_id}")
}

pub fn participant_character(character_id: &str) -> String {
    format!("character:{character_id}")
}

pub fn owner_phone_uuid(owner_user_id: &str) -> Uuid {
    Uuid::new_v5(&OWNER_PHONE_NS, owner_user_id.as_bytes())
}

/// Deterministic direct-channel UUID, independent of argument order.
pub fn direct_channel_uuid(a: &str, b: &str) -> Uuid {
    let (first, second) = if a <= b { (a, b) } else { (b, a) };
    let key = format!("{first}\0{second}");
    Uuid::new_v5(&DIRECT_CHANNEL_NS, key.as_bytes())
}

pub fn valid_group_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= MAX_GROUP_NAME_BYTES
}

pub fn valid_message_text(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= MAX_MESSAGE_BYTES
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Group,
    Direct,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyPolicy {
    SpecialCare,
    Normal,
    DoNotDisturb,
    Muted,
}

impl NotifyPolicy {
    pub fn default_for(kind: ChannelKind) -> Self {
        match kind {
            ChannelKind::Group => Self::Normal,
            ChannelKind::Direct => Self::SpecialCare,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Image,
    File,
    Sticker,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelAttachment {
    pub attachment_id: Uuid,
    pub kind: AttachmentKind,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_key: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberApprovalKind {
    CreateGroup,
    AddMember,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChannelAction {
    Created {
        channel_kind: ChannelKind,
        name: Option<String>,
        creator: String,
        members: Vec<String>,
    },
    MemberAdded {
        actor: String,
        member: String,
    },
    MemberRemoved {
        actor: String,
        member: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_admin: Option<String>,
    },
    AdminTransferred {
        actor: String,
        new_admin: String,
    },
    Renamed {
        actor: String,
        name: String,
    },
    Dissolved {
        actor: String,
    },
    MessagePosted {
        sender: String,
        text: String,
        #[serde(default)]
        mentions: Vec<String>,
        #[serde(default)]
        mention_all: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<ChannelAttachment>,
    },
}

impl ChannelAction {
    pub fn validate(&self) -> Result<(), CoreError> {
        let participant_ok = |p: &str| !p.trim().is_empty();
        match self {
            Self::Created {
                channel_kind,
                name,
                creator,
                members,
            } => {
                if !participant_ok(creator) {
                    return Err(CoreError::InvalidChannel("creator must not be empty".into()));
                }
                if members.is_empty() || members.iter().any(|m| !participant_ok(m)) {
                    return Err(CoreError::InvalidChannel(
                        "members must be non-empty participant ids".into(),
                    ));
                }
                let unique: BTreeSet<&String> = members.iter().collect();
                if unique.len() != members.len() {
                    return Err(CoreError::InvalidChannel(
                        "members must not contain duplicates".into(),
                    ));
                }
                if !members.iter().any(|m| m == creator) {
                    return Err(CoreError::InvalidChannel(
                        "creator must be a member of the channel".into(),
                    ));
                }
                match channel_kind {
                    ChannelKind::Group => {
                        let Some(name) = name else {
                            return Err(CoreError::InvalidChannel(
                                "group channels require a name".into(),
                            ));
                        };
                        if !valid_group_name(name) {
                            return Err(CoreError::InvalidChannel(format!(
                                "group name must be non-blank and at most {MAX_GROUP_NAME_BYTES} bytes"
                            )));
                        }
                        if members.len() < 2 {
                            return Err(CoreError::InvalidChannel(
                                "group channels require at least two members".into(),
                            ));
                        }
                    }
                    ChannelKind::Direct => {
                        if name.is_some() {
                            return Err(CoreError::InvalidChannel(
                                "direct channels must not have a name".into(),
                            ));
                        }
                        if members.len() != 2
                            || members.iter().any(|m| !m.starts_with("character:"))
                        {
                            return Err(CoreError::InvalidChannel(
                                "direct channels require exactly two character participants".into(),
                            ));
                        }
                    }
                }
                Ok(())
            }
            Self::MemberAdded { actor, member } => {
                if participant_ok(actor) && participant_ok(member) {
                    Ok(())
                } else {
                    Err(CoreError::InvalidChannel(
                        "member add requires non-empty participants".into(),
                    ))
                }
            }
            Self::MemberRemoved {
                actor,
                member,
                next_admin,
            } => {
                if !participant_ok(actor) || !participant_ok(member) {
                    return Err(CoreError::InvalidChannel(
                        "member removal requires non-empty participants".into(),
                    ));
                }
                if next_admin.as_deref().is_some_and(|n| !participant_ok(n)) {
                    return Err(CoreError::InvalidChannel(
                        "next_admin must not be empty when present".into(),
                    ));
                }
                Ok(())
            }
            Self::AdminTransferred { actor, new_admin } => {
                if participant_ok(actor) && participant_ok(new_admin) {
                    Ok(())
                } else {
                    Err(CoreError::InvalidChannel(
                        "admin transfer requires non-empty participants".into(),
                    ))
                }
            }
            Self::Renamed { actor, name } => {
                if !participant_ok(actor) {
                    return Err(CoreError::InvalidChannel("actor must not be empty".into()));
                }
                if !valid_group_name(name) {
                    return Err(CoreError::InvalidChannel(format!(
                        "group name must be non-blank and at most {MAX_GROUP_NAME_BYTES} bytes"
                    )));
                }
                Ok(())
            }
            Self::Dissolved { actor } => {
                if participant_ok(actor) {
                    Ok(())
                } else {
                    Err(CoreError::InvalidChannel("actor must not be empty".into()))
                }
            }
            Self::MessagePosted {
                sender,
                text,
                mentions,
                attachments,
                ..
            } => {
                if !participant_ok(sender) {
                    return Err(CoreError::InvalidChannel(
                        "message sender must not be empty".into(),
                    ));
                }
                if attachments.len() > 8 {
                    return Err(CoreError::InvalidChannel(
                        "at most 8 attachments are allowed per message".into(),
                    ));
                }
                for att in attachments {
                    if att.attachment_id.is_nil()
                        || att.filename.trim().is_empty()
                        || att.filename.len() > 256
                        || att.mime_type.trim().is_empty()
                    {
                        return Err(CoreError::InvalidChannel(
                            "invalid attachment metadata".into(),
                        ));
                    }
                }
                if attachments.is_empty() {
                    if !valid_message_text(text) {
                        return Err(CoreError::InvalidChannel(format!(
                            "message text must be non-blank and at most {MAX_MESSAGE_BYTES} bytes"
                        )));
                    }
                } else if text.len() > MAX_MESSAGE_BYTES {
                    return Err(CoreError::InvalidChannel(format!(
                        "message text must be at most {MAX_MESSAGE_BYTES} bytes"
                    )));
                }
                if mentions.iter().any(|m| !participant_ok(m)) {
                    return Err(CoreError::InvalidChannel(
                        "mentions must not contain empty participant ids".into(),
                    ));
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PhoneAction {
    ChannelTracked {
        channel_id: Uuid,
        channel_kind: ChannelKind,
        dek_version: u32,
        channel_dek: [u8; 32],
    },
    PolicyUpdated {
        channel_id: Uuid,
        policy: NotifyPolicy,
    },
    ReadAdvanced {
        channel_id: Uuid,
        last_read_event_id: Uuid,
        last_read_at: i64,
    },
    ChannelUntracked {
        channel_id: Uuid,
    },
    MemberApprovalRequested {
        request_id: Uuid,
        action: MemberApprovalKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<Uuid>,
        group_name: String,
        target_members: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    MemberApprovalResolved {
        request_id: Uuid,
        approved: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved_channel_id: Option<Uuid>,
    },
    ProfileUpdated {
        display_name: String,
    },
}

impl PhoneAction {
    pub fn validate(&self) -> Result<(), CoreError> {
        let channel_ok = |id: &Uuid| !id.is_nil();
        match self {
            Self::ChannelTracked {
                channel_id,
                dek_version,
                ..
            } => {
                if !channel_ok(channel_id) {
                    return Err(CoreError::InvalidPhoneAction(
                        "channel_id must not be nil".into(),
                    ));
                }
                if *dek_version == 0 {
                    return Err(CoreError::InvalidPhoneAction(
                        "dek_version must be at least 1".into(),
                    ));
                }
                Ok(())
            }
            Self::PolicyUpdated { channel_id, .. } => {
                if channel_ok(channel_id) {
                    Ok(())
                } else {
                    Err(CoreError::InvalidPhoneAction(
                        "channel_id must not be nil".into(),
                    ))
                }
            }
            Self::ReadAdvanced {
                channel_id,
                last_read_event_id,
                last_read_at,
            } => {
                if !channel_ok(channel_id) || last_read_event_id.is_nil() {
                    return Err(CoreError::InvalidPhoneAction(
                        "read cursor requires non-nil channel and event ids".into(),
                    ));
                }
                if *last_read_at < 0 {
                    return Err(CoreError::InvalidPhoneAction(
                        "last_read_at must not be negative".into(),
                    ));
                }
                Ok(())
            }
            Self::ChannelUntracked { channel_id } => {
                if channel_ok(channel_id) {
                    Ok(())
                } else {
                    Err(CoreError::InvalidPhoneAction(
                        "channel_id must not be nil".into(),
                    ))
                }
            }
            Self::MemberApprovalRequested {
                request_id,
                channel_id,
                group_name,
                target_members,
                ..
            } => {
                if request_id.is_nil() {
                    return Err(CoreError::InvalidPhoneAction(
                        "request_id must not be nil".into(),
                    ));
                }
                if channel_id.is_some_and(|id| id.is_nil()) {
                    return Err(CoreError::InvalidPhoneAction(
                        "channel_id must not be nil when present".into(),
                    ));
                }
                if !valid_group_name(group_name) {
                    return Err(CoreError::InvalidPhoneAction(format!(
                        "group name must be non-blank and at most {MAX_GROUP_NAME_BYTES} bytes"
                    )));
                }
                if target_members.is_empty()
                    || target_members.iter().any(|m| m.trim().is_empty())
                {
                    return Err(CoreError::InvalidPhoneAction(
                        "target_members must be non-empty participant ids".into(),
                    ));
                }
                let unique: BTreeSet<&String> = target_members.iter().collect();
                if unique.len() != target_members.len() {
                    return Err(CoreError::InvalidPhoneAction(
                        "target_members must not contain duplicates".into(),
                    ));
                }
                Ok(())
            }
            Self::MemberApprovalResolved { request_id, .. } => {
                if request_id.is_nil() {
                    Err(CoreError::InvalidPhoneAction(
                        "request_id must not be nil".into(),
                    ))
                } else {
                    Ok(())
                }
            }
            Self::ProfileUpdated { display_name } => {
                let trimmed = display_name.trim();
                if trimmed.is_empty() || trimmed.len() > 64 {
                    Err(CoreError::InvalidPhoneAction(
                        "display_name must be non-blank and at most 64 bytes".into(),
                    ))
                } else {
                    Ok(())
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelMessage {
    pub event_id: Uuid,
    pub occurred_at: i64,
    pub sender: String,
    pub text: String,
    pub mentions: Vec<String>,
    pub mention_all: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ChannelAttachment>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChannelTimelineEntry {
    Message(ChannelMessage),
    System {
        event_id: Uuid,
        occurred_at: i64,
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelState {
    pub id: Uuid,
    pub kind: ChannelKind,
    pub name: Option<String>,
    pub admin: Option<String>,
    pub members: Vec<String>,
    pub dissolved: bool,
    pub messages: Vec<ChannelMessage>,
    pub timeline: Vec<ChannelTimelineEntry>,
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedChannel {
    pub channel_id: Uuid,
    pub channel_kind: ChannelKind,
    pub policy: NotifyPolicy,
    pub last_read_event_id: Option<Uuid>,
    pub last_read_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldedApproval {
    pub request_id: Uuid,
    pub requester_character_uuid: Uuid,
    pub action: MemberApprovalKind,
    pub channel_id: Option<Uuid>,
    pub group_name: String,
    pub target_members: Vec<String>,
    pub reason: Option<String>,
    pub created_at: i64,
    pub status: ApprovalStatus,
    pub resolved_channel_id: Option<Uuid>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub tracked: BTreeMap<Uuid, TrackedChannel>,
    pub approvals: BTreeMap<Uuid, FoldedApproval>,
}

fn participant_short(id: &str) -> &str {
    if let Some(rest) = id.strip_prefix("user:") {
        if rest.starts_with("u1:") && rest.len() > 16 {
            return "主人";
        }
        return rest;
    }
    id.strip_prefix("character:").unwrap_or(id)
}

pub fn parse_mentions(
    text: &str,
    members: &[String],
    display_names: &BTreeMap<String, String>,
) -> (Vec<String>, bool) {
    let member_set: BTreeSet<&str> = members.iter().map(String::as_str).collect();
    let mut matched: BTreeSet<String> = BTreeSet::new();
    let mut mention_all = false;
    let mut i = 0usize;

    while i < text.len() {
        if text.as_bytes()[i] != b'@' {
            i += 1;
            continue;
        }
        if i > 0 {
            let previous = text[..i].chars().next_back().unwrap_or('\0');
            if previous.is_ascii_alphanumeric() || previous == '_' {
                i += 1;
                continue;
            }
        }

        let start = i + 1;
        let rest = &text[start..];
        let (token, token_end) = if rest.starts_with("所有人") {
            ("所有人", start + "所有人".len())
        } else {
            let mut end = start;
            for ch in rest.chars() {
                if ch.is_alphanumeric() || ch == '_' || ch == '-' {
                    end += ch.len_utf8();
                } else {
                    break;
                }
            }
            if end == start {
                i += 1;
                continue;
            }
            (&text[start..end], end)
        };

        if token.eq_ignore_ascii_case("all") || token == "所有人" {
            mention_all = true;
        } else {
            let candidate = format!("character:{token}");
            if member_set.contains(candidate.as_str()) {
                matched.insert(candidate);
            } else {
                let mut display_match = display_names
                    .iter()
                    .filter(|(member, display)| {
                        member_set.contains(member.as_str()) && display.as_str() == token
                    })
                    .map(|(member, _)| member.clone());
                if let Some(first) = display_match.next()
                    && display_match.next().is_none()
                {
                    matched.insert(first);
                }
            }
        }
        i = token_end;
    }

    let mentions = members
        .iter()
        .filter(|member| matched.contains(member.as_str()))
        .cloned()
        .collect();
    (mentions, mention_all)
}

fn dedup_members(members: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    members
        .iter()
        .filter(|member| seen.insert((*member).clone()))
        .cloned()
        .collect()
}

fn system_entry(event: &EventEnvelope, text: String) -> ChannelTimelineEntry {
    ChannelTimelineEntry::System {
        event_id: event.event_id,
        occurred_at: event.occurred_at,
        text,
    }
}

pub fn fold_channel(channel_id: Uuid, events: &[EventEnvelope]) -> Option<ChannelState> {
    let mut state: Option<ChannelState> = None;
    let mut seen = BTreeSet::new();

    for event in events {
        if event.character_uuid != channel_id {
            continue;
        }
        let EventPayload::Channel { action } = &event.payload else {
            continue;
        };
        if !seen.insert(event.event_id) || action.validate().is_err() {
            continue;
        }

        if let ChannelAction::Created {
            channel_kind,
            name,
            creator,
            members,
        } = action
        {
            if state.is_some() {
                continue;
            }
            let members = dedup_members(members);
            state = Some(ChannelState {
                id: channel_id,
                kind: *channel_kind,
                name: name.clone(),
                admin: match channel_kind {
                    ChannelKind::Group => Some(creator.clone()),
                    ChannelKind::Direct => None,
                },
                members,
                dissolved: false,
                messages: Vec::new(),
                timeline: Vec::new(),
                updated_at: event.occurred_at,
            });
            continue;
        }

        let Some(channel) = state.as_mut() else {
            continue;
        };

        match action {
            ChannelAction::Created { .. } => {}
            ChannelAction::MemberAdded { actor, member } => {
                if channel.kind == ChannelKind::Group
                    && !channel.dissolved
                    && channel.admin.as_deref() == Some(actor.as_str())
                    && !channel.members.contains(member)
                {
                    channel.members.push(member.clone());
                    channel.timeline.push(system_entry(
                        event,
                        format!("{} 加入了群聊", participant_short(member)),
                    ));
                    channel.updated_at = channel.updated_at.max(event.occurred_at);
                }
            }
            ChannelAction::MemberRemoved {
                actor,
                member,
                next_admin,
            } => {
                if channel.kind != ChannelKind::Group
                    || channel.dissolved
                    || !channel.members.contains(member)
                    || !(actor == member || channel.admin.as_deref() == Some(actor.as_str()))
                {
                    continue;
                }
                let was_admin = channel.admin.as_deref() == Some(member.as_str());
                let remaining: Vec<String> = channel
                    .members
                    .iter()
                    .filter(|candidate| *candidate != member)
                    .cloned()
                    .collect();

                if was_admin && !remaining.is_empty() {
                    let Some(next) = next_admin.as_ref() else {
                        continue;
                    };
                    if !remaining.contains(next) {
                        continue;
                    }
                    channel.members = remaining;
                    channel.admin = Some(next.clone());
                    channel.timeline.push(system_entry(
                        event,
                        format!(
                            "{} 退出了群聊，{} 成为新管理员",
                            participant_short(member),
                            participant_short(next)
                        ),
                    ));
                } else if was_admin {
                    channel.members = remaining;
                    channel.admin = None;
                    channel.dissolved = true;
                    channel.timeline.push(system_entry(
                        event,
                        format!("{} 退出了群聊，群聊已解散", participant_short(member)),
                    ));
                } else {
                    channel.members = remaining;
                    if actor == member {
                        channel.timeline.push(system_entry(
                            event,
                            format!("{} 退出了群聊", participant_short(member)),
                        ));
                    } else {
                        channel.timeline.push(system_entry(
                            event,
                            format!(
                                "{} 将 {} 移出了群聊",
                                participant_short(actor),
                                participant_short(member)
                            ),
                        ));
                    }
                }
                channel.updated_at = channel.updated_at.max(event.occurred_at);
            }
            ChannelAction::AdminTransferred { actor, new_admin } => {
                if channel.kind == ChannelKind::Group
                    && !channel.dissolved
                    && channel.admin.as_deref() == Some(actor.as_str())
                    && channel.members.contains(new_admin)
                {
                    channel.admin = Some(new_admin.clone());
                    channel.timeline.push(system_entry(
                        event,
                        format!("管理员已转让给 {}", participant_short(new_admin)),
                    ));
                    channel.updated_at = channel.updated_at.max(event.occurred_at);
                }
            }
            ChannelAction::Renamed { actor, name } => {
                if channel.kind == ChannelKind::Group
                    && !channel.dissolved
                    && channel.admin.as_deref() == Some(actor.as_str())
                {
                    channel.name = Some(name.clone());
                    channel.timeline.push(system_entry(
                        event,
                        format!("群聊已改名为「{name}」"),
                    ));
                    channel.updated_at = channel.updated_at.max(event.occurred_at);
                }
            }
            ChannelAction::Dissolved { actor } => {
                if channel.kind == ChannelKind::Group
                    && !channel.dissolved
                    && channel.admin.as_deref() == Some(actor.as_str())
                {
                    channel.dissolved = true;
                    channel.timeline.push(system_entry(
                        event,
                        format!("{} 解散了群聊", participant_short(actor)),
                    ));
                    channel.updated_at = channel.updated_at.max(event.occurred_at);
                }
            }
            ChannelAction::MessagePosted {
                sender,
                text,
                mentions,
                mention_all,
                attachments,
            } => {
                if !channel.dissolved && channel.members.contains(sender) {
                    let message = ChannelMessage {
                        event_id: event.event_id,
                        occurred_at: event.occurred_at,
                        sender: sender.clone(),
                        text: text.clone(),
                        mentions: mentions.clone(),
                        mention_all: *mention_all,
                        attachments: attachments.clone(),
                    };
                    channel.messages.push(message.clone());
                    channel.timeline.push(ChannelTimelineEntry::Message(message));
                    channel.updated_at = channel.updated_at.max(event.occurred_at);
                }
            }
        }
    }

    state
}

pub fn fold_phone_state(owner_stream_uuid: Uuid, events: &[EventEnvelope]) -> PhoneState {
    let mut state = PhoneState::default();
    let mut seen = BTreeSet::new();

    for event in events {
        if event.character_uuid != owner_stream_uuid {
            continue;
        }
        let EventPayload::Phone { action } = &event.payload else {
            continue;
        };
        if !seen.insert(event.event_id) || action.validate().is_err() {
            continue;
        }

        match action {
            PhoneAction::ChannelTracked {
                channel_id,
                channel_kind,
                ..
            } => {
                state.tracked.entry(*channel_id).or_insert_with(|| TrackedChannel {
                    channel_id: *channel_id,
                    channel_kind: *channel_kind,
                    policy: NotifyPolicy::default_for(*channel_kind),
                    last_read_event_id: None,
                    last_read_at: 0,
                });
            }
            PhoneAction::PolicyUpdated { channel_id, policy } => {
                if let Some(tracked) = state.tracked.get_mut(channel_id) {
                    tracked.policy = *policy;
                }
            }
            PhoneAction::ReadAdvanced {
                channel_id,
                last_read_event_id,
                last_read_at,
            } => {
                if let Some(tracked) = state.tracked.get_mut(channel_id) {
                    let current = (
                        tracked.last_read_at,
                        tracked.last_read_event_id.unwrap_or_else(Uuid::nil),
                    );
                    let next = (*last_read_at, *last_read_event_id);
                    if next > current {
                        tracked.last_read_at = *last_read_at;
                        tracked.last_read_event_id = Some(*last_read_event_id);
                    }
                }
            }
            PhoneAction::ChannelUntracked { channel_id } => {
                state.tracked.remove(channel_id);
            }
            PhoneAction::MemberApprovalRequested {
                request_id,
                action,
                channel_id,
                group_name,
                target_members,
                reason,
            } => {
                state.approvals.entry(*request_id).or_insert_with(|| FoldedApproval {
                    request_id: *request_id,
                    requester_character_uuid: event.character_uuid,
                    action: *action,
                    channel_id: *channel_id,
                    group_name: group_name.clone(),
                    target_members: target_members.clone(),
                    reason: reason.clone(),
                    created_at: event.occurred_at,
                    status: ApprovalStatus::Pending,
                    resolved_channel_id: None,
                });
            }
            PhoneAction::MemberApprovalResolved {
                request_id,
                approved,
                resolved_channel_id,
            } => {
                if let Some(approval) = state.approvals.get_mut(request_id)
                    && approval.status == ApprovalStatus::Pending
                {
                    approval.status = if *approved {
                        ApprovalStatus::Approved
                    } else {
                        ApprovalStatus::Rejected
                    };
                    approval.resolved_channel_id = *resolved_channel_id;
                }
            }
            PhoneAction::ProfileUpdated { display_name } => {
                let trimmed = display_name.trim();
                if !trimmed.is_empty() {
                    state.display_name = Some(trimmed.to_string());
                }
            }
        }
    }

    state
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use uuid::Uuid;

    fn event(
        event_id: Uuid,
        stream: Uuid,
        occurred_at: i64,
        payload: EventPayload,
    ) -> EventEnvelope {
        EventEnvelope::new(event_id, stream, occurred_at, "test-device", payload).unwrap()
    }

    fn channel_event(
        event_id: Uuid,
        channel_id: Uuid,
        occurred_at: i64,
        action: ChannelAction,
    ) -> EventEnvelope {
        event(event_id, channel_id, occurred_at, EventPayload::Channel { action })
    }

    fn phone_event(
        event_id: Uuid,
        stream: Uuid,
        occurred_at: i64,
        action: PhoneAction,
    ) -> EventEnvelope {
        event(event_id, stream, occurred_at, EventPayload::Phone { action })
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn group_members() -> Vec<String> {
        vec![
            participant_character("a"),
            participant_character("b"),
            participant_character("c"),
        ]
    }

    #[test]
    fn direct_channel_uuid_is_order_independent() {
        let a = participant_character("alice");
        let b = participant_character("bob");
        assert_eq!(direct_channel_uuid(&a, &b), direct_channel_uuid(&b, &a));
        assert_ne!(direct_channel_uuid(&a, &b), direct_channel_uuid(&a, &a));
        assert_eq!(owner_phone_uuid("usr_1"), owner_phone_uuid("usr_1"));
        assert_ne!(owner_phone_uuid("usr_1"), owner_phone_uuid("usr_2"));
    }

    #[test]
    fn fold_channel_enforces_admin_transfer_leave_and_dissolve() {
        let channel_id = id(100);
        let a = participant_character("a");
        let b = participant_character("b");
        let c = participant_character("c");
        let d = participant_character("d");

        let events = vec![
            channel_event(
                id(1),
                channel_id,
                10,
                ChannelAction::Created {
                    channel_kind: ChannelKind::Group,
                    name: Some("Night Shift".into()),
                    creator: a.clone(),
                    members: group_members(),
                },
            ),
            // A non-admin cannot add members.
            channel_event(
                id(2),
                channel_id,
                11,
                ChannelAction::MemberAdded {
                    actor: b.clone(),
                    member: d.clone(),
                },
            ),
            // A non-admin cannot rename the group.
            channel_event(
                id(3),
                channel_id,
                12,
                ChannelAction::Renamed {
                    actor: b.clone(),
                    name: "Hijacked".into(),
                },
            ),
            // Current admin transfers to b.
            channel_event(
                id(4),
                channel_id,
                13,
                ChannelAction::AdminTransferred {
                    actor: a.clone(),
                    new_admin: b.clone(),
                },
            ),
            // The old admin can no longer transfer.
            channel_event(
                id(5),
                channel_id,
                14,
                ChannelAction::AdminTransferred {
                    actor: a.clone(),
                    new_admin: c.clone(),
                },
            ),
            // Admin leaving with remaining members must name a valid next admin.
            channel_event(
                id(6),
                channel_id,
                15,
                ChannelAction::MemberRemoved {
                    actor: b.clone(),
                    member: b.clone(),
                    next_admin: None,
                },
            ),
            // A next admin outside the remaining members is equally invalid.
            channel_event(
                id(7),
                channel_id,
                16,
                ChannelAction::MemberRemoved {
                    actor: b.clone(),
                    member: b.clone(),
                    next_admin: Some(d.clone()),
                },
            ),
            // Valid handover on admin leave.
            channel_event(
                id(8),
                channel_id,
                17,
                ChannelAction::MemberRemoved {
                    actor: b.clone(),
                    member: b.clone(),
                    next_admin: Some(c.clone()),
                },
            ),
            // Admin removes the last other member.
            channel_event(
                id(9),
                channel_id,
                18,
                ChannelAction::MemberRemoved {
                    actor: c.clone(),
                    member: a.clone(),
                    next_admin: None,
                },
            ),
            // Last member leaves -> dissolved.
            channel_event(
                id(10),
                channel_id,
                19,
                ChannelAction::MemberRemoved {
                    actor: c.clone(),
                    member: c.clone(),
                    next_admin: None,
                },
            ),
            // Messages after dissolution are ignored.
            channel_event(
                id(11),
                channel_id,
                20,
                ChannelAction::MessagePosted {
                    sender: c.clone(),
                    text: "still here?".into(),
                    mentions: vec![],
                    mention_all: false,
                    attachments: vec![],
                },
            ),
        ];

        let state = fold_channel(channel_id, &events).unwrap();
        assert_eq!(state.kind, ChannelKind::Group);
        assert_eq!(state.admin, None);
        assert!(state.dissolved);
        assert!(state.members.is_empty());
        assert!(state.messages.is_empty());
        // Only successful system transitions enter the timeline: transfer a->b,
        // leave b->c, remove a, leave c, and dissolve.
        assert_eq!(state.timeline.len(), 4);
        assert_eq!(state.updated_at, 19);

        // Duplicate event ids are idempotent.
        let mut with_duplicate = events.clone();
        with_duplicate.push(events[7].clone());
        let folded_again = fold_channel(channel_id, &with_duplicate).unwrap();
        assert_eq!(folded_again.timeline.len(), state.timeline.len());
        assert_eq!(folded_again.messages.len(), 0);

        // A direct channel ignores group management actions but accepts messages.
        let direct_id = id(101);
        let x = participant_character("x");
        let y = participant_character("y");
        let direct_events = vec![
            channel_event(
                id(20),
                direct_id,
                30,
                ChannelAction::Created {
                    channel_kind: ChannelKind::Direct,
                    name: None,
                    creator: x.clone(),
                    members: vec![x.clone(), y.clone()],
                },
            ),
            channel_event(
                id(21),
                direct_id,
                31,
                ChannelAction::MemberAdded {
                    actor: x.clone(),
                    member: participant_character("z"),
                },
            ),
            channel_event(
                id(22),
                direct_id,
                32,
                ChannelAction::MessagePosted {
                    sender: y.clone(),
                    text: "hi".into(),
                    mentions: vec![x.clone()],
                    mention_all: false,
                    attachments: vec![],
                },
            ),
        ];
        let direct = fold_channel(direct_id, &direct_events).unwrap();
        assert_eq!(direct.kind, ChannelKind::Direct);
        assert_eq!(direct.admin, None);
        assert_eq!(direct.members, vec![x.clone(), y.clone()]);
        assert_eq!(direct.messages.len(), 1);
        assert_eq!(direct.messages[0].sender, y);
    }

    #[test]
    fn parse_mentions_ignores_emails_and_detects_all() {
        let alice = participant_character("alice");
        let bob = participant_character("bob");
        let members = vec![alice.clone(), bob.clone()];
        let display_names = BTreeMap::from([
            (alice.clone(), "Alice".to_string()),
            (bob.clone(), "Bob".to_string()),
        ]);

        let (mentions, mention_all) =
            parse_mentions("Mail alice@example.com, ping @alice and @所有人", &members, &display_names);
        assert_eq!(mentions, vec![alice.clone()]);
        assert!(mention_all);

        let (mentions, mention_all) = parse_mentions("@Bob @ALL", &members, &display_names);
        assert_eq!(mentions, vec![bob.clone()]);
        assert!(mention_all);

        let (mentions, mention_all) = parse_mentions("no mentions here", &members, &display_names);
        assert!(mentions.is_empty());
        assert!(!mention_all);

        // Ambiguous display names do not resolve to anyone.
        let ambiguous = BTreeMap::from([
            (alice.clone(), "Same".to_string()),
            (bob.clone(), "Same".to_string()),
        ]);
        let (mentions, _) = parse_mentions("@Same", &members, &ambiguous);
        assert!(mentions.is_empty());

        // Mentions are returned in member order, not text order.
        let (mentions, _) = parse_mentions("@bob @alice", &members, &display_names);
        assert_eq!(mentions, vec![alice, bob]);
    }

    #[test]
    fn fold_phone_state_monotonic_read_and_approval_lifecycle() {
        let stream = id(200);
        let channel_id = id(300);
        let request_id = id(400);
        let e1 = id(501);
        let e2 = id(502);
        let e0 = id(500);
        let e3 = id(503);
        let resolved_channel_id = id(301);

        let events = vec![
            phone_event(
                id(1),
                stream,
                10,
                PhoneAction::ChannelTracked {
                    channel_id,
                    channel_kind: ChannelKind::Group,
                    dek_version: 1,
                    channel_dek: [7u8; 32],
                },
            ),
            phone_event(
                id(2),
                stream,
                11,
                PhoneAction::ReadAdvanced {
                    channel_id,
                    last_read_event_id: e1,
                    last_read_at: 100,
                },
            ),
            // Older timestamp cannot move the cursor back.
            phone_event(
                id(3),
                stream,
                12,
                PhoneAction::ReadAdvanced {
                    channel_id,
                    last_read_event_id: e2,
                    last_read_at: 90,
                },
            ),
            // Same timestamp but smaller event id cannot move it back either.
            phone_event(
                id(4),
                stream,
                13,
                PhoneAction::ReadAdvanced {
                    channel_id,
                    last_read_event_id: e0,
                    last_read_at: 100,
                },
            ),
            // Duplicate event ids are ignored.
            phone_event(
                id(2),
                stream,
                14,
                PhoneAction::ReadAdvanced {
                    channel_id,
                    last_read_event_id: e2,
                    last_read_at: 999,
                },
            ),
            phone_event(
                id(5),
                stream,
                15,
                PhoneAction::ReadAdvanced {
                    channel_id,
                    last_read_event_id: e3,
                    last_read_at: 101,
                },
            ),
            phone_event(
                id(6),
                stream,
                16,
                PhoneAction::PolicyUpdated {
                    channel_id,
                    policy: NotifyPolicy::Muted,
                },
            ),
            phone_event(
                id(7),
                stream,
                17,
                PhoneAction::MemberApprovalRequested {
                    request_id,
                    action: MemberApprovalKind::CreateGroup,
                    channel_id: None,
                    group_name: "Book Club".into(),
                    target_members: vec![participant_character("bob")],
                    reason: Some("weekly reading".into()),
                },
            ),
            phone_event(
                id(8),
                stream,
                18,
                PhoneAction::MemberApprovalResolved {
                    request_id,
                    approved: true,
                    resolved_channel_id: Some(resolved_channel_id),
                },
            ),
            // Resolving twice must not overwrite the first outcome.
            phone_event(
                id(9),
                stream,
                19,
                PhoneAction::MemberApprovalResolved {
                    request_id,
                    approved: false,
                    resolved_channel_id: None,
                },
            ),
            // Resolving an unknown request must not create or panic.
            phone_event(
                id(10),
                stream,
                20,
                PhoneAction::MemberApprovalResolved {
                    request_id: id(401),
                    approved: false,
                    resolved_channel_id: None,
                },
            ),
        ];

        let state = fold_phone_state(stream, &events);
        let tracked = state.tracked.get(&channel_id).unwrap();
        assert_eq!(tracked.policy, NotifyPolicy::Muted);
        assert_eq!(tracked.last_read_at, 101);
        assert_eq!(tracked.last_read_event_id, Some(e3));

        let approval = state.approvals.get(&request_id).unwrap();
        assert_eq!(approval.requester_character_uuid, stream);
        assert_eq!(approval.status, ApprovalStatus::Approved);
        assert_eq!(approval.resolved_channel_id, Some(resolved_channel_id));
        assert_eq!(approval.created_at, 17);
        assert_eq!(state.approvals.len(), 1);

        // Untracking removes only the tracked channel.
        let untracked = fold_phone_state(
            stream,
            &[phone_event(
                id(30),
                stream,
                30,
                PhoneAction::ChannelUntracked { channel_id },
            )],
        );
        assert!(untracked.tracked.is_empty());
    }
}
