use super::builds::{list_buildkit_cache_entries, prune_buildkit_cache_entries, run_image_build};
use super::history_db::{
    fetch_buildkit_cli_history, merge_build_history, persist_build_history_atomic,
};
use super::networks::{
    create_docker_network, list_docker_networks, prune_docker_networks, remove_docker_network,
    remove_docker_networks_bulk, validate_create_network_spec,
};
use super::status_blob::{
    fetch_cli_build_details, load_dismissed_cli_builds, record_dismissed_cli_builds,
};
use super::{
    BuildCachePruneResult, BuildDetailsResponse, BuildImageSpec, BulkNetworkRemoveResult,
    CreateNetworkSpec, NetworkPruneResult, BUILD_PROGRESS_EVENT,
};
use crate::contracts::{BuildKitCacheEntry, BuildRecord, KeelResult, NetworkSummary};
use crate::docker::registry_auth::RegistryAuthManager;
use crate::state::AppState;
use std::collections::{HashMap, HashSet};
use tauri::{AppHandle, Emitter, State};
use tokio::sync::RwLock;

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
    let cli_records: Vec<BuildRecord> = cli_raw
        .into_iter()
        .filter(|r| !dismissed.contains(&r.id))
        .collect();
    Ok(merge_build_history(&ui_records, &cli_records, MAX_BUILD_HISTORY))
}

#[tauri::command]
pub async fn get_build_logs(
    state: State<'_, AppState>,
    build_id: String,
) -> KeelResult<Vec<String>> {
    let logs = state.build_logs.read().await;
    Ok(logs.get(&build_id).cloned().unwrap_or_default())
}

#[tauri::command]
pub async fn get_build_details(
    state: State<'_, AppState>,
    build_id: String,
) -> KeelResult<BuildDetailsResponse> {
    let ui_steps = {
        let history = state.build_history.read().await;
        history
            .iter()
            .find(|r| r.id == build_id)
            .map(|r| r.steps.clone())
            .unwrap_or_default()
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

#[tauri::command]
pub async fn delete_builds(
    state: State<'_, AppState>,
    build_ids: Vec<String>,
) -> KeelResult<u32> {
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

    let (record, logs) = run_image_build(&client, registry_manager, &spec, |evt| {
        let _ = app.emit(BUILD_PROGRESS_EVENT, &evt);
    })
    .await;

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
}
