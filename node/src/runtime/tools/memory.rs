use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use uuid::Uuid;

use crate::core::{
    CoreState, EventEnvelope, EventPayload, ExperienceCategory, ExperienceKind, ExperienceStatus,
    ExperienceVisibilityScope, InputOrigin, MemorySlot, MemoryUpdateSource, ModelOutputItem,
    is_experience_visible, normalize_experience_summary, normalize_experience_tag,
    normalize_experience_tags,
};
use crate::network::P2pNode;
use crate::runtime::plugin::{BoxFuture, CapabilitySpec, HostCapability, PluginRegistry};
use crate::storage::sqlite::ExperienceQuery;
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

/// Provider-safe (alphanumeric + underscore only) tool names exposed to
/// Dreaming exploration. Dotted chat tool names are deliberately not used.
pub(crate) const DREAM_READ_TOOL_NAMES: [&str; 4] = [
    "experience_list",
    "experience_search",
    "experience_open",
    "experience_expand_compact",
];

/// Explicit schemas for the four read-only Dreaming tools.
pub(crate) fn dream_read_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "name": DREAM_READ_TOOL_NAMES[0],
            "description": "List the directory of past experiences you are allowed to read in this dream.",
            "parameters": {
                "type": "object",
                "properties": {
                    "since": {"type": "integer"},
                    "until": {"type": "integer"},
                    "status": {"type": "string", "enum": ["active", "completed"]},
                    "category": {"type": "string", "enum": ["conversation", "dream"]},
                    "tags": {"type": "array", "items": {"type": "string"}},
                    "limit": {"type": "integer"}
                },
                "additionalProperties": false
            }
        }),
        json!({
            "type": "function",
            "name": DREAM_READ_TOOL_NAMES[1],
            "description": "Search visible history. With no exact hits, queries of 4+ characters allow one typo.",
            "parameters": {
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "category": {"type": "string", "enum": ["conversation", "dream"]},
                    "tags": {"type": "array", "items": {"type": "string"}},
                    "source_device_id": {"type": "string"},
                    "since": {"type": "integer"},
                    "until": {"type": "integer"},
                    "limit": {"type": "integer"}
                },
                "additionalProperties": false
            }
        }),
        json!({
            "type": "function",
            "name": DREAM_READ_TOOL_NAMES[2],
            "description": "Read events from one allowed past experience (local cache, then cloud, then paired device).",
            "parameters": {
                "type": "object",
                "properties": {
                    "experience_id": {"type": "string"},
                    "offset": {"type": "integer"},
                    "limit": {"type": "integer"}
                },
                "required": ["experience_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "type": "function",
            "name": DREAM_READ_TOOL_NAMES[3],
            "description": "Read messages and tool statuses covered by a compact summary.",
            "parameters": {
                "type": "object",
                "properties": {
                    "checkpoint_id": {"type": "string"},
                    "include_previous": {"type": "boolean"},
                    "offset": {"type": "integer"},
                    "limit": {"type": "integer"}
                },
                "required": ["checkpoint_id"],
                "additionalProperties": false
            }
        }),
    ]
}

/// Explicit provider-safe tool schemas for a Dream experience. The host
/// enforces the same scope again when dispatching; the schema only keeps
/// forbidden tools out of the model's view.
pub(crate) fn dream_tool_definitions(is_group: bool, include_skills: bool) -> Vec<Value> {
    let mut tools = dream_read_tool_definitions();
    tools.push(json!({
        "type": "function",
        "name": "memory_update_soul",
        "description": "Rewrite your Soul page in your own voice. Never put another person's private facts or stories here.",
        "parameters": {
            "type": "object",
            "properties": {"content": {"type": "string"}},
            "required": ["content"],
            "additionalProperties": false
        }
    }));
    let relationship_parameters = if is_group {
        json!({
            "type": "object",
            "properties": {
                "user_id": {"type": "string", "description": "A participant who actually spoke in this group's new events."},
                "content": {"type": "string"}
            },
            "required": ["user_id", "content"],
            "additionalProperties": false
        })
    } else {
        json!({
            "type": "object",
            "properties": {"content": {"type": "string"}},
            "required": ["content"],
            "additionalProperties": false
        })
    };
    tools.push(json!({
        "type": "function",
        "name": "memory_update_relationship",
        "description": "Update the non-private Relationship page for this dream's direct peer, or for a speaking participant in a group dream. Never include private events or secrets.",
        "parameters": relationship_parameters
    }));
    if !is_group {
        tools.push(json!({
            "type": "function",
            "name": "memory_update_private",
            "description": "Update the 1:1 private memory page (PrivateRecent or PrivateLongTerm) for this dream's direct peer only.",
            "parameters": {
                "type": "object",
                "properties": {
                    "layer": {"type": "string", "enum": ["recent", "long_term"]},
                    "content": {"type": "string"}
                },
                "required": ["layer", "content"],
                "additionalProperties": false
            }
        }));
    }
    if include_skills {
        tools.push(json!({
            "type": "function",
            "name": "skill_upsert_file",
            "description": "Create or update SKILL.md or a refs/ file in one of your own skills when this dream found genuinely reusable methodology. Always provide an audit reason.",
            "parameters": {
                "type": "object",
                "properties": {
                    "slug": {"type": "string"},
                    "path": {"type": "string", "description": "'SKILL.md' or 'refs/...'"},
                    "name": {"type": "string"},
                    "description": {"type": "string"},
                    "content": {"type": "string"},
                    "reason": {"type": "string"}
                },
                "required": ["slug", "content", "reason"],
                "additionalProperties": false
            }
        }));
        tools.push(json!({
            "type": "function",
            "name": "skill_delete_file",
            "description": "Delete a refs/ file from one of your own skills with an audit reason.",
            "parameters": {
                "type": "object",
                "properties": {
                    "slug": {"type": "string"},
                    "path": {"type": "string"},
                    "reason": {"type": "string"}
                },
                "required": ["slug", "path", "reason"],
                "additionalProperties": false
            }
        }));
        tools.push(json!({
            "type": "function",
            "name": "skill_delete",
            "description": "Delete an obsolete self-maintained skill with an audit reason.",
            "parameters": {
                "type": "object",
                "properties": {
                    "slug": {"type": "string"},
                    "reason": {"type": "string"}
                },
                "required": ["slug", "reason"],
                "additionalProperties": false
            }
        }));
    }
    tools.push(json!({
        "type": "function",
        "name": "dream_leave_note",
        "description": "Optionally leave a short note for your waking self in this Dream experience's own summary. At most 1000 characters; leave it uncalled if there is nothing to carry.",
        "parameters": {
            "type": "object",
            "properties": {"summary": {"type": "string"}},
            "required": ["summary"],
            "additionalProperties": false
        }
    }));
    tools
}

pub(crate) async fn read_experience_list(
    store: &StoreHandle,
    character_uuid: Uuid,
    active_experience_id: Option<Uuid>,
    scope: ExperienceVisibilityScope,
    args: &Value,
) -> Result<Value, String> {
    let since = args.get("since").and_then(Value::as_i64);
    let until = args.get("until").and_then(Value::as_i64);
    let status_filter = match args.get("status").and_then(Value::as_str) {
        None => None,
        Some("active") => Some(ExperienceStatus::Active),
        Some("completed") => Some(ExperienceStatus::Completed),
        Some(other) => return Err(format!("invalid status `{other}`")),
    };
    let category_filter = match args.get("category") {
        None | Some(Value::Null) => None,
        Some(Value::String(category)) => match category.as_str() {
            "conversation" => Some(ExperienceCategory::Conversation),
            "dream" => Some(ExperienceCategory::Dream),
            other => return Err(format!("invalid category `{other}`")),
        },
        Some(_) => return Err("`category` must be a string".to_string()),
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

    let active_id = active_experience_id.ok_or_else(|| {
        "forbidden: experience.list requires an active experience context (fail-closed)"
            .to_string()
    })?;
    let state = load_read_state(store, character_uuid).await?;
    let active_exp = state.experiences.get(&active_id).ok_or_else(|| {
        format!("forbidden: active experience `{active_id}` is unknown (fail-closed)")
    })?;

    let mut list: Vec<_> = state
        .experiences
        .values()
        .filter(|exp| {
            if !is_experience_visible(exp, active_exp, &state.policy, scope) {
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
            let category_matches = match category_filter {
                Some(category) => exp.category == category,
                None => {
                    exp.category == ExperienceCategory::Conversation
                        || exp
                            .summary
                            .as_deref()
                            .is_some_and(|summary| !summary.trim().is_empty())
                }
            };
            if !category_matches {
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
                "category": exp.category,
                "status": exp.status,
                "source_device_id": exp.source_device_id,
                "created_at": exp.created_at,
                "last_active_at": exp.last_active_at,
                "latest_checkpoint_id": exp.latest_checkpoint_id,
            })
        })
        .collect();

    Ok(json!({ "experiences": items }))
}

pub(crate) async fn read_experience_search(
    store: &StoreHandle,
    character_uuid: Uuid,
    active_experience_id: Option<Uuid>,
    scope: ExperienceVisibilityScope,
    mut query: ExperienceQuery,
) -> Result<Value, String> {
    let active_id = active_experience_id.ok_or_else(|| {
        "forbidden: experience.search requires an active experience context (fail-closed)"
            .to_string()
    })?;
    query.validate()?;
    let desired_limit = query.limit.unwrap_or(8).min(20);

    let state = load_read_state(store, character_uuid).await?;
    let active_exp = state.experiences.get(&active_id).ok_or_else(|| {
        format!("forbidden: active experience `{active_id}` is unknown (fail-closed)")
    })?;
    let allowed_ids: Vec<Uuid> = state
        .experiences
        .values()
        .filter(|exp| is_experience_visible(exp, active_exp, &state.policy, scope))
        .filter(|exp| match query.category {
            Some(category) => exp.category == category,
            None => {
                exp.category == ExperienceCategory::Conversation
                    || exp
                        .summary
                        .as_deref()
                        .is_some_and(|summary| !summary.trim().is_empty())
            }
        })
        .map(|exp| exp.experience_id)
        .collect();

    query.allowed_experience_ids = Some(allowed_ids);
    query.limit = Some(desired_limit);
    let mut hits = store
        .search_experiences(character_uuid, query.clone())
        .await
        .map_err(|e| e.to_string())?;
    let fuzzy = hits.is_empty() && query.query.trim().chars().count() >= 4;
    if fuzzy {
        query.fuzzy = true;
        hits = store
            .search_experiences(character_uuid, query)
            .await
            .map_err(|e| e.to_string())?;
    }
    let hits: Vec<_> = hits
        .into_iter()
        .map(|hit| {
            json!({
                "experience_id": hit.experience_id,
                "occurred_at": hit.cursor.0,
                "kind": hit.kind,
                "text": hit.text.chars().take(1000).collect::<String>(),
                "tags": hit.tags,
            })
        })
        .collect();
    Ok(json!({ "hits": hits, "fuzzy": fuzzy }))
}

// Only expose readable history. Raw tool results can contain secrets or entire nested histories.
pub(crate) fn readable_event(event: &EventEnvelope) -> Option<Value> {
    let mut item = match &event.payload {
        EventPayload::InputRecorded {
            origin,
            content,
            speaker_user_id,
            ..
        } => {
            if matches!(
                origin,
                InputOrigin::SystemPrompt
                    | InputOrigin::PostToolGuidance
                    | InputOrigin::SyncDirectoryHint
                    | InputOrigin::RuntimeNotice
            ) {
                return None;
            }
            let mut input = json!({"type": origin, "content": content});
            if let Some(id) = speaker_user_id {
                input["speaker_user_id"] = json!(id);
            }
            input
        }
        EventPayload::AgentStepCompleted {
            outputs,
            tool_results,
            ..
        } => {
            let mut messages = Vec::new();
            let mut tools = Vec::new();
            for output in outputs {
                match output {
                    ModelOutputItem::Message { text } => messages.push(text.as_str()),
                    ModelOutputItem::ToolCall {
                        call_id,
                        tool_name,
                        arguments_json,
                    } => {
                        let name =
                            crate::runtime::engine::describe_tool_call(tool_name, arguments_json);
                        let failed = tool_results
                            .iter()
                            .any(|r| r.call_id == *call_id && r.is_error);
                        tools.push(json!({"name": name, "failed": failed}));
                    }
                    ModelOutputItem::Reasoning { .. } => {}
                }
            }
            if messages.is_empty() && tools.is_empty() {
                return None;
            }
            let mut step = json!({"type": "assistant"});
            if !messages.is_empty() {
                step["content"] = json!(messages.join("\n"));
            }
            if !tools.is_empty() {
                step["tools"] = json!(tools);
            }
            step
        }
        EventPayload::CompactCheckpoint { summary, .. } => json!({
            "type": "compact", "checkpoint_id": event.event_id, "summary": summary
        }),
        _ => return None,
    };
    item["occurred_at"] = json!(event.occurred_at);
    Some(item)
}

fn history_page(
    stream: &[EventEnvelope],
    offset: usize,
    limit: usize,
    provisional: &BTreeSet<Uuid>,
) -> Value {
    let mut events = Vec::new();
    let mut total = 0;
    for event in stream {
        let Some(mut item) = readable_event(event) else {
            continue;
        };
        if total >= offset && events.len() < limit {
            if provisional.contains(&event.event_id) {
                item["provisional"] = json!(true);
            }
            events.push(item);
        }
        total += 1;
    }
    json!({"offset": offset, "total": total, "events": events})
}

pub(crate) async fn read_experience_open(
    store: &StoreHandle,
    peer: Option<&P2pNode>,
    cloud: Option<&CloudSyncClient>,
    character_uuid: Uuid,
    active_experience_id: Option<Uuid>,
    scope: ExperienceVisibilityScope,
    args: &Value,
) -> Result<Value, String> {
    let exp_id_str = args
        .get("experience_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing string `experience_id`".to_string())?;
    let exp_id = Uuid::parse_str(exp_id_str)
        .map_err(|e| format!("invalid `experience_id`: {e}"))?;
    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;

    if scope == ExperienceVisibilityScope::Dream
        && (args.get("source_peer").is_some_and(|v| !v.is_null())
            || args.get("device").is_some_and(|v| !v.is_null()))
    {
        return Err(
            "forbidden: source_peer/device overrides are not available during Dreaming".to_string(),
        );
    }

    let state = load_read_state(store, character_uuid).await?;
    check_experience_visibility(&state, exp_id, active_experience_id, scope)?;

    let character_key = character_uuid.to_string();
    let mut stream = store
        .load_experience_stream(&character_key, exp_id)
        .await
        .map_err(|e| format!("failed to load stream: {e}"))?;

    // Tier 2: on-demand pull from Cloudflare D1 (always check for newer cloud events when configured).
    let mut cloud_warning: Option<String> = None;
    if let Some(client) = cloud {
        match client
            .pull_experience_stream(store, &character_key, exp_id, 500)
            .await
        {
            Ok(pulled) if pulled > 0 => {
                stream = store
                    .load_experience_stream(&character_key, exp_id)
                    .await
                    .map_err(|e| format!("failed to reload cached stream: {e}"))?;
            }
            Ok(_) => {}
            Err(_) => {
                cloud_warning = Some("Cloud unavailable. History may be incomplete.".into());
            }
        }
    }

    // Tier 3: optional Iroh direct pull for unsynced provisional tail from source peer.
    let mut provisional_ids = BTreeSet::new();
    let mut peer_warning: Option<String> = None;
    let requested = if scope == ExperienceVisibilityScope::Dream {
        None
    } else {
        args.get("source_peer")
            .map(|v| v.as_str().ok_or("source_peer must be a string"))
            .transpose()?
    };
    let missing = state.experiences.get(&exp_id).filter(|exp| {
        exp.stream_tip
            .is_some_and(|tip| !stream.iter().any(|e| e.event_id == tip))
    });
    let inferred = missing
        .and_then(|exp| exp.source_endpoint.as_deref())
        .filter(|source| state.policy.sync_device_ids.contains(*source))
        .filter(|source| peer.is_none_or(|node| node.endpoint_id() != *source));
    if let Some(source) = requested.or(inferred) {
        match peer {
            None => {
                peer_warning = Some("P2P unavailable on this device".to_string());
            }
            Some(node) => {
                match node
                    .pull_paired_tail(
                        source,
                        character_uuid,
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
                                provisional_ids.insert(event.event_id);
                                stream.push(event);
                            }
                        }
                    }
                    Err(_) => {
                        if stream.is_empty() {
                            return Err("Source device unavailable and no cached history.".into());
                        }
                        peer_warning = Some("Source device unavailable. Showing cached history.".into());
                    }
                }
            }
        }
    }

    if let Some(tip) = missing.and_then(|exp| exp.stream_tip)
        && !stream.iter().any(|ev| ev.event_id == tip)
        && peer_warning.is_none()
    {
        peer_warning = Some("Latest stream events are not yet available on this device".into());
    }
    state.retain_visible_stream(&mut stream);
    let mut result = history_page(&stream, offset, limit, &provisional_ids);
    result["experience_id"] = json!(exp_id);
    if state.experiences.get(&exp_id).is_some_and(|exp|exp.stream_archived) {
        result["archived"]=json!(true);
    }
    if let Some(warn) = cloud_warning {
        result["cloud_warning"] = json!(warn);
    }
    if let Some(warn) = peer_warning {
        result["peer_warning"] = json!(warn);
    }
    Ok(result)
}

pub(crate) async fn read_experience_expand_compact(
    store: &StoreHandle,
    character_uuid: Uuid,
    active_experience_id: Option<Uuid>,
    scope: ExperienceVisibilityScope,
    args: &Value,
) -> Result<Value, String> {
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

    let state = load_read_state(store, character_uuid).await?;
    let record = state
        .checkpoints
        .get(&cp_id)
        .ok_or_else(|| format!("unknown compact checkpoint `{cp_id}`"))?;
    check_experience_visibility(&state, record.experience_id, active_experience_id, scope)?;

    let mut target_ids = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut cursor = Some(cp_id);
    while let Some(cp) = cursor {
        if !visited.insert(cp) {
            break;
        }
        let node = state
            .checkpoints
            .get(&cp)
            .ok_or_else(|| format!("unknown compact checkpoint `{cp}`"))?;
        if node.experience_id != record.experience_id {
            return Err(format!(
                "forbidden: checkpoint `{cp}` belongs to another experience"
            ));
        }
        target_ids.extend(node.direct_covered_event_ids.iter().copied());
        cursor = if include_previous {
            node.previous_checkpoint_id
        } else {
            None
        };
    }

    let mut stream = store
        .load_experience_stream(&character_uuid.to_string(), record.experience_id)
        .await
        .map_err(|e| format!("failed to load stream: {e}"))?;

    state.retain_visible_stream(&mut stream);
    let matched: Vec<EventEnvelope> = stream
        .into_iter()
        .filter(|ev| target_ids.contains(&ev.event_id))
        .collect();
    let mut result = history_page(&matched, offset, limit, &BTreeSet::new());
    result["experience_id"] = json!(record.experience_id);
    result["previous_checkpoint_id"] = json!(record.previous_checkpoint_id);
    Ok(result)
}

async fn load_read_state(store: &StoreHandle, character_uuid: Uuid) -> Result<CoreState, String> {
    let state = store
        .load_core_state(character_uuid)
        .await
        .map_err(|e| format!("failed to load events: {e}"))?;
    Ok(state)
}

fn check_experience_visibility(
    state: &CoreState,
    target_exp_id: Uuid,
    active_experience_id: Option<Uuid>,
    scope: ExperienceVisibilityScope,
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
    if !is_experience_visible(target_exp, active_exp, &state.policy, scope) {
        return Err(format!(
            "forbidden: experience `{target_exp_id}` is not visible in current context"
        ));
    }
    Ok(())
}

#[derive(Clone)]
struct MemoryToolContext {
    character_uuid: Uuid,
    device_id: String,
    store: StoreHandle,
}

impl MemoryToolContext {
    async fn load_state(&self) -> Result<CoreState, String> {
        let state = self
            .store
            .load_core_state(self.character_uuid)
            .await
            .map_err(|e| format!("failed to load events: {e}"))?;
        Ok(state)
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
            signature: "{ since?: number, until?: number, status?: 'active'|'completed', category?: 'conversation'|'dream', tags?: string[], limit?: number } -> { experiences }".into(),
            description: "List visible Experience directory within an optional time range (Unix ms), category, and tag filters. Without a category, returns daytime conversations plus Dream experiences that have a summary.".into(),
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
            read_experience_list(
                &ctx.store,
                ctx.character_uuid,
                experience_id,
                ExperienceVisibilityScope::Chat,
                &args,
            )
            .await
        })
    }
}

struct ExperienceSearchTool(MemoryToolContext);

impl HostCapability for ExperienceSearchTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "experience.search".into(),
            signature: "{ query?: string, category?: 'conversation'|'dream', tags?: string[], source_device_id?: string, since?: number, until?: number, limit?: number } -> { hits }".into(),
            description: "Full-text and tag search in this character's locally available visible experience titles, summaries, tags, and messages, newest first. Without a category, searches daytime conversations plus Dream summaries. With no exact hits, queries of 4+ characters allow one typo. Times in Unix ms. Use experience.open for context.".into(),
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
            let query: ExperienceQuery =
                serde_json::from_value(args).map_err(|e| e.to_string())?;
            read_experience_search(
                &ctx.store,
                ctx.character_uuid,
                experience_id,
                ExperienceVisibilityScope::Chat,
                query,
            )
            .await
        })
    }
}

struct ExperienceOpenTool(MemoryToolContext, Option<P2pNode>, Option<CloudSyncClient>);

impl HostCapability for ExperienceOpenTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "experience.open".into(),
            signature: "{ experience_id: string, source_peer?: string, offset?: number, limit?: number } -> { experience_id, total, events }".into(),
            description: "Read chronological messages (type, occurred_at, content, optional speaker_user_id or tools) and compact summaries (checkpoint_id, summary). Provisional entries may change.".into(),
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
            read_experience_open(
                &ctx.store,
                peer.as_ref(),
                cloud.as_ref(),
                ctx.character_uuid,
                active_experience_id,
                ExperienceVisibilityScope::Chat,
                &args,
            )
            .await
        })
    }
}

struct ExperienceExpandCompactTool(MemoryToolContext);

impl HostCapability for ExperienceExpandCompactTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "experience.expand_compact".into(),
            signature: "{ checkpoint_id: string, include_previous?: boolean, offset?: number, limit?: number } -> { experience_id, previous_checkpoint_id, offset, total, events }".into(),
            description: "Read messages and tool statuses covered by a compact summary. Same event format as experience.open.".into(),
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
            read_experience_expand_compact(
                &ctx.store,
                ctx.character_uuid,
                active_experience_id,
                ExperienceVisibilityScope::Chat,
                &args,
            )
            .await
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
                category: crate::core::ExperienceCategory::Conversation,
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
            check_experience_visibility(
                &state,
                exp_id,
                active_experience_id,
                ExperienceVisibilityScope::Chat,
            )?;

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

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use serde_json::json;
    use uuid::Uuid;

    use super::{
        read_experience_expand_compact, read_experience_list, read_experience_open,
        read_experience_search,
    };
    use crate::core::{
        CharacterPolicy, CompactTrigger, EventEnvelope, EventPayload, ExperienceKind,
        ExperienceVisibilityScope, GroupAccessRole, InputOrigin,
    };
    use crate::storage::sqlite::ExperienceQuery;
    use crate::storage::{DataPaths, SqliteStore, StoreHandle};

    fn env(
        character_uuid: Uuid,
        occurred_at: i64,
        payload: EventPayload,
    ) -> EventEnvelope {
        EventEnvelope::new(
            Uuid::now_v7(),
            character_uuid,
            occurred_at,
            "device-a",
            payload,
        )
        .expect("valid test event")
    }

    #[test]
    fn history_keeps_messages_and_tool_status_without_replaying_secrets() {
        use crate::core::{ModelOutputItem, ToolCallResult};
        let step = env(
            Uuid::now_v7(),
            1,
            EventPayload::AgentStepCompleted {
                experience_id: Uuid::now_v7(),
                model: "internal".into(),
                outputs: vec![
                    ModelOutputItem::Reasoning {
                        item_id: None,
                        summary: vec!["private".into()],
                        encrypted_content: Some("ciphertext".into()),
                    },
                    ModelOutputItem::ToolCall {
                        call_id: "hidden".into(),
                        tool_name: "wake.create".into(),
                        arguments_json: "{}".into(),
                    },
                    ModelOutputItem::Message {
                        text: "Done".into(),
                    },
                ],
                tool_results: vec![ToolCallResult {
                    call_id: "hidden".into(),
                    output: "webhook secret".into(),
                    is_error: false,
                    attachments: vec![],
                }],
            },
        );
        assert_eq!(
            super::readable_event(&step).unwrap(),
            json!({
                "occurred_at": 1, "type": "assistant", "content": "Done",
                "tools": [{"name": "wake.create", "failed": false}]
            })
        );
    }

    fn ids_from_list(value: &serde_json::Value) -> Vec<Uuid> {
        value["experiences"]
            .as_array()
            .expect("experiences array")
            .iter()
            .map(|exp| {
                Uuid::parse_str(exp["experience_id"].as_str().expect("experience id")).unwrap()
            })
            .collect()
    }

    fn ids_from_hits(value: &serde_json::Value) -> Vec<Uuid> {
        value["hits"]
            .as_array()
            .expect("hits array")
            .iter()
            .map(|hit| Uuid::parse_str(hit["experience_id"].as_str().expect("hit id")).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn experience_read_functions_enforce_chat_and_dream_visibility_matrix() {
        let owner = "usr_owner".to_string();
        let friend = "usr_friend".to_string();
        let character_a = Uuid::now_v7();
        let character_b = Uuid::now_v7();
        let exp_owner = Uuid::now_v7();
        let exp_letter = Uuid::now_v7();
        let exp_friend = Uuid::now_v7();
        let exp_group = Uuid::now_v7();
        let exp_other_character = Uuid::now_v7();

        let dir = std::env::temp_dir().join(format!("animus-visibility-matrix-{}", Uuid::now_v7()));
        let paths = DataPaths::from_root(&dir);
        paths.ensure_dirs().unwrap();
        let mut sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
        for cid in [character_a, character_b] {
            sqlite.vault().write().unwrap().ensure_character_dek(cid).unwrap();
        }

        let policy = CharacterPolicy {
            owner_user_id: owner.clone(),
            direct_chat_users: BTreeSet::from([friend.clone()]),
            group_members: BTreeMap::from([(friend.clone(), GroupAccessRole::Chat)]),
            ..CharacterPolicy::default()
        };
        let owner_msg = env(
            character_a,
            10,
            EventPayload::InputRecorded {
                experience_id: exp_owner,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(owner.clone()),
                content: "OWNER_MARKER_ONE".into(),
            },
        );
        let friend_msg = env(
            character_a,
            20,
            EventPayload::InputRecorded {
                experience_id: exp_friend,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(friend.clone()),
                content: "FRIEND_ONLY_SECRET_TOKEN".into(),
            },
        );
        let group_owner_msg = env(
            character_a,
            30,
            EventPayload::InputRecorded {
                experience_id: exp_group,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(owner.clone()),
                content: "GROUP_MARKER_OWNER".into(),
            },
        );
        let group_friend_msg = env(
            character_a,
            31,
            EventPayload::InputRecorded {
                experience_id: exp_group,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(friend.clone()),
                content: "GROUP_MARKER_FRIEND".into(),
            },
        );
        let group_revoked_msg = env(
            character_a,
            32,
            EventPayload::InputRecorded {
                experience_id: exp_group,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(friend.clone()),
                content: "GROUP_REVOKED_TOKEN".into(),
            },
        );
        let cp_owner = env(
            character_a,
            40,
            EventPayload::CompactCheckpoint {
                experience_id: exp_owner,
                trigger: CompactTrigger::ContextLimit,
                model: "test-model".into(),
                previous_checkpoint_id: None,
                covered_event_ids: vec![owner_msg.event_id],
                references: vec![],
                summary: "OWNER_CP_SUMMARY".into(),
            },
        );
        let cp_friend = env(
            character_a,
            50,
            EventPayload::CompactCheckpoint {
                experience_id: exp_friend,
                trigger: CompactTrigger::ContextLimit,
                model: "test-model".into(),
                previous_checkpoint_id: Some(cp_owner.event_id),
                covered_event_ids: vec![friend_msg.event_id],
                references: vec![],
                summary: "FRIEND_CP_SUMMARY".into(),
            },
        );
        let cp_group = env(
            character_a,
            60,
            EventPayload::CompactCheckpoint {
                experience_id: exp_group,
                trigger: CompactTrigger::ContextLimit,
                model: "test-model".into(),
                previous_checkpoint_id: None,
                covered_event_ids: vec![group_owner_msg.event_id, group_revoked_msg.event_id],
                references: vec![],
                summary: "GROUP_CP_SUMMARY".into(),
            },
        );

        let events_a = vec![
            env(
                character_a,
                1,
                EventPayload::CharacterPolicyUpdated {
                    policy: policy.clone(),
                    base_revision: 0,
                    auth_claim: None,
                },
            ),
            env(
                character_a,
                2,
                EventPayload::ExperienceCreated {
                    category: crate::core::ExperienceCategory::Conversation,
                    experience_id: exp_owner,
                    title: Some("Owner direct".into()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: owner.clone(),
                    },
                    participants: BTreeSet::from([owner.clone()]),
                    tags: BTreeSet::new(),
                },
            ),
            owner_msg.clone(),
            env(
                character_a,
                3,
                EventPayload::ExperienceCreated {
                    category: crate::core::ExperienceCategory::Conversation,
                    experience_id: exp_letter,
                    title: Some("给醒来的自己".into()),
                    summary: Some("LETTER_MARKER_TWO".into()),
                    kind: ExperienceKind::Direct {
                        peer_user_id: owner.clone(),
                    },
                    participants: BTreeSet::from([owner.clone()]),
                    tags: BTreeSet::from(["dream".into()]),
                },
            ),
            env(
                character_a,
                4,
                EventPayload::ExperienceUpdated {
                    stream_tip: None,
                    source_endpoint: None,
                    experience_id: exp_letter,
                    title: None,
                    summary: None,
                    status: Some(crate::core::ExperienceStatus::Completed),
                    participants: None,
                    tags: None,
                },
            ),
            env(
                character_a,
                5,
                EventPayload::ExperienceCreated {
                    category: crate::core::ExperienceCategory::Conversation,
                    experience_id: exp_friend,
                    title: Some("Friend direct".into()),
                    summary: None,
                    kind: ExperienceKind::Direct {
                        peer_user_id: friend.clone(),
                    },
                    participants: BTreeSet::from([friend.clone()]),
                    tags: BTreeSet::new(),
                },
            ),
            friend_msg.clone(),
            env(
                character_a,
                6,
                EventPayload::ExperienceCreated {
                    category: crate::core::ExperienceCategory::Conversation,
                    experience_id: exp_group,
                    title: Some("Group chat".into()),
                    summary: None,
                    kind: ExperienceKind::Group,
                    participants: BTreeSet::from([owner.clone(), friend.clone()]),
                    tags: BTreeSet::new(),
                },
            ),
            group_owner_msg.clone(),
            group_friend_msg.clone(),
            group_revoked_msg.clone(),
            env(
                character_a,
                33,
                EventPayload::EventRevoked {
                    experience_id: exp_group,
                    target_event_ids: vec![group_revoked_msg.event_id],
                    reason: Some("test revoke".into()),
                },
            ),
            cp_owner.clone(),
            cp_friend.clone(),
            cp_group.clone(),
        ];
        let events_b = vec![
            env(
                character_b,
                1,
                EventPayload::CharacterPolicyUpdated {
                    policy: CharacterPolicy::new(owner.clone()),
                    base_revision: 0,
                    auth_claim: None,
                },
            ),
            env(
                character_b,
                2,
                EventPayload::ExperienceCreated {
                    category: crate::core::ExperienceCategory::Conversation,
                    experience_id: exp_other_character,
                    title: Some("Other character".into()),
                    summary: Some("CHAR_B_SECRET".into()),
                    kind: ExperienceKind::Direct {
                        peer_user_id: owner.clone(),
                    },
                    participants: BTreeSet::from([owner.clone()]),
                    tags: BTreeSet::new(),
                },
            ),
        ];
        sqlite.append_local_batch(&events_a).unwrap();
        sqlite.append_local_batch(&events_b).unwrap();
        let store = StoreHandle::spawn(sqlite);

        let empty_args = json!({});
        let query_marker = || ExperienceQuery {
            query: "MARKER".into(),
            ..Default::default()
        };

        // Chat from owner Direct: owner still sees everything (cross-character excluded).
        let chat_owner_list = ids_from_list(
            &read_experience_list(
                &store,
                character_a,
                Some(exp_owner),
                ExperienceVisibilityScope::Chat,
                &empty_args,
            )
            .await
            .unwrap(),
        );
        for exp in [exp_owner, exp_letter, exp_friend, exp_group] {
            assert!(chat_owner_list.contains(&exp), "Chat owner should see {exp}");
        }
        assert!(!chat_owner_list.contains(&exp_other_character));
        let chat_owner_hits = ids_from_hits(
            &read_experience_search(
                &store,
                character_a,
                Some(exp_owner),
                ExperienceVisibilityScope::Chat,
                query_marker(),
            )
            .await
            .unwrap(),
        );
        assert!(chat_owner_hits.contains(&exp_owner));
        assert!(chat_owner_hits.contains(&exp_letter));
        assert!(chat_owner_hits.contains(&exp_group));
        assert!(!chat_owner_hits.contains(&exp_other_character));
        let typo = read_experience_search(
            &store,
            character_a,
            Some(exp_owner),
            ExperienceVisibilityScope::Chat,
            ExperienceQuery {
                query: "MARXER".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(typo["fuzzy"], true);
        assert!(ids_from_hits(&typo).contains(&exp_owner));
        assert!(!typo.to_string().contains("cursor"));
        assert!(!typo.to_string().contains("event_id"));
        let opened_friend = read_experience_open(
            &store,
            None,
            None,
            character_a,
            Some(exp_owner),
            ExperienceVisibilityScope::Chat,
            &json!({ "experience_id": exp_friend }),
        )
        .await
        .unwrap();
        assert!(opened_friend["total"].as_u64().unwrap() >= 1);
        assert!(
            opened_friend["events"]
                .to_string()
                .contains("FRIEND_ONLY_SECRET_TOKEN")
        );
        let opened_group = read_experience_open(
            &store,
            None,
            None,
            character_a,
            Some(exp_owner),
            ExperienceVisibilityScope::Chat,
            &json!({ "experience_id": exp_group }),
        )
        .await
        .unwrap();
        assert!(!opened_group["events"].to_string().contains("GROUP_REVOKED_TOKEN"));
        let chat_owner_expand = read_experience_expand_compact(
            &store,
            character_a,
            Some(exp_owner),
            ExperienceVisibilityScope::Chat,
            &json!({ "checkpoint_id": cp_friend.event_id }),
        )
        .await
        .unwrap();
        assert_eq!(chat_owner_expand["total"], 1);

        // Chat from Group: only jointly visible Group experiences.
        let chat_group_list = ids_from_list(
            &read_experience_list(
                &store,
                character_a,
                Some(exp_group),
                ExperienceVisibilityScope::Chat,
                &empty_args,
            )
            .await
            .unwrap(),
        );
        assert_eq!(chat_group_list, vec![exp_group]);
        let chat_group_hits = ids_from_hits(
            &read_experience_search(
                &store,
                character_a,
                Some(exp_group),
                ExperienceVisibilityScope::Chat,
                query_marker(),
            )
            .await
            .unwrap(),
        );
        assert!(chat_group_hits.iter().all(|id| *id == exp_group));
        assert!(
            read_experience_open(
                &store,
                None,
                None,
                character_a,
                Some(exp_group),
                ExperienceVisibilityScope::Chat,
                &json!({ "experience_id": exp_owner }),
            )
            .await
            .is_err()
        );
        assert!(
            read_experience_expand_compact(
                &store,
                character_a,
                Some(exp_group),
                ExperienceVisibilityScope::Chat,
                &json!({ "checkpoint_id": cp_owner.event_id }),
            )
            .await
            .is_err()
        );
        let chat_group_opened = read_experience_open(
            &store,
            None,
            None,
            character_a,
            Some(exp_group),
            ExperienceVisibilityScope::Chat,
            &json!({ "experience_id": exp_group }),
        )
        .await
        .unwrap();
        let group_events_text = chat_group_opened["events"].to_string();
        assert!(group_events_text.contains("GROUP_MARKER_OWNER"));
        assert!(group_events_text.contains("GROUP_MARKER_FRIEND"));
        assert!(!group_events_text.contains("GROUP_REVOKED_TOKEN"));
        let chat_group_expand = read_experience_expand_compact(
            &store,
            character_a,
            Some(exp_group),
            ExperienceVisibilityScope::Chat,
            &json!({ "checkpoint_id": cp_group.event_id }),
        )
        .await
        .unwrap();
        let expanded_text = chat_group_expand["events"].to_string();
        assert!(expanded_text.contains("GROUP_MARKER_OWNER"));
        assert!(!expanded_text.contains("GROUP_REVOKED_TOKEN"));

        // Dream from owner Direct: ONLY owner Direct experiences (including a letter).
        let dream_owner_list = ids_from_list(
            &read_experience_list(
                &store,
                character_a,
                Some(exp_owner),
                ExperienceVisibilityScope::Dream,
                &empty_args,
            )
            .await
            .unwrap(),
        );
        assert!(dream_owner_list.contains(&exp_owner));
        assert!(dream_owner_list.contains(&exp_letter));
        assert!(!dream_owner_list.contains(&exp_friend));
        assert!(!dream_owner_list.contains(&exp_group));
        assert!(!dream_owner_list.contains(&exp_other_character));
        let dream_owner_hits = ids_from_hits(
            &read_experience_search(
                &store,
                character_a,
                Some(exp_owner),
                ExperienceVisibilityScope::Dream,
                query_marker(),
            )
            .await
            .unwrap(),
        );
        assert!(dream_owner_hits.contains(&exp_owner));
        assert!(dream_owner_hits.contains(&exp_letter));
        assert!(!dream_owner_hits.contains(&exp_friend));
        assert!(!dream_owner_hits.contains(&exp_group));
        assert!(
            read_experience_open(
                &store,
                None,
                None,
                character_a,
                Some(exp_owner),
                ExperienceVisibilityScope::Dream,
                &json!({ "experience_id": exp_friend }),
            )
            .await
            .is_err()
        );
        assert!(
            read_experience_open(
                &store,
                None,
                None,
                character_a,
                Some(exp_owner),
                ExperienceVisibilityScope::Dream,
                &json!({ "experience_id": exp_group }),
            )
            .await
            .is_err()
        );
        assert!(
            read_experience_open(
                &store,
                None,
                None,
                character_a,
                Some(exp_owner),
                ExperienceVisibilityScope::Dream,
                &json!({ "experience_id": exp_owner, "source_peer": "evil-peer" }),
            )
            .await
            .is_err()
        );
        assert!(
            read_experience_open(
                &store,
                None,
                None,
                character_a,
                Some(exp_owner),
                ExperienceVisibilityScope::Dream,
                &json!({ "experience_id": exp_owner, "device": "evil-device" }),
            )
            .await
            .is_err()
        );
        let dream_owner_open = read_experience_open(
            &store,
            None,
            None,
            character_a,
            Some(exp_owner),
            ExperienceVisibilityScope::Dream,
            &json!({ "experience_id": exp_owner }),
        )
        .await
        .unwrap();
        assert!(dream_owner_open["total"].as_u64().unwrap() >= 1);
        let dream_owner_expand = read_experience_expand_compact(
            &store,
            character_a,
            Some(exp_owner),
            ExperienceVisibilityScope::Dream,
            &json!({ "checkpoint_id": cp_owner.event_id }),
        )
        .await
        .unwrap();
        assert_eq!(dream_owner_expand["total"], 1);
        assert!(
            read_experience_expand_compact(
                &store,
                character_a,
                Some(exp_owner),
                ExperienceVisibilityScope::Dream,
                &json!({ "checkpoint_id": cp_friend.event_id }),
            )
            .await
            .is_err()
        );

        // Dream from friend Direct: only that friend's Direct experiences.
        let dream_friend_list = ids_from_list(
            &read_experience_list(
                &store,
                character_a,
                Some(exp_friend),
                ExperienceVisibilityScope::Dream,
                &empty_args,
            )
            .await
            .unwrap(),
        );
        assert_eq!(dream_friend_list, vec![exp_friend]);
        assert!(
            read_experience_open(
                &store,
                None,
                None,
                character_a,
                Some(exp_friend),
                ExperienceVisibilityScope::Dream,
                &json!({ "experience_id": exp_group }),
            )
            .await
            .is_err()
        );
        let dream_friend_expand = read_experience_expand_compact(
            &store,
            character_a,
            Some(exp_friend),
            ExperienceVisibilityScope::Dream,
            &json!({ "checkpoint_id": cp_friend.event_id }),
        )
        .await
        .unwrap();
        assert_eq!(dream_friend_expand["total"], 1);
        assert!(
            read_experience_expand_compact(
                &store,
                character_a,
                Some(exp_friend),
                ExperienceVisibilityScope::Dream,
                &json!({ "checkpoint_id": cp_friend.event_id, "include_previous": true }),
            )
            .await
            .is_err(),
            "a previous_checkpoint_id chain crossing experiences must be rejected"
        );

        // Dream from Group: only jointly visible Group experiences.
        let dream_group_list = ids_from_list(
            &read_experience_list(
                &store,
                character_a,
                Some(exp_group),
                ExperienceVisibilityScope::Dream,
                &empty_args,
            )
            .await
            .unwrap(),
        );
        assert_eq!(dream_group_list, vec![exp_group]);
        let dream_group_hits = ids_from_hits(
            &read_experience_search(
                &store,
                character_a,
                Some(exp_group),
                ExperienceVisibilityScope::Dream,
                query_marker(),
            )
            .await
            .unwrap(),
        );
        assert!(dream_group_hits.iter().all(|id| *id == exp_group));
        assert!(
            read_experience_open(
                &store,
                None,
                None,
                character_a,
                Some(exp_group),
                ExperienceVisibilityScope::Dream,
                &json!({ "experience_id": exp_owner }),
            )
            .await
            .is_err()
        );
        let dream_group_expand = read_experience_expand_compact(
            &store,
            character_a,
            Some(exp_group),
            ExperienceVisibilityScope::Dream,
            &json!({ "checkpoint_id": cp_group.event_id }),
        )
        .await
        .unwrap();
        assert!(dream_group_expand["events"].to_string().contains("GROUP_MARKER_OWNER"));

        // Forged IDs and other-character experience IDs are rejected.
        let forged_exp = Uuid::now_v7();
        let forged_cp = Uuid::now_v7();
        assert!(
            read_experience_open(
                &store,
                None,
                None,
                character_a,
                Some(exp_owner),
                ExperienceVisibilityScope::Dream,
                &json!({ "experience_id": forged_exp }),
            )
            .await
            .is_err()
        );
        assert!(
            read_experience_open(
                &store,
                None,
                None,
                character_a,
                Some(exp_owner),
                ExperienceVisibilityScope::Dream,
                &json!({ "experience_id": exp_other_character }),
            )
            .await
            .is_err()
        );
        assert!(
            read_experience_expand_compact(
                &store,
                character_a,
                Some(exp_owner),
                ExperienceVisibilityScope::Dream,
                &json!({ "checkpoint_id": forged_cp }),
            )
            .await
            .is_err()
        );

        // Policy change: remove the friend from direct chats and group membership.
        let restricted_policy = CharacterPolicy {
            owner_user_id: owner.clone(),
            direct_chat_users: BTreeSet::new(),
            group_members: BTreeMap::new(),
            ..policy
        };
        store
            .append_local(env(
                character_a,
                100,
                EventPayload::CharacterPolicyUpdated {
                    policy: restricted_policy,
                    base_revision: 1,
                    auth_claim: None,
                },
            ))
            .await
            .unwrap();

        let dream_friend_after_removal = ids_from_list(
            &read_experience_list(
                &store,
                character_a,
                Some(exp_friend),
                ExperienceVisibilityScope::Dream,
                &empty_args,
            )
            .await
            .unwrap(),
        );
        assert!(
            dream_friend_after_removal.is_empty(),
            "Dream must fail closed once the peer loses direct-chat permission"
        );
        assert!(
            read_experience_open(
                &store,
                None,
                None,
                character_a,
                Some(exp_friend),
                ExperienceVisibilityScope::Dream,
                &json!({ "experience_id": exp_friend }),
            )
            .await
            .is_err()
        );
        let dream_group_after_removal = ids_from_list(
            &read_experience_list(
                &store,
                character_a,
                Some(exp_group),
                ExperienceVisibilityScope::Dream,
                &empty_args,
            )
            .await
            .unwrap(),
        );
        assert!(
            dream_group_after_removal.is_empty(),
            "Dream Group visibility must fail closed when membership changes"
        );
        assert!(
            read_experience_open(
                &store,
                None,
                None,
                character_a,
                Some(exp_group),
                ExperienceVisibilityScope::Dream,
                &json!({ "experience_id": exp_group }),
            )
            .await
            .is_err()
        );
        assert!(
            read_experience_expand_compact(
                &store,
                character_a,
                Some(exp_group),
                ExperienceVisibilityScope::Dream,
                &json!({ "checkpoint_id": cp_group.event_id }),
            )
            .await
            .is_err()
        );

        let _ = std::fs::remove_dir_all(dir);
    }
    #[tokio::test]
    async fn experience_list_and_search_support_category_and_hide_blank_dreams_by_default() {
        use crate::core::ExperienceCategory;
        use crate::core::ExperienceKind as Kind;

        let character = Uuid::now_v7();
        let dir = std::env::temp_dir().join(format!("animus-category-filter-{}", Uuid::now_v7()));
        let paths = DataPaths::from_root(&dir);
        paths.ensure_dirs().unwrap();
        let mut sqlite = SqliteStore::open_in_data_dir(&paths).unwrap();
        sqlite
            .vault()
            .write()
            .unwrap()
            .ensure_character_dek(character)
            .unwrap();
        let owner = "usr_owner".to_string();
        let active = Uuid::now_v7();
        let dream_summary = Uuid::now_v7();
        let dream_blank = Uuid::now_v7();
        let created = |experience_id, title: &str, summary: Option<&str>, category| {
            EventPayload::ExperienceCreated {
                experience_id,
                title: Some(title.into()),
                summary: summary.map(str::to_string),
                kind: Kind::Direct {
                    peer_user_id: owner.clone(),
                },
                participants: BTreeSet::from([owner.clone()]),
                tags: BTreeSet::new(),
                category,
            }
        };
        sqlite
            .append_local_batch(&vec![
                env(
                    character,
                    1,
                    EventPayload::CharacterPolicyUpdated {
                        policy: CharacterPolicy::new(&owner),
                        base_revision: 0,
                        auth_claim: None,
                    },
                ),
                env(
                    character,
                    2,
                    created(
                        active,
                        "Daytime chat",
                        None,
                        ExperienceCategory::Conversation,
                    ),
                ),
                env(
                    character,
                    3,
                    created(
                        dream_summary,
                        "Dream with note",
                        Some("DREAM_SUMMARY_SENTENCE"),
                        ExperienceCategory::Dream,
                    ),
                ),
                env(
                    character,
                    4,
                    created(
                        dream_blank,
                        "Dream without note",
                        None,
                        ExperienceCategory::Dream,
                    ),
                ),
                env(
                    character,
                    5,
                    EventPayload::InputRecorded {
                        experience_id: active,
                        origin: InputOrigin::UserClient,
                        speaker_user_id: Some(owner.clone()),
                        content: "CONVERSATION_MARKER".into(),
                    },
                ),
                env(
                    character,
                    6,
                    EventPayload::InputRecorded {
                        experience_id: dream_summary,
                        origin: InputOrigin::UserClient,
                        speaker_user_id: Some(owner.clone()),
                        content: "DREAM_SUMMARY_MARKER".into(),
                    },
                ),
                env(
                    character,
                    7,
                    EventPayload::InputRecorded {
                        experience_id: dream_blank,
                        origin: InputOrigin::UserClient,
                        speaker_user_id: Some(owner.clone()),
                        content: "DREAM_BLANK_MARKER".into(),
                    },
                ),
            ])
            .unwrap();
        let store = StoreHandle::spawn(sqlite);

        let all = ids_from_list(
            &read_experience_list(
                &store,
                character,
                Some(active),
                ExperienceVisibilityScope::Chat,
                &json!({}),
            )
            .await
            .unwrap(),
        );
        assert!(all.contains(&active));
        assert!(all.contains(&dream_summary));
        assert!(
            !all.contains(&dream_blank),
            "the default directory returns only Dream summaries"
        );

        let dreams = ids_from_list(
            &read_experience_list(
                &store,
                character,
                Some(active),
                ExperienceVisibilityScope::Chat,
                &json!({"category": "dream"}),
            )
            .await
            .unwrap(),
        );
        assert!(dreams.contains(&dream_summary));
        assert!(dreams.contains(&dream_blank));
        assert!(!dreams.contains(&active));

        let conversations = ids_from_list(
            &read_experience_list(
                &store,
                character,
                Some(active),
                ExperienceVisibilityScope::Chat,
                &json!({"category": "conversation"}),
            )
            .await
            .unwrap(),
        );
        assert_eq!(conversations, vec![active]);

        let default_hits = ids_from_hits(
            &read_experience_search(
                &store,
                character,
                Some(active),
                ExperienceVisibilityScope::Chat,
                ExperienceQuery {
                    query: "DREAM_BLANK_MARKER".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap(),
        );
        assert!(
            !default_hits.contains(&dream_blank),
            "blank Dream experiences stay out of the default search scope"
        );
        let dream_hits = ids_from_hits(
            &read_experience_search(
                &store,
                character,
                Some(active),
                ExperienceVisibilityScope::Chat,
                ExperienceQuery {
                    query: "DREAM_BLANK_MARKER".into(),
                    category: Some(ExperienceCategory::Dream),
                    ..Default::default()
                },
            )
            .await
            .unwrap(),
        );
        assert!(dream_hits.contains(&dream_blank));

        let storage_hits = store
            .search_experiences(
                character,
                ExperienceQuery {
                    query: "MARKER".into(),
                    category: Some(ExperienceCategory::Dream),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(!storage_hits
            .iter()
            .any(|hit| hit.experience_id == active.to_string()));
        assert!(storage_hits
            .iter()
            .any(|hit| hit.experience_id == dream_blank.to_string()));

        let _ = std::fs::remove_dir_all(dir);
    }

}
