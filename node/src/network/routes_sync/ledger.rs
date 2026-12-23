use super::*;
use crate::storage::sqlite::ledger::Prepare;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HIGH: u64 = 450_000_000;
const LOW: u64 = 300_000_000;

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Options {
    dry_run: bool,
    confirm: bool,
    expected_cutoffs: Option<std::collections::BTreeMap<Uuid, u64>>,
    force_include_stale_active_days: Option<u32>,
    experience_ids: Option<Vec<Uuid>>,
}
pub(super) async fn compact(
    State(state): State<ApiState>,
    Json(opts): Json<Options>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !opts.dry_run && !opts.confirm
        || opts.force_include_stale_active_days == Some(0)
        || opts.experience_ids.as_ref().is_some_and(Vec::is_empty)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(
                json!({"error":"Preview with dry_run or explicitly confirm. Stale days must be positive. experience_ids must not be empty."}),
            ),
        ));
    }
    run(&state, opts, false)
        .await
        .map(Json)
        .map_err(|e| (StatusCode::CONFLICT, Json(json!({"error":e}))))
}

fn sizes(state: &ApiState) -> (u64, u64) {
    (
        state
            .paths
            .ledger_db
            .metadata()
            .map(|m| m.len())
            .unwrap_or(0),
        state.store.d1_bytes.load(Ordering::Relaxed),
    )
}
pub(crate) async fn maintain_ledger(state: &ApiState) -> Result<(), String> {
    let (local, d1) = sizes(state);
    if (if state.coordinator.cloud_client().is_some() {
        d1
    } else {
        local
    }) >= HIGH
    {
        run(state, Options::default(), true).await?;
    }
    Ok(())
}

async fn run(state: &ApiState, opts: Options, auto: bool) -> Result<Value, String> {
    let _guard = state
        .vault_lock
        .try_lock()
        .map_err(|_| "ledger maintenance busy")?;
    let cloud = state.coordinator.cloud_client();
    let local = cloud.is_none();
    let device_id = state.config_snapshot().device_id;
    if opts.experience_ids.is_some() {
        return run_selective(state, opts, local).await;
    }
    let (before, d1) = sizes(state);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let stale_before = opts
        .force_include_stale_active_days
        .map(|d| now - i64::from(d) * 86_400_000);
    let characters = state.list_characters()?;
    let mut results = Vec::new();
    for (cid, bytes) in state
        .store
        .ledger_sizes()
        .await
        .map_err(|e| e.to_string())?
    {
        let Some(ch) = characters.iter().find(|ch| ch.resolved_uuid() == cid) else {
            continue;
        };
        if let Some(expected) = &opts.expected_cutoffs {
            let Some(&cut) = expected.get(&cid) else {
                continue;
            };
            if cut == 0 {
                continue;
            }
            let check = state
                .store
                .prepare_ledger(Prepare {
                    cid,
                    local,
                    stale_before,
                    dry_run: true,
                })
                .await
                .map_err(|e| e.to_string())?;
            if check.cutoff != cut {
                return Err("ledger changed, preview again".into());
            }
        }
        if auto && local {
            loop {
                let size = sizes(state);
                if size.0 < LOW {
                    break;
                }
                let candidates = state
                    .store
                    .dream_stream_eviction_candidates(cid)
                    .await
                    .map_err(|e| e.to_string())?;
                let Some(experience_id) = candidates.first().copied() else {
                    break;
                };
                let preview = state
                    .store
                    .evict_dream_streams(
                        cid,
                        vec![experience_id],
                        device_id.clone(),
                        true,
                        false,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                if preview.blocked.is_some() {
                    break;
                }
                state.evict_runtime(&ch.character_id);
                state.coordinator.notify_priority_change();
                state.publish_event(ServerPushEvent::StateChanged {
                    character_id: Some(ch.character_id.clone()),
                });
            }
        }
        let mut lease = None;
        if !opts.dry_run {
            if let Some(c) = &cloud {
                lease = c
                    .acquire_lease_with_watchdog(
                        cid,
                        format!("compact:{cid}"),
                        device_id.clone(),
                        Duration::from_secs(300),
                        Duration::from_secs(120),
                    )
                    .await?;
                if lease.is_none() {
                    results.push(json!({"character_uuid":cid,"blocked":"lease unavailable"}));
                    continue;
                }
                if !c.resume_ledger(&state.store, cid).await? {
                    results.push(json!({"character_uuid":cid,"blocked":"D1 daily budget"}));
                    break;
                }
            }
        }
        loop {
            let size = sizes(state);
            if auto && (if local { size.0 } else { size.1 }) < LOW {
                break;
            }
            let mut preview = state
                .store
                .prepare_ledger(Prepare {
                    cid,
                    local,
                    stale_before,
                    dry_run: opts.dry_run,
                })
                .await
                .map_err(|e| e.to_string())?;
            if !opts.dry_run
                && opts
                    .expected_cutoffs
                    .as_ref()
                    .is_some_and(|cuts| cuts.get(&cid) != Some(&preview.cutoff))
            {
                return Err("ledger changed, preview again".into());
            }
            let mut result = serde_json::to_value(&preview).map_err(|e| e.to_string())?;
            result["character_uuid"] = json!(cid);
            result["bytes"] = json!(bytes);
            let Some(p) = preview.package.take() else {
                results.push(result);
                break;
            };
            if lease.as_ref().is_some_and(|l| l.is_cancelled()) {
                return Err("lost compaction lease".into());
            }
            if let Some(c) = &cloud {
                c.upload_ledger(&p).await?;
            }
            let signed = p.signed.clone();
            state
                .store
                .adopt_ledger(p, local)
                .await
                .map_err(|e| e.to_string())?;
            state.evict_runtime(&ch.character_id);
            if let Some(c) = &cloud {
                if lease.as_ref().is_some_and(|l| l.is_cancelled()) {
                    return Err("lost lease after snapshot commit".into());
                }
                if !c.drain_ledger(&state.store, &signed).await? {
                    result["delete_pending"] = json!(true);
                    results.push(result);
                    break;
                }
            }
            results.push(result);
            if !auto {
                break;
            }
        }
    }
    Ok(
        json!({"local_only":local,"dry_run":opts.dry_run,"ledger_bytes":before,"d1_bytes":d1,"characters":results}),
    )
}


async fn run_selective(
    state: &ApiState,
    opts: Options,
    local: bool,
) -> Result<Value, String> {
    if !local {
        return Err(
            "selective Dream stream cleanup requires a local-only ledger; use full ledger compaction with cloud backup instead"
                .into(),
        );
    }
    let selected = opts.experience_ids.unwrap_or_default();
    if selected.is_empty() {
        return Err("experience_ids must not be empty".into());
    }
    let device_id = state.config_snapshot().device_id;
    let mut found = std::collections::BTreeSet::new();
    let mut results = Vec::new();
    for ch in state.list_characters()? {
        let cid = ch.resolved_uuid();
        let core = state
            .store
            .load_core_state(cid)
            .await
            .map_err(|e| e.to_string())?;
        let ids: Vec<Uuid> = selected
            .iter()
            .copied()
            .filter(|experience_id| core.experiences.contains_key(experience_id))
            .collect();
        if ids.is_empty() {
            continue;
        }
        found.extend(ids.iter().copied());
        let preview = state
            .store
            .evict_dream_streams(cid, ids, device_id.clone(), true, opts.dry_run)
            .await
            .map_err(|e| e.to_string())?;
        let mut value = serde_json::to_value(&preview).map_err(|e| e.to_string())?;
        value["character_uuid"] = json!(cid);
        results.push(value);
        if !opts.dry_run && preview.blocked.is_none() {
            state.evict_runtime(&ch.character_id);
            state.coordinator.notify_priority_change();
            state.publish_event(ServerPushEvent::StateChanged {
                character_id: Some(ch.character_id.clone()),
            });
        }
    }
    if found.len() != selected.len() {
        let missing: Vec<Uuid> = selected
            .into_iter()
            .filter(|experience_id| !found.contains(experience_id))
            .collect();
        return Err(format!("unknown experience ids: {missing:?}"));
    }
    Ok(json!({
        "local_only": local,
        "dry_run": opts.dry_run,
        "selective": true,
        "characters": results,
        "ledger_bytes": state.paths.ledger_db.metadata().map(|m| m.len()).unwrap_or(0),
        "d1_bytes": state.store.d1_bytes.load(Ordering::Relaxed),
    }))
}
