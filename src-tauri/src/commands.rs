use crate::config::{self, TauriAutostartBackend};
use crate::contracts::{
    AppConfig, AppInfo, ComposeStackSummary, ContainerDetail, ContainerSummary, DockerDaemonConfig,
    DockerDaemonConfigUpdate, ImageSummary, KeelError, KeelResult, TelemetrySnapshot,
    VolumeSummary,
};
use crate::docker::{
    self, ComposeActionResult, ComposeGroupAction, ComposeUpSpec, ContainerEditSpec,
    CreateContainerSpec, EngineStatus, PruneOptions, PruneSummary, PullImageResult,
    PushImageRequest, PushImageResult, RecreateResult, RegistryAuth, RegistryAuthManager,
    DOCKER_PUSH_PROGRESS_EVENT,
};
use crate::state::{AppState, KEEL_APP_NAME, KEEL_WSL_DISTRO};
use crate::telemetry::{self, TELEMETRY_EVENT_NAME};
use crate::wsl::daemon_config::{self, DaemonApplyMode};
use tauri::{AppHandle, Emitter, Manager, State};

/// Event emitted while pulling an image via `pull_image`.
pub const DOCKER_PULL_PROGRESS_EVENT: &str = "docker:pull-progress";

/// Event emitted whenever Docker Engine connectivity or active endpoint changes.
pub const ENGINE_STATUS_EVENT: &str = "engine:status";

fn validate_non_empty<'a>(field: &str, value: &'a str) -> KeelResult<&'a str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(KeelError::new(
            "INVALID_INPUT",
            format!("{field} cannot be empty"),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(KeelError::new(
            "INVALID_INPUT",
            format!("{field} contains invalid control characters"),
        ));
    }
    Ok(trimmed)
}

// ============================================================================
// App Info, Configuration & Telemetry Commands
// ============================================================================

#[tauri::command]
pub async fn get_app_info(state: State<'_, AppState>) -> KeelResult<AppInfo> {
    Ok(AppInfo {
        name: KEEL_APP_NAME.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        data_dir: state.data_dir.clone(),
        wsl_distro: KEEL_WSL_DISTRO.to_string(),
    })
}

#[tauri::command]
pub async fn get_app_config(state: State<'_, AppState>) -> KeelResult<AppConfig> {
    let config = state.config.read().await.clone();
    Ok(config)
}

#[tauri::command]
pub async fn update_app_config(
    app: AppHandle,
    state: State<'_, AppState>,
    config: AppConfig,
) -> KeelResult<AppConfig> {
    let previous = state.config.read().await.clone();
    let data_dir = state.data_dir.clone();
    let previous_for_task = previous.clone();
    let app_for_task = app.clone();
    let saved = tokio::task::spawn_blocking(move || {
        let autostart = TauriAutostartBackend::new(&app_for_task);
        config::apply_config_update(&data_dir, &previous_for_task, &config, &autostart)
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "CONFIG_TASK_FAILED",
            "Failed to apply application configuration update",
            err.to_string(),
        )
    })??;

    {
        let mut guard = state.config.write().await;
        *guard = saved.clone();
    }
    state.set_minimize_to_tray(saved.minimize_to_tray);
    state.set_tray_close_behavior(saved.tray_close_behavior);
    if saved.engine_mode != previous.engine_mode {
        docker::stop_named_pipe_bridge();
        docker::stop_wsl_docker_bridge();
        state.wsl_supervisor.stop();
        let mut client_guard = state.docker_client.write().await;
        *client_guard = None;
    }

    {
        let mut telemetry = state.telemetry.write().await;
        if telemetry.wsl_used_mb == 0.0 {
            telemetry.wsl_limit_mb = f64::from(saved.wsl_memory_gb.max(1)) * 1024.0;
        }
    }

    Ok(saved)
}

#[tauri::command]
pub async fn get_telemetry_snapshot(state: State<'_, AppState>) -> KeelResult<TelemetrySnapshot> {
    let snapshot = state.telemetry.read().await.clone();
    Ok(snapshot)
}

#[tauri::command]
pub async fn get_engine_status(state: State<'_, AppState>) -> KeelResult<EngineStatus> {
    Ok(state.current_engine_status().await)
}

#[tauri::command]
pub async fn start_engine(app: AppHandle, state: State<'_, AppState>) -> KeelResult<EngineStatus> {
    let result = state.start_and_connect().await;

    if result.is_ok() {
        state.start_docker_event_bridge(app.clone());
    }

    let configured_gb = state.config.read().await.wsl_memory_gb;
    let active_alerts = state.telemetry.read().await.active_alerts;
    let client = state.docker_client.read().await.clone();
    let snapshot = telemetry::sample_once(client.as_ref(), configured_gb, active_alerts).await;
    {
        let mut guard = state.telemetry.write().await;
        *guard = snapshot.clone();
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.emit(TELEMETRY_EVENT_NAME, &snapshot);
    }

    match &result {
        Ok(status) => {
            let _ = app.emit(ENGINE_STATUS_EVENT, status);
        }
        Err(err) => {
            let offline_status = EngineStatus::offline(None, Some(err.to_string()));
            let _ = app.emit(ENGINE_STATUS_EVENT, &offline_status);
        }
    }

    result
}

#[tauri::command]
pub async fn sleep_engine(app: AppHandle, state: State<'_, AppState>) -> KeelResult<EngineStatus> {
    let status = state.sleep_engine().await;
    let _ = app.emit(ENGINE_STATUS_EVENT, &status);

    let configured_gb = state.config.read().await.wsl_memory_gb;
    let active_alerts = state.telemetry.read().await.active_alerts;
    let snapshot = telemetry::sample_once(None, configured_gb, active_alerts).await;
    {
        let mut guard = state.telemetry.write().await;
        *guard = snapshot.clone();
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.emit(TELEMETRY_EVENT_NAME, &snapshot);
    }

    Ok(status)
}

#[tauri::command]
pub async fn stop_engine(app: AppHandle, state: State<'_, AppState>) -> KeelResult<EngineStatus> {
    let status = state.stop_engine().await;
    let _ = app.emit(ENGINE_STATUS_EVENT, &status);

    let configured_gb = state.config.read().await.wsl_memory_gb;
    let active_alerts = state.telemetry.read().await.active_alerts;
    let snapshot = telemetry::sample_once(None, configured_gb, active_alerts).await;
    {
        let mut guard = state.telemetry.write().await;
        *guard = snapshot.clone();
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.emit(TELEMETRY_EVENT_NAME, &snapshot);
    }

    Ok(status)
}

#[tauri::command]
pub async fn reconnect_engine(
    app: AppHandle,
    state: State<'_, AppState>,
) -> KeelResult<TelemetrySnapshot> {
    let status = match state.reconnect_docker_client().await {
        Ok(client) => client.to_engine_status(true, None, None),
        Err(_) => match state.start_and_connect().await {
            Ok(s) => s,
            Err(err) => EngineStatus::offline(None, Some(err.to_string())),
        },
    };

    if status.connected {
        state.start_docker_event_bridge(app.clone());
    }
    let _ = app.emit(ENGINE_STATUS_EVENT, &status);

    let configured_gb = state.config.read().await.wsl_memory_gb;
    let active_alerts = state.telemetry.read().await.active_alerts;
    let client = state.docker_client.read().await.clone();
    let snapshot = telemetry::sample_once(client.as_ref(), configured_gb, active_alerts).await;

    {
        let mut guard = state.telemetry.write().await;
        *guard = snapshot.clone();
    }

    if let Some(window) = app.get_webview_window("main") {
        let _ = window.emit(TELEMETRY_EVENT_NAME, &snapshot);
    }

    Ok(snapshot)
}

// ============================================================================
// Docker Containers & Compose IPC Commands
// ============================================================================

#[tauri::command]
pub async fn list_containers(
    state: State<'_, AppState>,
    all: Option<bool>,
) -> KeelResult<Vec<ContainerSummary>> {
    let client = state.get_docker_client().await?;
    docker::list_containers(&client, all.unwrap_or(true)).await
}

#[tauri::command]
pub async fn inspect_container(
    state: State<'_, AppState>,
    id: String,
) -> KeelResult<ContainerDetail> {
    let valid_id = validate_non_empty("Container ID", &id)?;
    let client = state.get_docker_client().await?;
    docker::inspect_container(&client, valid_id).await
}

#[tauri::command]
pub async fn create_container(
    state: State<'_, AppState>,
    spec: CreateContainerSpec,
) -> KeelResult<String> {
    let _ = validate_non_empty("Image", &spec.image)?;
    if let Some(name) = &spec.name {
        let _ = validate_non_empty("Container name", name)?;
    }
    let client = state.get_docker_client().await?;
    docker::create_container(&client, &spec).await
}

#[tauri::command]
pub async fn start_container(state: State<'_, AppState>, id: String) -> KeelResult<()> {
    let valid_id = validate_non_empty("Container ID", &id)?;
    let client = state.get_docker_client().await?;
    docker::start_container(&client, valid_id).await
}

#[tauri::command]
pub async fn stop_container(
    state: State<'_, AppState>,
    id: String,
    timeout_secs: Option<i64>,
) -> KeelResult<()> {
    let valid_id = validate_non_empty("Container ID", &id)?;
    let client = state.get_docker_client().await?;
    docker::stop_container(&client, valid_id, timeout_secs).await
}

#[tauri::command]
pub async fn restart_container(
    state: State<'_, AppState>,
    id: String,
    timeout_secs: Option<i64>,
) -> KeelResult<()> {
    let valid_id = validate_non_empty("Container ID", &id)?;
    let client = state.get_docker_client().await?;
    docker::restart_container(&client, valid_id, timeout_secs).await
}

#[tauri::command]
pub async fn pause_container(state: State<'_, AppState>, id: String) -> KeelResult<()> {
    let valid_id = validate_non_empty("Container ID", &id)?;
    let client = state.get_docker_client().await?;
    docker::pause_container(&client, valid_id).await
}

#[tauri::command]
pub async fn unpause_container(state: State<'_, AppState>, id: String) -> KeelResult<()> {
    let valid_id = validate_non_empty("Container ID", &id)?;
    let client = state.get_docker_client().await?;
    docker::unpause_container(&client, valid_id).await
}

#[tauri::command]
pub async fn rename_container(
    state: State<'_, AppState>,
    id: String,
    new_name: String,
) -> KeelResult<()> {
    let valid_id = validate_non_empty("Container ID", &id)?;
    let valid_name = validate_non_empty("New container name", &new_name)?;
    let client = state.get_docker_client().await?;
    docker::rename_container(&client, valid_id, valid_name).await
}

#[tauri::command]
pub async fn remove_container(
    state: State<'_, AppState>,
    id: String,
    force: Option<bool>,
    remove_volumes: Option<bool>,
) -> KeelResult<()> {
    let valid_id = validate_non_empty("Container ID", &id)?;
    let client = state.get_docker_client().await?;
    docker::remove_container(
        &client,
        valid_id,
        force.unwrap_or(false),
        remove_volumes.unwrap_or(false),
    )
    .await
}

#[tauri::command]
pub async fn edit_recreate_container(
    state: State<'_, AppState>,
    id: String,
    patch: ContainerEditSpec,
) -> KeelResult<RecreateResult> {
    let valid_id = validate_non_empty("Container ID", &id)?;
    if let Some(name) = &patch.name {
        let _ = validate_non_empty("Container name", name)?;
    }
    if let Some(image) = &patch.image {
        let _ = validate_non_empty("Image", image)?;
    }
    let client = state.get_docker_client().await?;
    let _task = state.begin_engine_task();
    docker::edit_recreate(&client, valid_id, &patch).await
}

#[tauri::command]
pub async fn list_compose_stacks(
    state: State<'_, AppState>,
    all: Option<bool>,
) -> KeelResult<Vec<ComposeStackSummary>> {
    let client = state.get_docker_client().await?;
    docker::list_compose_stacks(&client, all.unwrap_or(true)).await
}

#[tauri::command]
pub async fn compose_up(
    state: State<'_, AppState>,
    spec: ComposeUpSpec,
) -> KeelResult<ComposeActionResult> {
    let _ = validate_non_empty("Compose project", &spec.project)?;
    let client = state.get_docker_client().await?;
    let _task = state.begin_engine_task();
    docker::compose_up(&client, &spec).await
}

#[tauri::command]
pub async fn compose_group_action(
    state: State<'_, AppState>,
    project: String,
    action: ComposeGroupAction,
) -> KeelResult<ComposeActionResult> {
    let valid_project = validate_non_empty("Compose project", &project)?;
    let client = state.get_docker_client().await?;
    docker::compose_group_action(&client, valid_project, action).await
}

#[tauri::command]
pub async fn compose_down(
    state: State<'_, AppState>,
    project: String,
    remove_volumes: Option<bool>,
) -> KeelResult<ComposeActionResult> {
    let valid_project = validate_non_empty("Compose project", &project)?;
    let client = state.get_docker_client().await?;
    docker::compose_down(&client, valid_project, remove_volumes.unwrap_or(false)).await
}

// ============================================================================
// Docker Images, Volumes & Prune IPC Commands
// ============================================================================

#[tauri::command]
pub async fn list_images(state: State<'_, AppState>) -> KeelResult<Vec<ImageSummary>> {
    let client = state.get_docker_client().await?;
    docker::list_images(&client).await
}

#[tauri::command]
pub async fn pull_image(
    app: AppHandle,
    state: State<'_, AppState>,
    image: String,
    tag: Option<String>,
    auth: Option<RegistryAuth>,
) -> KeelResult<PullImageResult> {
    let valid_image = validate_non_empty("Image reference", &image)?;
    if let Some(ref t) = tag {
        if !t.trim().is_empty() {
            let _ = validate_non_empty("Image tag", t)?;
        }
    }

    let client = state.get_docker_client().await?;
    let _task = state.begin_engine_task();
    docker::pull_image(&client, valid_image, tag.as_deref(), auth.as_ref(), |ev| {
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.emit(DOCKER_PULL_PROGRESS_EVENT, &ev);
        }
    })
    .await
}

#[tauri::command]
pub async fn remove_image(
    state: State<'_, AppState>,
    image_id: String,
    force: Option<bool>,
    noprune: Option<bool>,
) -> KeelResult<Vec<String>> {
    let valid_id = validate_non_empty("Image ID", &image_id)?;
    let client = state.get_docker_client().await?;
    docker::remove_image(
        &client,
        valid_id,
        force.unwrap_or(false),
        noprune.unwrap_or(false),
    )
    .await
}

#[tauri::command]
pub async fn remove_image_tags(
    state: State<'_, AppState>,
    tags: Vec<String>,
    noprune: Option<bool>,
) -> KeelResult<Vec<String>> {
    let valid_tags: Vec<String> = tags
        .into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
        .collect();
    if valid_tags.is_empty() {
        return Err(KeelError::new(
            "INVALID_INPUT",
            "At least one repository tag is required",
        ));
    }
    let client = state.get_docker_client().await?;
    docker::remove_image_tags(&client, &valid_tags, noprune.unwrap_or(false)).await
}

#[tauri::command]
pub async fn list_volumes(
    state: State<'_, AppState>,
    with_sizes: Option<bool>,
) -> KeelResult<Vec<VolumeSummary>> {
    let client = state.get_docker_client().await?;
    docker::list_volumes(&client, with_sizes.unwrap_or(false)).await
}

#[tauri::command]
pub async fn remove_volume(
    state: State<'_, AppState>,
    name: String,
    force: Option<bool>,
) -> KeelResult<()> {
    let valid_name = validate_non_empty("Volume name", &name)?;
    let client = state.get_docker_client().await?;
    docker::remove_volume(&client, valid_name, force.unwrap_or(false)).await
}

#[tauri::command]
pub async fn prune_reclaimable(
    state: State<'_, AppState>,
    options: Option<PruneOptions>,
) -> KeelResult<PruneSummary> {
    let client = state.get_docker_client().await?;
    let _task = state.begin_engine_task();
    docker::prune_reclaimable(&client, options.unwrap_or_default()).await
}

#[tauri::command]
pub async fn tag_image(
    state: State<'_, AppState>,
    source_image: String,
    target_repository: String,
    target_tag: String,
) -> KeelResult<String> {
    let client = state.get_docker_client().await?;
    docker::tag_image(&client, &source_image, &target_repository, &target_tag).await
}

#[tauri::command]
pub async fn push_image(
    app: AppHandle,
    state: State<'_, AppState>,
    mut request: PushImageRequest,
) -> KeelResult<PushImageResult> {
    let push_id = request
        .push_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    request.push_id = Some(push_id.clone());

    let data_dir = state.data_dir.clone();
    let repo_for_auth = request.target_repository.clone();
    let profile_for_auth = request.registry_profile_id.clone();
    let auth = tokio::task::spawn_blocking(move || {
        let manager = RegistryAuthManager::new_wincred(&data_dir);
        docker::resolve_push_credentials(&manager, &repo_for_auth, profile_for_auth.as_deref())
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "REGISTRY_TASK_FAILED",
            "Failed to resolve registry credentials",
            err.to_string(),
        )
    })??;

    let client = state.get_docker_client().await?;
    let _task = state.begin_engine_task();
    let cancel_token = state.push_cancellations.register(&push_id);
    let result = docker::push_image(&client, &request, auth.as_ref(), cancel_token, |ev| {
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.emit(DOCKER_PUSH_PROGRESS_EVENT, &ev);
        }
    })
    .await;
    state.push_cancellations.unregister(&push_id);
    result
}

#[tauri::command]
pub async fn cancel_image_push(state: State<'_, AppState>, push_id: String) -> KeelResult<bool> {
    let valid_id = validate_non_empty("Push ID", &push_id)?;
    Ok(state.push_cancellations.cancel(valid_id))
}

// ============================================================================
// Docker Daemon & Local Registry Config IPC Commands (keel-wsl)
// ============================================================================

#[tauri::command]
pub async fn get_docker_daemon_config() -> KeelResult<DockerDaemonConfig> {
    daemon_config::read_daemon_config().await
}

#[tauri::command]
pub async fn update_docker_daemon_config(
    app: AppHandle,
    state: State<'_, AppState>,
    update: DockerDaemonConfigUpdate,
) -> KeelResult<DockerDaemonConfig> {
    let apply_mode = DaemonApplyMode::from_restart_flag(update.restart_daemon);
    let gc_update = daemon_config::BuildKitGcUpdate {
        enabled: update.buildkit_gc_enabled,
        keep_storage_gb: update.buildkit_gc_keep_storage_gb,
    };
    let mut running_before = Vec::new();
    if apply_mode == DaemonApplyMode::SaveAndRestart {
        running_before = crate::wsl::running_container_ids(&state).await;
        // An intentional restart must not look like an engine crash to the offline watcher.
        state.stop_docker_event_bridge();
    }
    let result = daemon_config::update_daemon_config(
        &update.insecure_registries,
        &update.registry_mirrors,
        gc_update,
        apply_mode,
    )
    .await;
    if apply_mode == DaemonApplyMode::SaveAndRestart {
        let _ = state.reconnect_docker_client().await;
        crate::wsl::start_containers_again(&state, &running_before).await;
        state.start_docker_event_bridge(app);
    }
    result
}

#[tauri::command]
pub async fn upload_registry_ca_cert(
    host: String,
    pem_content: String,
) -> KeelResult<DockerDaemonConfig> {
    daemon_config::upload_custom_ca_cert(&host, &pem_content).await
}

#[tauri::command]
pub async fn delete_registry_ca_cert(host: String) -> KeelResult<DockerDaemonConfig> {
    daemon_config::delete_custom_ca_cert(&host).await
}
