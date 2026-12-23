use super::builds::{
    list_buildkit_cache_entries, prune_buildkit_cache_entries, run_image_build_with_cancel,
};
use super::grpc_stream::emit_active_builds_changed;
use super::history_db::{
    fetch_buildkit_cli_entries, fetch_buildkit_cli_history, is_same_build_window,
    merge_build_history, persist_build_history_atomic,
};
use super::networks::{
    create_docker_network, list_docker_networks, prune_docker_networks, remove_docker_network,
    remove_docker_networks_bulk, validate_create_network_spec,
};
use super::status_blob::{
    fetch_cli_build_details, fetch_status_blob_details, is_cli_build_stale,
    load_dismissed_cli_builds, record_dismissed_cli_builds,
};
use super::{
    ActiveBuildEntry, BuildCachePruneResult, BuildDetailsResponse, BuildImageSpec,
    BulkNetworkRemoveResult, CreateNetworkSpec, NetworkPruneResult, BUILD_PROGRESS_EVENT,
};
use crate::contracts::{
    BuildKitCacheEntry, BuildRecord, BuildStatus, KeelError, KeelResult, NetworkSummary,
};
use crate::docker::named_pipe_bridge::{is_named_pipe_sleeping, is_named_pipe_waking};
use crate::docker::registry_auth::RegistryAuthManager;
use crate::state::AppState;
use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_BUILD_HISTORY: usize = 50;

#[tauri::command]
pub async fn list_builds(state: State<'_, AppState>) -> KeelResult<Vec<BuildRecord>> {
    let ui_records = {
        let history = state.build_history.read().await;
        history.clone()
    };
    let data_dir = state.data_dir.clone();
    let dismissed_task = tokio::task::spawn_blocking(move || load_dismissed_cli_builds(&data_dir));
    let (cli_raw, dismissed_res) = tokio::join!(fetch_buildkit_cli_history(), dismissed_task);
    let dismissed = dismissed_res.unwrap_or_default();
    let cli_records =
        merge_recent_cli_records(state.recent_cli_build_records(), cli_raw, &dismissed);
    Ok(merge_build_history(
        &ui_records,
        &cli_records,
        MAX_BUILD_HISTORY,
    ))
}

/// Combines just-completed CLI builds (live stream cache, which has steps) with `history.db`
/// records; the cache wins on the same ID so History never flickers or duplicates.
fn merge_recent_cli_records(
    recent: Vec<BuildRecord>,
    from_history_db: Vec<BuildRecord>,
    dismissed: &HashSet<String>,
) -> Vec<BuildRecord> {
    let mut seen: HashSet<String> = HashSet::new();
    recent
        .into_iter()
        .chain(from_history_db)
        .filter(|r| !dismissed.contains(&r.id) && seen.insert(r.id.clone()))
        .collect()
}

#[tauri::command]
pub async fn get_build_logs(
    state: State<'_, AppState>,
    build_id: String,
) -> KeelResult<Vec<String>> {
    if let Some((_, logs)) = state
        .live_ui_build_details(&build_id)
        .or_else(|| state.live_cli_build_details(&build_id))
        .or_else(|| state.recent_cli_build_details(&build_id))
    {
        return Ok(logs);
    }
    let logs = state.build_logs.read().await;
    Ok(logs.get(&build_id).cloned().unwrap_or_default())
}

#[tauri::command]
pub async fn get_build_details(
    state: State<'_, AppState>,
    build_id: String,
) -> KeelResult<BuildDetailsResponse> {
    if let Some((steps, logs)) = state
        .live_ui_build_details(&build_id)
        .or_else(|| state.live_cli_build_details(&build_id))
    {
        return Ok(BuildDetailsResponse { steps, logs });
    }
    if let Some((steps, logs)) = state.recent_cli_build_details(&build_id) {
        if !steps.is_empty() || !logs.is_empty() {
            return Ok(BuildDetailsResponse { steps, logs });
        }
    }
    let ui_steps = {
        let history = state.build_history.read().await;
        history
            .iter()
            .find(|r| r.id == build_id)
            .map_or_default(|r| r.steps.clone())
    };
    let ui_logs = {
        let logs = state.build_logs.read().await;
        logs.get(&build_id).cloned().unwrap_or_default()
    };
    if !ui_steps.is_empty() || !ui_logs.is_empty() {
        return Ok(BuildDetailsResponse {
            steps: ui_steps,
            logs: ui_logs,
        });
    }
    Ok(fetch_cli_build_details(&build_id).await)
}

fn should_skip_active_build_poll(has_client: bool, sleeping: bool, waking: bool) -> bool {
    !has_client || sleeping || waking
}

#[tauri::command]
pub async fn list_active_builds(state: State<'_, AppState>) -> KeelResult<Vec<ActiveBuildEntry>> {
    let has_client = state.docker_client.read().await.is_some();
    if should_skip_active_build_poll(has_client, is_named_pipe_sleeping(), is_named_pipe_waking()) {
        return Ok(Vec::new());
    }

    let mut active: Vec<ActiveBuildEntry> = state
        .snapshot_live_ui_builds()
        .into_iter()
        .map(|(record, logs, last_activity_at)| {
            let tail_start = logs.len().saturating_sub(4);
            ActiveBuildEntry {
                record,
                can_cancel: true,
                stale: false,
                recent_logs: logs[tail_start..].to_vec(),
                last_activity_at,
            }
        })
        .collect();

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));

    // Live gRPC path (TKT-KEEL-86): CLI builds pushed by BuildKit `ListenBuildHistory` + `Status`.
    for (record, recent_logs, last_activity_at) in state.snapshot_live_cli_builds(4) {
        if active
            .iter()
            .any(|a| is_same_build_window(&a.record, &record))
        {
            continue;
        }
        let stale = is_cli_build_stale(record.started_at, Some(last_activity_at), now_secs);
        active.push(ActiveBuildEntry {
            record,
            can_cancel: false,
            stale,
            recent_logs,
            last_activity_at,
        });
    }
    if state.is_buildkit_stream_connected() {
        active.sort_by_key(|a| std::cmp::Reverse(a.record.started_at));
        return Ok(active);
    }

    // Fallback (stream unavailable): poll BuildKit's `history.db` through `wsl.exe`.
    let data_dir = state.data_dir.clone();
    let dismissed_task = tokio::task::spawn_blocking(move || load_dismissed_cli_builds(&data_dir));
    let (cli_entries, dismissed_res) = tokio::join!(fetch_buildkit_cli_entries(), dismissed_task);
    let dismissed = dismissed_res.unwrap_or_default();

    for mut entry in cli_entries {
        if entry.record.status != BuildStatus::Running || dismissed.contains(&entry.record.id) {
            continue;
        }
        let already_listed = active.iter().any(|a| {
            a.record.id == entry.record.id || is_same_build_window(&a.record, &entry.record)
        });
        if already_listed {
            continue;
        }

        let mut last_activity_at = entry.record.started_at;
        let mut recent_logs = Vec::new();
        if let Some(digest) = entry.status_digest.as_deref() {
            let (details, max_vtx_secs) = fetch_status_blob_details(digest).await;
            if let Some(ts) = max_vtx_secs {
                last_activity_at = ts.max(last_activity_at);
            }
            if !details.steps.is_empty() {
                let cached =
                    u32::try_from(details.steps.iter().filter(|s| s.cached).count()).unwrap_or(0);
                let total = u32::try_from(details.steps.len()).unwrap_or(0);
                entry.record.steps = details.steps;
                entry.record.cached_steps = Some(cached);
                entry.record.total_steps = Some(total);
            }
            if !details.logs.is_empty() {
                let tail_start = details.logs.len().saturating_sub(4);
                recent_logs = details.logs[tail_start..].to_vec();
            }
        }
        if now_secs >= entry.record.started_at {
            entry.record.duration_ms =
                u64::try_from(now_secs - entry.record.started_at).unwrap_or(0) * 1000;
        }
        let stale = is_cli_build_stale(entry.record.started_at, Some(last_activity_at), now_secs);
        active.push(ActiveBuildEntry {
            record: entry.record,
            can_cancel: false,
            stale,
            recent_logs,
            last_activity_at,
        });
    }

    active.sort_by_key(|a| std::cmp::Reverse(a.record.started_at));
    Ok(active)
}

#[tauri::command]
pub async fn cancel_build(state: State<'_, AppState>, build_id: String) -> KeelResult<bool> {
    let trimmed = build_id.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    if state.cancel_live_ui_build(trimmed) {
        return Ok(true);
    }
    Err(KeelError::new(
        "BUILD_CANCEL_TERMINAL",
        "Started from the terminal: press Ctrl+C there",
    ))
}

#[tauri::command]
pub async fn delete_builds(state: State<'_, AppState>, build_ids: Vec<String>) -> KeelResult<u32> {
    let target_ids: HashSet<String> = build_ids
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if target_ids.is_empty() {
        return Ok(0);
    }

    let (removed_ui_ids, snapshot): (HashSet<String>, Vec<BuildRecord>) = {
        let mut history = state.build_history.write().await;
        let mut removed = HashSet::new();
        history.retain(|r| {
            if target_ids.contains(&r.id) {
                removed.insert(r.id.clone());
                false
            } else {
                true
            }
        });
        (removed, history.clone())
    };
    {
        let mut log_map = state.build_logs.write().await;
        for id in &target_ids {
            log_map.remove(id);
        }
    }

    let cli_dismiss_ids: Vec<String> = target_ids
        .iter()
        .filter(|id| !removed_ui_ids.contains(*id))
        .cloned()
        .collect();
    state.forget_recent_cli_builds(&cli_dismiss_ids);
    let persist_ui = !removed_ui_ids.is_empty();
    let data_dir = state.data_dir.clone();

    let _ = tokio::task::spawn_blocking(move || {
        if persist_ui {
            persist_build_history_atomic(&data_dir, &snapshot);
        }
        if !cli_dismiss_ids.is_empty() {
            record_dismissed_cli_builds(&data_dir, &cli_dismiss_ids);
        }
    })
    .await;

    Ok(u32::try_from(target_ids.len()).unwrap_or(u32::MAX))
}

#[tauri::command]
pub async fn start_image_build(
    app: AppHandle,
    state: State<'_, AppState>,
    spec: BuildImageSpec,
) -> KeelResult<BuildRecord> {
    let client = state.get_docker_client().await?;
    let registry_manager = RegistryAuthManager::new_wincred(&state.data_dir);
    let _active_build = state.begin_build();

    let build_id = Uuid::new_v4().to_string();
    let cancel_token = CancellationToken::new();
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
    let dockerfile = spec
        .dockerfile
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Dockerfile")
        .to_string();

    let initial_record = BuildRecord {
        id: build_id.clone(),
        tag: spec.tag.trim().to_string(),
        context_path: spec.context_path.trim().to_string(),
        dockerfile,
        status: BuildStatus::Running,
        started_at: now_secs,
        duration_ms: 0,
        steps: Vec::new(),
        error_message: None,
        source: Some("ui".to_string()),
        cached_steps: Some(0),
        total_steps: Some(0),
    };
    state.register_live_ui_build(initial_record, cancel_token.clone());
    emit_active_builds_changed(&app, "started", Some(build_id.clone()), Some("ui"), None);

    let app_for_progress = app.clone();
    let (record, logs) = run_image_build_with_cancel(
        &client,
        registry_manager,
        &spec,
        Some(build_id.clone()),
        cancel_token,
        move |evt| {
            let st = app_for_progress.state::<AppState>();
            st.push_live_ui_build_event(&evt);
            let _ = app_for_progress.emit(BUILD_PROGRESS_EVENT, &evt);
        },
    )
    .await;

    state.finish_live_ui_build(&build_id);
    emit_active_builds_changed(
        &app,
        "completed",
        Some(build_id.clone()),
        Some("ui"),
        Some(record.clone()),
    );

    let snapshot = record_completed_build(
        &state.build_history,
        &state.build_logs,
        record.clone(),
        logs,
    )
    .await;

    let data_dir = state.data_dir.clone();
    let _ = tokio::task::spawn_blocking(move || {
        persist_build_history_atomic(&data_dir, &snapshot);
    })
    .await;

    Ok(record)
}

async fn record_completed_build(
    history_lock: &RwLock<Vec<BuildRecord>>,
    logs_lock: &RwLock<HashMap<String, Vec<String>>>,
    record: BuildRecord,
    logs: Vec<String>,
) -> Vec<BuildRecord> {
    let build_id = record.id.clone();
    let (evicted_ids, snapshot): (Vec<String>, Vec<BuildRecord>) = {
        let mut history = history_lock.write().await;
        history.insert(0, record);
        let evicted = if history.len() > MAX_BUILD_HISTORY {
            history.drain(MAX_BUILD_HISTORY..).map(|r| r.id).collect()
        } else {
            Vec::new()
        };
        (evicted, history.clone())
    };
    let mut log_map = logs_lock.write().await;
    for evicted_id in evicted_ids {
        log_map.remove(&evicted_id);
    }
    log_map.insert(build_id, logs);
    snapshot
}

#[tauri::command]
pub async fn list_buildkit_cache(
    state: State<'_, AppState>,
) -> KeelResult<Vec<BuildKitCacheEntry>> {
    let client = state.get_docker_client().await?;
    list_buildkit_cache_entries(&client).await
}

#[tauri::command]
pub async fn prune_buildkit_cache(
    state: State<'_, AppState>,
    all: bool,
) -> KeelResult<BuildCachePruneResult> {
    let client = state.get_docker_client().await?;
    let _task = state.begin_engine_task();
    let result = prune_buildkit_cache_entries(&client, all).await?;

    // Keep status bar Reclaimable & Disk totals synchronized after cache prune
    if result.space_reclaimed_bytes > 0 {
        let reclaimed_mb = result.space_reclaimed_bytes as f64 / (1024.0 * 1024.0);
        let reclaimed_gb = reclaimed_mb / 1024.0;
        let mut telemetry = state.telemetry.write().await;
        telemetry.reclaimable_mb = (telemetry.reclaimable_mb - reclaimed_mb).max(0.0);
        telemetry.disk_used_gb = (telemetry.disk_used_gb - reclaimed_gb).max(0.0);
    }

    Ok(result)
}

#[tauri::command]
pub async fn list_networks(state: State<'_, AppState>) -> KeelResult<Vec<NetworkSummary>> {
    let client = state.get_docker_client().await?;
    list_docker_networks(&client).await
}

#[tauri::command]
pub async fn create_network(
    state: State<'_, AppState>,
    spec: CreateNetworkSpec,
) -> KeelResult<NetworkSummary> {
    validate_create_network_spec(&spec)?;
    let client = state.get_docker_client().await?;
    create_docker_network(&client, &spec).await
}

#[tauri::command]
pub async fn remove_network(state: State<'_, AppState>, network_id: String) -> KeelResult<()> {
    let client = state.get_docker_client().await?;
    remove_docker_network(&client, &network_id).await
}

#[tauri::command]
pub async fn remove_networks_bulk(
    state: State<'_, AppState>,
    network_ids: Vec<String>,
) -> KeelResult<BulkNetworkRemoveResult> {
    let client = state.get_docker_client().await?;
    Ok(remove_docker_networks_bulk(&client, &network_ids).await)
}

#[tauri::command]
pub async fn prune_unused_networks(state: State<'_, AppState>) -> KeelResult<NetworkPruneResult> {
    let client = state.get_docker_client().await?;
    prune_docker_networks(&client).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::BuildStatus;

    #[tokio::test]
    async fn build_logs_evicts_pruned_build_ids_beyond_history_limit() {
        let history = RwLock::new(Vec::new());
        let logs = RwLock::new(HashMap::new());

        for idx in 0..55 {
            let record = BuildRecord {
                id: format!("build-{idx}"),
                tag: "app:latest".to_string(),
                context_path: ".".to_string(),
                dockerfile: "Dockerfile".to_string(),
                status: BuildStatus::Succeeded,
                started_at: idx,
                duration_ms: 10,
                steps: Vec::new(),
                error_message: None,
                source: Some("ui".to_string()),
                cached_steps: None,
                total_steps: None,
            };
            record_completed_build(&history, &logs, record, vec![format!("log-{idx}")]).await;
        }

        let hist_guard = history.read().await;
        let logs_guard = logs.read().await;
        assert_eq!(hist_guard.len(), MAX_BUILD_HISTORY);
        assert_eq!(logs_guard.len(), MAX_BUILD_HISTORY);
        for evicted in 0..5 {
            assert!(!logs_guard.contains_key(&format!("build-{evicted}")));
        }
        for kept in 5..55 {
            assert!(logs_guard.contains_key(&format!("build-{kept}")));
        }
    }

    fn cli(id: &str, started_at: i64) -> BuildRecord {
        BuildRecord {
            id: id.to_string(),
            tag: "web:dev".to_string(),
            context_path: "CLI BuildKit session".to_string(),
            dockerfile: "Dockerfile".to_string(),
            status: BuildStatus::Succeeded,
            started_at,
            duration_ms: 1_000,
            steps: Vec::new(),
            error_message: None,
            source: Some("cli".to_string()),
            cached_steps: None,
            total_steps: None,
        }
    }

    #[test]
    fn recent_cli_cache_wins_over_history_db_and_respects_dismissed() {
        let mut recent = cli("bk-1", 100);
        recent.steps = vec![crate::contracts::BuildStep {
            index: 1,
            command: "RUN echo hi".to_string(),
            cached: false,
            duration_ms: 5,
            status: BuildStatus::Succeeded,
        }];
        let dismissed: HashSet<String> = std::iter::once("bk-gone".to_string()).collect();
        let merged = merge_recent_cli_records(
            vec![recent, cli("bk-gone", 90)],
            vec![cli("bk-1", 100), cli("bk-2", 50)],
            &dismissed,
        );
        let ids: Vec<&str> = merged.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["bk-1", "bk-2"]);
        assert_eq!(
            merged[0].steps.len(),
            1,
            "live cache copy (with steps) is kept"
        );
    }

    #[test]
    fn active_build_poll_skips_when_offline_sleeping_or_waking() {
        assert!(should_skip_active_build_poll(false, false, false));
        assert!(should_skip_active_build_poll(true, true, false));
        assert!(should_skip_active_build_poll(true, false, true));
        assert!(!should_skip_active_build_poll(true, false, false));
    }
}
