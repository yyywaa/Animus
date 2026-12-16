use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use uuid::Uuid;

use crate::core::{
    ContextItem, ContextRole, CoreState, EventEnvelope, EventPayload, MemorySlot,
    MemoryUpdateSource, ModelOutputItem, OpenConflict,
};
use crate::storage::StoreHandle;

use super::llm::{LlmProvider, ModelRequest};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictFixOutcome {
    pub resolved_conflict_ids: Vec<Uuid>,
    pub emitted_event_ids: Vec<Uuid>,
}

/// Independent short-lived conflict merger.
/// Reads open conflicts from folded `CoreState`, launches an isolated LLM merge
/// call (never touching live `LocalContext` or breaking Prefix Cache), and appends
/// a single atomic `MemoryUpdated` event carrying `base_revision` and
/// `resolves_conflict_id`.
pub struct ConflictFixEngine;

impl ConflictFixEngine {
    pub async fn resolve_open_conflicts(
        character_id: &str,
        device_id: &str,
        model: &str,
        store: &StoreHandle,
        llm: &Arc<dyn LlmProvider>,
    ) -> Result<ConflictFixOutcome, String> {
        Self::resolve_open_conflicts_for_uuid(
            crate::legacy_character_uuid(character_id),
            device_id,
            model,
            store,
            llm,
        )
        .await
    }

    pub async fn resolve_open_conflicts_for_uuid(
        character_uuid: Uuid,
        device_id: &str,
        model: &str,
        store: &StoreHandle,
        llm: &Arc<dyn LlmProvider>,
    ) -> Result<ConflictFixOutcome, String> {
        let events = store
            .load_events(character_uuid)
            .await
            .map_err(|e| format!("fix engine failed to load ledger: {e}"))?;
        let mut working_state = CoreState::fold(character_uuid, &events);

        if working_state.open_conflicts.is_empty() {
            return Ok(ConflictFixOutcome {
                resolved_conflict_ids: Vec::new(),
                emitted_event_ids: Vec::new(),
            });
        }

        let conflicts: Vec<OpenConflict> = working_state.open_conflicts.values().cloned().collect();
        let mut resolved_conflict_ids = Vec::new();
        let mut emitted_event_ids = Vec::new();

        for conflict in &conflicts {
            if working_state
                .memory(&conflict.slot)
                .is_some_and(|d| d.locked)
            {
                continue;
            }
            let current_content = working_state.memory_content(&conflict.slot).to_string();
            let current_rev = working_state.memory_revision(&conflict.slot);
            // The winning revision may still be on a later pull page.
            if current_rev < conflict.cloud_revision {
                continue;
            }
            let prompt = build_fix_prompt(conflict, &current_content);

            let outputs = llm
                .complete(ModelRequest {
                    model,
                    input: &prompt,
                    prompt_cache_key: None,
                    reasoning_effort: None,
                })
                .await?;

            let merged_content = outputs
                .into_iter()
                .rev()
                .find_map(|item| match item {
                    ModelOutputItem::Message { text } => Some(text.trim().to_string()),
                    _ => None,
                })
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!(
                        "conflict fix model returned empty merge for conflict {}",
                        conflict.conflict_event_id
                    )
                })?;

            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);

            let fix_event = EventEnvelope::new(
                Uuid::now_v7(),
                character_uuid,
                now_ms,
                device_id,
                EventPayload::MemoryUpdated {
                    slot: conflict.slot.clone(),
                    content: merged_content,
                    base_revision: current_rev,
                    source: MemoryUpdateSource::ConflictFix,
                    digested_event_ids: Vec::new(),
                    locked: None,
                    resolves_conflict_id: Some(conflict.conflict_event_id),
                },
            )
            .map_err(|e| format!("invalid fix event: {e}"))?;

            let event_id = fix_event.event_id;
            if !store
                .commit_memory(vec![fix_event.clone()])
                .await
                .map_err(|e| format!("fix engine failed to persist resolution event: {e}"))?
            {
                break;
            }
            working_state.apply_in_place(&fix_event);

            resolved_conflict_ids.push(conflict.conflict_event_id);
            emitted_event_ids.push(event_id);
        }

        Ok(ConflictFixOutcome {
            resolved_conflict_ids,
            emitted_event_ids,
        })
    }
}

fn build_fix_prompt(conflict: &OpenConflict, cloud_content: &str) -> Vec<ContextItem> {
    let slot_key = conflict.slot.slot_key();
    let privacy_note = match &conflict.slot {
        MemorySlot::Soul => {
            "This is the character's Soul slot: keep only self-identity/worldview and NEVER include private facts about specific users."
        }
        MemorySlot::Relationship { .. } => {
            "This is a non-private Relationship slot: keep only public social impressions and NEVER include private secrets."
        }
        MemorySlot::PrivateLongTerm { .. } | MemorySlot::PrivateRecent { .. } => {
            "This is a 1:1 private memory slot for a single user."
        }
    };

    let system = ContextItem::Message {
        role: ContextRole::System,
        content: format!(
            "You are an isolated conflict-resolution merger for a personal agent memory document. \
             {privacy_note} \
             Merge the authoritative cloud version and the conflicting local version into a single \
             coherent, concise document preserving non-conflicting facts from both sides and keeping \
             current states distinct from past states. Output ONLY the merged document text with no \
             markdown fences or commentary."
        ),
    };

    let user = ContextItem::Message {
        role: ContextRole::User,
        content: format!(
            "Memory slot: {slot_key}\n\n\
             === Authoritative Cloud Version ===\n{cloud_content}\n\n\
             === Conflicting Local Version (from device `{}`) ===\n{}",
            conflict.source_device_id, conflict.local_content
        ),
    };

    vec![system, user]
}
