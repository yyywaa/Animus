use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::{
    CompactReference, CompactTrigger, ContextItem, ContextRole, CoreState, EventEnvelope,
    EventPayload, ModelOutputItem,
};
use crate::storage::StoreHandle;

use super::llm::{LlmProvider, ModelRequest};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CompactOutcome {
    SkippedNoUncoveredEvents,
    Compacted {
        checkpoint_event_id: Uuid,
        experience_id: Uuid,
        previous_checkpoint_id: Option<Uuid>,
        covered_count: usize,
        references: Vec<CompactReference>,
        summary: String,
    },
}

/// Lossless short-term working memory compactor (AGENTS.md §6.4).
/// Never deletes raw Experience Stream events; deterministically extracts
/// loaded skills/file references so resuming contexts always prompt re-reading.
pub struct CompactEngine;

impl CompactEngine {
    pub async fn run_once(
        character_id: &str,
        device_id: &str,
        experience_id: Uuid,
        model: &str,
        trigger: CompactTrigger,
        extra_references: Vec<CompactReference>,
        store: &StoreHandle,
        llm: &Arc<dyn LlmProvider>,
    ) -> Result<CompactOutcome, String> {
        Self::run_compact(
            crate::legacy_character_uuid(character_id),
            device_id,
            experience_id,
            model,
            trigger,
            extra_references,
            store,
            llm,
        )
        .await
    }

    /// Runs prefix-free compaction strictly consuming only `experience_id`'s own
    /// uncovered stream events (with `speaker_user_id` metadata) + prior checkpoint.
    /// Never passes System Prefix (`Soul`, `Relationship`, `PrivateMemory`) to the model.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_compact(
        character_uuid: Uuid,
        device_id: &str,
        experience_id: Uuid,
        model: &str,
        trigger: CompactTrigger,
        extra_references: Vec<CompactReference>,
        store: &StoreHandle,
        llm: &Arc<dyn LlmProvider>,
    ) -> Result<CompactOutcome, String> {
        let character_key = character_uuid.to_string();
        let all_events = store
            .load_events(character_uuid)
            .await
            .map_err(|e| format!("compact failed to load ledger: {e}"))?;
        let state = CoreState::fold(character_uuid, &all_events);

        let stream = store
            .load_experience_stream(&character_key, experience_id)
            .await
            .map_err(|e| format!("compact failed to load experience stream: {e}"))?;

        let prev_cp = state.latest_checkpoint(experience_id);
        let prev_cp_id = prev_cp.map(|c| c.checkpoint_event_id);
        let already_covered = prev_cp_id
            .map(|id| state.cumulative_covered_event_ids(id))
            .unwrap_or_default();

        let uncovered: Vec<&EventEnvelope> = stream
            .iter()
            .filter(|ev| {
                !matches!(
                    ev.payload,
                    EventPayload::CompactCheckpoint { .. } | EventPayload::EventRevoked { .. }
                ) && !state.revoked_event_ids.contains(&ev.event_id)
                    && !already_covered.contains(&ev.event_id)
            })
            .collect();

        if uncovered.is_empty() {
            return Ok(CompactOutcome::SkippedNoUncoveredEvents);
        }

        let covered_event_ids: Vec<Uuid> = uncovered.iter().map(|e| e.event_id).collect();
        let references = collect_references(
            prev_cp.map(|c| c.references.as_slice()).unwrap_or(&[]),
            &uncovered,
            extra_references,
        );

        let prompt = build_compact_prompt(
            prev_cp.map(|c| c.summary.as_str()),
            &uncovered,
            &references,
        );
        let outputs = llm
            .complete(ModelRequest {
                model,
                input: &prompt,
                prompt_cache_key: None,
                reasoning_effort: None,
            })
            .await?;

        let summary = outputs
            .into_iter()
            .rev()
            .find_map(|item| match item {
                ModelOutputItem::Message { text } => Some(text),
                _ => None,
            })
            .ok_or_else(|| "compact model returned no summary message".to_string())?;

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);

        let checkpoint_event = EventEnvelope::new(
            Uuid::now_v7(),
            character_uuid,
            now_ms,
            device_id,
            EventPayload::CompactCheckpoint {
                experience_id,
                trigger,
                model: model.to_string(),
                previous_checkpoint_id: prev_cp_id,
                covered_event_ids: covered_event_ids.clone(),
                references: references.clone(),
                summary: summary.clone(),
            },
        )
        .map_err(|e| format!("invalid compact checkpoint event: {e}"))?;

        let checkpoint_event_id = checkpoint_event.event_id;
        store
            .append_local(checkpoint_event)
            .await
            .map_err(|e| format!("failed to persist compact checkpoint: {e}"))?;

        Ok(CompactOutcome::Compacted {
            checkpoint_event_id,
            experience_id,
            previous_checkpoint_id: prev_cp_id,
            covered_count: covered_event_ids.len(),
            references,
            summary,
        })
    }
}

/// Deterministically harvests references (skills, files, etc.) from prior
/// checkpoint + uncovered tool calls + explicit caller hints so the compactor
/// LLM cannot accidentally forget them.
fn collect_references(
    inherited: &[CompactReference],
    uncovered: &[&EventEnvelope],
    extra: Vec<CompactReference>,
) -> Vec<CompactReference> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    let mut push_unique = |r: CompactReference| {
        if seen.insert((r.kind.clone(), r.target.clone())) {
            out.push(r);
        }
    };

    for r in inherited {
        push_unique(r.clone());
    }

    for ev in uncovered {
        if let EventPayload::AgentStepCompleted { outputs, .. } = &ev.payload {
            for item in outputs {
                if let ModelOutputItem::ToolCall { arguments_json, .. } = item {
                    extract_references_from_text(arguments_json, &mut push_unique);
                }
            }
        }
    }

    for r in extra {
        push_unique(r);
    }
    out
}

/// Lightweight deterministic extractor for SKILL.md paths mentioned in tool
/// arguments (handles both raw strings and JSON-escaped `code` payloads).
fn extract_references_from_text(text: &str, push: &mut impl FnMut(CompactReference)) {
    let decoded = serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| v.get("code").and_then(|c| c.as_str()).map(str::to_string));
    let target_text = decoded.as_deref().unwrap_or(text);

    for token in target_text.split(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | ',' | '{' | '}' | '(' | ')')
    }) {
        if (token.ends_with("SKILL.md") && !token.is_empty())
            || token
                .strip_prefix("skill://")
                .is_some_and(|slug| crate::core::normalize_skill_slug(slug).is_some())
        {
            push(CompactReference {
                kind: "skill".to_string(),
                target: token.to_string(),
                note: Some("re-read if still relevant to current task".to_string()),
            });
        }
    }
}

fn build_compact_prompt(
    previous_summary: Option<&str>,
    uncovered: &[&EventEnvelope],
    references: &[CompactReference],
) -> Vec<ContextItem> {
    let system = concat!(
        "Compact this device's short-term working memory into a concise, accurate handoff memo.\n",
        "Preserve: goals, hard constraints, key decisions/conclusions, and unfinished open items.\n",
        "Do NOT invent facts; raw events remain losslessly archived and expandable by checkpoint_id."
    );

    let prev_section = previous_summary
        .map(|s| format!("# Previous Compact Summary\n{s}\n\n"))
        .unwrap_or_default();
    let refs_section = if references.is_empty() {
        String::new()
    } else {
        let lines: Vec<String> = references
            .iter()
            .map(|r| format!("- [{}] {}", r.kind, r.target))
            .collect();
        format!("# Active References\n{}\n\n", lines.join("\n"))
    };
    let events_json = serde_json::to_string_pretty(uncovered).unwrap_or_else(|_| "[]".to_string());

    vec![
        ContextItem::Message {
            role: ContextRole::System,
            content: system.to_string(),
        },
        ContextItem::Message {
            role: ContextRole::User,
            content: format!(
                "{prev_section}{refs_section}# Uncovered Stream Events ({})\n{events_json}",
                uncovered.len()
            ),
        },
    ]
}
