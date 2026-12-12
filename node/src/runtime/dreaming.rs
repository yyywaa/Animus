use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use uuid::Uuid;

use crate::core::{
    ContextItem, ContextRole, CoreState, EventEnvelope, EventPayload, MemoryLayer,
    MemoryUpdateSource, ModelOutputItem, SyncChannel,
};
use crate::storage::StoreHandle;

use super::llm::{LlmProvider, ModelRequest};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DreamOutcome {
    SkippedNoNewEvents,
    Updated {
        digested_count: usize,
        updated_layers: Vec<MemoryLayer>,
    },
}

#[derive(Debug, Deserialize)]
struct DreamProposal {
    #[serde(default)]
    soul: Option<String>,
    #[serde(default)]
    habits: serde_json::Value,
    #[serde(default)]
    user_long_term: Option<String>,
    #[serde(default)]
    user_recent: Option<String>,
}

/// Independent short-lived background Dreaming runner.
/// Never touches the live conversation `LocalContext`, allows restrained
/// first-person evolution of Layer 1 (`Soul`), consolidates `UserLongTerm` and
/// `UserRecent`, and tracks exact `digested_event_ids` so late-synced events
/// from offline devices are never missed.
pub struct DreamingEngine;

impl DreamingEngine {
    pub async fn run_once(
        character_id: &str,
        device_id: &str,
        model: &str,
        store: &StoreHandle,
        llm: &Arc<dyn LlmProvider>,
    ) -> Result<DreamOutcome, String> {
        let all_events = store
            .load_for_fold(character_id)
            .await
            .map_err(|e| format!("dreaming failed to load ledger: {e}"))?;
        let state = CoreState::fold(character_id, &all_events);

        let already_digested = state.all_digested_event_ids();
        let undigested: Vec<&EventEnvelope> = all_events
            .iter()
            .filter(|ev| {
                ev.payload.sync_channel() == SyncChannel::Stream
                    && !already_digested.contains(&ev.event_id)
            })
            .collect();

        if undigested.is_empty() {
            return Ok(DreamOutcome::SkippedNoNewEvents);
        }

        let digested_ids: Vec<Uuid> = undigested.iter().map(|e| e.event_id).collect();
        let feedback = super::persona::feedback(&state, &all_events);
        let mut prompt_items = build_dreaming_prompt(&state, &undigested);
        super::persona::extend_prompt(&mut prompt_items, &feedback);

        let outputs = llm
            .complete(ModelRequest {
                model,
                input: &prompt_items,
                prompt_cache_key: None,
            })
            .await?;

        let raw_text = outputs
            .into_iter()
            .rev()
            .find_map(|item| match item {
                ModelOutputItem::Message { text } => Some(text),
                _ => None,
            })
            .ok_or_else(|| "dreaming model returned no message".to_string())?;

        let mut proposal = parse_dream_proposal(&raw_text)?;
        let current = &state.memory(MemoryLayer::Soul).content;
        let (next, support) = super::persona::evolve(current, proposal.soul.as_deref(),
            &proposal.habits, &feedback, &digested_ids);
        proposal.soul = next;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);

        let mut batch = Vec::new();
        let mut updated_layers = Vec::new();

        if let Some(soul) = proposal.soul {
            let trimmed = soul.trim();
            if !trimmed.is_empty() && trimmed != state.memory(MemoryLayer::Soul).content.trim() {
                let base_rev = state.memory(MemoryLayer::Soul).revision;
                let digested_ids: Vec<_> = digested_ids.iter().chain(support.iter())
                    .copied().collect::<std::collections::BTreeSet<_>>().into_iter().collect();
                batch.push(
                    EventEnvelope::new(
                        Uuid::now_v7(),
                        character_id,
                        now_ms,
                        device_id,
                        EventPayload::MemoryUpdated {
                            layer: MemoryLayer::Soul,
                            source: MemoryUpdateSource::Dreaming,
                            content: soul,
                            base_revision: base_rev,
                            digested_event_ids: digested_ids.clone(),
                            resolves_conflict_id: None,
                        },
                    )
                    .map_err(|e| format!("invalid dreaming soul event: {e}"))?,
                );
                updated_layers.push(MemoryLayer::Soul);
            }
        }

        if let Some(long_term) = proposal.user_long_term {
            let base_rev = state.memory(MemoryLayer::UserLongTerm).revision;
            batch.push(
                EventEnvelope::new(
                    Uuid::now_v7(),
                    character_id,
                    now_ms,
                    device_id,
                    EventPayload::MemoryUpdated {
                        layer: MemoryLayer::UserLongTerm,
                        source: MemoryUpdateSource::Dreaming,
                        content: long_term,
                        base_revision: base_rev,
                        digested_event_ids: digested_ids.clone(),
                        resolves_conflict_id: None,
                    },
                )
                .map_err(|e| format!("invalid dreaming long_term event: {e}"))?,
            );
            updated_layers.push(MemoryLayer::UserLongTerm);
        }

        // Always record `digested_event_ids` on UserRecent (keeping existing content if unchanged)
        // so these events are marked digested even if only one layer changed.
        let recent_content = proposal
            .user_recent
            .unwrap_or_else(|| state.memory(MemoryLayer::UserRecent).content.clone());
        let recent_rev = state.memory(MemoryLayer::UserRecent).revision;
        batch.push(
            EventEnvelope::new(
                Uuid::now_v7(),
                character_id,
                now_ms,
                device_id,
                EventPayload::MemoryUpdated {
                    layer: MemoryLayer::UserRecent,
                    source: MemoryUpdateSource::Dreaming,
                    content: recent_content,
                    base_revision: recent_rev,
                    digested_event_ids: digested_ids.clone(),
                    resolves_conflict_id: None,
                },
            )
            .map_err(|e| format!("invalid dreaming recent event: {e}"))?,
        );
        updated_layers.push(MemoryLayer::UserRecent);

        store
            .append_local_batch(batch)
            .await
            .map_err(|e| format!("dreaming failed to persist memory updates: {e}"))?;

        Ok(DreamOutcome::Updated {
            digested_count: digested_ids.len(),
            updated_layers,
        })
    }
}

fn build_dreaming_prompt(state: &CoreState, undigested: &[&EventEnvelope]) -> Vec<ContextItem> {
    let system = concat!(
        "You are running an offline Dreaming memory consolidation pass for a single Character.\n",
        "Rules:\n",
        "1. Layer 1 (`soul`) is the character's own living worldview, tastes, views, and self-reflection in first person. Return `null` unless recent experiences genuinely shifted how the character sees itself or the world; never flatten it into generic helpful-assistant prose.\n",
        "2. Consolidate stable, recurring facts into Layer 2 (`user_long_term`), distinguishing past vs current state.\n",
        "3. Refresh Layer 3 (`user_recent`) with current preferences/active context and forget obsolete items.\n",
        "4. Reply with strict JSON only: {\"soul\": \"...\" | null, \"user_long_term\": \"...\" | null, \"user_recent\": \"...\" | null}."
    );

    let events_json = serde_json::to_string_pretty(undigested).unwrap_or_else(|_| "[]".to_string());
    let user_body = format!(
        "# Layer 1: Soul (current)\n{}\n\n# Layer 2: UserLongTerm (current)\n{}\n\n# Layer 3: UserRecent (current)\n{}\n\n# Undigested Stream Events ({})\n{}",
        state.memory(MemoryLayer::Soul).content,
        state.memory(MemoryLayer::UserLongTerm).content,
        state.memory(MemoryLayer::UserRecent).content,
        undigested.len(),
        events_json,
    );

    vec![
        ContextItem::Message {
            role: ContextRole::System,
            content: system.to_string(),
        },
        ContextItem::Message {
            role: ContextRole::User,
            content: user_body,
        },
    ]
}

fn parse_dream_proposal(raw: &str) -> Result<DreamProposal, String> {
    let trimmed = raw.trim();
    let json_slice = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);

    serde_json::from_str(json_slice)
        .map_err(|e| format!("failed to parse dreaming JSON proposal: {e} (raw: {trimmed})"))
}
