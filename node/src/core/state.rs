use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;

use super::event::{
    CompactReference, EventEnvelope, EventPayload, ExperienceStatus, MemoryLayer,
    MemoryUpdateSource, WakeRule,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryDoc {
    pub content: String,
    pub revision: u64,
    pub digested_event_ids: BTreeSet<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenConflict {
    pub conflict_event_id: Uuid,
    pub layer: MemoryLayer,
    pub rejected_event_id: Uuid,
    pub base_revision: u64,
    pub cloud_revision: u64,
    pub local_content: String,
    pub occurred_at: i64,
    pub source_device_id: String,
}

/// Lossless checkpoint index entry keyed by the `CompactCheckpoint` event's own `event_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointRecord {
    pub checkpoint_event_id: Uuid,
    pub experience_id: Uuid,
    pub previous_checkpoint_id: Option<Uuid>,
    pub summary: String,
    pub references: Vec<CompactReference>,
    pub direct_covered_event_ids: Vec<Uuid>,
    pub occurred_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperienceSummary {
    pub experience_id: Uuid,
    pub title: Option<String>,
    pub status: ExperienceStatus,
    pub source_device_id: String,
    pub last_active_device_id: String,
    pub created_at: i64,
    pub last_active_at: i64,
    pub latest_checkpoint_id: Option<Uuid>,
}

/// Deterministic state for a single character derived solely by folding
/// that character's immutable events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreState {
    pub character_id: String,
    pub memories: BTreeMap<MemoryLayer, MemoryDoc>,
    pub open_conflicts: BTreeMap<Uuid, OpenConflict>,
    pub experiences: BTreeMap<Uuid, ExperienceSummary>,
    pub checkpoints: BTreeMap<Uuid, CheckpointRecord>,
    pub wake_rules: BTreeMap<Uuid, WakeRule>,
    pub revoked_event_ids: BTreeSet<Uuid>,
    pub seen_event_ids: BTreeSet<Uuid>,
    pub last_dreamed_at: Option<i64>,
}

impl CoreState {
    pub fn new(character_id: impl Into<String>) -> Self {
        let mut memories = BTreeMap::new();
        for layer in MemoryLayer::ALL {
            memories.insert(layer, MemoryDoc::default());
        }
        Self {
            character_id: character_id.into(),
            memories,
            open_conflicts: BTreeMap::new(),
            experiences: BTreeMap::new(),
            checkpoints: BTreeMap::new(),
            wake_rules: BTreeMap::new(),
            revoked_event_ids: BTreeSet::new(),
            seen_event_ids: BTreeSet::new(),
            last_dreamed_at: None,
        }
    }

    pub fn fold<'a>(
        character_id: impl Into<String>,
        events: impl IntoIterator<Item = &'a EventEnvelope>,
    ) -> Self {
        let mut state = Self::new(character_id);
        for event in events {
            state.apply_in_place(event);
        }
        state
    }

    pub fn apply(&self, event: &EventEnvelope) -> Self {
        let mut next = self.clone();
        next.apply_in_place(event);
        next
    }

    pub fn apply_in_place(&mut self, event: &EventEnvelope) {
        if event.character_id != self.character_id {
            return;
        }
        if !self.seen_event_ids.insert(event.event_id) {
            return;
        }

        match &event.payload {
            EventPayload::MemoryUpdated {
                layer,
                source,
                content,
                base_revision,
                digested_event_ids,
                resolves_conflict_id,
            } => {
                let doc = self.memories.entry(*layer).or_default();
                if doc.revision == *base_revision {
                    doc.content = content.clone();
                    doc.revision = base_revision + 1;
                    doc.digested_event_ids
                        .extend(digested_event_ids.iter().copied());
                    if *source == MemoryUpdateSource::Dreaming {
                        self.last_dreamed_at = Some(
                            self.last_dreamed_at
                                .map_or(event.occurred_at, |prev| prev.max(event.occurred_at)),
                        );
                    }
                    if let Some(conflict_id) = resolves_conflict_id {
                        self.open_conflicts.remove(conflict_id);
                    }
                }
            }

            EventPayload::ConflictRecorded {
                layer,
                rejected_event_id,
                base_revision,
                cloud_revision,
                local_content,
            } => {
                self.open_conflicts.insert(
                    event.event_id,
                    OpenConflict {
                        conflict_event_id: event.event_id,
                        layer: *layer,
                        rejected_event_id: *rejected_event_id,
                        base_revision: *base_revision,
                        cloud_revision: *cloud_revision,
                        local_content: local_content.clone(),
                        occurred_at: event.occurred_at,
                        source_device_id: event.source_device_id.clone(),
                    },
                );
            }

            EventPayload::ExperienceCreated {
                experience_id,
                title,
            } => {
                self.experiences
                    .entry(*experience_id)
                    .and_modify(|exp| {
                        // Fill authoritative creation metadata if stream/update events
                        // created a provisional entry before `ExperienceCreated` arrived.
                        exp.source_device_id = event.source_device_id.clone();
                        exp.created_at = exp.created_at.min(event.occurred_at);
                        if exp.title.is_none() {
                            exp.title = title.clone();
                        }
                        if event.occurred_at > exp.last_active_at {
                            exp.last_active_at = event.occurred_at;
                            exp.last_active_device_id = event.source_device_id.clone();
                        }
                    })
                    .or_insert_with(|| ExperienceSummary {
                        experience_id: *experience_id,
                        title: title.clone(),
                        status: ExperienceStatus::Active,
                        source_device_id: event.source_device_id.clone(),
                        last_active_device_id: event.source_device_id.clone(),
                        created_at: event.occurred_at,
                        last_active_at: event.occurred_at,
                        latest_checkpoint_id: None,
                    });
            }

            EventPayload::ExperienceUpdated {
                experience_id,
                title,
                status,
            } => {
                let exp = self.ensure_experience_entry(*experience_id, event);
                if let Some(new_title) = title {
                    exp.title = Some(new_title.clone());
                }
                if let Some(new_status) = status {
                    exp.status = *new_status;
                }
                if event.occurred_at >= exp.last_active_at {
                    exp.last_active_at = event.occurred_at;
                    exp.last_active_device_id = event.source_device_id.clone();
                }
            }

            EventPayload::InputRecorded { experience_id, .. }
            | EventPayload::AgentStepCompleted { experience_id, .. } => {
                let exp = self.ensure_experience_entry(*experience_id, event);
                if event.occurred_at >= exp.last_active_at {
                    exp.last_active_at = event.occurred_at;
                    exp.last_active_device_id = event.source_device_id.clone();
                }
            }

            EventPayload::EventRevoked {
                target_event_ids, ..
            } => {
                self.revoked_event_ids
                    .extend(target_event_ids.iter().copied());
            }

            EventPayload::CompactCheckpoint {
                experience_id,
                previous_checkpoint_id,
                covered_event_ids,
                references,
                summary,
                ..
            } => {
                self.checkpoints.insert(
                    event.event_id,
                    CheckpointRecord {
                        checkpoint_event_id: event.event_id,
                        experience_id: *experience_id,
                        previous_checkpoint_id: *previous_checkpoint_id,
                        summary: summary.clone(),
                        references: references.clone(),
                        direct_covered_event_ids: covered_event_ids.clone(),
                        occurred_at: event.occurred_at,
                    },
                );

                let should_advance_cp = match self
                    .experiences
                    .get(experience_id)
                    .and_then(|e| e.latest_checkpoint_id)
                    .and_then(|id| self.checkpoints.get(&id))
                {
                    None => true,
                    Some(existing) => {
                        *previous_checkpoint_id == Some(existing.checkpoint_event_id)
                            || event.occurred_at >= existing.occurred_at
                    }
                };

                let exp = self.ensure_experience_entry(*experience_id, event);
                if should_advance_cp {
                    exp.latest_checkpoint_id = Some(event.event_id);
                }
                if event.occurred_at >= exp.last_active_at {
                    exp.last_active_at = event.occurred_at;
                    exp.last_active_device_id = event.source_device_id.clone();
                }
            }

            EventPayload::WakeRuleUpserted { rule } => {
                self.wake_rules.insert(rule.rule_id, rule.clone());
            }

            EventPayload::WakeRuleDeleted { rule_id } => {
                self.wake_rules.remove(rule_id);
            }
        }
    }

    fn ensure_experience_entry(
        &mut self,
        experience_id: Uuid,
        event: &EventEnvelope,
    ) -> &mut ExperienceSummary {
        self.experiences
            .entry(experience_id)
            .or_insert_with(|| ExperienceSummary {
                experience_id,
                title: None,
                status: ExperienceStatus::Active,
                source_device_id: event.source_device_id.clone(),
                last_active_device_id: event.source_device_id.clone(),
                created_at: event.occurred_at,
                last_active_at: event.occurred_at,
                latest_checkpoint_id: None,
            })
    }

    pub fn memory(&self, layer: MemoryLayer) -> &MemoryDoc {
        self.memories
            .get(&layer)
            .expect("all MemoryLayer variants are initialized in CoreState::new")
    }

    pub fn latest_checkpoint(&self, experience_id: Uuid) -> Option<&CheckpointRecord> {
        let exp = self.experiences.get(&experience_id)?;
        let cp_id = exp.latest_checkpoint_id?;
        self.checkpoints.get(&cp_id)
    }

    /// Computes all event IDs covered by `checkpoint_id` and its entire
    /// `previous_checkpoint_id` ancestor chain (cycle-safe, order-independent).
    pub fn cumulative_covered_event_ids(&self, checkpoint_id: Uuid) -> BTreeSet<Uuid> {
        let mut covered = BTreeSet::new();
        let mut visited_cps = BTreeSet::new();
        let mut cursor = Some(checkpoint_id);

        while let Some(cp_id) = cursor {
            if !visited_cps.insert(cp_id) {
                break;
            }
            if let Some(rec) = self.checkpoints.get(&cp_id) {
                covered.extend(rec.direct_covered_event_ids.iter().copied());
                cursor = rec.previous_checkpoint_id;
            } else {
                break;
            }
        }
        covered
    }

    /// Returns all event IDs already digested across `UserLongTerm` and `UserRecent`.
    pub fn all_digested_event_ids(&self) -> BTreeSet<Uuid> {
        let mut set = BTreeSet::new();
        for layer in [MemoryLayer::UserLongTerm, MemoryLayer::UserRecent] {
            set.extend(self.memory(layer).digested_event_ids.iter().copied());
        }
        set
    }

    /// Returns the most recently active `Active` experience across all devices
    /// for this character.
    pub fn resolve_target_experience(&self) -> Option<Uuid> {
        self.experiences
            .values()
            .filter(|exp| exp.status == ExperienceStatus::Active)
            .max_by_key(|exp| (exp.last_active_at, exp.experience_id))
            .map(|exp| exp.experience_id)
    }

    /// Cognitive scoping order: Character first (`self.character_id`), Device
    /// second (`device_id`). Returns the most recently active `Active` experience
    /// on `device_id` so switching to another device loads only the directory
    /// instead of pre-stuffing another device's raw stream.
    pub fn resolve_active_experience_for_device(&self, device_id: &str) -> Option<Uuid> {
        self.experiences
            .values()
            .filter(|exp| {
                exp.status == ExperienceStatus::Active && exp.last_active_device_id == device_id
            })
            .max_by_key(|exp| (exp.last_active_at, exp.experience_id))
            .map(|exp| exp.experience_id)
    }
}
