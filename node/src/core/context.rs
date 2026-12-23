use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::event::{
    CharacterPolicy, CompactReference, EventEnvelope, EventPayload, ExperienceCategory,
    ExperienceKind, ExperienceStatus, InputOrigin, MemorySlot, ModelOutputItem, ToolCallResult,
};
use super::state::{
    CheckpointRecord, CoreState, ExperienceSummary, ExperienceVisibilityScope,
    is_experience_visible,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextRole {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningSummaryPart {
    #[serde(rename = "type")]
    pub kind: String,
    pub text: String,
}

impl ReasoningSummaryPart {
    pub fn summary_text(text: impl Into<String>) -> Self {
        Self {
            kind: "summary_text".to_string(),
            text: text.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputContentPart {
    InputText { text: String },
    InputImage { image_url: String },
}

/// Wire-ready `output` payload for OpenAI Responses API `function_call_output`.
/// Serializes as a plain JSON string when no multimodal attachments exist
/// (preserving existing Prefix Cache wire format) or as an array of content parts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FunctionCallOutputContent {
    Text(String),
    Parts(Vec<InputContentPart>),
}

impl FunctionCallOutputContent {
    pub fn contains(&self, pat: &str) -> bool {
        match self {
            Self::Text(s) => s.contains(pat),
            Self::Parts(parts) => parts.iter().any(|p| match p {
                InputContentPart::InputText { text } => text.contains(pat),
                InputContentPart::InputImage { .. } => false,
            }),
        }
    }

    pub fn text_content(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s.as_str()),
            Self::Parts(parts) => parts.iter().find_map(|p| match p {
                InputContentPart::InputText { text } => Some(text.as_str()),
                InputContentPart::InputImage { .. } => None,
            }),
        }
    }
}

/// Wire-ready item for stateless OpenAI Responses API (`store: false`) `input`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContextItem {
    Message {
        role: ContextRole,
        content: String,
    },
    Reasoning {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        summary: Vec<ReasoningSummaryPart>,
        #[serde(skip_serializing_if = "Option::is_none")]
        encrypted_content: Option<String>,
    },
    FunctionCall {
        call_id: String,
        name: String,
        arguments: String,
    },
    FunctionCallOutput {
        call_id: String,
        output: FunctionCallOutputContent,
    },
}

/// Default bootstrap text shown under `# Soul` before the character writes its own Soul.
pub const DEFAULT_SOUL_BOOTSTRAP: &str = "This page is yours. You can leave it blank until you have something of your own to put here.";

/// Pure identity sections shared by the live chat `LocalContext` prefix and
/// Dreaming: waking-self letter -> base instructions -> current Soul.
pub fn build_identity_sections(state: &CoreState, base_instructions: &str) -> Vec<String> {
    let mut sections = vec![include_str!("letter.md").trim().to_owned()];
    if !base_instructions.trim().is_empty() {
        sections.push(base_instructions.trim().to_string());
    }
    let soul_content = state.soul().content.trim();
    let soul_section = if soul_content.is_empty() {
        DEFAULT_SOUL_BOOTSTRAP
    } else {
        soul_content
    };
    sections.push(format!("# Soul\n{soul_section}"));
    sections
}

/// Append-only local working context for a single `(character_uuid, experience_id)` on a device.
/// Prefix strictly enforces physical privacy isolation by `ExperienceKind`:
/// - `Direct { peer_user_id }`: Soul -> Relationship(peer) -> Private*(peer)
///   (+ social-circle Relationships when peer is Owner; or optional read-only Owner Private*
///   when `share_owner_private_memory_externally` is true) -> filtered Experience directory.
/// - `Group`: Soul -> non-private Relationship(p) for each participant `p`
///   (+ optional read-only Owner Private* when flag is true) -> jointly-visible Experience directory.
///   NEVER loads any participant's `PrivateLongTerm` / `PrivateRecent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalContext {
    character_uuid: Uuid,
    owner_user_id: String,
    active_experience_id: Option<Uuid>,
    items: Vec<ContextItem>,
    prefix_len: usize,
    applied_event_ids: BTreeSet<Uuid>,
}

impl LocalContext {
    pub fn build_for_experience<'a>(
        state: &CoreState,
        base_instructions: &str,
        experience_id: Uuid,
        viewer_policy: &CharacterPolicy,
        max_experiences: usize,
        stream: impl IntoIterator<Item = &'a EventEnvelope>,
    ) -> Self {
        Self::build_with_tools(
            state, base_instructions, "", experience_id, viewer_policy, max_experiences, stream,
        )
    }

    pub(crate) fn build_with_tools<'a>(
        state: &CoreState,
        base_instructions: &str,
        tools: &str,
        experience_id: Uuid,
        viewer_policy: &CharacterPolicy,
        max_experiences: usize,
        stream: impl IntoIterator<Item = &'a EventEnvelope>,
    ) -> Self {
        let mut items = Vec::new();
        let mut applied_event_ids = BTreeSet::new();

        // Stable prefix: letter -> base instructions -> Soul -> tools -> privacy-isolated memory slots.
        let mut system_sections = build_identity_sections(state, base_instructions);

        if !tools.trim().is_empty() {
            system_sections.push(tools.trim().to_owned());
        }

        let experience = state.experiences.get(&experience_id);
        match experience.map(|e| &e.kind) {
            Some(ExperienceKind::Direct { peer_user_id }) => {
                push_slot_if_non_empty(
                    &mut system_sections,
                    state,
                    &MemorySlot::Relationship {
                        user_id: peer_user_id.clone(),
                    },
                    &format!("# Relationship ({peer_user_id})"),
                );
                push_slot_if_non_empty(
                    &mut system_sections,
                    state,
                    &MemorySlot::PrivateLongTerm {
                        user_id: peer_user_id.clone(),
                    },
                    &format!("# Private Long-Term Memory ({peer_user_id})"),
                );
                push_slot_if_non_empty(
                    &mut system_sections,
                    state,
                    &MemorySlot::PrivateRecent {
                        user_id: peer_user_id.clone(),
                    },
                    &format!("# Private Recent Memory ({peer_user_id})"),
                );

                if viewer_policy.is_owner(peer_user_id) {
                    // Owner solo chat: include non-private Relationship summaries of social circle
                    // (strictly excluding other users' Private* slots).
                    let mut social_lines = Vec::new();
                    for (slot, doc) in &state.memories {
                        if let MemorySlot::Relationship { user_id } = slot
                            && user_id != peer_user_id
                        {
                            let trimmed = doc.content.trim();
                            if !trimmed.is_empty() {
                                social_lines.push(format!("## {user_id}\n{trimmed}"));
                            }
                        }
                    }
                    if !social_lines.is_empty() {
                        system_sections.push(format!(
                            "# Social Circle Relationships\n{}",
                            social_lines.join("\n\n")
                        ));
                    }
                } else if viewer_policy.share_owner_private_memory_externally
                    && !viewer_policy.owner_user_id.is_empty()
                {
                    push_owner_readonly_memory(
                        &mut system_sections,
                        state,
                        &viewer_policy.owner_user_id,
                        true,
                    );
                }
            }
            Some(ExperienceKind::Group) => {
                let participants = &experience.unwrap().participants;
                for uid in participants {
                    push_slot_if_non_empty(
                        &mut system_sections,
                        state,
                        &MemorySlot::Relationship {
                            user_id: uid.clone(),
                        },
                        &format!("# Relationship ({uid})"),
                    );
                }
                if viewer_policy.share_owner_private_memory_externally
                    && !viewer_policy.owner_user_id.is_empty()
                {
                    let include_owner_rel = !participants.contains(&viewer_policy.owner_user_id);
                    push_owner_readonly_memory(
                        &mut system_sections,
                        state,
                        &viewer_policy.owner_user_id,
                        include_owner_rel,
                    );
                }
            }
            None => {
                // Fail-closed: unknown experience loads only base instructions + Soul.
            }
        }

        if !system_sections.is_empty() {
            items.push(ContextItem::Message {
                role: ContextRole::System,
                content: system_sections.join("\n\n"),
            });
        }

        // Filtered experience directory enforcing visibility boundaries.
        let directory =
            format_experience_directory(state, experience, viewer_policy, max_experiences);
        if let Some(dir_text) = directory {
            items.push(ContextItem::Message {
                role: ContextRole::User,
                content: dir_text,
            });
        }

        // Resume checkpoint + uncovered stream for `experience_id`.
        let mut covered_ids = BTreeSet::new();
        if let Some(checkpoint) = state.latest_checkpoint(experience_id) {
            covered_ids = state.cumulative_covered_event_ids(checkpoint.checkpoint_event_id);
            items.push(ContextItem::Message {
                role: ContextRole::User,
                content: format_checkpoint(checkpoint, covered_ids.len()),
            });
            applied_event_ids.insert(checkpoint.checkpoint_event_id);
            applied_event_ids.extend(covered_ids.iter().copied());
        }

        let owner_user_id = viewer_policy.owner_user_id.clone();
        for event in stream {
            if event.character_uuid != state.character_uuid {
                continue;
            }
            if event.payload.experience_id() != Some(experience_id) {
                continue;
            }
            if covered_ids.contains(&event.event_id)
                || state.revoked_event_ids.contains(&event.event_id)
                || !applied_event_ids.insert(event.event_id)
            {
                continue;
            }
            append_payload_items(&mut items, event, &owner_user_id);
        }

        let prefix_len = items.len();
        Self {
            character_uuid: state.character_uuid,
            owner_user_id,
            active_experience_id: Some(experience_id),
            items,
            prefix_len,
            applied_event_ids,
        }
    }

    pub fn set_active_experience_id(&mut self, experience_id: Uuid) {
        self.active_experience_id = Some(experience_id);
    }

    pub fn character_uuid(&self) -> Uuid {
        self.character_uuid
    }

    pub fn active_experience_id(&self) -> Option<Uuid> {
        self.active_experience_id
    }

    pub fn items(&self) -> &[ContextItem] {
        &self.items
    }

    pub fn prefix_len(&self) -> usize {
        self.prefix_len
    }

    /// Appends a new stream event to the tail without mutating any prior item.
    pub fn append_event(&mut self, event: &EventEnvelope) {
        if event.character_uuid != self.character_uuid {
            return;
        }
        if let Some(ev_exp_id) = event.payload.experience_id() {
            match self.active_experience_id {
                Some(active_id) if active_id != ev_exp_id => return,
                None => self.active_experience_id = Some(ev_exp_id),
                Some(_) => {}
            }
        }
        if !self.applied_event_ids.insert(event.event_id) {
            return;
        }
        append_payload_items(&mut self.items, event, &self.owner_user_id);
    }

    pub(crate) fn append_peer_hint(&mut self, experience_id: Uuid, endpoint: &str) {
        self.items.push(ContextItem::Message {
            role: ContextRole::User,
            content: format!(
                "[sync_directory_hint] Experience {experience_id} has provisional updates. Use experience.open with source_peer={endpoint} for the latest events."
            ),
        });
    }

    /// Appends a lightweight cross-device directory update hint at the tail,
    /// preserving the existing prefix for Prefix Cache hits.
    pub fn append_directory_hint(&mut self, summary: &ExperienceSummary) {
        let title = summary.title.as_deref().unwrap_or("(untitled)");
        let status = format_status(summary.status);
        self.items.push(ContextItem::Message {
            role: ContextRole::User,
            content: format!(
                "[sync_directory_hint] Experience {} ({title}, {status}) was updated on device {}. Call experience.open if you need its latest stream.",
                summary.experience_id, summary.last_active_device_id
            ),
        });
    }

    /// Conservative token estimate for pre-request auto-compact checks and
    /// fallback when a model endpoint omits `usage.input_tokens`.
    /// Base64 image data URLs are counted with a fixed per-image token budget
    /// rather than raw string byte length.
    pub fn estimate_tokens(&self) -> u64 {
        const IMAGE_TOKEN_BUDGET: u64 = 1_000;
        let mut text_bytes: u64 = 0;
        let mut image_tokens: u64 = 0;

        for item in &self.items {
            match item {
                ContextItem::Message { content, .. } => {
                    text_bytes += content.len() as u64 + 16;
                }
                ContextItem::Reasoning {
                    summary,
                    encrypted_content,
                    ..
                } => {
                    for part in summary {
                        text_bytes += part.text.len() as u64 + 8;
                    }
                    if let Some(enc) = encrypted_content {
                        text_bytes += (enc.len() as u64) / 4;
                    }
                }
                ContextItem::FunctionCall {
                    name, arguments, ..
                } => {
                    text_bytes += name.len() as u64 + arguments.len() as u64 + 24;
                }
                ContextItem::FunctionCallOutput { output, .. } => match output {
                    FunctionCallOutputContent::Text(s) => {
                        text_bytes += s.len() as u64 + 16;
                    }
                    FunctionCallOutputContent::Parts(parts) => {
                        for part in parts {
                            match part {
                                InputContentPart::InputText { text } => {
                                    text_bytes += text.len() as u64 + 8;
                                }
                                InputContentPart::InputImage { .. } => {
                                    image_tokens += IMAGE_TOKEN_BUDGET;
                                }
                            }
                        }
                    }
                },
            }
        }

        (text_bytes / 3) + image_tokens
    }
}

fn push_slot_if_non_empty(
    sections: &mut Vec<String>,
    state: &CoreState,
    slot: &MemorySlot,
    heading: &str,
) {
    let content = state.memory_content(slot).trim();
    if !content.is_empty() {
        sections.push(format!("{heading}\n{content}"));
    }
}

fn push_owner_readonly_memory(
    sections: &mut Vec<String>,
    state: &CoreState,
    owner_user_id: &str,
    include_relationship: bool,
) {
    if include_relationship {
        push_slot_if_non_empty(
            sections,
            state,
            &MemorySlot::Relationship {
                user_id: owner_user_id.to_string(),
            },
            &format!("# Owner Relationship ({owner_user_id}, read-only)"),
        );
    }
    push_slot_if_non_empty(
        sections,
        state,
        &MemorySlot::PrivateLongTerm {
            user_id: owner_user_id.to_string(),
        },
        &format!("# Owner Private Long-Term Memory ({owner_user_id}, read-only)"),
    );
    push_slot_if_non_empty(
        sections,
        state,
        &MemorySlot::PrivateRecent {
            user_id: owner_user_id.to_string(),
        },
        &format!("# Owner Private Recent Memory ({owner_user_id}, read-only)"),
    );
}

/// Pairs one model step's output items with its tool results, preserving the
/// exact Responses/ACP wire order (reasoning / message / function_call, then
/// `function_call_output` items with multimodal attachments). Guarantees every
/// `ToolCall` receives exactly one matching `FunctionCallOutput`, including
/// multiple calls in one model output; missing results become explicit tool
/// errors and stray results are ignored.
pub fn append_step_outputs_and_results(
    items: &mut Vec<ContextItem>,
    outputs: &[ModelOutputItem],
    tool_results: &[ToolCallResult],
) {
    let mut requested_call_ids: Vec<&str> = Vec::new();
    for output in outputs {
        match output {
            ModelOutputItem::Reasoning {
                item_id,
                summary,
                encrypted_content,
            } => {
                items.push(ContextItem::Reasoning {
                    id: item_id.clone(),
                    summary: summary
                        .iter()
                        .map(|s| ReasoningSummaryPart::summary_text(s.clone()))
                        .collect(),
                    encrypted_content: encrypted_content.clone(),
                });
            }
            ModelOutputItem::ToolCall {
                call_id,
                tool_name,
                arguments_json,
            } => {
                requested_call_ids.push(call_id.as_str());
                items.push(ContextItem::FunctionCall {
                    call_id: call_id.clone(),
                    name: tool_name.clone(),
                    arguments: arguments_json.clone(),
                });
            }
            ModelOutputItem::Message { text } => {
                items.push(ContextItem::Message {
                    role: ContextRole::Assistant,
                    content: text.clone(),
                });
            }
        }
    }

    let mut answered: Vec<&str> = Vec::new();
    for result in tool_results {
        if !requested_call_ids.contains(&result.call_id.as_str())
            || answered.contains(&result.call_id.as_str())
        {
            continue;
        }
        answered.push(result.call_id.as_str());
        let mut text = if result.is_error {
            format!("[tool_error] {}", result.output)
        } else {
            result.output.clone()
        };
        let output = if result.attachments.is_empty() {
            FunctionCallOutputContent::Text(text)
        } else {
            let mut image_parts = Vec::new();
            for att in &result.attachments {
                if let Some(url) = &att.inline_data_url {
                    image_parts.push(InputContentPart::InputImage {
                        image_url: url.clone(),
                    });
                } else {
                    let dev = att.source_device_id.as_deref().unwrap_or("unknown");
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&format!(
                        "[image_unavailable: {} (device={}, mime={}); call read again if needed]",
                        att.source_path, dev, att.mime_type
                    ));
                }
            }
            let mut parts = Vec::with_capacity(1 + image_parts.len());
            parts.push(InputContentPart::InputText { text });
            parts.extend(image_parts);
            FunctionCallOutputContent::Parts(parts)
        };
        items.push(ContextItem::FunctionCallOutput {
            call_id: result.call_id.clone(),
            output,
        });
    }

    for call_id in requested_call_ids {
        if answered.contains(&call_id) {
            continue;
        }
        items.push(ContextItem::FunctionCallOutput {
            call_id: call_id.to_string(),
            output: FunctionCallOutputContent::Text(
                "[tool_error] missing tool result".to_string(),
            ),
        });
    }
}

fn append_payload_items(
    items: &mut Vec<ContextItem>,
    event: &EventEnvelope,
    owner_user_id: &str,
) {
    match &event.payload {
        EventPayload::InputRecorded {
            origin,
            content,
            speaker_user_id,
            ..
        } => {
            items.push(ContextItem::Message {
                role: ContextRole::User,
                content: format_input(
                    *origin,
                    content,
                    event.occurred_at,
                    speaker_user_id.as_deref(),
                    owner_user_id,
                ),
            });
        }
        EventPayload::AgentStepCompleted {
            outputs,
            tool_results,
            ..
        } => {
            append_step_outputs_and_results(items, outputs, tool_results);
        }
        // Directory/Memory/Conflict/Compact/Policy/Dreaming events do not inject raw stream messages.
        EventPayload::MemoryUpdated { .. }
        | EventPayload::ConflictRecorded { .. }
        | EventPayload::ExperienceCreated { .. }
        | EventPayload::ExperienceUpdated { .. }
        | EventPayload::CompactCheckpoint { .. }
        | EventPayload::EventRevoked { .. }
        | EventPayload::WakeRuleUpserted { .. }
        | EventPayload::WakeRuleDeleted { .. }
        | EventPayload::CharacterPolicyUpdated { .. }
        | EventPayload::DreamCheckpointRecorded { .. }
        | EventPayload::ExperienceStreamArchived { .. }
        | EventPayload::OwnerKeyRotated { .. }
        | EventPayload::JobChanged { .. }
        | EventPayload::InboxReceipt { .. }
        | EventPayload::Board { .. }
        | EventPayload::SkillChanged { .. } => {}
    }
}

fn format_speaker_tag(speaker_user_id: Option<&str>, owner_user_id: &str) -> String {
    match speaker_user_id {
        Some(uid) if !owner_user_id.is_empty() && uid == owner_user_id => {
            format!("[Owner:{uid}] ")
        }
        Some(uid) => format!("[Peer:{uid}] "),
        None => "[UnknownSpeaker] ".to_string(),
    }
}

fn format_input(
    origin: InputOrigin,
    content: &str,
    occurred_at_ms: i64,
    speaker_user_id: Option<&str>,
    owner_user_id: &str,
) -> String {
    let ts_prefix = format_utc_timestamp(occurred_at_ms)
        .map(|ts| format!("[{ts}] "))
        .unwrap_or_default();
    match origin {
        InputOrigin::UserClient => {
            let speaker = format_speaker_tag(speaker_user_id, owner_user_id);
            format!("{ts_prefix}{speaker}{content}")
        }
        InputOrigin::SystemPrompt => format!("[system_prompt] {ts_prefix}\n{content}"),
        InputOrigin::PostToolGuidance => format!("[post_tool_guidance]\n{content}"),
        InputOrigin::ExternalTrigger => format!("[external_trigger] {ts_prefix}\n{content}"),
        InputOrigin::SyncDirectoryHint => format!("[sync_directory_hint]\n{content}"),
        InputOrigin::PeerRelay => format!("[peer_relay] {ts_prefix}\n{content}"),
        InputOrigin::RuntimeNotice => format!("[runtime_notice] {ts_prefix}\n{content}"),
    }
}

/// Formats realistic Unix-ms timestamps (>= 2000-01-01 UTC) into deterministic
/// `YYYY-MM-DD HH:MM:SS UTC` strings without external date crates.
fn format_utc_timestamp(occurred_at_ms: i64) -> Option<String> {
    const Y2K_MS: i64 = 946_684_800_000;
    if occurred_at_ms < Y2K_MS {
        return None;
    }
    let total_secs = occurred_at_ms.div_euclid(1000);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let days = total_secs.div_euclid(86_400);

    // Howard Hinnant civil-from-days algorithm (Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    Some(format!(
        "{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02} UTC"
    ))
}

const MAX_DREAM_DIRECTORY_SUMMARIES: usize = 3;

fn format_experience_directory(
    state: &CoreState,
    active_experience: Option<&ExperienceSummary>,
    viewer_policy: &CharacterPolicy,
    max_experiences: usize,
) -> Option<String> {
    if state.experiences.is_empty() {
        return None;
    }
    let active_exp = active_experience?;
    let visible = |exp: &&ExperienceSummary| {
        is_experience_visible(exp, active_exp, viewer_policy, ExperienceVisibilityScope::Chat)
    };

    let mut recent_conversations: Vec<&ExperienceSummary> = state
        .experiences
        .values()
        .filter(|exp| exp.category == ExperienceCategory::Conversation)
        .filter(visible)
        .collect();
    let mut recent_dreams: Vec<&ExperienceSummary> = state
        .experiences
        .values()
        .filter(|exp| exp.category == ExperienceCategory::Dream)
        .filter(|exp| {
            exp.summary
                .as_deref()
                .is_some_and(|summary| !summary.trim().is_empty())
        })
        .filter(visible)
        .collect();

    let by_recent = |a: &&ExperienceSummary, b: &&ExperienceSummary| {
        b.last_active_at
            .cmp(&a.last_active_at)
            .then_with(|| b.experience_id.cmp(&a.experience_id))
    };
    recent_conversations.sort_by(by_recent);
    recent_dreams.sort_by(by_recent);
    recent_conversations.truncate(max_experiences);
    recent_dreams.truncate(MAX_DREAM_DIRECTORY_SUMMARIES);

    let mut sections = Vec::new();
    if !recent_conversations.is_empty() {
        let mut lines = vec![
            "[experience_directory] Recent experiences (use experience.open to inspect details):"
                .to_string(),
        ];
        for exp in recent_conversations {
            lines.push(format_directory_entry(exp));
        }
        sections.push(lines.join("\n"));
    }
    if !recent_dreams.is_empty() {
        let mut lines = vec![
            "[recent_dreams] Recent dream summaries (separate from daytime conversations; use experience.open to inspect details):"
                .to_string(),
        ];
        for exp in recent_dreams {
            lines.push(format_directory_entry(exp));
        }
        sections.push(lines.join("\n"));
    }
    if sections.is_empty() {
        None
    } else {
        Some(sections.join("\n\n"))
    }
}

fn format_directory_entry(exp: &ExperienceSummary) -> String {
    let title = exp.title.as_deref().unwrap_or("(untitled)");
    let tags_suffix = if exp.tags.is_empty() {
        String::new()
    } else {
        let joined = exp
            .tags
            .iter()
            .map(|t| format!("#{t}"))
            .collect::<Vec<_>>()
            .join(" ");
        format!(" | tags=[{joined}]")
    };
    let summary_suffix = exp
        .summary
        .as_deref()
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
        .map(|s| {
            let mut truncated: String = s.chars().take(180).collect();
            if s.chars().count() > 180 {
                truncated.push('…');
            }
            format!(" | summary={truncated}")
        })
        .unwrap_or_default();
    format!(
        "- {} | {} | {} | device={}{}{}",
        exp.experience_id,
        title,
        format_status(exp.status),
        exp.last_active_device_id,
        tags_suffix,
        summary_suffix
    )
}

fn format_checkpoint(checkpoint: &CheckpointRecord, cumulative_covered_count: usize) -> String {
    let prev = checkpoint
        .previous_checkpoint_id
        .map(|id| id.to_string())
        .unwrap_or_else(|| "none".to_string());
    let header = format!(
        "[compact_checkpoint id={} experience_id={} previous_checkpoint_id={} direct_covered={} total_covered={}]\nA note I left myself earlier in this conversation (past context, not a new request):\n{}\n\n[lossless_expand] This is a compacted summary. To inspect or filter the exact original events behind it inside `run_js`, call: await callTool(\"experience.expand_compact\", {{ checkpoint_id: \"{}\", include_previous: false }})",
        checkpoint.checkpoint_event_id,
        checkpoint.experience_id,
        prev,
        checkpoint.direct_covered_event_ids.len(),
        cumulative_covered_count,
        checkpoint.summary,
        checkpoint.checkpoint_event_id,
    );

    let mut sections = vec![header];
    if !checkpoint.references.is_empty() {
        let mut ref_lines = vec![
            "[prior_references] The following references were loaded before compaction. If any of them is relevant to your current action, re-read it:".to_string(),
        ];
        for r in &checkpoint.references {
            ref_lines.push(format_reference(r));
        }
        sections.push(ref_lines.join("\n"));
    }
    sections.join("\n\n")
}

fn format_reference(reference: &CompactReference) -> String {
    match &reference.note {
        Some(note) if !note.trim().is_empty() => {
            format!("- [{}] {} ({})", reference.kind, reference.target, note.trim())
        }
        _ => format!("- [{}] {}", reference.kind, reference.target),
    }
}

fn format_status(status: ExperienceStatus) -> &'static str {
    match status {
        ExperienceStatus::Active => "active",
        ExperienceStatus::Completed => "completed",
    }
}
