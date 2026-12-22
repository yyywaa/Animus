use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use uuid::Uuid;

use crate::core::{
    CharacterPolicy, CoreState, EventEnvelope, EventPayload, ExperienceKind, ExperienceStatus,
    ExperienceSummary, MemorySlot, MemoryUpdateSource, normalize_experience_summary,
    normalize_experience_tag, normalize_experience_tags,
};
use crate::network::P2pNode;
use crate::runtime::plugin::{BoxFuture, CapabilitySpec, HostCapability, PluginRegistry};
use crate::storage::{CloudSyncClient, StoreHandle};

pub const CORE_MEMORY_PLUGIN_ID: &str = "core.memory";

/// Registers the privacy-guarded Experience & Memory tools (`experience.list`,
/// `experience.open`, `experience.expand_compact`, `experience.create`,
/// `experience.update`, `memory.read`, `memory.update_soul`,
/// `memory.update_relationship`, `memory.update_private`) for a specific character.
pub fn register_memory_tools(
    registry: &PluginRegistry,
    character_id: impl Into<String>,
    device_id: impl Into<String>,
    store: StoreHandle,
    peer: Option<P2pNode>,
    cloud: Option<CloudSyncClient>,
) -> Result<(), String> {
    let character_id = character_id.into();
    let character_uuid = crate::legacy_character_uuid(&character_id);
    register_memory_tools_for_uuid(
        registry,
        character_uuid,
        character_id,
        device_id,
        store,
        peer,
        cloud,
    )
}

/// Registers the privacy-guarded Experience & Memory tools directly bound to an
/// explicit `character_uuid` and plugin scope key so runtime and tools always
/// target the exact same character ledger.
pub fn register_memory_tools_for_uuid(
    registry: &PluginRegistry,
    character_uuid: Uuid,
    scope_key: impl Into<String>,
    device_id: impl Into<String>,
    store: StoreHandle,
    peer: Option<P2pNode>,
    cloud: Option<CloudSyncClient>,
) -> Result<(), String> {
    let scope_key = scope_key.into();
    let ctx = MemoryToolContext {
        character_id: character_uuid.to_string(),
        character_uuid,
        device_id: device_id.into(),
        store,
    };
    let capabilities: Vec<Arc<dyn HostCapability>> = vec![
        Arc::new(ExperienceListTool(ctx.clone())),
        Arc::new(ExperienceSearchTool(ctx.clone())),
        Arc::new(ExperienceOpenTool(ctx.clone(), peer, cloud)),
        Arc::new(ExperienceExpandCompactTool(ctx.clone())),
        Arc::new(ExperienceCreateTool(ctx.clone())),
        Arc::new(ExperienceUpdateTool(ctx.clone())),
        Arc::new(MemoryReadTool(ctx.clone())),
        Arc::new(MemoryUpdateSoulTool(ctx.clone())),
        Arc::new(MemoryUpdateRelationshipTool(ctx.clone())),
        Arc::new(MemoryUpdatePrivateTool(ctx)),
    ];
    registry.register_plugin(CORE_MEMORY_PLUGIN_ID, Some(scope_key), capabilities)?;
    Ok(())
}

/// Returns whether `target` experience is visible from within `active` experience
/// under `policy`:
/// - `Direct { peer_user_id }`: `target.is_visible_to(peer_user_id, policy)`
/// - `Group`: `target` must also be `Group` AND jointly visible to every participant in `active`.
pub(crate) fn is_experience_visible_in_context(
    target: &ExperienceSummary,
    active: &ExperienceSummary,
    policy: &CharacterPolicy,
) -> bool {
    match &active.kind {
        ExperienceKind::Direct { peer_user_id } => target.is_visible_to(peer_user_id, policy),
        ExperienceKind::Group => {
            matches!(target.kind, ExperienceKind::Group)
                && target.is_visible_to_all(&active.participants, policy)
        }
    }
}

fn check_experience_visibility(
    state: &CoreState,
    target_exp_id: Uuid,
    active_experience_id: Option<Uuid>,
) -> Result<(), String> {
    let active_id = active_experience_id.ok_or_else(|| {
        "forbidden: active experience context is required (fail-closed)".to_string()
    })?;
    let active_exp = state.experiences.get(&active_id).ok_or_else(|| {
        format!("forbidden: active experience `{active_id}` is unknown (fail-closed)")
    })?;
    let target_exp = state.experiences.get(&target_exp_id).ok_or_else(|| {
        format!("forbidden: experience `{target_exp_id}` is not visible in current context")
    })?;
    if !is_experience_visible_in_context(target_exp, active_exp, &state.policy) {
        return Err(format!(
            "forbidden: experience `{target_exp_id}` is not visible in current context"
        ));
    }
    Ok(())
}

#[derive(Clone)]
struct MemoryToolContext {
    character_id: String,
    character_uuid: Uuid,
    device_id: String,
    store: StoreHandle,
}

impl MemoryToolContext {
    async fn load_state(&self) -> Result<CoreState, String> {
        let events = self
            .store
            .load_events(self.character_uuid)
            .await
            .map_err(|e| format!("failed to load events: {e}"))?;
        Ok(CoreState::fold(self.character_uuid, &events))
    }

    fn make_envelope(&self, payload: EventPayload) -> Result<EventEnvelope, String> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        EventEnvelope::new(
            Uuid::now_v7(),
            self.character_uuid,
            now_ms,
            self.device_id.clone(),
            payload,
        )
        .map_err(|e| format!("invalid event: {e}"))
    }
}

struct ExperienceListTool(MemoryToolContext);

impl HostCapability for ExperienceListTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "experience.list".into(),
            signature: "{ since?: number, until?: number, status?: 'active'|'completed', tags?: string[], limit?: number } -> { experiences }".into(),
            description: "List visible Experience directory within an optional time range (Unix ms) and optional tag filters.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(args, None, None)
    }

    fn invoke_with_context(
        &self,
        args: Value,
        _character_id: Option<&str>,
        experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let since = args.get("since").and_then(Value::as_i64);
            let until = args.get("until").and_then(Value::as_i64);
            let status_filter = match args.get("status").and_then(Value::as_str) {
                None => None,
                Some("active") => Some(ExperienceStatus::Active),
                Some("completed") => Some(ExperienceStatus::Completed),
                Some(other) => return Err(format!("invalid status `{other}`")),
            };
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(100);
            let tag_filters: Vec<String> = args
                .get("tags")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .filter_map(normalize_experience_tag)
                        .collect()
                })
                .unwrap_or_default();

            let active_id = experience_id.ok_or_else(|| {
                "forbidden: experience.list requires an active experience context (fail-closed)"
                    .to_string()
            })?;
            let state = ctx.load_state().await?;
            let active_exp = state.experiences.get(&active_id).ok_or_else(|| {
                format!("forbidden: active experience `{active_id}` is unknown (fail-closed)")
            })?;

            let mut list: Vec<_> = state
                .experiences
                .values()
                .filter(|exp| {
                    if !is_experience_visible_in_context(exp, active_exp, &state.policy) {
                        return false;
                    }
                    if let Some(s) = since
                        && exp.last_active_at < s
                    {
                        return false;
                    }
                    if let Some(u) = until
                        && exp.created_at > u
                    {
                        return false;
                    }
                    if let Some(st) = status_filter
                        && exp.status != st
                    {
                        return false;
                    }
                    if !tag_filters.is_empty() && !tag_filters.iter().all(|t| exp.tags.contains(t)) {
                        return false;
                    }
                    true
                })
                .collect();

            list.sort_by(|a, b| {
                b.last_active_at
                    .cmp(&a.last_active_at)
                    .then_with(|| b.experience_id.cmp(&a.experience_id))
            });
            list.truncate(limit);

            let items: Vec<Value> = list
                .into_iter()
                .map(|exp| {
                    json!({
                        "experience_id": exp.experience_id,
                        "title": exp.title,
                        "summary": exp.summary,
                        "tags": exp.tags,
                        "status": exp.status,
                        "source_device_id": exp.source_device_id,
                        "created_at": exp.created_at,
                        "last_active_at": exp.last_active_at,
                        "latest_checkpoint_id": exp.latest_checkpoint_id,
                    })
                })
                .collect();

            Ok(json!({ "experiences": items }))
        })
    }
}

struct ExperienceSearchTool(MemoryToolContext);

impl HostCapability for ExperienceSearchTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "experience.search".into(),
            signature: "{ query?: string, tags?: string[], source_device_id?: string, since?: number, until?: number, limit?: number } -> { hits }".into(),
            description: "Full-text and tag search in this character's locally available visible experience titles, summaries, tags, and messages, newest first. Times in Unix ms. Use experience.open for context.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(args, None, None)
    }

    fn invoke_with_context(
        &self,
        args: Value,
        _character_id: Option<&str>,
        experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let active_id = experience_id.ok_or_else(|| {
                "forbidden: experience.search requires an active experience context (fail-closed)"
                    .to_string()
            })?;
            let mut query: crate::storage::sqlite::ExperienceQuery =
                serde_json::from_value(args).map_err(|e| e.to_string())?;
            query.validate()?;
            let desired_limit = query.limit.unwrap_or(8).min(20);
            query.limit = Some(100);

            let state = ctx.load_state().await?;
            let active_exp = state.experiences.get(&active_id).ok_or_else(|| {
                format!("forbidden: active experience `{active_id}` is unknown (fail-closed)")
            })?;
            let allowed_exp_ids: std::collections::HashSet<String> = state
                .experiences
                .values()
                .filter(|exp| is_experience_visible_in_context(exp, active_exp, &state.policy))
                .map(|exp| exp.experience_id.to_string())
                .collect();

            let mut hits = ctx
                .store
                .search_experiences(ctx.character_uuid, query)
                .await
                .map_err(|e| e.to_string())?;
            hits.retain(|hit| allowed_exp_ids.contains(&hit.experience_id));
            hits.truncate(desired_limit);
            for hit in &mut hits {
                hit.text = hit.text.chars().take(1000).collect();
            }
            Ok(json!({ "hits": hits }))
        })
    }
}

struct ExperienceOpenTool(MemoryToolContext, Option<P2pNode>, Option<CloudSyncClient>);

impl HostCapability for ExperienceOpenTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "experience.open".into(),
            signature: "{ experience_id: string, source_peer?: string, offset?: number, limit?: number } -> { experience_id, total, events }".into(),
            description: "Read events for a visible experience (local cache -> cloud D1 -> Iroh peer tail).".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(args, None, None)
    }

    fn invoke_with_context(
        &self,
        args: Value,
        _character_id: Option<&str>,
        active_experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        let peer = self.1.clone();
        let cloud = self.2.clone();
        Box::pin(async move {
            let exp_id_str = args
                .get("experience_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing string `experience_id`".to_string())?;
            let exp_id = Uuid::parse_str(exp_id_str)
                .map_err(|e| format!("invalid `experience_id`: {e}"))?;
            let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;

            let state = ctx.load_state().await?;
            check_experience_visibility(&state, exp_id, active_experience_id)?;

            let mut stream = ctx
                .store
                .load_experience_stream(&ctx.character_id, exp_id)
                .await
                .map_err(|e| format!("failed to load stream: {e}"))?;

            // Tier 2: on-demand pull from Cloudflare D1 (always check for newer cloud events when configured).
            let mut pulled_from_cloud = false;
            let mut cloud_warning: Option<String> = None;
            if let Some(client) = &cloud {
                match client
                    .pull_experience_stream(&ctx.store, &ctx.character_id, exp_id, 500)
                    .await
                {
                    Ok(pulled) if pulled > 0 => {
                        pulled_from_cloud = true;
                        stream = ctx
                            .store
                            .load_experience_stream(&ctx.character_id, exp_id)
                            .await
                            .map_err(|e| format!("failed to reload cached stream: {e}"))?;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        cloud_warning = Some(err);
                    }
                }
            }

            // Tier 3: optional Iroh direct pull for unsynced provisional tail from source peer.
            let mut provisional_ids = Vec::new();
            let mut peer_warning: Option<String> = None;
            let requested = args
                .get("source_peer")
                .map(|v| v.as_str().ok_or("source_peer must be a string"))
                .transpose()?;
            let missing = state.experiences.get(&exp_id).filter(|exp| {
                exp.stream_tip
                    .is_some_and(|tip| !stream.iter().any(|e| e.event_id == tip))
            });
            let inferred = missing
                .and_then(|exp| exp.source_endpoint.as_deref())
                .filter(|source| state.policy.sync_device_ids.contains(*source))
                .filter(|source| {
                    peer.as_ref()
                        .is_none_or(|node| node.endpoint_id() != *source)
                });
            if let Some(source) = requested.or(inferred) {
                match peer.as_ref() {
                    None => {
                        peer_warning = Some("P2P unavailable on this device".to_string());
                    }
                    Some(node) => {
                        match node
                            .pull_paired_tail(
                                source,
                                ctx.character_uuid,
                                exp_id,
                                stream.last().map(|event| event.event_id),
                            )
                            .await
                        {
                            Ok(tail) => {
                                let mut seen: BTreeSet<_> =
                                    stream.iter().map(|event| event.event_id).collect();
                                for event in tail {
                                    if seen.insert(event.event_id) {
                                        provisional_ids.push(event.event_id);
                                        stream.push(event);
                                    }
                                }
                            }
                            Err(err) => {
                                if stream.is_empty() {
                                    return Err(err);
                                }
                                peer_warning = Some(format!(
                                    "source peer `{source}` unreachable (returning cached events only): {err}"
                                ));
                            }
                        }
                    }
                }
            }

            if let Some(tip) = missing.and_then(|exp| exp.stream_tip)
                && !stream.iter().any(|ev| ev.event_id == tip)
                && peer_warning.is_none()
            {
                peer_warning =
                    Some("Latest stream events are not yet available on this device".into());
            }
            state.retain_visible_stream(&mut stream);
            let total = stream.len();
            let page: Vec<_> = stream.into_iter().skip(offset).take(limit).collect();

            let mut result = json!({
                "experience_id": exp_id,
                "offset": offset,
                "total": total,
                "events": page,
            });
            if pulled_from_cloud {
                result["fetched_from_cloud"] = json!(true);
            }
            if let Some(warn) = cloud_warning {
                result["cloud_warning"] = json!(warn);
            }
            if requested.or(inferred).is_some() {
                result["provisional_event_ids"] = json!(provisional_ids);
            }
            if let Some(warn) = peer_warning {
                result["peer_warning"] = json!(warn);
            }
            Ok(result)
        })
    }
}

struct ExperienceExpandCompactTool(MemoryToolContext);

impl HostCapability for ExperienceExpandCompactTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "experience.expand_compact".into(),
            signature: "{ checkpoint_id: string, include_previous?: boolean, offset?: number, limit?: number } -> { checkpoint_id, experience_id, previous_checkpoint_id, total, events }".into(),
            description: "Losslessly expand the original raw events covered by a visible CompactCheckpoint for JS filtering.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(args, None, None)
    }

    fn invoke_with_context(
        &self,
        args: Value,
        _character_id: Option<&str>,
        active_experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let cp_id_str = args
                .get("checkpoint_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing string `checkpoint_id`".to_string())?;
            let cp_id = Uuid::parse_str(cp_id_str)
                .map_err(|e| format!("invalid `checkpoint_id`: {e}"))?;
            let include_previous = args
                .get("include_previous")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(200) as usize;

            let state = ctx.load_state().await?;
            let record = state
                .checkpoints
                .get(&cp_id)
                .ok_or_else(|| format!("unknown compact checkpoint `{cp_id}`"))?;

            check_experience_visibility(&state, record.experience_id, active_experience_id)?;

            let target_ids: BTreeSet<Uuid> = if include_previous {
                state.cumulative_covered_event_ids(cp_id)
            } else {
                record.direct_covered_event_ids.iter().copied().collect()
            };

            let mut stream = ctx
                .store
                .load_experience_stream(&ctx.character_id, record.experience_id)
                .await
                .map_err(|e| format!("failed to load stream: {e}"))?;

            state.retain_visible_stream(&mut stream);
            let matched: Vec<EventEnvelope> = stream
                .into_iter()
                .filter(|ev| target_ids.contains(&ev.event_id))
                .collect();
            let total = matched.len();
            let page: Vec<_> = matched.into_iter().skip(offset).take(limit).collect();

            Ok(json!({
                "checkpoint_id": record.checkpoint_event_id,
                "experience_id": record.experience_id,
                "previous_checkpoint_id": record.previous_checkpoint_id,
                "include_previous": include_previous,
                "offset": offset,
                "total": total,
                "events": page,
            }))
        })
    }
}

struct ExperienceCreateTool(MemoryToolContext);

impl HostCapability for ExperienceCreateTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "experience.create".into(),
            signature: "{ title?: string, summary?: string, tags?: string[] } -> { experience_id, title, summary, tags }".into(),
            description: "Start a new Experience for the current character with optional title, summary, and tags.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(args, None, None)
    }

    fn invoke_with_context(
        &self,
        args: Value,
        _character_id: Option<&str>,
        active_experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let active_id = active_experience_id.ok_or_else(|| {
                "forbidden: experience.create requires an active Direct experience context (fail-closed)"
                    .to_string()
            })?;
            let state = ctx.load_state().await?;
            let active = state.experiences.get(&active_id).ok_or_else(|| {
                format!("forbidden: active experience `{active_id}` is unknown (fail-closed)")
            })?;
            let (kind, participants) = match &active.kind {
                ExperienceKind::Direct { peer_user_id } => (
                    ExperienceKind::Direct {
                        peer_user_id: peer_user_id.clone(),
                    },
                    BTreeSet::from([peer_user_id.clone()]),
                ),
                ExperienceKind::Group => {
                    return Err(
                        "forbidden: cannot create new experiences from inside a Group context"
                            .to_string(),
                    );
                }
            };

            let title = args.get("title").and_then(Value::as_str).map(str::to_string);
            let summary = match args.get("summary").and_then(Value::as_str) {
                Some(raw) => Some(normalize_experience_summary(raw)?),
                None => None,
            };
            let tags = match args.get("tags").and_then(Value::as_array) {
                Some(arr) => {
                    let raw: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                    normalize_experience_tags(raw)?
                }
                None => BTreeSet::new(),
            };
            let exp_id = Uuid::now_v7();
            let envelope = ctx.make_envelope(EventPayload::ExperienceCreated {
                experience_id: exp_id,
                title: title.clone(),
                summary: summary.clone(),
                kind,
                participants,
                tags: tags.clone(),
            })?;
            ctx.store
                .append_local(envelope)
                .await
                .map_err(|e| format!("failed to create experience: {e}"))?;
            Ok(json!({ "experience_id": exp_id, "title": title, "summary": summary, "tags": tags }))
        })
    }
}

struct ExperienceUpdateTool(MemoryToolContext);

impl HostCapability for ExperienceUpdateTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "experience.update".into(),
            signature: "{ experience_id?: string, title?: string, summary?: string, status?: 'active'|'completed', tags?: string[], add_tags?: string[], remove_tags?: string[] } -> { experience_id, title, summary, tags, updated: true }".into(),
            description: "Maintain title, concise summary (for future recall/search), status, or tags on a visible Experience (defaults to current active Experience; pass empty string to clear title/summary; cannot modify participants).".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(args, None, None)
    }

    fn invoke_with_context(
        &self,
        args: Value,
        _character_id: Option<&str>,
        active_experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let state = ctx.load_state().await?;
            let exp_id = match args.get("experience_id").and_then(Value::as_str) {
                Some(s) => Uuid::parse_str(s).map_err(|e| format!("invalid `experience_id`: {e}"))?,
                None => active_experience_id
                    .or_else(|| state.resolve_target_experience())
                    .ok_or_else(|| "no active experience to update".to_string())?,
            };
            check_experience_visibility(&state, exp_id, active_experience_id)?;

            let title = args.get("title").and_then(Value::as_str).map(str::to_string);
            let summary = match args.get("summary").and_then(Value::as_str) {
                Some(raw) => Some(normalize_experience_summary(raw)?),
                None => None,
            };
            let status = match args.get("status").and_then(Value::as_str) {
                None => None,
                Some("active") => Some(ExperienceStatus::Active),
                Some("completed") => Some(ExperienceStatus::Completed),
                Some(other) => return Err(format!("invalid status `{other}`")),
            };

            let existing_tags = state
                .experiences
                .get(&exp_id)
                .map(|e| e.tags.clone())
                .unwrap_or_default();
            let mut next_tags: Option<BTreeSet<String>> = None;
            if let Some(arr) = args.get("tags").and_then(Value::as_array) {
                let raw: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                next_tags = Some(normalize_experience_tags(raw)?);
            }
            if let Some(arr) = args.get("add_tags").and_then(Value::as_array) {
                let mut merged = next_tags.unwrap_or_else(|| existing_tags.clone());
                for s in arr.iter().filter_map(Value::as_str) {
                    if s.trim().is_empty() {
                        continue;
                    }
                    let Some(norm) = normalize_experience_tag(s) else {
                        return Err(format!("invalid experience tag `{s}`"));
                    };
                    merged.insert(norm);
                }
                if merged.len() > crate::core::event::MAX_EXPERIENCE_TAGS {
                    return Err(format!(
                        "too many experience tags (max {})",
                        crate::core::event::MAX_EXPERIENCE_TAGS
                    ));
                }
                next_tags = Some(merged);
            }
            if let Some(arr) = args.get("remove_tags").and_then(Value::as_array) {
                let mut merged = next_tags.unwrap_or_else(|| existing_tags.clone());
                for s in arr.iter().filter_map(Value::as_str) {
                    if let Some(norm) = normalize_experience_tag(s) {
                        merged.remove(&norm);
                    }
                }
                next_tags = Some(merged);
            }

            let existing_exp = state.experiences.get(&exp_id);
            let resulting_title = match &title {
                Some(t) if t.trim().is_empty() => None,
                Some(t) => Some(t.trim().to_string()),
                None => existing_exp.and_then(|e| e.title.clone()),
            };
            let resulting_summary = match &summary {
                Some(s) if s.trim().is_empty() => None,
                Some(s) => Some(s.trim().to_string()),
                None => existing_exp.and_then(|e| e.summary.clone()),
            };
            let resulting_tags = next_tags.clone().unwrap_or(existing_tags);
            let envelope = ctx.make_envelope(EventPayload::ExperienceUpdated {
                stream_tip: None,
                source_endpoint: None,
                experience_id: exp_id,
                title,
                summary,
                status,
                participants: None,
                tags: next_tags,
            })?;
            ctx.store
                .append_local(envelope)
                .await
                .map_err(|e| format!("failed to update experience: {e}"))?;
            Ok(json!({
                "experience_id": exp_id,
                "title": resulting_title,
                "summary": resulting_summary,
                "tags": resulting_tags,
                "updated": true
            }))
        })
    }
}

struct MemoryReadTool(MemoryToolContext);

impl HostCapability for MemoryReadTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "memory.read".into(),
            signature: "{ slot?: 'soul'|'relationship'|'private_long_term'|'private_recent', user_id?: string } -> { ... }".into(),
            description: "Read privacy-scoped memory slots visible in the current experience.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(args, None, None)
    }

    fn invoke_with_context(
        &self,
        _args: Value,
        _character_id: Option<&str>,
        active_experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let active_id = active_experience_id.ok_or_else(|| {
                "forbidden: memory.read requires an active experience context (fail-closed)"
                    .to_string()
            })?;
            let state = ctx.load_state().await?;
            let active_exp = state.experiences.get(&active_id).ok_or_else(|| {
                format!("forbidden: active experience `{active_id}` is unknown (fail-closed)")
            })?;

            match &active_exp.kind {
                ExperienceKind::Group => {
                    let participants = &active_exp.participants;
                    let mut relationships = BTreeMap::new();
                    for uid in participants {
                        relationships.insert(
                            uid.clone(),
                            state
                                .memory_content(&MemorySlot::Relationship {
                                    user_id: uid.clone(),
                                })
                                .to_string(),
                        );
                    }
                    let mut out = json!({
                        "soul": state.memory_content(&MemorySlot::Soul),
                        "relationships": relationships,
                    });
                    if state.policy.share_owner_private_memory_externally
                        && !state.policy.owner_user_id.is_empty()
                    {
                        let owner = &state.policy.owner_user_id;
                        out["owner_private_readonly"] = json!({
                            "long_term": state.memory_content(&MemorySlot::PrivateLongTerm {
                                user_id: owner.clone(),
                            }),
                            "recent": state.memory_content(&MemorySlot::PrivateRecent {
                                user_id: owner.clone(),
                            }),
                        });
                    }
                    Ok(out)
                }
                ExperienceKind::Direct { peer_user_id } => {
                    let mut out = json!({
                        "soul": state.memory_content(&MemorySlot::Soul),
                        "relationship": state.memory_content(&MemorySlot::Relationship {
                            user_id: peer_user_id.clone(),
                        }),
                        "private_long_term": state.memory_content(&MemorySlot::PrivateLongTerm {
                            user_id: peer_user_id.clone(),
                        }),
                        "private_recent": state.memory_content(&MemorySlot::PrivateRecent {
                            user_id: peer_user_id.clone(),
                        }),
                    });
                    if !state.policy.is_owner(peer_user_id)
                        && state.policy.share_owner_private_memory_externally
                        && !state.policy.owner_user_id.is_empty()
                    {
                        let owner = &state.policy.owner_user_id;
                        out["owner_private_readonly"] = json!({
                            "long_term": state.memory_content(&MemorySlot::PrivateLongTerm {
                                user_id: owner.clone(),
                            }),
                            "recent": state.memory_content(&MemorySlot::PrivateRecent {
                                user_id: owner.clone(),
                            }),
                        });
                    }
                    Ok(out)
                }
            }
        })
    }
}

struct MemoryUpdateSoulTool(MemoryToolContext);

impl HostCapability for MemoryUpdateSoulTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "memory.update_soul".into(),
            signature: "{ content: string } -> { slot: 'soul', updated: true }".into(),
            description: "Rewrite Soul in your own voice to record how you see yourself, the world, your tastes, views, and personal evolution (never private user facts).".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing string `content`".to_string())?
                .to_string();

            let state = ctx.load_state().await?;
            let base_revision = state.memory_revision(&MemorySlot::Soul);
            let envelope = ctx.make_envelope(EventPayload::MemoryUpdated {
                slot: MemorySlot::Soul,
                source: MemoryUpdateSource::AgentTool,
                content,
                base_revision,
                digested_event_ids: vec![],
                locked: None,
                resolves_conflict_id: None,
            })?;

            if !ctx
                .store
                .commit_memory(vec![envelope])
                .await
                .map_err(|e| format!("failed to update soul memory: {e}"))?
            {
                return Err("Memory locked by user or changed since last read".into());
            }

            Ok(json!({ "slot": "soul", "layer": "soul", "updated": true }))
        })
    }
}

struct MemoryUpdateRelationshipTool(MemoryToolContext);

impl HostCapability for MemoryUpdateRelationshipTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "memory.update_relationship".into(),
            signature: "{ user_id: string, content: string } -> { slot: string, user_id: string, updated: true }".into(),
            description: "Update non-private social impression (`Relationship`) for a user (public address, interaction style, expertise; never private secrets).".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let user_id = args
                .get("user_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing non-empty string `user_id`".to_string())?
                .to_string();
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing string `content`".to_string())?
                .to_string();

            let state = ctx.load_state().await?;
            let slot = MemorySlot::Relationship {
                user_id: user_id.clone(),
            };
            let slot_key = slot.slot_key();
            let base_revision = state.memory_revision(&slot);
            let envelope = ctx.make_envelope(EventPayload::MemoryUpdated {
                slot,
                source: MemoryUpdateSource::AgentTool,
                content,
                base_revision,
                digested_event_ids: vec![],
                locked: None,
                resolves_conflict_id: None,
            })?;

            if !ctx
                .store
                .commit_memory(vec![envelope])
                .await
                .map_err(|e| format!("failed to update relationship memory: {e}"))?
            {
                return Err("Memory locked by user or changed since last read".into());
            }

            Ok(json!({
                "slot": slot_key,
                "user_id": user_id,
                "updated": true,
            }))
        })
    }
}

struct MemoryUpdatePrivateTool(MemoryToolContext);

impl HostCapability for MemoryUpdatePrivateTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "memory.update_private".into(),
            signature: "{ user_id: string, layer: 'long_term'|'recent', content: string } -> { slot: string, user_id: string, layer: string, updated: true }".into(),
            description: "Update 1:1 private memory (`PrivateLongTerm` or `PrivateRecent`). Hard-guarded to 1:1 Direct experiences for the matching peer_user_id only.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        self.invoke_with_context(args, None, None)
    }

    fn invoke_with_context(
        &self,
        args: Value,
        _character_id: Option<&str>,
        active_experience_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let active_id = active_experience_id.ok_or_else(|| {
                "forbidden: memory.update_private requires an active 1:1 Direct experience context"
                    .to_string()
            })?;

            let user_id = args
                .get("user_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing non-empty string `user_id`".to_string())?
                .to_string();
            let layer = args
                .get("layer")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing string `layer` ('long_term' | 'recent')".to_string())?;
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing string `content`".to_string())?
                .to_string();

            let state = ctx.load_state().await?;
            let active_exp = state.experiences.get(&active_id).ok_or_else(|| {
                format!("forbidden: active experience `{active_id}` is unknown (fail-closed)")
            })?;

            match &active_exp.kind {
                ExperienceKind::Group => {
                    return Err(
                        "forbidden: memory.update_private is strictly prohibited in Group experiences"
                            .to_string(),
                    );
                }
                ExperienceKind::Direct { peer_user_id } => {
                    if *peer_user_id != user_id {
                        if state.policy.is_owner(&user_id) {
                            return Err(format!(
                                "forbidden: owner private memory (`{user_id}`) is read-only inside Direct experience with `{peer_user_id}`"
                            ));
                        }
                        return Err(format!(
                            "forbidden: memory.update_private can only target active Direct peer `{peer_user_id}`, not `{user_id}`"
                        ));
                    }
                }
            }

            let slot = match layer {
                "long_term" => MemorySlot::PrivateLongTerm {
                    user_id: user_id.clone(),
                },
                "recent" => MemorySlot::PrivateRecent {
                    user_id: user_id.clone(),
                },
                other => {
                    return Err(format!(
                        "invalid private memory layer `{other}` (expected 'long_term' or 'recent')"
                    ));
                }
            };
            let slot_key = slot.slot_key();
            let base_revision = state.memory_revision(&slot);
            let envelope = ctx.make_envelope(EventPayload::MemoryUpdated {
                slot,
                source: MemoryUpdateSource::AgentTool,
                content,
                base_revision,
                digested_event_ids: vec![],
                locked: None,
                resolves_conflict_id: None,
            })?;

            if !ctx
                .store
                .commit_memory(vec![envelope])
                .await
                .map_err(|e| format!("failed to update private memory: {e}"))?
            {
                return Err("Memory locked by user or changed since last read".into());
            }

            Ok(json!({
                "slot": slot_key,
                "user_id": user_id,
                "layer": layer,
                "updated": true,
            }))
        })
    }
}
