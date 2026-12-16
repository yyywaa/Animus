use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use uuid::Uuid;

use crate::core::{
    ContextItem, ContextRole, CoreState, EventEnvelope, EventPayload, ExperienceKind, MemorySlot,
    MemoryUpdateSource, ModelOutputItem, SkillActor, SkillChangeOp, SyncChannel,
};
use crate::storage::StoreHandle;

use super::llm::{LlmProvider, ModelRequest};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DreamOutcome {
    SkippedNoNewEvents,
    Updated {
        digested_count: usize,
        experiences_processed: usize,
        updated_layers: Vec<MemorySlot>,
    },
}

#[derive(Debug, Deserialize)]
struct LayerDreamDecision {
    should_update: bool,
    #[serde(default)]
    content: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SkillReflectionDecision {
    should_update: bool,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    operations: Vec<SkillChangeOp>,
}

/// Independent short-lived background Dreaming runner.
/// Never touches the live conversation `LocalContext`. Processes each recently
/// changed Experience in chronological order with its full current stream
/// context (latest `CompactCheckpoint` summary + uncovered stream, or full
/// stream), branching strictly on `ExperienceKind`:
/// - `Direct { peer_user_id }`: `PrivateRecent(peer)` -> `PrivateLongTerm(peer)`
///   -> `Relationship(peer)` -> `Soul`.
/// - `Group`: `Relationship(uid)` per active speaker -> `Soul` (NEVER touches any `Private*` slot).
/// When all inspected slots return `should_update: false`, emits
/// `DreamCheckpointRecorded` without bumping any memory slot revision.
pub struct DreamingEngine;

impl DreamingEngine {
    pub async fn run_once(
        character_id: &str,
        device_id: &str,
        model: &str,
        store: &StoreHandle,
        llm: &Arc<dyn LlmProvider>,
    ) -> Result<DreamOutcome, String> {
        Self::run_dreaming_for_character_with_cancel(
            crate::legacy_character_uuid(character_id),
            device_id,
            model,
            store,
            llm,
            || false,
        )
        .await
    }

    pub async fn run_once_with_cancel<F>(
        character_id: &str,
        device_id: &str,
        model: &str,
        store: &StoreHandle,
        llm: &Arc<dyn LlmProvider>,
        is_cancelled: F,
    ) -> Result<DreamOutcome, String>
    where
        F: Fn() -> bool,
    {
        Self::run_dreaming_for_character_with_cancel(
            crate::legacy_character_uuid(character_id),
            device_id,
            model,
            store,
            llm,
            is_cancelled,
        )
        .await
    }

    pub async fn run_dreaming_for_character(
        character_uuid: Uuid,
        device_id: &str,
        model: &str,
        store: &StoreHandle,
        llm: &Arc<dyn LlmProvider>,
    ) -> Result<DreamOutcome, String> {
        Self::run_dreaming_for_character_with_cancel(
            character_uuid,
            device_id,
            model,
            store,
            llm,
            || false,
        )
        .await
    }

    pub async fn run_dreaming_for_character_with_cancel<F>(
        character_uuid: Uuid,
        device_id: &str,
        model: &str,
        store: &StoreHandle,
        llm: &Arc<dyn LlmProvider>,
        is_cancelled: F,
    ) -> Result<DreamOutcome, String>
    where
        F: Fn() -> bool,
    {
        let character_key = character_uuid.to_string();
        let all_events = store
            .load_events(character_uuid)
            .await
            .map_err(|e| format!("dreaming failed to load ledger: {e}"))?;
        let mut state = CoreState::fold(character_uuid, &all_events);

        let already_digested = state.all_digested_event_ids();
        let mut by_experience: BTreeMap<Uuid, Vec<EventEnvelope>> = BTreeMap::new();
        let mut orphan_events: Vec<EventEnvelope> = Vec::new();

        for ev in &all_events {
            if ev.payload.sync_channel() != SyncChannel::Stream
                || already_digested.contains(&ev.event_id)
                || state.revoked_event_ids.contains(&ev.event_id)
            {
                continue;
            }
            if let Some(exp_id) = ev.payload.experience_id() {
                // The directory can arrive before the corresponding stream page.
                if state
                    .experiences
                    .get(&exp_id)
                    .and_then(|e| e.stream_tip)
                    .is_some_and(|id| !state.seen_event_ids.contains(&id))
                {
                    continue;
                }
                by_experience.entry(exp_id).or_default().push(ev.clone());
            } else {
                orphan_events.push(ev.clone());
            }
        }

        if by_experience.is_empty() && orphan_events.is_empty() {
            return Ok(DreamOutcome::SkippedNoNewEvents);
        }

        // Order changed experiences chronologically by last_active_at (tie-break by UUID).
        let mut ordered_experiences: Vec<(i64, Uuid, Vec<EventEnvelope>)> = by_experience
            .into_iter()
            .map(|(exp_id, evs)| {
                let ts = state
                    .experiences
                    .get(&exp_id)
                    .map(|s| s.last_active_at)
                    .unwrap_or_else(|| evs.iter().map(|e| e.occurred_at).max().unwrap_or(0));
                (ts, exp_id, evs)
            })
            .collect();
        ordered_experiences.sort_by_key(|(ts, exp_id, _)| (*ts, *exp_id));

        let mut total_digested = 0usize;
        let mut experiences_processed = 0usize;
        let mut updated_layers_set: Vec<MemorySlot> = Vec::new();

        for (_ts, exp_id, undigested_evs) in ordered_experiences {
            if is_cancelled() {
                break;
            }

            let full_stream = store
                .load_experience_stream(&character_key, exp_id)
                .await
                .map_err(|e| format!("dreaming failed to load experience stream {exp_id}: {e}"))?;

            let undigested_ids: BTreeSet<Uuid> =
                undigested_evs.iter().map(|e| e.event_id).collect();
            let context_text =
                build_experience_context(&state, exp_id, &full_stream, &undigested_ids);
            let digested_vec: Vec<Uuid> = undigested_evs.iter().map(|e| e.event_id).collect();

            let slot_order = select_slots_for_experience(&state, exp_id, &undigested_evs);

            let changed_layers = process_unit(
                character_uuid,
                exp_id,
                device_id,
                model,
                &mut state,
                &slot_order,
                &context_text,
                &digested_vec,
                store,
                llm,
            )
            .await?;

            total_digested += digested_vec.len();
            experiences_processed += 1;
            for layer in changed_layers {
                if !updated_layers_set.contains(&layer) {
                    updated_layers_set.push(layer);
                }
            }

            // Reuse-gated autonomous Skill Reflection for owner Direct experiences only.
            let is_owner_direct = state.experiences.get(&exp_id).is_some_and(|exp| {
                matches!(
                    &exp.kind,
                    ExperienceKind::Direct { peer_user_id }
                        if state.policy.owner_user_id.is_empty()
                            || peer_user_id == &state.policy.owner_user_id
                )
            });
            if is_owner_direct && !is_cancelled() {
                let _ = reflect_skills_for_experience(
                    character_uuid,
                    device_id,
                    model,
                    &mut state,
                    &context_text,
                    store,
                    llm,
                )
                .await;
            }
        }

        if !orphan_events.is_empty() && !is_cancelled() {
            let undigested_ids: BTreeSet<Uuid> =
                orphan_events.iter().map(|e| e.event_id).collect();
            let context_text = format_events_section(None, &orphan_events, &undigested_ids);
            let digested_vec: Vec<Uuid> = orphan_events.iter().map(|e| e.event_id).collect();
            // Fail-closed for orphan events without an ExperienceKind: Soul only.
            let slot_order = vec![MemorySlot::Soul];

            let changed_layers = process_unit(
                character_uuid,
                Uuid::nil(),
                device_id,
                model,
                &mut state,
                &slot_order,
                &context_text,
                &digested_vec,
                store,
                llm,
            )
            .await?;

            total_digested += digested_vec.len();
            experiences_processed += 1;
            for layer in changed_layers {
                if !updated_layers_set.contains(&layer) {
                    updated_layers_set.push(layer);
                }
            }
        }

        if experiences_processed == 0 {
            return Ok(DreamOutcome::SkippedNoNewEvents);
        }

        Ok(DreamOutcome::Updated {
            digested_count: total_digested,
            experiences_processed,
            updated_layers: updated_layers_set,
        })
    }
}

/// Determines the ordered list of `MemorySlot`s to evaluate for a single experience:
/// - `Direct { peer_user_id }`: `PrivateRecent(peer)` -> `PrivateLongTerm(peer)` -> `Relationship(peer)` -> `Soul`.
/// - `Group` (or unknown/unestablished, fail-closed): `Relationship(uid)` for each
///   distinct active speaker in `undigested_evs` -> `Soul`. NEVER touches `Private*`.
fn select_slots_for_experience(
    state: &CoreState,
    experience_id: Uuid,
    undigested_evs: &[EventEnvelope],
) -> Vec<MemorySlot> {
    match state.experiences.get(&experience_id).map(|e| &e.kind) {
        Some(ExperienceKind::Direct { peer_user_id }) => vec![
            MemorySlot::PrivateRecent {
                user_id: peer_user_id.clone(),
            },
            MemorySlot::PrivateLongTerm {
                user_id: peer_user_id.clone(),
            },
            MemorySlot::Relationship {
                user_id: peer_user_id.clone(),
            },
            MemorySlot::Soul,
        ],
        Some(ExperienceKind::Group) | None => {
            let active_speakers: BTreeSet<String> = undigested_evs
                .iter()
                .filter_map(|ev| match &ev.payload {
                    EventPayload::InputRecorded {
                        speaker_user_id: Some(uid),
                        ..
                    } if !uid.trim().is_empty() => Some(uid.clone()),
                    _ => None,
                })
                .collect();
            let mut slots: Vec<MemorySlot> = active_speakers
                .into_iter()
                .map(|user_id| MemorySlot::Relationship { user_id })
                .collect();
            slots.push(MemorySlot::Soul);
            slots
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn process_unit(
    character_uuid: Uuid,
    experience_id: Uuid,
    device_id: &str,
    model: &str,
    state: &mut CoreState,
    slot_order: &[MemorySlot],
    experience_context: &str,
    digested_ids: &[Uuid],
    store: &StoreHandle,
    llm: &Arc<dyn LlmProvider>,
) -> Result<Vec<MemorySlot>, String> {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    let mut batch = Vec::new();
    let mut updated_layers = Vec::new();

    for slot in slot_order {
        if state.memory(slot).is_some_and(|d| d.locked) {
            continue;
        }
        let current_content = state.memory_content(slot).to_string();
        let prompt_items = build_layer_prompt(slot, &current_content, experience_context);
        let outputs = llm
            .complete(ModelRequest {
                model,
                input: &prompt_items,
                prompt_cache_key: None,
                reasoning_effort: None,
            })
            .await?;

        let raw_text = outputs
            .into_iter()
            .rev()
            .find_map(|item| match item {
                ModelOutputItem::Message { text } => Some(text),
                _ => None,
            })
            .ok_or_else(|| format!("dreaming model returned no message for {slot:?}"))?;

        let decision = parse_layer_decision(&raw_text)?;
        if decision.should_update
            && let Some(new_content) = decision.content
        {
            let trimmed = new_content.trim();
            if !trimmed.is_empty() && trimmed != current_content.trim() {
                let base_rev = state.memory_revision(slot);
                let ev = EventEnvelope::new(
                    Uuid::now_v7(),
                    character_uuid,
                    now_ms,
                    device_id,
                    EventPayload::MemoryUpdated {
                        slot: slot.clone(),
                        source: MemoryUpdateSource::Dreaming,
                        content: new_content,
                        base_revision: base_rev,
                        digested_event_ids: digested_ids.to_vec(),
                        locked: None,
                        resolves_conflict_id: None,
                    },
                )
                .map_err(|e| format!("invalid dreaming {slot:?} event: {e}"))?;
                batch.push(ev);
                updated_layers.push(slot.clone());
            }
        }
    }

    if batch.is_empty() {
        let ev = EventEnvelope::new(
            Uuid::now_v7(),
            character_uuid,
            now_ms,
            device_id,
            EventPayload::DreamCheckpointRecorded {
                experience_id,
                digested_event_ids: digested_ids.to_vec(),
            },
        )
        .map_err(|e| format!("invalid dreaming checkpoint event: {e}"))?;
        batch.push(ev);
    }

    if !store
        .commit_memory(batch.clone())
        .await
        .map_err(|e| format!("dreaming failed to persist memory updates: {e}"))?
    {
        return Err("Memory changed or was locked during Dreaming, retry with current revisions".into());
    }

    for ev in &batch {
        state.apply_in_place(ev);
    }

    Ok(updated_layers)
}

/// Builds the full current context for a single Experience so the model always
/// sees continuity rather than isolated delta fragments:
/// - If compacted before: latest `CompactCheckpoint` summary + all uncovered events.
/// - Otherwise: all non-revoked events in this Experience's stream.
fn build_experience_context(
    state: &CoreState,
    experience_id: Uuid,
    full_stream: &[EventEnvelope],
    undigested_ids: &BTreeSet<Uuid>,
) -> String {
    let title = state
        .experiences
        .get(&experience_id)
        .and_then(|s| s.title.as_deref())
        .unwrap_or("(untitled)");

    let (checkpoint_summary, events_to_show): (Option<&str>, Vec<EventEnvelope>) =
        if let Some(cp) = state.latest_checkpoint(experience_id) {
            let covered = state.cumulative_covered_event_ids(cp.checkpoint_event_id);
            let remaining = full_stream
                .iter()
                .filter(|ev| {
                    !state.revoked_event_ids.contains(&ev.event_id)
                        && !matches!(ev.payload, EventPayload::CompactCheckpoint { .. })
                        && !covered.contains(&ev.event_id)
                })
                .cloned()
                .collect();
            (Some(cp.summary.as_str()), remaining)
        } else {
            let all = full_stream
                .iter()
                .filter(|ev| {
                    !state.revoked_event_ids.contains(&ev.event_id)
                        && !matches!(ev.payload, EventPayload::CompactCheckpoint { .. })
                })
                .cloned()
                .collect();
            (None, all)
        };

    let header = format!("# Experience: {title} ({experience_id})\n\n");
    let body = format_events_section(checkpoint_summary, &events_to_show, undigested_ids);
    format!("{header}{body}")
}

fn format_events_section(
    checkpoint_summary: Option<&str>,
    events: &[EventEnvelope],
    undigested_ids: &BTreeSet<Uuid>,
) -> String {
    let mut sections = Vec::new();
    if let Some(summary) = checkpoint_summary {
        sections.push(format!("## Previous Compact Summary\n{summary}"));
    }

    let mut lines = Vec::new();
    for ev in events {
        let tag = if undigested_ids.contains(&ev.event_id) {
            "NEW"
        } else {
            "PRIOR_CONTEXT"
        };
        let rendered = serde_json::to_string(ev).unwrap_or_else(|_| "{}".to_string());
        lines.push(format!("[{tag}] {rendered}"));
    }
    sections.push(format!(
        "## Stream Context ({} events; [NEW] marks events added since the last Dreaming pass)\n{}",
        events.len(),
        lines.join("\n")
    ));
    sections.join("\n\n")
}

fn build_layer_prompt(
    slot: &MemorySlot,
    current_content: &str,
    experience_context: &str,
) -> Vec<ContextItem> {
    let (slot_label, rules) = match slot {
        MemorySlot::PrivateRecent { user_id } => (
            format!("PrivateRecent ({user_id})"),
            format!(
                "You are running a Dreaming pass specifically for `PrivateRecent ({user_id})`.\n\
                 Goal: keep short-term 1:1 private context, ongoing personal matters, recent moods, and active private interactions with `{user_id}` accurate while dropping obsolete items.\n\
                 Use the full Experience stream context (including [PRIOR_CONTEXT]) to understand continuity, and focus on what changed in [NEW] events.\n\
                 If nothing in this experience warrants changing PrivateRecent, return {{\"should_update\": false, \"content\": null}}.\n\
                 Reply with strict JSON only: {{\"should_update\": true|false, \"content\": \"...\" | null}}."
            ),
        ),
        MemorySlot::PrivateLongTerm { user_id } => (
            format!("PrivateLongTerm ({user_id})"),
            format!(
                "You are running a Dreaming pass specifically for `PrivateLongTerm ({user_id})`.\n\
                 Goal: decide independently whether this 1:1 private experience revealed genuinely durable, long-term personal facts, stable private preferences, life milestones, or enduring private context for `{user_id}`.\n\
                 IMPORTANT: Most recent conversations do NOT belong in PrivateLongTerm. Do NOT promote temporary tasks, passing moods, or ordinary recent chatter.\n\
                 If no long-term change occurred, return {{\"should_update\": false, \"content\": null}}.\n\
                 If a genuine long-term update is needed, integrate it cleanly into the existing document while distinguishing past vs current state.\n\
                 Reply with strict JSON only: {{\"should_update\": true|false, \"content\": \"...\" | null}}."
            ),
        ),
        MemorySlot::Relationship { user_id } => (
            format!("Relationship ({user_id})"),
            format!(
                "You are running a Dreaming pass specifically for the NON-PRIVATE `Relationship ({user_id})` slot.\n\
                 Goal: maintain public, shareable social impressions of `{user_id}` (preferred name/address, communication style, collaboration role, areas of expertise).\n\
                 STRICT PRIVACY RULE: NEVER include private secrets, personal confessions, emotional vulnerabilities, or anything that could not be safely seen in a group conversation.\n\
                 If nothing publicly shareable changed about `{user_id}`, return {{\"should_update\": false, \"content\": null}}.\n\
                 Reply with strict JSON only: {{\"should_update\": true|false, \"content\": \"...\" | null}}."
            ),
        ),
        MemorySlot::Soul => (
            "Soul".to_string(),
            concat!(
                "You are running a Dreaming pass specifically for `Soul`.\n",
                "Goal: decide independently whether this experience genuinely shifted the character's own living worldview, tastes, stance, or self-reflection in first person.\n",
                "STRICT PRIVACY RULE: Soul is purely about the character's own self. NEVER write any specific user's private facts, secrets, or personal details into Soul.\n",
                "IMPORTANT: Soul changes rarely. Never flatten it into generic helpful-assistant prose and do NOT update it for routine tasks or user facts.\n",
                "If nothing genuinely shifted the character's inner perspective, return {\"should_update\": false, \"content\": null}.\n",
                "Reply with strict JSON only: {\"should_update\": true|false, \"content\": \"...\" | null}."
            )
            .to_string(),
        ),
    };

    let user_body = format!(
        "# Current {slot_label}\n{}\n\n{}",
        if current_content.trim().is_empty() {
            "(empty)"
        } else {
            current_content
        },
        experience_context,
    );

    vec![
        ContextItem::Message {
            role: ContextRole::System,
            content: rules,
        },
        ContextItem::Message {
            role: ContextRole::User,
            content: user_body,
        },
    ]
}

fn parse_layer_decision(raw: &str) -> Result<LayerDreamDecision, String> {
    let trimmed = raw.trim();
    let json_slice = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);

    serde_json::from_str(json_slice)
        .map_err(|e| format!("failed to parse dreaming layer JSON decision: {e} (raw: {trimmed})"))
}

/// Autonomous, reuse-gated Skill Reflection pass run after Dreaming digests an
/// owner Direct experience. Preserves full tool calls and error trajectories,
/// and enforces a strict reusability bar (defaults to `should_update: false`).
async fn reflect_skills_for_experience(
    character_uuid: Uuid,
    device_id: &str,
    model: &str,
    state: &mut CoreState,
    experience_context: &str,
    store: &StoreHandle,
    llm: &Arc<dyn LlmProvider>,
) -> Result<usize, String> {
    let mut existing_summary = Vec::new();
    for doc in state.skills.values() {
        let files: Vec<&str> = doc.files.keys().map(String::as_str).collect();
        existing_summary.push(format!(
            "- slug=`{}` | name=`{}` | desc=`{}` | files={:?}",
            doc.slug, doc.name, doc.description, files
        ));
    }
    let catalog_block = if existing_summary.is_empty() {
        "(no self-maintained skills yet)".to_string()
    } else {
        existing_summary.join("\n")
    };

    let system_prompt = concat!(
        "You are running an autonomous Skill Reflection pass over a recently digested Experience.\n",
        "STRICT REUSABILITY GATE: Most conversations and tasks do NOT merit creating or updating a Skill.\n",
        "- Default to {\"should_update\": false, \"reason\": \"\", \"operations\": []}.\n",
        "- NEVER create a skill for casual chat, one-off factual Q&A, trivial commands, or narrow single-use answers.\n",
        "- ONLY update when this trajectory reveals genuinely reusable methodology, cross-task workflows, or non-obvious troubleshooting/pitfall lessons.\n",
        "- Pay special attention to FAILED tool calls, error messages, dead ends, and root-cause debugging steps — failure trajectories are often far more valuable than the final success reply.\n",
        "- Structure skills cleanly: `SKILL.md` holds the core methodology/workflow; put detailed tables, checklists, error patterns, or templates into `refs/<name>.md`.\n",
        "- Every change is audited by the user, so write a concise, honest `reason` explaining why this is reusable.\n",
        "Reply with strict JSON only:\n",
        "{\"should_update\": true|false, \"reason\": \"...\", \"operations\": [",
        "{\"op\": \"upsert_file\", \"slug\": \"kebab-slug\", \"path\": \"SKILL.md\"|\"refs/...\", \"name\": \"...\", \"description\": \"...\", \"content\": \"...\"} | ",
        "{\"op\": \"delete_file\", \"slug\": \"...\", \"path\": \"refs/...\"} | ",
        "{\"op\": \"delete_skill\", \"slug\": \"...\"}]}"
    );

    let user_prompt = format!(
        "# Existing Self-Maintained Skills\n{catalog_block}\n\n{experience_context}"
    );

    let input = vec![
        ContextItem::Message {
            role: ContextRole::System,
            content: system_prompt.to_string(),
        },
        ContextItem::Message {
            role: ContextRole::User,
            content: user_prompt,
        },
    ];

    let outputs = llm
        .complete(ModelRequest {
            model,
            input: &input,
            prompt_cache_key: None,
            reasoning_effort: None,
        })
        .await?;

    let raw_text = outputs
        .into_iter()
        .find_map(|item| match item {
            ModelOutputItem::Message { text } => Some(text),
            _ => None,
        })
        .unwrap_or_default();

    let trimmed = raw_text.trim();
    let json_slice = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);

    let decision: SkillReflectionDecision = serde_json::from_str(json_slice)
        .map_err(|e| format!("failed to parse skill reflection JSON: {e}"))?;

    if !decision.should_update || decision.operations.is_empty() {
        return Ok(0);
    }

    let reason = decision.reason.trim().to_string();
    if reason.is_empty() {
        return Ok(0);
    }

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    let mut applied = 0usize;
    for op in decision.operations.into_iter().take(8) {
        let Ok(env) = EventEnvelope::new(
            Uuid::now_v7(),
            character_uuid,
            now_ms,
            device_id.to_string(),
            EventPayload::SkillChanged {
                op,
                actor: SkillActor::Agent,
                reason: reason.clone(),
            },
        ) else {
            continue;
        };
        if store.append_local(env.clone()).await.is_ok() {
            state.apply_in_place(&env);
            applied += 1;
        }
    }
    Ok(applied)
}
