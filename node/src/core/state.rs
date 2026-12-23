use std::collections::{BTreeMap, BTreeSet};

use animus_crypto::{CharacterAuthClaim, HybridVerifyKey, compute_user_id};
use uuid::Uuid;

use super::event::{
    CharacterPolicy, CompactReference, CoreError, EventEnvelope, EventPayload, ExperienceCategory,
    ExperienceKind, ExperienceStatus, MemorySlot, MemoryUpdateSource, WakeRule,
    normalize_experience_tag, owner_key_rotation_signing_bytes,
};

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryDoc {
    pub content: String,
    pub revision: u64,
    pub locked: bool,
    pub digested_event_ids: BTreeSet<Uuid>,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct OpenConflict {
    pub conflict_event_id: Uuid,
    pub slot: MemorySlot,
    pub rejected_event_id: Uuid,
    pub base_revision: u64,
    pub cloud_revision: u64,
    pub local_content: String,
    pub occurred_at: i64,
    pub source_device_id: String,
}

/// Lossless checkpoint index entry keyed by the `CompactCheckpoint` event's own `event_id`.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct CheckpointRecord {
    pub checkpoint_event_id: Uuid,
    pub experience_id: Uuid,
    pub previous_checkpoint_id: Option<Uuid>,
    pub summary: String,
    pub references: Vec<CompactReference>,
    pub direct_covered_event_ids: Vec<Uuid>,
    pub occurred_at: i64,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ExperienceSummary {
    pub experience_id: Uuid,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub kind: ExperienceKind,
    pub participants: BTreeSet<String>,
    pub tags: BTreeSet<String>,
    #[serde(default)]
    pub category: ExperienceCategory,
    pub status: ExperienceStatus,
    pub source_device_id: String,
    pub last_active_device_id: String,
    pub created_at: i64,
    pub last_active_at: i64,
    pub latest_checkpoint_id: Option<Uuid>,
    #[serde(default)]
    pub stream_archived: bool,
    #[serde(default)]
    pub directory_event_id: Option<Uuid>,
    pub stream_tip: Option<Uuid>,
    pub source_endpoint: Option<String>,
    pub(crate) kind_established: bool,
}

impl ExperienceSummary {
    /// Returns whether `user_id` is authorized to view this experience under `policy`.
    /// - Owner sees all experiences of their character.
    /// - `Direct { peer_user_id }`: only `peer_user_id` (when permitted in `direct_chat_users`) and owner.
    /// - `Group`: only users present in both `self.participants` and `policy.group_members` (plus owner).
    pub fn is_visible_to(&self, user_id: &str, policy: &CharacterPolicy) -> bool {
        if policy.is_owner(user_id) {
            return true;
        }
        match &self.kind {
            ExperienceKind::Direct { peer_user_id } => {
                peer_user_id == user_id && policy.direct_chat_users.contains(user_id)
            }
            ExperienceKind::Group => {
                self.participants.contains(user_id) && policy.group_members.contains_key(user_id)
            }
        }
    }

    /// Returns whether this experience is jointly visible to every user in `viewer_users`.
    pub fn is_visible_to_all(
        &self,
        viewer_users: &BTreeSet<String>,
        policy: &CharacterPolicy,
    ) -> bool {
        !viewer_users.is_empty()
            && viewer_users
                .iter()
                .all(|uid| self.is_visible_to(uid, policy))
    }
}

/// Which privacy regime is asking to read an Experience.
///
/// `Chat` keeps the existing per-active-experience visibility rules (owner
/// Direct sees everything). `Dream` additionally intersects with the active
/// experience's own kind: an owner Direct dream can only read the same owner
/// Direct experience, and a Group dream can only read jointly visible groups.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExperienceVisibilityScope {
    Chat,
    Dream,
}

/// Returns whether `target` experience is visible from within `active`
/// experience under `policy` and the current visibility scope.
pub fn is_experience_visible(
    target: &ExperienceSummary,
    active: &ExperienceSummary,
    policy: &CharacterPolicy,
    scope: ExperienceVisibilityScope,
) -> bool {
    match scope {
        ExperienceVisibilityScope::Chat => match &active.kind {
            ExperienceKind::Direct { peer_user_id } => target.is_visible_to(peer_user_id, policy),
            ExperienceKind::Group => {
                matches!(target.kind, ExperienceKind::Group)
                    && target.is_visible_to_all(&active.participants, policy)
            }
        },
        ExperienceVisibilityScope::Dream => {
            if !active.kind_established || !target.kind_established {
                return false;
            }
            match &active.kind {
                ExperienceKind::Direct { peer_user_id } => {
                    target.is_visible_to(peer_user_id, policy)
                        && matches!(
                            &target.kind,
                            ExperienceKind::Direct { peer_user_id: target_peer }
                                if target_peer == peer_user_id
                        )
                }
                ExperienceKind::Group => {
                    matches!(target.kind, ExperienceKind::Group)
                        && target.is_visible_to_all(&active.participants, policy)
                }
            }
        }
    }
}

/// Deterministic state for a single character derived solely by folding
/// that character's immutable events.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct CoreState {
    pub character_uuid: Uuid,
    pub policy: CharacterPolicy,
    pub policy_revision: u64,
    pub owner_public_key: Option<HybridVerifyKey>,
    pub latest_auth_claim: Option<CharacterAuthClaim>,
    #[serde(with = "memory_entries")]
    pub memories: BTreeMap<MemorySlot, MemoryDoc>,
    pub open_conflicts: BTreeMap<Uuid, OpenConflict>,
    pub experiences: BTreeMap<Uuid, ExperienceSummary>,
    pub checkpoints: BTreeMap<Uuid, CheckpointRecord>,
    pub wake_rules: BTreeMap<Uuid, WakeRule>,
    pub jobs: BTreeMap<Uuid, crate::core::jobs::Job>,
    pub job_revisions: BTreeMap<Uuid, u64>,
    pub skills: BTreeMap<String, super::skills::SkillDoc>,
    pub skill_audit: Vec<super::skills::SkillAuditEntry>,
    pub revoked_event_ids: BTreeSet<Uuid>,
    pub dream_digested_event_ids: BTreeSet<Uuid>,
    pub seen_event_ids: BTreeSet<Uuid>,
    pub last_dreamed_at: Option<i64>,
}

impl CoreState {
    pub fn new(character_uuid: Uuid) -> Self {
        let mut memories = BTreeMap::new();
        memories.insert(MemorySlot::Soul, MemoryDoc::default());
        Self {
            character_uuid,
            policy: CharacterPolicy::default(),
            policy_revision: 0,
            owner_public_key: None,
            latest_auth_claim: None,
            memories,
            open_conflicts: BTreeMap::new(),
            experiences: BTreeMap::new(),
            checkpoints: BTreeMap::new(),
            wake_rules: BTreeMap::new(),
            jobs: BTreeMap::new(),
            job_revisions: BTreeMap::new(),
            skills: BTreeMap::new(),
            skill_audit: Vec::new(),
            revoked_event_ids: BTreeSet::new(),
            dream_digested_event_ids: BTreeSet::new(),
            seen_event_ids: BTreeSet::new(),
            last_dreamed_at: None,
        }
    }

    pub fn fold<'a>(
        character_uuid: Uuid,
        events: impl IntoIterator<Item = &'a EventEnvelope>,
    ) -> Self {
        Self::fold_from(Self::new(character_uuid), events)
    }

    pub fn fold_from<'a>(
        mut state: Self,
        events: impl IntoIterator<Item = &'a EventEnvelope>,
    ) -> Self {
        for event in events {
            state.apply_in_place(event);
        }
        state
    }

    /// Only call on a prefix state. Never trim IDs from the live tail.
    pub fn compact_for_cutoff(&mut self, prefix: &[EventEnvelope]) {
        for event in prefix {
            if event.payload.sync_channel() != super::SyncChannel::Stream {
                continue;
            }
            let Some(exp) = event
                .payload
                .experience_id()
                .and_then(|id| self.experiences.get_mut(&id))
            else {
                continue;
            };
            exp.stream_archived = true;
            if exp.stream_tip == Some(event.event_id) {
                exp.stream_tip = None;
            }
            if exp.status == ExperienceStatus::Completed
                && self.dream_digested_event_ids.remove(&event.event_id)
            {
                self.seen_event_ids.remove(&event.event_id);
                for doc in self.memories.values_mut() {
                    doc.digested_event_ids.remove(&event.event_id);
                }
            }
        }
    }

    pub fn apply(&self, event: &EventEnvelope) -> Self {
        let mut next = self.clone();
        next.apply_in_place(event);
        next
    }

    /// Validates both envelope-level invariants and state-dependent transition invariants
    /// (such as forbidding `Direct -> Group` conversions or mutating `Direct` participants).
    pub fn validate_event(&self, event: &EventEnvelope) -> Result<(), CoreError> {
        event.validate()?;
        match &event.payload {
            EventPayload::ExperienceCreated {
                experience_id,
                kind,
                ..
            } => {
                if let Some(existing) = self.experiences.get(experience_id)
                    && existing.kind_established
                    && existing.kind != *kind
                {
                    return Err(CoreError::InvalidExperienceTransition(format!(
                        "cannot change experience `{experience_id}` kind from `{:?}` to `{:?}`",
                        existing.kind, kind
                    )));
                }
            }
            EventPayload::ExperienceUpdated {
                experience_id,
                participants: Some(new_participants),
                ..
            } => {
                if let Some(existing) = self.experiences.get(experience_id)
                    && let ExperienceKind::Direct { peer_user_id } = &existing.kind
                {
                    let expected = BTreeSet::from([peer_user_id.clone()]);
                    if *new_participants != expected {
                        return Err(CoreError::InvalidExperienceTransition(format!(
                            "cannot change participants of Direct experience `{experience_id}`"
                        )));
                    }
                }
            }
            EventPayload::OwnerKeyRotated {
                previous_owner_user_id,
                new_owner_user_id,
                new_owner_public_key,
                rotation_signature,
            } => {
                if *previous_owner_user_id != self.policy.owner_user_id {
                    return Err(CoreError::InvalidOwnerKeyRotation(format!(
                        "previous_owner_user_id `{previous_owner_user_id}` does not match current owner `{}`",
                        self.policy.owner_user_id
                    )));
                }
                if let Some(ref current_pk) = self.owner_public_key {
                    let transcript = owner_key_rotation_signing_bytes(
                        event.character_uuid,
                        previous_owner_user_id,
                        new_owner_user_id,
                        new_owner_public_key,
                        event.occurred_at,
                    );
                    current_pk
                        .verify(&transcript, rotation_signature)
                        .map_err(|e| {
                            CoreError::InvalidOwnerKeyRotation(format!(
                                "rotation signature verification failed: {e}"
                            ))
                        })?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn apply_in_place(&mut self, event: &EventEnvelope) {
        if event.character_uuid != self.character_uuid {
            return;
        }
        if !self.seen_event_ids.insert(event.event_id) {
            return;
        }

        match &event.payload {
            EventPayload::MemoryUpdated {
                slot,
                source,
                content,
                base_revision,
                digested_event_ids,
                locked,
                resolves_conflict_id,
            } => {
                let doc = self.memories.entry(slot.clone()).or_default();
                if doc.revision == *base_revision {
                    if *source == MemoryUpdateSource::Manual {
                        doc.locked = locked.unwrap_or(doc.locked);
                        doc.content = content.clone();
                    } else if !doc.locked {
                        doc.content = content.clone();
                    }
                    doc.revision = base_revision + 1;
                    doc.digested_event_ids
                        .extend(digested_event_ids.iter().copied());
                    // Legacy Dreaming batches carried the digested source IDs with the page.
                    // Live tool writes during an in-progress Dream have no digested IDs yet;
                    // only a completed Dream checkpoint should advance the daily cooldown.
                    if *source == MemoryUpdateSource::Dreaming && !digested_event_ids.is_empty() {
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
                slot,
                rejected_event_id,
                base_revision,
                cloud_revision,
                local_content,
            } => {
                self.open_conflicts.insert(
                    event.event_id,
                    OpenConflict {
                        conflict_event_id: event.event_id,
                        slot: slot.clone(),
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
                summary,
                kind,
                participants,
                tags,
                category,
            } => {
                if let ExperienceKind::Direct { peer_user_id } = kind
                    && participants.iter().any(|p| p != peer_user_id)
                {
                    return;
                }
                let normalized_participants = match kind {
                    ExperienceKind::Direct { peer_user_id } => {
                        BTreeSet::from([peer_user_id.clone()])
                    }
                    ExperienceKind::Group => participants.clone(),
                };
                let normalized_tags: BTreeSet<String> = tags
                    .iter()
                    .filter_map(|t| normalize_experience_tag(t))
                    .collect();
                let normalized_summary = summary
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);

                self.experiences
                    .entry(*experience_id)
                    .and_modify(|exp| {
                        // Never allow an established Direct experience to convert to Group
                        // or overwrite its kind/participants.
                        if exp.kind_established && exp.kind != *kind {
                            return;
                        }
                        if !exp.kind_established {
                            exp.kind = kind.clone();
                            exp.participants = normalized_participants.clone();
                            exp.category = *category;
                            exp.kind_established = true;
                        }
                        exp.directory_event_id = Some(event.event_id);
                        exp.source_device_id = event.source_device_id.clone();
                        exp.created_at = exp.created_at.min(event.occurred_at);
                        if exp.title.is_none() {
                            exp.title = title.clone();
                        }
                        if exp.summary.is_none() {
                            exp.summary = normalized_summary.clone();
                        }
                        if exp.tags.is_empty() && !normalized_tags.is_empty() {
                            exp.tags = normalized_tags.clone();
                        }
                        if event.occurred_at > exp.last_active_at {
                            exp.last_active_at = event.occurred_at;
                            exp.last_active_device_id = event.source_device_id.clone();
                        }
                    })
                    .or_insert_with(|| ExperienceSummary {
                        experience_id: *experience_id,
                        directory_event_id: Some(event.event_id),
                        title: title.clone(),
                        summary: normalized_summary,
                        kind: kind.clone(),
                        participants: normalized_participants,
                        tags: normalized_tags,
                        category: *category,
                        status: ExperienceStatus::Active,
                        source_device_id: event.source_device_id.clone(),
                        last_active_device_id: event.source_device_id.clone(),
                        created_at: event.occurred_at,
                        last_active_at: event.occurred_at,
                        latest_checkpoint_id: None,
                        stream_archived: false,

                        stream_tip: None,
                        source_endpoint: None,
                        kind_established: true,
                    });
            }

            EventPayload::ExperienceUpdated {
                stream_tip,
                source_endpoint,
                experience_id,
                title,
                summary,
                status,
                participants,
                tags,
            } => {
                let exp = self.ensure_experience_entry(*experience_id, event);
                exp.directory_event_id = Some(event.event_id);
                if let Some(tip) = stream_tip {
                    exp.stream_tip = Some(*tip);
                    exp.source_endpoint = source_endpoint.clone();
                }
                if let Some(new_participants) = participants {
                    // Security invariant: Direct experiences cannot gain/change participants.
                    if matches!(exp.kind, ExperienceKind::Group) {
                        exp.participants = new_participants.clone();
                    }
                }
                if let Some(new_title) = title {
                    let trimmed = new_title.trim();
                    exp.title = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    };
                }
                if let Some(new_summary) = summary {
                    let trimmed = new_summary.trim();
                    exp.summary = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    };
                }
                if let Some(new_status) = status {
                    exp.status = *new_status;
                }
                if let Some(new_tags) = tags {
                    exp.tags = new_tags
                        .iter()
                        .filter_map(|t| normalize_experience_tag(t))
                        .collect();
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

            EventPayload::InboxReceipt { .. } | EventPayload::Board { .. } => {}

            EventPayload::SkillChanged { op, actor, reason } => {
                super::skills::apply_skill_change(
                    &mut self.skills,
                    &mut self.skill_audit,
                    event.event_id,
                    event.occurred_at,
                    &event.source_device_id,
                    op,
                    *actor,
                    reason,
                );
            }

            EventPayload::CharacterPolicyUpdated {
                policy,
                base_revision,
                auth_claim,
            } => {
                if self.policy_revision == *base_revision {
                    self.policy = policy.clone();
                    self.policy_revision = base_revision + 1;
                    if let Some(claim) = auth_claim {
                        self.latest_auth_claim = Some(claim.clone());
                    }
                }
            }

            EventPayload::DreamCheckpointRecorded {
                digested_event_ids, ..
            } => {
                self.dream_digested_event_ids
                    .extend(digested_event_ids.iter().copied());
                self.last_dreamed_at = Some(
                    self.last_dreamed_at
                        .map_or(event.occurred_at, |prev| prev.max(event.occurred_at)),
                );
            }

            EventPayload::ExperienceStreamArchived { experience_id } => {
                let exp = self.ensure_experience_entry(*experience_id, event);
                exp.stream_archived = true;
                exp.stream_tip = None;
                exp.directory_event_id = Some(event.event_id);
            }

            EventPayload::JobChanged { base_revision, job } => {
                if job.from_timer {
                    self.wake_rules.remove(&job.id);
                }
                self.job_revisions
                    .insert(job.id, base_revision.saturating_add(1));
                self.jobs.insert(job.id, (**job).clone());
            }

            EventPayload::OwnerKeyRotated {
                previous_owner_user_id,
                new_owner_user_id,
                new_owner_public_key,
                rotation_signature,
            } => {
                if compute_user_id(new_owner_public_key) != *new_owner_user_id {
                    return;
                }
                if !self.policy.owner_user_id.is_empty()
                    && self.policy.owner_user_id != *previous_owner_user_id
                {
                    return;
                }
                if let Some(ref current_pk) = self.owner_public_key {
                    let transcript = owner_key_rotation_signing_bytes(
                        event.character_uuid,
                        previous_owner_user_id,
                        new_owner_user_id,
                        new_owner_public_key,
                        event.occurred_at,
                    );
                    if current_pk.verify(&transcript, rotation_signature).is_err() {
                        return;
                    }
                }
                self.policy.owner_user_id = new_owner_user_id.clone();
                self.owner_public_key = Some(new_owner_public_key.clone());
                self.latest_auth_claim = None;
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
                summary: None,
                // Fail-closed provisional kind until authoritative ExperienceCreated arrives.
                kind: ExperienceKind::Group,
                participants: BTreeSet::new(),
                tags: BTreeSet::new(),
                category: ExperienceCategory::Conversation,
                status: ExperienceStatus::Active,
                source_device_id: event.source_device_id.clone(),
                last_active_device_id: event.source_device_id.clone(),
                created_at: event.occurred_at,
                last_active_at: event.occurred_at,
                latest_checkpoint_id: None,
                stream_archived: false,
                directory_event_id: None,
                stream_tip: None,
                source_endpoint: None,
                kind_established: false,
            })
    }

    pub fn memory(&self, slot: &MemorySlot) -> Option<&MemoryDoc> {
        self.memories.get(slot)
    }

    pub fn soul(&self) -> &MemoryDoc {
        self.memories
            .get(&MemorySlot::Soul)
            .expect("MemorySlot::Soul is initialized in CoreState::new")
    }

    pub fn memory_revision(&self, slot: &MemorySlot) -> u64 {
        self.memories.get(slot).map_or(0, |d| d.revision)
    }

    pub fn memory_content(&self, slot: &MemorySlot) -> &str {
        self.memories.get(slot).map_or("", |d| d.content.as_str())
    }

    pub fn latest_checkpoint(&self, experience_id: Uuid) -> Option<&CheckpointRecord> {
        let exp = self.experiences.get(&experience_id)?;
        let cp_id = exp.latest_checkpoint_id?;
        let cp = self.checkpoints.get(&cp_id)?;
        // A summary can contain a withdrawn message even when the raw turn is filtered.
        if !self.revoked_event_ids.is_empty() && !self.checkpoint_visible(cp_id) {
            return None;
        }
        Some(cp)
    }

    /// Filter after merging all sources, before pagination. A newly pulled
    /// revocation can invalidate both cached messages and earlier summaries.
    pub fn retain_visible_stream(&self, events: &mut Vec<EventEnvelope>) {
        let mut revoked = self.revoked_event_ids.clone();
        for event in events.iter() {
            if let EventPayload::EventRevoked {
                target_event_ids, ..
            } = &event.payload
            {
                revoked.extend(target_event_ids);
            }
        }
        if revoked.is_empty() {
            return;
        }
        // Include provisional checkpoints, which may not be in this fold yet.
        let invalid = events
            .iter()
            .filter_map(|ev| {
                if let EventPayload::CompactCheckpoint {
                    covered_event_ids,
                    previous_checkpoint_id,
                    ..
                } = &ev.payload
                {
                    Some((ev.event_id, (previous_checkpoint_id, covered_event_ids)))
                } else {
                    None
                }
            })
            .collect::<BTreeMap<_, _>>();
        loop {
            let before = revoked.len();
            for (id, (parent, covered)) in &invalid {
                if parent.is_some_and(|id| revoked.contains(&id))
                    || covered.iter().any(|id| revoked.contains(id))
                {
                    revoked.insert(*id);
                }
            }
            if revoked.len() == before {
                break;
            }
        }
        drop(invalid);
        events.retain(|ev| !revoked.contains(&ev.event_id));
    }

    fn checkpoint_visible(&self, id: Uuid) -> bool {
        let mut cursor = Some(id);
        let mut seen = BTreeSet::new();
        while let Some(cp) = cursor {
            if !seen.insert(cp) || self.revoked_event_ids.contains(&cp) {
                return false;
            }
            let Some(record) = self.checkpoints.get(&cp) else {
                return false;
            };
            if record
                .direct_covered_event_ids
                .iter()
                .any(|id| self.revoked_event_ids.contains(id))
            {
                return false;
            }
            cursor = record.previous_checkpoint_id;
        }
        true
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

    /// Returns all event IDs already digested across all memory slots and
    /// `DreamCheckpointRecorded` markers.
    pub fn all_digested_event_ids(&self) -> BTreeSet<Uuid> {
        let mut set = self.dream_digested_event_ids.clone();
        for doc in self.memories.values() {
            set.extend(doc.digested_event_ids.iter().copied());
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

    pub fn is_job_experience(&self, id: Uuid) -> bool {
        self.jobs.values().any(|job| job.experience_id == id)
    }

    /// Cognitive scoping order: Character first (`self.character_uuid`), Device
    /// second (`device_id`). Returns the most recently active `Active` experience
    /// on `device_id` so switching to another device loads only the directory
    /// instead of pre-stuffing another device's raw stream.
    pub fn resolve_active_experience_for_device(&self, device_id: &str) -> Option<Uuid> {
        let owner = if self.policy.owner_user_id.is_empty() {
            "owner"
        } else {
            &self.policy.owner_user_id
        };
        self.experiences
            .values()
            .filter(|exp| {
                exp.status == ExperienceStatus::Active
                    && exp.category == ExperienceCategory::Conversation
                    && exp.last_active_device_id == device_id
                    && !self.is_job_experience(exp.experience_id)
                    && matches!(&exp.kind, ExperienceKind::Direct { peer_user_id }
                        if peer_user_id == owner)
            })
            .max_by_key(|exp| (exp.last_active_at, exp.experience_id))
            .map(|exp| exp.experience_id)
    }
}

pub const CORE_STATE_SNAPSHOT_VERSION: u32 = 1;
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct CoreStateSnapshot {
    pub schema_version: u32,
    pub character_uuid: Uuid,
    pub cutoff_cloud_seq: u64,
    pub local_cutoff_seq: Option<i64>,
    pub state: CoreState,
}
impl CoreStateSnapshot {
    pub fn matches(&self, cid: Uuid, cutoff: u64) -> bool {
        self.schema_version == CORE_STATE_SNAPSHOT_VERSION
            && self.character_uuid == cid
            && self.state.character_uuid == cid
            && self.cutoff_cloud_seq == cutoff
    }
}
mod memory_entries {
    use super::*;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    pub fn serialize<S: Serializer>(
        docs: &BTreeMap<MemorySlot, MemoryDoc>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        docs.iter().collect::<Vec<_>>().serialize(s)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<BTreeMap<MemorySlot, MemoryDoc>, D::Error> {
        Ok(Vec::<(MemorySlot, MemoryDoc)>::deserialize(d)?
            .into_iter()
            .collect())
    }
}
