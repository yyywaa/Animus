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
}
pub(super) async fn compact(
    State(state): State<ApiState>,
    Json(opts): Json<Options>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !opts.dry_run && !opts.confirm || opts.force_include_stale_active_days == Some(0) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(
                json!({"error":"Preview with dry_run or explicitly confirm. Stale days must be positive."}),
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
        let mut lease = None;
        if !opts.dry_run {
            if let Some(c) = &cloud {
                lease = c
                    .acquire_lease_with_watchdog(
                        cid,
                        format!("compact:{cid}"),
                        state.config_snapshot().device_id,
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
