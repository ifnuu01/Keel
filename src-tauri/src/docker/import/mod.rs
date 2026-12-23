pub mod types;

use crate::contracts::{KeelError, KeelResult};
use crate::docker::client::{
    map_bollard_error, BackoffPolicy, DockerClient, DEFAULT_KEEL_PIPE, DOCKER_DESKTOP_LINUX_PIPE,
    DOCKER_ENGINE_ALIAS_PIPE,
};
use crate::state::AppState;
use crate::wsl::hardware::find_available_disk_bytes;
use bollard::container::{
    Config, CreateContainerOptions, DownloadFromContainerOptions, ListContainersOptions,
    RemoveContainerOptions, UploadToContainerOptions,
};
use bollard::errors::Error as BollardError;
use bollard::image::{CreateImageOptions, ImportImageOptions, ListImagesOptions};
use bollard::models::{HostConfig, MountPointTypeEnum};
use bollard::volume::{CreateVolumeOptions, ListVolumesOptions, RemoveVolumeOptions};
use futures_util::{stream, Stream, StreamExt as _};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

pub use types::{
    build_keel_image_lookup, check_disk_space_guard, parse_import_cli_args,
    platform_warning_for_arch, select_primary_image_ref, validate_source_vs_keel_endpoint,
    DockerDesktopImageItem, DockerDesktopImportInventory, DockerDesktopImportItemResult,
    DockerDesktopImportProgressEvent, DockerDesktopImportRequest, DockerDesktopImportSummary,
    DockerDesktopVolumeItem, ImportCancellationRegistry, ImportCliOptions,
    DOCKER_IMPORT_PROGRESS_EVENT,
};

const HELPER_VOLUME_MOUNT_PATH: &str = "/keel_import_vol";
const PROGRESS_EMIT_INTERVAL_MS: u64 = 200;
const STREAM_CHANNEL_CAPACITY: usize = 16;

/// Connects directly to Docker Desktop's engine pipe while guarding against self-import into Keel.
pub async fn connect_docker_desktop_client(
    keel_endpoint: Option<&str>,
) -> KeelResult<DockerClient> {
    let candidates = [DOCKER_DESKTOP_LINUX_PIPE, DOCKER_ENGINE_ALIAS_PIPE];
    let mut last_err: Option<KeelError> = None;

    for endpoint in candidates {
        if validate_source_vs_keel_endpoint(endpoint, keel_endpoint, None).is_err() {
            continue;
        }
        let client = match DockerClient::connect_endpoint_and_ping(
            endpoint,
            BackoffPolicy::new(1, 100, 200),
        )
        .await
        {
            Ok(c) => c,
            Err(err) => {
                last_err = Some(err);
                continue;
            }
        };

        let server_name = client
            .docker()
            .info()
            .await
            .ok()
            .and_then(|info| info.name.or(info.operating_system));

        if let Err(err) =
            validate_source_vs_keel_endpoint(endpoint, keel_endpoint, server_name.as_deref())
        {
            last_err = Some(err);
            continue;
        }

        return Ok(client);
    }

    Err(last_err.unwrap_or_else(|| {
        KeelError::new(
            "DOCKER_DESKTOP_UNAVAILABLE",
            "Docker Desktop Engine Named Pipe was not reachable (start Docker Desktop or check pipe access)",
        )
    }))
}

/// Inspect Docker Desktop images & volumes alongside Keel overlap and target free disk space.
#[tauri::command]
pub async fn inspect_docker_desktop_import(
    state: State<'_, AppState>,
) -> KeelResult<DockerDesktopImportInventory> {
    let keel_client = state.get_docker_client().await.ok();
    Ok(collect_docker_desktop_inventory(&state.data_dir, keel_client.as_ref()).await)
}

/// Collect full Docker Desktop inventory, Keel overlap badges, container mount warnings, and disk space.
pub async fn collect_docker_desktop_inventory(
    data_dir: &str,
    keel_client: Option<&DockerClient>,
) -> DockerDesktopImportInventory {
    let keel_free_bytes = find_available_disk_bytes(Path::new(data_dir));
    let (keel_online, keel_endpoint, keel_image_refs, keel_volumes) =
        collect_keel_existing_assets(keel_client).await;

    let source_client = match connect_docker_desktop_client(keel_endpoint.as_deref()).await {
        Ok(c) => c,
        Err(err) => {
            return DockerDesktopImportInventory {
                source_available: false,
                source_endpoint: None,
                source_error: Some(err.message),
                keel_online,
                keel_free_bytes,
                images: Vec::new(),
                volumes: Vec::new(),
            };
        }
    };

    let source_endpoint = Some(source_client.active_endpoint());
    let images = collect_source_images(&source_client, &keel_image_refs).await;
    let volumes = collect_source_volumes(&source_client, &keel_volumes).await;

    DockerDesktopImportInventory {
        source_available: true,
        source_endpoint,
        source_error: None,
        keel_online,
        keel_free_bytes,
        images,
        volumes,
    }
}

async fn collect_keel_existing_assets(
    keel_client: Option<&DockerClient>,
) -> (bool, Option<String>, HashSet<String>, HashSet<String>) {
    let Some(keel) = keel_client else {
        return (false, None, HashSet::new(), HashSet::new());
    };
    let endpoint = Some(keel.active_endpoint());
    let mut ids = Vec::new();
    let mut tags = Vec::new();

    if let Ok(imgs) = keel
        .docker()
        .list_images(Some(ListImagesOptions::<String>::default()))
        .await
    {
        for img in imgs {
            ids.push(img.id);
            tags.extend(img.repo_tags);
        }
    }

    let mut vols = HashSet::new();
    if let Ok(resp) = keel
        .docker()
        .list_volumes(Some(ListVolumesOptions::<String>::default()))
        .await
    {
        if let Some(list) = resp.volumes {
            for vol in list {
                vols.insert(vol.name);
            }
        }
    }

    (true, endpoint, build_keel_image_lookup(&ids, &tags), vols)
}

async fn collect_source_images(
    source: &DockerClient,
    keel_refs: &HashSet<String>,
) -> Vec<DockerDesktopImageItem> {
    let Ok(raw_images) = source
        .docker()
        .list_images(Some(ListImagesOptions::<String>::default()))
        .await
    else {
        return Vec::new();
    };

    let mut items = Vec::with_capacity(raw_images.len());
    for img in raw_images {
        let (repo_tags, primary_ref) = select_primary_image_ref(&img.id, &img.repo_tags);
        let size_bytes = u64::try_from(img.size.max(0)).unwrap_or(0);
        let inspect = source.docker().inspect_image(&img.id).await.ok();
        let architecture = inspect.as_ref().and_then(|i| i.architecture.clone());
        let os = inspect.as_ref().and_then(|i| i.os.clone());
        let platform_warning = platform_warning_for_arch(os.as_deref(), architecture.as_deref());
        let exists_in_keel =
            keel_refs.contains(&img.id) || repo_tags.iter().any(|tag| keel_refs.contains(tag));

        items.push(DockerDesktopImageItem {
            id: img.id,
            repo_tags,
            primary_ref,
            size_bytes,
            architecture,
            os,
            platform_warning,
            exists_in_keel,
        });
    }

    items.sort_by_key(|item| std::cmp::Reverse(item.size_bytes));
    items
}

async fn collect_source_volumes(
    source: &DockerClient,
    keel_volumes: &HashSet<String>,
) -> Vec<DockerDesktopVolumeItem> {
    let mut size_map: HashMap<String, u64> = HashMap::new();
    if let Ok(df) = source.docker().df().await {
        if let Some(vols) = df.volumes {
            for v in vols {
                if let Some(size) = v.usage_data.and_then(|u| u64::try_from(u.size).ok()) {
                    size_map.insert(v.name, size);
                }
            }
        }
    }

    let mut running_usage: HashMap<String, Vec<String>> = HashMap::new();
    if let Ok(containers) = source
        .docker()
        .list_containers(Some(ListContainersOptions::<String> {
            all: false,
            ..Default::default()
        }))
        .await
    {
        for container in containers {
            let cname = container
                .names
                .as_ref()
                .and_then(|n| n.first())
                .map(|n| n.trim_start_matches('/').to_string())
                .or(container.id)
                .unwrap_or_else(|| String::from("container"));
            if let Some(mounts) = container.mounts {
                for m in mounts {
                    if m.typ == Some(MountPointTypeEnum::VOLUME) {
                        if let Some(vol_name) = m.name {
                            running_usage
                                .entry(vol_name)
                                .or_default()
                                .push(cname.clone());
                        }
                    }
                }
            }
        }
    }

    let Ok(vol_resp) = source
        .docker()
        .list_volumes(Some(ListVolumesOptions::<String>::default()))
        .await
    else {
        return Vec::new();
    };

    let mut items = Vec::new();
    if let Some(list) = vol_resp.volumes {
        for vol in list {
            let size_bytes = size_map
                .get(&vol.name)
                .copied()
                .or_else(|| vol.usage_data.and_then(|u| u64::try_from(u.size).ok()));
            let in_use = running_usage.remove(&vol.name).unwrap_or_default();
            let exists_in_keel = keel_volumes.contains(&vol.name);
            items.push(DockerDesktopVolumeItem {
                name: vol.name,
                driver: vol.driver,
                mountpoint: vol.mountpoint,
                size_bytes,
                in_use_by_containers: in_use,
                exists_in_keel,
            });
        }
    }

    items.sort_by(|a, b| a.name.cmp(&b.name));
    items
}

/// Start streaming selected images and volumes from Docker Desktop into Keel.
#[tauri::command]
pub async fn start_docker_desktop_import(
    app: AppHandle,
    state: State<'_, AppState>,
    request: DockerDesktopImportRequest,
) -> KeelResult<DockerDesktopImportSummary> {
    let keel = state.get_docker_client().await?;
    let import_id = if request.import_id.trim().is_empty() {
        format!("import-{}", Uuid::new_v4())
    } else {
        request.import_id.clone()
    };
    let normalized_req = DockerDesktopImportRequest {
        import_id: import_id.clone(),
        ..request
    };

    let _task = state.begin_engine_task();
    let token = state.import_cancellations.register(&import_id);
    let result =
        execute_docker_desktop_import(&state.data_dir, &keel, &normalized_req, token, |progress| {
            let _ = app.emit(DOCKER_IMPORT_PROGRESS_EVENT, progress);
        })
        .await;
    state.import_cancellations.remove(&import_id);
    result
}

/// Cancel an active Docker Desktop import session by `import_id`.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn cancel_docker_desktop_import(state: State<'_, AppState>, import_id: &str) -> bool {
    state.import_cancellations.cancel(import_id.trim())
}

/// Execute streaming Docker Desktop -> Keel import without intermediate archive files on disk.
pub async fn execute_docker_desktop_import<F>(
    data_dir: &str,
    keel: &DockerClient,
    request: &DockerDesktopImportRequest,
    cancel: CancellationToken,
    mut on_progress: F,
) -> KeelResult<DockerDesktopImportSummary>
where
    F: FnMut(DockerDesktopImportProgressEvent),
{
    if request.images.is_empty() && request.volumes.is_empty() {
        return Err(KeelError::new(
            "IMPORT_EMPTY_SELECTION",
            "Select at least one Docker Desktop image or volume to import",
        ));
    }

    let source = connect_docker_desktop_client(Some(keel.active_pipe())).await?;
    let total_items = request.images.len() + request.volumes.len();

    emit_progress(
        &mut on_progress,
        &request.import_id,
        "preflight",
        None,
        None,
        0,
        total_items,
        0,
        "Checking Docker Desktop sizes and target drive space...",
        false,
        false,
    );

    let inventory = collect_docker_desktop_inventory(data_dir, Some(keel)).await;
    let estimated_bytes = estimate_selected_bytes(&inventory, &request.images, &request.volumes);
    check_disk_space_guard(
        estimated_bytes,
        inventory.keel_free_bytes,
        request.ignore_disk_warning,
    )?;

    let mut summary = DockerDesktopImportSummary {
        import_id: request.import_id.clone(),
        images_imported: 0,
        volumes_imported: 0,
        skipped: 0,
        failed: 0,
        cancelled: false,
        total_bytes_transferred: 0,
        items: Vec::with_capacity(total_items),
    };

    let mut item_index = 0usize;

    for image_ref in &request.images {
        item_index += 1;
        if cancel.is_cancelled() {
            summary.cancelled = true;
            summary.items.push(DockerDesktopImportItemResult {
                kind: String::from("image"),
                name: image_ref.clone(),
                status: String::from("cancelled"),
                bytes_transferred: 0,
                warning: None,
                error: Some(String::from("Import cancelled")),
            });
            break;
        }

        let arch_warning = inventory
            .images
            .iter()
            .find(|i| {
                i.primary_ref == *image_ref || i.id == *image_ref || i.repo_tags.contains(image_ref)
            })
            .and_then(|i| i.platform_warning.clone());

        match stream_single_image(&source, keel, image_ref, &cancel, |bytes| {
            emit_progress(
                &mut on_progress,
                &request.import_id,
                "image",
                Some("image"),
                Some(image_ref),
                item_index,
                total_items,
                bytes,
                &format!("Streaming image {image_ref} ({item_index}/{total_items})..."),
                false,
                false,
            );
        })
        .await
        {
            Ok(bytes) => {
                summary.images_imported += 1;
                summary.total_bytes_transferred += bytes;
                summary.items.push(DockerDesktopImportItemResult {
                    kind: String::from("image"),
                    name: image_ref.clone(),
                    status: String::from("imported"),
                    bytes_transferred: bytes,
                    warning: arch_warning,
                    error: None,
                });
            }
            Err(err) if cancel.is_cancelled() || err.code == "IMPORT_CANCELLED" => {
                summary.cancelled = true;
                summary.items.push(DockerDesktopImportItemResult {
                    kind: String::from("image"),
                    name: image_ref.clone(),
                    status: String::from("cancelled"),
                    bytes_transferred: 0,
                    warning: arch_warning,
                    error: Some(err.message),
                });
                break;
            }
            Err(err) => {
                warn!("Image import failed for {image_ref}: {}", err.message);
                summary.failed += 1;
                summary.items.push(DockerDesktopImportItemResult {
                    kind: String::from("image"),
                    name: image_ref.clone(),
                    status: String::from("failed"),
                    bytes_transferred: 0,
                    warning: arch_warning,
                    error: Some(err.message),
                });
            }
        }
    }

    if !summary.cancelled && !request.volumes.is_empty() {
        let src_helper_image = ensure_helper_image(&source).await?;
        let dst_helper_image = ensure_helper_image(keel).await?;
        let existing_keel_volumes: HashSet<String> = inventory
            .volumes
            .iter()
            .filter(|v| v.exists_in_keel)
            .map(|v| v.name.clone())
            .collect();

        for volume_name in &request.volumes {
            item_index += 1;
            if cancel.is_cancelled() {
                summary.cancelled = true;
                summary.items.push(DockerDesktopImportItemResult {
                    kind: String::from("volume"),
                    name: volume_name.clone(),
                    status: String::from("cancelled"),
                    bytes_transferred: 0,
                    warning: None,
                    error: Some(String::from("Import cancelled")),
                });
                break;
            }

            let in_use_warn = inventory
                .volumes
                .iter()
                .find(|v| v.name == *volume_name)
                .filter(|v| !v.in_use_by_containers.is_empty())
                .map(|v| {
                    format!(
                        "Source volume was mounted by running container(s): {}",
                        v.in_use_by_containers.join(", ")
                    )
                });

            if existing_keel_volumes.contains(volume_name) && !request.overwrite_existing_volumes {
                summary.skipped += 1;
                summary.items.push(DockerDesktopImportItemResult {
                    kind: String::from("volume"),
                    name: volume_name.clone(),
                    status: String::from("skipped"),
                    bytes_transferred: 0,
                    warning: Some(String::from(
                        "Volume already exists in Keel; enable overwrite to replace it",
                    )),
                    error: None,
                });
                continue;
            }

            match stream_single_volume(
                &source,
                keel,
                volume_name,
                &src_helper_image,
                &dst_helper_image,
                request.overwrite_existing_volumes && existing_keel_volumes.contains(volume_name),
                &cancel,
                |bytes| {
                    emit_progress(
                        &mut on_progress,
                        &request.import_id,
                        "volume",
                        Some("volume"),
                        Some(volume_name),
                        item_index,
                        total_items,
                        bytes,
                        &format!("Streaming volume {volume_name} ({item_index}/{total_items})..."),
                        false,
                        false,
                    );
                },
            )
            .await
            {
                Ok(bytes) => {
                    summary.volumes_imported += 1;
                    summary.total_bytes_transferred += bytes;
                    summary.items.push(DockerDesktopImportItemResult {
                        kind: String::from("volume"),
                        name: volume_name.clone(),
                        status: String::from("imported"),
                        bytes_transferred: bytes,
                        warning: in_use_warn,
                        error: None,
                    });
                }
                Err(err) if cancel.is_cancelled() || err.code == "IMPORT_CANCELLED" => {
                    summary.cancelled = true;
                    summary.items.push(DockerDesktopImportItemResult {
                        kind: String::from("volume"),
                        name: volume_name.clone(),
                        status: String::from("cancelled"),
                        bytes_transferred: 0,
                        warning: in_use_warn,
                        error: Some(err.message),
                    });
                    break;
                }
                Err(err) => {
                    warn!("Volume import failed for {volume_name}: {}", err.message);
                    summary.failed += 1;
                    summary.items.push(DockerDesktopImportItemResult {
                        kind: String::from("volume"),
                        name: volume_name.clone(),
                        status: String::from("failed"),
                        bytes_transferred: 0,
                        warning: in_use_warn,
                        error: Some(err.message),
                    });
                }
            }
        }
    }

    emit_progress(
        &mut on_progress,
        &request.import_id,
        if summary.cancelled {
            "cancelled"
        } else {
            "complete"
        },
        None,
        None,
        total_items,
        total_items,
        summary.total_bytes_transferred,
        if summary.cancelled {
            "Docker Desktop import cancelled"
        } else {
            "Docker Desktop import finished"
        },
        true,
        summary.cancelled,
    );

    info!(
        "Docker Desktop import {} complete: {} images, {} volumes, {} failed, {} skipped",
        summary.import_id,
        summary.images_imported,
        summary.volumes_imported,
        summary.failed,
        summary.skipped
    );

    Ok(summary)
}

async fn stream_single_image<F>(
    source: &DockerClient,
    keel: &DockerClient,
    image_ref: &str,
    cancel: &CancellationToken,
    mut on_bytes: F,
) -> KeelResult<u64>
where
    F: FnMut(u64),
{
    let transferred = Arc::new(AtomicU64::new(0));
    let stream_err: Arc<StdMutex<Option<KeelError>>> = Arc::new(StdMutex::new(None));
    let export_stream = source.docker().export_image(image_ref);

    let forwarded = forward_byte_stream(
        export_stream,
        cancel.clone(),
        Arc::clone(&transferred),
        Arc::clone(&stream_err),
        format!("export Docker Desktop image '{image_ref}'"),
    );

    let mut import_stream =
        keel.docker()
            .import_image_stream(ImportImageOptions { quiet: false }, forwarded, None);

    let mut last_tick = Instant::now();
    while let Some(step) = import_stream.next().await {
        if cancel.is_cancelled() {
            return Err(KeelError::new(
                "IMPORT_CANCELLED",
                "Import cancelled by user",
            ));
        }
        if let Err(err) = step {
            return Err(map_bollard_error(
                &format!("import image '{image_ref}' into Keel"),
                err,
            ));
        }
        if last_tick.elapsed() >= Duration::from_millis(PROGRESS_EMIT_INTERVAL_MS) {
            on_bytes(transferred.load(Ordering::Relaxed));
            last_tick = Instant::now();
        }
    }

    if let Ok(mut guard) = stream_err.lock() {
        if let Some(err) = guard.take() {
            return Err(err);
        }
    }

    let final_bytes = transferred.load(Ordering::Relaxed);
    on_bytes(final_bytes);
    Ok(final_bytes)
}

#[allow(clippy::too_many_arguments)]
async fn stream_single_volume<F>(
    source: &DockerClient,
    keel: &DockerClient,
    volume_name: &str,
    src_helper_image: &str,
    dst_helper_image: &str,
    recreate_existing: bool,
    cancel: &CancellationToken,
    mut on_bytes: F,
) -> KeelResult<u64>
where
    F: FnMut(u64),
{
    if recreate_existing {
        let _ = keel
            .docker()
            .remove_volume(volume_name, Some(RemoveVolumeOptions { force: false }))
            .await;
    }

    keel.docker()
        .create_volume(CreateVolumeOptions {
            name: volume_name.to_string(),
            driver: String::from("local"),
            driver_opts: HashMap::new(),
            labels: HashMap::new(),
        })
        .await
        .map_err(|err| map_bollard_error(&format!("create volume '{volume_name}' in Keel"), err))?;

    let suffix = Uuid::new_v4().simple().to_string();
    let src_cname = format!("keel-import-src-{suffix}");
    let dst_cname = format!("keel-import-dst-{suffix}");

    let src_cfg = Config {
        image: Some(src_helper_image.to_string()),
        cmd: Some(vec![String::from("true")]),
        host_config: Some(HostConfig {
            binds: Some(vec![format!("{volume_name}:{HELPER_VOLUME_MOUNT_PATH}:ro")]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let dst_cfg = Config {
        image: Some(dst_helper_image.to_string()),
        cmd: Some(vec![String::from("true")]),
        host_config: Some(HostConfig {
            binds: Some(vec![format!("{volume_name}:{HELPER_VOLUME_MOUNT_PATH}:rw")]),
            ..Default::default()
        }),
        ..Default::default()
    };

    source
        .docker()
        .create_container(
            Some(CreateContainerOptions {
                name: src_cname.as_str(),
                platform: None,
            }),
            src_cfg,
        )
        .await
        .map_err(|err| {
            map_bollard_error(
                &format!("create source helper container for volume '{volume_name}'"),
                err,
            )
        })?;

    if let Err(err) = keel
        .docker()
        .create_container(
            Some(CreateContainerOptions {
                name: dst_cname.as_str(),
                platform: None,
            }),
            dst_cfg,
        )
        .await
    {
        cleanup_helper_container(source, &src_cname).await;
        return Err(map_bollard_error(
            &format!("create destination helper container for volume '{volume_name}'"),
            err,
        ));
    }

    let transfer_res = perform_volume_pipe_transfer(
        source,
        keel,
        &src_cname,
        &dst_cname,
        volume_name,
        cancel,
        &mut on_bytes,
    )
    .await;

    cleanup_helper_container(source, &src_cname).await;
    cleanup_helper_container(keel, &dst_cname).await;
    transfer_res
}

async fn perform_volume_pipe_transfer<F>(
    source: &DockerClient,
    keel: &DockerClient,
    src_cname: &str,
    dst_cname: &str,
    volume_name: &str,
    cancel: &CancellationToken,
    on_bytes: &mut F,
) -> KeelResult<u64>
where
    F: FnMut(u64),
{
    let transferred = Arc::new(AtomicU64::new(0));
    let stream_err: Arc<StdMutex<Option<KeelError>>> = Arc::new(StdMutex::new(None));
    let download_stream = source.docker().download_from_container(
        src_cname,
        Some(DownloadFromContainerOptions {
            path: HELPER_VOLUME_MOUNT_PATH,
        }),
    );

    let forwarded = forward_byte_stream(
        download_stream,
        cancel.clone(),
        Arc::clone(&transferred),
        Arc::clone(&stream_err),
        format!("archive Docker Desktop volume '{volume_name}'"),
    );

    let upload_fut = keel.docker().upload_to_container_streaming(
        dst_cname,
        Some(UploadToContainerOptions {
            path: "/",
            no_overwrite_dir_non_dir: "false",
        }),
        forwarded,
    );

    tokio::pin!(upload_fut);
    let mut ticker = tokio::time::interval(Duration::from_millis(PROGRESS_EMIT_INTERVAL_MS));

    let upload_res = loop {
        tokio::select! {
            res = &mut upload_fut => break res,
            _ = ticker.tick() => {
                on_bytes(transferred.load(Ordering::Relaxed));
            }
            () = cancel.cancelled() => {
                return Err(KeelError::new("IMPORT_CANCELLED", "Import cancelled by user"));
            }
        }
    };

    if let Err(err) = upload_res {
        return Err(map_bollard_error(
            &format!("upload volume archive '{volume_name}' into Keel"),
            err,
        ));
    }

    if let Ok(mut guard) = stream_err.lock() {
        if let Some(err) = guard.take() {
            return Err(err);
        }
    }

    let final_bytes = transferred.load(Ordering::Relaxed);
    on_bytes(final_bytes);
    Ok(final_bytes)
}

async fn cleanup_helper_container(client: &DockerClient, name: &str) {
    let _ = client
        .docker()
        .remove_container(
            name,
            Some(RemoveContainerOptions {
                force: true,
                v: false,
                ..Default::default()
            }),
        )
        .await;
}

/// Ensure a minimal helper image exists on `client` for stopped-container volume archive access.
async fn ensure_helper_image(client: &DockerClient) -> KeelResult<String> {
    if let Ok(images) = client
        .docker()
        .list_images(Some(ListImagesOptions::<String>::default()))
        .await
    {
        for candidate in ["alpine:latest", "alpine", "busybox:latest", "busybox"] {
            if images.iter().any(|img| {
                img.repo_tags
                    .iter()
                    .any(|t| t == candidate || t.starts_with(candidate))
            }) {
                return Ok(candidate.to_string());
            }
        }
        // Any locally tagged image works because the helper container is never started.
        for img in &images {
            if let Some(tag) = img
                .repo_tags
                .iter()
                .find(|t| !t.trim().is_empty() && *t != "<none>:<none>")
            {
                return Ok(tag.clone());
            }
        }
    }

    let mut pull = client.docker().create_image(
        Some(CreateImageOptions {
            from_image: "alpine:latest",
            ..Default::default()
        }),
        None,
        None,
    );
    while let Some(step) = pull.next().await {
        step.map_err(|err| {
            map_bollard_error("pull helper image alpine:latest for volume import", err)
        })?;
    }
    Ok(String::from("alpine:latest"))
}

/// Stream chunks from `src` through a bounded async channel while counting bytes & handling cancel.
fn forward_byte_stream<S, B>(
    mut src: S,
    cancel: CancellationToken,
    transferred: Arc<AtomicU64>,
    stream_err: Arc<StdMutex<Option<KeelError>>>,
    operation: String,
) -> impl Stream<Item = B> + Send + 'static
where
    S: Stream<Item = Result<B, BollardError>> + Send + Unpin + 'static,
    B: AsRef<[u8]> + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<B>(STREAM_CHANNEL_CAPACITY);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = cancel.cancelled() => {
                    if let Ok(mut guard) = stream_err.lock() {
                        *guard = Some(KeelError::new("IMPORT_CANCELLED", "Import cancelled by user"));
                    }
                    break;
                }
                next_item = src.next() => {
                    match next_item {
                        Some(Ok(chunk)) => {
                            let len = u64::try_from(chunk.as_ref().len()).unwrap_or(0);
                            transferred.fetch_add(len, Ordering::Relaxed);
                            if tx.send(chunk).await.is_err() {
                                break;
                            }
                        }
                        Some(Err(err)) => {
                            if let Ok(mut guard) = stream_err.lock() {
                                *guard = Some(map_bollard_error(&operation, err));
                            }
                            break;
                        }
                        None => break,
                    }
                }
            }
        }
    });

    stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|chunk| (chunk, rx))
    })
}

fn estimate_selected_bytes(
    inventory: &DockerDesktopImportInventory,
    selected_images: &[String],
    selected_volumes: &[String],
) -> u64 {
    let mut total = 0u64;
    for img_ref in selected_images {
        if let Some(found) = inventory.images.iter().find(|i| {
            i.primary_ref == *img_ref || i.id == *img_ref || i.repo_tags.contains(img_ref)
        }) {
            total = total.saturating_add(found.size_bytes);
        }
    }
    for vol_name in selected_volumes {
        if let Some(found) = inventory.volumes.iter().find(|v| v.name == *vol_name) {
            if let Some(sz) = found.size_bytes {
                total = total.saturating_add(sz);
            }
        }
    }
    total
}

#[allow(clippy::too_many_arguments)]
fn emit_progress<F>(
    on_progress: &mut F,
    import_id: &str,
    phase: &str,
    item_kind: Option<&str>,
    item_name: Option<&str>,
    index: usize,
    total: usize,
    bytes_transferred: u64,
    message: &str,
    done: bool,
    cancelled: bool,
) where
    F: FnMut(DockerDesktopImportProgressEvent),
{
    on_progress(DockerDesktopImportProgressEvent {
        import_id: import_id.to_string(),
        phase: phase.to_string(),
        item_kind: item_kind.map(str::to_string),
        item_name: item_name.map(str::to_string),
        index,
        total,
        bytes_transferred,
        message: message.to_string(),
        done,
        cancelled,
    });
}

/// Dispatch `keel import docker-desktop ...` CLI invocation; returns `None` when not an `import` command.
pub fn maybe_handle_import_cli_args(args: &[String]) -> Option<i32> {
    let parsed = parse_import_cli_args(args)?;
    let opts = match parsed {
        Ok(o) => o,
        Err(usage_err) => {
            let mut err = std::io::stderr().lock();
            let _ = writeln!(err, "{usage_err}");
            return Some(2);
        }
    };

    Some(run_cli_import(opts))
}

fn run_cli_import(opts: ImportCliOptions) -> i32 {
    let Ok(rt) = tokio::runtime::Runtime::new() else {
        let mut err = std::io::stderr().lock();
        let _ = writeln!(err, "Failed to initialize Tokio runtime for keel import");
        return 1;
    };

    rt.block_on(async move {
        let data_dir = AppState::resolve_default_data_dir();
        let keel = match DockerClient::connect_endpoint_and_ping(
            DEFAULT_KEEL_PIPE,
            BackoffPolicy::new(2, 150, 300),
        )
        .await
        {
            Ok(client) => client,
            Err(err) => {
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(
                    stderr,
                    "Keel engine pipe ({DEFAULT_KEEL_PIPE}) is offline: {}. Start Keel first.",
                    err.message
                );
                return 1;
            }
        };

        let inventory = collect_docker_desktop_inventory(&data_dir, Some(&keel)).await;
        if !inventory.source_available {
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(
                stderr,
                "Docker Desktop unavailable: {}",
                inventory.source_error.unwrap_or_default()
            );
            return 1;
        }

        let (images, volumes) = if opts.import_all {
            (
                inventory
                    .images
                    .iter()
                    .map(|i| i.primary_ref.clone())
                    .collect(),
                inventory.volumes.iter().map(|v| v.name.clone()).collect(),
            )
        } else {
            (opts.images.clone(), opts.volumes.clone())
        };

        if images.is_empty() && volumes.is_empty() {
            let mut out = std::io::stdout().lock();
            if opts.json {
                if let Ok(json) = serde_json::to_string_pretty(&inventory) {
                    let _ = writeln!(out, "{json}");
                }
            } else {
                let _ = writeln!(
                    out,
                    "Found {} image(s) and {} volume(s) on Docker Desktop. Pass --all or --images/--volumes to import.",
                    inventory.images.len(),
                    inventory.volumes.len()
                );
            }
            return 0;
        }

        let req = DockerDesktopImportRequest {
            import_id: format!("cli-{}", Uuid::new_v4()),
            images,
            volumes,
            overwrite_existing_volumes: opts.overwrite_existing_volumes,
            ignore_disk_warning: opts.ignore_disk_warning,
        };

        match execute_docker_desktop_import(
            &data_dir,
            &keel,
            &req,
            CancellationToken::new(),
            |ev| {
                if !opts.json {
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(out, "[{}] {}", ev.phase, ev.message);
                }
            },
        )
        .await
        {
            Ok(summary) => {
                let mut out = std::io::stdout().lock();
                if opts.json {
                    if let Ok(json) = serde_json::to_string_pretty(&summary) {
                        let _ = writeln!(out, "{json}");
                    }
                } else {
                    let _ = writeln!(
                        out,
                        "Imported {} image(s), {} volume(s) (skipped {}, failed {}).",
                        summary.images_imported,
                        summary.volumes_imported,
                        summary.skipped,
                        summary.failed
                    );
                }
                i32::from(summary.failed > 0 || summary.cancelled)
            }
            Err(err) => {
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(stderr, "Import failed ({}): {}", err.code, err.message);
                1
            }
        }
    })
}
