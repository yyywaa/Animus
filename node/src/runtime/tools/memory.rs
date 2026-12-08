use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use uuid::Uuid;

use crate::core::{
    CoreState, EventEnvelope, EventPayload, ExperienceKind, ExperienceStatus, MemorySlot,
    MemoryUpdateSource,
};
use crate::network::P2pNode;
use crate::runtime::plugin::{BoxFuture, CapabilitySpec, HostCapability, PluginRegistry};
use crate::storage::{CloudSyncClient, StoreHandle};

pub const CORE_MEMORY_PLUGIN_ID: &str = "core.memory";

/// Registers the Experience & Memory tools (`experience.list`, `experience.open`,
/// `experience.expand_compact`, `experience.create`, `experience.update`,
/// `memory.read`, `memory.update_soul`, `memory.update_recent`) for a specific character.
pub fn register_memory_tools(
    registry: &PluginRegistry,
    character_id: impl Into<String>,
    device_id: impl Into<String>,
    store: StoreHandle,
    peer: Option<P2pNode>,
    cloud: Option<CloudSyncClient>,
) -> Result<(), String> {
    let character_id = character_id.into();
    let ctx = MemoryToolContext {
        character_id: character_id.clone(),
        device_id: device_id.into(),
        store,
    };
    let capabilities: Vec<Arc<dyn HostCapability>> = vec![
        Arc::new(ExperienceListTool(ctx.clone())),
        Arc::new(ExperienceOpenTool(ctx.clone(), peer, cloud)),
        Arc::new(ExperienceExpandCompactTool(ctx.clone())),
        Arc::new(ExperienceCreateTool(ctx.clone())),
        Arc::new(ExperienceUpdateTool(ctx.clone())),
        Arc::new(MemoryReadTool(ctx.clone())),
        Arc::new(MemoryUpdateSoulTool(ctx.clone())),
        Arc::new(MemoryUpdateRecentTool(ctx)),
    ];
    registry.register_plugin(CORE_MEMORY_PLUGIN_ID, Some(character_id), capabilities)?;
    Ok(())
}

#[derive(Clone)]
struct MemoryToolContext {
    character_id: String,
    device_id: String,
    store: StoreHandle,
}

impl MemoryToolContext {
    async fn load_state(&self) -> Result<CoreState, String> {
        let events = self
            .store
            .load_for_fold(&self.character_id)
            .await
            .map_err(|e| format!("failed to load events: {e}"))?;
        Ok(CoreState::fold(crate::legacy_character_uuid(&self.character_id), &events))
    }

    fn make_envelope(&self, payload: EventPayload) -> Result<EventEnvelope, String> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        EventEnvelope::new(
            Uuid::now_v7(),
            crate::legacy_character_uuid(&self.character_id),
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
            signature: "{ since?: number, until?: number, status?: 'active'|'completed', limit?: number } -> { experiences }".into(),
            description: "List full Experience directory within an optional time range (Unix ms).".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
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

            let state = ctx.load_state().await?;
            let mut list: Vec<_> = state
                .experiences
                .values()
                .filter(|exp| {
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

struct ExperienceOpenTool(MemoryToolContext, Option<P2pNode>, Option<CloudSyncClient>);

impl HostCapability for ExperienceOpenTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "experience.open".into(),
            signature: "{ experience_id: string, source_peer?: string, offset?: number, limit?: number } -> { experience_id, total, events }".into(),
            description: "Read events for an experience (local cache -> cloud D1 -> Iroh peer tail).".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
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
            let offset = args
                .get("offset")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(100) as usize;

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
            if let Some(source) = args.get("source_peer") {
                let source = source.as_str().ok_or("source_peer must be a string")?;
                match peer.as_ref() {
                    None => {
                        peer_warning = Some("P2P unavailable on this device".to_string());
                    }
                    Some(node) => {
                        match node
                            .pull_paired_tail(
                                source,
                                &ctx.character_id,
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
            if args.get("source_peer").is_some() {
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
            description: "Losslessly expand the original raw events covered by a CompactCheckpoint for JS filtering.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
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
            let offset = args
                .get("offset")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(200) as usize;

            let state = ctx.load_state().await?;
            let record = state
                .checkpoints
                .get(&cp_id)
                .ok_or_else(|| format!("unknown compact checkpoint `{cp_id}`"))?;

            let target_ids: BTreeSet<Uuid> = if include_previous {
                state.cumulative_covered_event_ids(cp_id)
            } else {
                record.direct_covered_event_ids.iter().copied().collect()
            };

            let stream = ctx
                .store
                .load_experience_stream(&ctx.character_id, record.experience_id)
                .await
                .map_err(|e| format!("failed to load stream: {e}"))?;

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
            signature: "{ title?: string } -> { experience_id, title }".into(),
            description: "Start a new Experience for the current character.".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let title = args.get("title").and_then(Value::as_str).map(str::to_string);
            let exp_id = Uuid::now_v7();
            let envelope = ctx.make_envelope(EventPayload::ExperienceCreated {
                experience_id: exp_id,
                title: title.clone(),
                kind: ExperienceKind::Direct {
                    peer_user_id: "owner".into(),
                },
                participants: BTreeSet::from(["owner".into()]),
            })?;
            ctx.store
                .append_local(envelope)
                .await
                .map_err(|e| format!("failed to create experience: {e}"))?;
            Ok(json!({ "experience_id": exp_id, "title": title }))
        })
    }
}

struct ExperienceUpdateTool(MemoryToolContext);

impl HostCapability for ExperienceUpdateTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "experience.update".into(),
            signature: "{ experience_id?: string, title?: string, status?: 'active'|'completed' } -> { experience_id, updated: true }".into(),
            description: "Rename or complete an Experience (defaults to current active Experience).".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let exp_id = match args.get("experience_id").and_then(Value::as_str) {
                Some(s) => Uuid::parse_str(s).map_err(|e| format!("invalid `experience_id`: {e}"))?,
                None => ctx
                    .load_state()
                    .await?
                    .resolve_target_experience()
                    .ok_or_else(|| "no active experience to update".to_string())?,
            };
            let title = args.get("title").and_then(Value::as_str).map(str::to_string);
            let status = match args.get("status").and_then(Value::as_str) {
                None => None,
                Some("active") => Some(ExperienceStatus::Active),
                Some("completed") => Some(ExperienceStatus::Completed),
                Some(other) => return Err(format!("invalid status `{other}`")),
            };

            let envelope = ctx.make_envelope(EventPayload::ExperienceUpdated {
                experience_id: exp_id,
                title,
                status,
                participants: None,
            })?;
            ctx.store
                .append_local(envelope)
                .await
                .map_err(|e| format!("failed to update experience: {e}"))?;
            Ok(json!({ "experience_id": exp_id, "updated": true }))
        })
    }
}

struct MemoryReadTool(MemoryToolContext);

impl HostCapability for MemoryReadTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "memory.read".into(),
            signature: "{ layer?: 'soul'|'user_long_term'|'user_recent' } -> { ... }".into(),
            description: "Read current content of one or all three Memory layers (Soul, UserLongTerm, UserRecent).".into(),
        }
    }

    fn invoke(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let ctx = self.0.clone();
        Box::pin(async move {
            let state = ctx.load_state().await?;
            let owner_uid = if state.policy.owner_user_id.is_empty() {
                "owner".to_string()
            } else {
                state.policy.owner_user_id.clone()
            };
            let lt_slot = MemorySlot::PrivateLongTerm {
                user_id: owner_uid.clone(),
            };
            let rc_slot = MemorySlot::PrivateRecent { user_id: owner_uid };
            match args.get("layer").and_then(Value::as_str) {
                None => Ok(json!({
                    "soul": state.memory_content(&MemorySlot::Soul),
                    "user_long_term": state.memory_content(&lt_slot),
                    "user_recent": state.memory_content(&rc_slot),
                })),
                Some("soul") => Ok(json!({
                    "layer": "soul",
                    "content": state.memory_content(&MemorySlot::Soul),
                })),
                Some("user_long_term") => Ok(json!({
                    "layer": "user_long_term",
                    "content": state.memory_content(&lt_slot),
                })),
                Some("user_recent") => Ok(json!({
                    "layer": "user_recent",
                    "content": state.memory_content(&rc_slot),
                })),
                Some(other) => Err(format!("unknown memory layer `{other}`")),
            }
        })
    }
}

struct MemoryUpdateSoulTool(MemoryToolContext);

impl HostCapability for MemoryUpdateSoulTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "memory.update_soul".into(),
            signature: "{ content: string } -> { layer: 'soul', updated: true }".into(),
            description: "Rewrite Layer 1 (Soul) in your own voice to record how you see yourself, the world, your tastes, views, and personal evolution.".into(),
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
                resolves_conflict_id: None,
            })?;

            ctx.store
                .append_local(envelope)
                .await
                .map_err(|e| format!("failed to update soul memory: {e}"))?;

            Ok(json!({ "layer": "soul", "updated": true }))
        })
    }
}

struct MemoryUpdateRecentTool(MemoryToolContext);

impl HostCapability for MemoryUpdateRecentTool {
    fn spec(&self) -> CapabilitySpec {
        CapabilitySpec {
            name: "memory.update_recent".into(),
            signature: "{ content: string } -> { layer: 'user_recent', updated: true }".into(),
            description: "Update Layer 3 (UserRecent) preferences immediately when the user states new preferences or requests.".into(),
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
            let owner_uid = if state.policy.owner_user_id.is_empty() {
                "owner".to_string()
            } else {
                state.policy.owner_user_id.clone()
            };
            let recent_slot = MemorySlot::PrivateRecent { user_id: owner_uid };
            let base_revision = state.memory_revision(&recent_slot);
            let envelope = ctx.make_envelope(EventPayload::MemoryUpdated {
                slot: recent_slot,
                source: MemoryUpdateSource::AgentTool,
                content,
                base_revision,
                digested_event_ids: vec![],
                resolves_conflict_id: None,
            })?;

            ctx.store
                .append_local(envelope)
                .await
                .map_err(|e| format!("failed to update user_recent memory: {e}"))?;

            Ok(json!({ "layer": "user_recent", "updated": true }))
        })
    }
}
