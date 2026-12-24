//! Backup and restore of Docker volumes as `.tar.gz` files on the Windows side.
//!
//! A backup holds the volume's tree under [`HELPER_VOLUME_MOUNT_PATH`], exactly as the Docker
//! archive API returns it, plus a small JSON file with the volume's labels. Restoring always
//! creates a new volume and never writes into an existing one.

use crate::contracts::{KeelError, KeelResult};
use crate::docker::client::{map_bollard_error, DockerClient};
use crate::docker::import::{
    cleanup_helper_container, create_volume_helper_container, ensure_helper_image,
    HELPER_VOLUME_MOUNT_PATH,
};
use crate::state::AppState;
use bollard::container::{
    DownloadFromContainerOptions, ListContainersOptions, UploadToContainerOptions,
};
use bollard::volume::{CreateVolumeOptions, RemoveVolumeOptions};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use futures_util::{stream, StreamExt as _};
use serde::{Deserialize, Serialize};
use sqlx::types::chrono::Utc;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tauri::ipc::Channel;
use tauri::State;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

const BACKUP_EXTENSION: &str = ".tar.gz";
const PARTIAL_EXTENSION: &str = ".partial";
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
const CHUNK_QUEUE: usize = 16;
const READ_CHUNK_BYTES: usize = 256 * 1024;

/// One backup file in the backup folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeBackup {
    pub file_name: String,
    pub volume_name: String,
    /// Unix seconds.
    pub created_at: i64,
    /// Size of the compressed file.
    pub size_bytes: u64,
}

/// Where backups live and which ones exist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeBackupList {
    pub folder: String,
    pub backups: Vec<VolumeBackup>,
}

/// Saved next to the backup as `<file>.json`. A backup without it can still be restored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupMetadata {
    volume_name: String,
    created_at: i64,
    labels: HashMap<String, String>,
}

/// Outside `%LOCALAPPDATA%\Keel` on purpose: uninstalling Keel can delete that folder.
fn backup_folder() -> KeelResult<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|home| PathBuf::from(home).join("Keel Backups"))
        .ok_or_else(|| KeelError::new("BACKUP_FOLDER_MISSING", "Could not find your user folder"))
}

fn io_error(action: &str, err: &std::io::Error) -> KeelError {
    KeelError::with_detail("BACKUP_IO_FAILED", action, err.to_string())
}

fn cancelled() -> KeelError {
    KeelError::new("BACKUP_CANCELLED", "Cancelled by user")
}

fn metadata_path(archive: &Path) -> PathBuf {
    let mut name = archive.as_os_str().to_os_string();
    name.push(".json");
    PathBuf::from(name)
}

/// Docker's own volume name rule, which also makes every name safe inside a Windows file name.
fn validate_volume_name(name: &str) -> KeelResult<&str> {
    let name = name.trim();
    let mut chars = name.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        && name.len() > 1
        && name.len() <= 200;
    if valid {
        return Ok(name);
    }
    Err(KeelError::new(
        "INVALID_VOLUME_NAME",
        "Volume names use letters, digits, '_', '.' and '-', and start with a letter or digit",
    ))
}

/// Resolves a file inside `folder`, refusing anything that is not a plain backup file name.
fn resolve_backup_file(folder: &Path, file_name: &str) -> KeelResult<PathBuf> {
    let plain = !file_name.contains(['/', '\\', ':']) && file_name.ends_with(BACKUP_EXTENSION);
    let path = folder.join(file_name);
    if plain && path.is_file() {
        return Ok(path);
    }
    Err(KeelError::new(
        "BACKUP_NOT_FOUND",
        format!("Backup '{file_name}' is not in the backup folder"),
    ))
}

/// Reads the volume name back from `<volume>_<yyyymmdd>-<hhmmss>.tar.gz`.
fn volume_name_from_file(file_name: &str) -> String {
    let stem = file_name.trim_end_matches(BACKUP_EXTENSION);
    stem.rsplit_once('_')
        .filter(|(_, stamp)| stamp.starts_with(|c: char| c.is_ascii_digit()))
        .map_or(stem, |(name, _)| name)
        .to_string()
}

fn read_metadata(archive: &Path) -> Option<BackupMetadata> {
    let raw = fs::read_to_string(metadata_path(archive)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn describe_backup(path: &Path) -> Option<VolumeBackup> {
    let file_name = path.file_name()?.to_str()?.to_string();
    if !file_name.ends_with(BACKUP_EXTENSION) {
        return None;
    }
    let file = fs::metadata(path).ok()?;
    let metadata = read_metadata(path);
    let modified = file
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    Some(VolumeBackup {
        volume_name: metadata.as_ref().map_or_else(
            || volume_name_from_file(&file_name),
            |m| m.volume_name.clone(),
        ),
        created_at: metadata.map_or(modified, |m| m.created_at),
        size_bytes: file.len(),
        file_name,
    })
}

fn list_backups_in(folder: &Path) -> Vec<VolumeBackup> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut backups: Vec<VolumeBackup> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| describe_backup(&entry.path()))
        .collect();
    backups.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.file_name.cmp(&b.file_name))
    });
    backups
}

/// Compresses the chunks it receives into `path`. Runs on a blocking thread.
fn write_archive(path: &Path, mut chunks: mpsc::Receiver<bytes::Bytes>) -> std::io::Result<()> {
    let file = File::create(path)?;
    let mut encoder = GzEncoder::new(BufWriter::new(file), Compression::fast());
    while let Some(chunk) = chunks.blocking_recv() {
        encoder.write_all(&chunk)?;
    }
    let file = encoder
        .finish()?
        .into_inner()
        .map_err(std::io::IntoInnerError::into_error)?;
    file.sync_all()
}

/// Running containers that use `volume` and are not paused already.
async fn containers_writing_to(client: &DockerClient, volume: &str) -> KeelResult<Vec<String>> {
    let filters = HashMap::from([
        ("volume".to_string(), vec![volume.to_string()]),
        ("status".to_string(), vec!["running".to_string()]),
    ]);
    let containers = client
        .docker()
        .list_containers(Some(ListContainersOptions {
            filters,
            ..Default::default()
        }))
        .await
        .map_err(|err| map_bollard_error("list containers using the volume", err))?;
    Ok(containers.into_iter().filter_map(|c| c.id).collect())
}

async fn unpause_all(client: &DockerClient, ids: &[String]) {
    for id in ids {
        if let Err(err) = client.docker().unpause_container(id).await {
            warn!(container_id = %id, error = %err, "Could not resume container after backup");
        }
    }
}

/// Freezes every writer so the copy is one consistent moment, which is what a database needs to
/// recover from it. Returns the containers to resume.
async fn pause_writers(client: &DockerClient, volume: &str) -> KeelResult<Vec<String>> {
    let mut paused = Vec::new();
    for id in containers_writing_to(client, volume).await? {
        if let Err(err) = client.docker().pause_container(&id).await {
            unpause_all(client, &paused).await;
            return Err(map_bollard_error("pause a container during backup", err));
        }
        paused.push(id);
    }
    Ok(paused)
}

/// Streams the helper container's view of the volume into `target`.
async fn download_volume(
    client: &DockerClient,
    helper: &str,
    target: &Path,
    cancel: &CancellationToken,
    on_bytes: &(dyn Fn(u64) + Send + Sync),
) -> KeelResult<()> {
    let mut source = client.docker().download_from_container(
        helper,
        Some(DownloadFromContainerOptions {
            path: HELPER_VOLUME_MOUNT_PATH,
        }),
    );
    let (tx, rx) = mpsc::channel(CHUNK_QUEUE);
    let path = target.to_path_buf();
    let writer = tokio::task::spawn_blocking(move || write_archive(&path, rx));

    let mut read = 0u64;
    let mut last_report = Instant::now();
    let copied = loop {
        let next = tokio::select! {
            () = cancel.cancelled() => break Err(cancelled()),
            next = source.next() => next,
        };
        match next {
            None => break Ok(()),
            Some(Err(err)) => break Err(map_bollard_error("read the volume", err)),
            Some(Ok(chunk)) => {
                read = read.saturating_add(chunk.len() as u64);
                // The writer only stops early on a disk error, which it reports below.
                if tx.send(chunk).await.is_err() {
                    break Ok(());
                }
                if last_report.elapsed() >= PROGRESS_INTERVAL {
                    on_bytes(read);
                    last_report = Instant::now();
                }
            }
        }
    };
    drop(tx);
    let written = writer.await.map_err(|err| {
        KeelError::with_detail("BACKUP_IO_FAILED", "Backup writer stopped", err.to_string())
    })?;
    copied?;
    written.map_err(|err| io_error("Could not write the backup file", &err))?;
    on_bytes(read);
    Ok(())
}

/// Saves `volume` into `folder`. Containers using it are paused while it is copied.
pub async fn backup_volume_to(
    client: &DockerClient,
    folder: &Path,
    volume: &str,
    cancel: &CancellationToken,
    on_bytes: &(dyn Fn(u64) + Send + Sync),
) -> KeelResult<VolumeBackup> {
    let volume = validate_volume_name(volume)?;
    let inspected = client
        .docker()
        .inspect_volume(volume)
        .await
        .map_err(|err| map_bollard_error("inspect the volume", err))?;
    fs::create_dir_all(folder)
        .map_err(|err| io_error("Could not create the backup folder", &err))?;

    let now = Utc::now();
    let file_name = format!("{volume}_{}{BACKUP_EXTENSION}", now.format("%Y%m%d-%H%M%S"));
    let target = folder.join(&file_name);
    let partial = folder.join(format!("{file_name}{PARTIAL_EXTENSION}"));

    let image = ensure_helper_image(client).await?;
    let helper = format!("keel-backup-{}", Uuid::new_v4().simple());
    create_volume_helper_container(client, &helper, &image, volume, true).await?;

    let result = match pause_writers(client, volume).await {
        Ok(paused) => {
            let result = download_volume(client, &helper, &partial, cancel, on_bytes).await;
            unpause_all(client, &paused).await;
            result
        }
        Err(err) => Err(err),
    };
    cleanup_helper_container(client, &helper).await;

    let metadata = BackupMetadata {
        volume_name: volume.to_string(),
        created_at: now.timestamp(),
        labels: inspected.labels,
    };
    let saved = result.and_then(|()| {
        let json = serde_json::to_string_pretty(&metadata).unwrap_or_default();
        fs::write(metadata_path(&target), json)
            .and_then(|()| fs::rename(&partial, &target))
            .map_err(|err| io_error("Could not finish the backup file", &err))
    });
    if let Err(err) = saved {
        let _ = fs::remove_file(&partial);
        let _ = fs::remove_file(metadata_path(&target));
        return Err(err);
    }

    info!(volume = %volume, file = %target.display(), "Volume backup saved");
    describe_backup(&target).ok_or_else(|| {
        KeelError::new(
            "BACKUP_IO_FAILED",
            "The backup file disappeared after it was saved",
        )
    })
}

/// Confirms the file is readable and was made by Keel. Any other archive would unpack next to the
/// volume and leave it empty without an error.
fn check_archive(path: &Path) -> KeelResult<()> {
    let not_a_backup = |detail: String| {
        KeelError::with_detail(
            "BACKUP_INVALID",
            "This file is not a Keel volume backup",
            detail,
        )
    };
    let file = File::open(path).map_err(|err| io_error("Could not open the backup file", &err))?;
    let mut archive = tar::Archive::new(GzDecoder::new(BufReader::new(file)));
    let first = archive
        .entries()
        .and_then(|mut entries| entries.next().transpose())
        .map_err(|err| not_a_backup(err.to_string()))?;
    let root = Path::new(HELPER_VOLUME_MOUNT_PATH.trim_start_matches('/'));
    let belongs = first.is_some_and(|entry| entry.path().is_ok_and(|p| p.starts_with(root)));
    if belongs {
        return Ok(());
    }
    Err(not_a_backup(format!(
        "Expected its content under '{}'",
        root.display()
    )))
}

async fn upload_archive(
    client: &DockerClient,
    helper: &str,
    path: &Path,
    cancel: &CancellationToken,
    on_bytes: &(dyn Fn(u64) + Send + Sync),
) -> KeelResult<()> {
    let mut file =
        File::open(path).map_err(|err| io_error("Could not open the backup file", &err))?;
    let (tx, rx) = mpsc::channel::<bytes::Bytes>(CHUNK_QUEUE);
    let reader = tokio::task::spawn_blocking(move || loop {
        let mut buffer = vec![0u8; READ_CHUNK_BYTES];
        let chunk = match file.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(len) => {
                buffer.truncate(len);
                bytes::Bytes::from(buffer)
            }
            Err(err) => return Err(err),
        };
        // The receiver is gone when Docker rejected the upload; that error is reported instead.
        if tx.blocking_send(chunk).is_err() {
            return Ok(());
        }
    });

    let sent = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counter = std::sync::Arc::clone(&sent);
    let body = stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|chunk| (chunk, rx))
    })
    .inspect(move |chunk| {
        counter.fetch_add(chunk.len() as u64, std::sync::atomic::Ordering::Relaxed);
    });

    let upload = client.docker().upload_to_container_streaming(
        helper,
        Some(UploadToContainerOptions {
            path: "/",
            no_overwrite_dir_non_dir: "false",
        }),
        body,
    );
    tokio::pin!(upload);
    let mut ticker = tokio::time::interval(PROGRESS_INTERVAL);
    let uploaded = loop {
        tokio::select! {
            () = cancel.cancelled() => return Err(cancelled()),
            _ = ticker.tick() => on_bytes(sent.load(std::sync::atomic::Ordering::Relaxed)),
            result = &mut upload => break result,
        }
    };
    uploaded.map_err(|err| map_bollard_error("write the volume", err))?;
    reader
        .await
        .map_err(|err| {
            KeelError::with_detail("BACKUP_IO_FAILED", "Backup reader stopped", err.to_string())
        })?
        .map_err(|err| io_error("Could not read the backup file", &err))?;
    on_bytes(sent.load(std::sync::atomic::Ordering::Relaxed));
    Ok(())
}

async fn ensure_volume_is_new(client: &DockerClient, volume: &str) -> KeelResult<()> {
    match client.docker().inspect_volume(volume).await {
        Ok(_) => Err(KeelError::with_detail(
            "VOLUME_EXISTS",
            format!("Volume '{volume}' already exists"),
            "Keel never overwrites a volume. Choose another name, or remove the old volume first.",
        )),
        Err(bollard::errors::Error::DockerResponseServerError {
            status_code: 404, ..
        }) => Ok(()),
        Err(err) => Err(map_bollard_error("inspect the volume", err)),
    }
}

/// Restores `archive` into a new volume called `volume`; a failed restore leaves no volume behind.
pub async fn restore_volume_from(
    client: &DockerClient,
    archive: &Path,
    volume: &str,
    cancel: &CancellationToken,
    on_bytes: &(dyn Fn(u64) + Send + Sync),
) -> KeelResult<()> {
    let volume = validate_volume_name(volume)?;
    ensure_volume_is_new(client, volume).await?;
    check_archive(archive)?;
    let image = ensure_helper_image(client).await?;

    // Compose recognises its own volumes by their labels, but only under their original name.
    let labels = read_metadata(archive)
        .filter(|metadata| metadata.volume_name == volume)
        .map_or_default(|metadata| metadata.labels);
    client
        .docker()
        .create_volume(CreateVolumeOptions {
            name: volume.to_string(),
            driver: "local".to_string(),
            driver_opts: HashMap::new(),
            labels,
        })
        .await
        .map_err(|err| map_bollard_error("create the volume", err))?;

    let helper = format!("keel-restore-{}", Uuid::new_v4().simple());
    let result = match create_volume_helper_container(client, &helper, &image, volume, false).await
    {
        Ok(()) => upload_archive(client, &helper, archive, cancel, on_bytes).await,
        Err(err) => Err(err),
    };
    cleanup_helper_container(client, &helper).await;

    if result.is_err() {
        let removed = client
            .docker()
            .remove_volume(volume, Some(RemoveVolumeOptions { force: false }))
            .await;
        if let Err(err) = removed {
            warn!(volume = %volume, error = %err, "Could not remove the half-restored volume");
        }
        return result;
    }
    info!(volume = %volume, file = %archive.display(), "Volume restored from backup");
    Ok(())
}

#[tauri::command]
pub async fn list_volume_backups() -> KeelResult<VolumeBackupList> {
    let folder = backup_folder()?;
    Ok(VolumeBackupList {
        backups: list_backups_in(&folder),
        folder: folder.to_string_lossy().into_owned(),
    })
}

#[tauri::command]
pub async fn backup_volume(
    state: State<'_, AppState>,
    volume: String,
    transfer_id: String,
    on_bytes: Channel<u64>,
) -> KeelResult<VolumeBackup> {
    let client = state.get_docker_client().await?;
    let folder = backup_folder()?;
    let _task = state.begin_engine_task();
    let cancel = state.import_cancellations.register(&transfer_id);
    let result = backup_volume_to(&client, &folder, &volume, &cancel, &|read| {
        let _ = on_bytes.send(read);
    })
    .await;
    state.import_cancellations.remove(&transfer_id);
    result
}

#[tauri::command]
pub async fn restore_volume_backup(
    state: State<'_, AppState>,
    file_name: String,
    volume: String,
    transfer_id: String,
    on_bytes: Channel<u64>,
) -> KeelResult<()> {
    let client = state.get_docker_client().await?;
    let archive = resolve_backup_file(&backup_folder()?, &file_name)?;
    let _task = state.begin_engine_task();
    let cancel = state.import_cancellations.register(&transfer_id);
    let result = restore_volume_from(&client, &archive, &volume, &cancel, &|sent| {
        let _ = on_bytes.send(sent);
    })
    .await;
    state.import_cancellations.remove(&transfer_id);
    result
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn cancel_volume_transfer(state: State<'_, AppState>, transfer_id: &str) -> bool {
    state.import_cancellations.cancel(transfer_id)
}

#[tauri::command]
pub async fn delete_volume_backup(file_name: String) -> KeelResult<()> {
    let path = resolve_backup_file(&backup_folder()?, &file_name)?;
    fs::remove_file(&path).map_err(|err| io_error("Could not delete the backup", &err))?;
    let _ = fs::remove_file(metadata_path(&path));
    Ok(())
}

#[tauri::command]
pub async fn open_volume_backup_folder() -> KeelResult<()> {
    let folder = backup_folder()?;
    fs::create_dir_all(&folder)
        .and_then(|()| {
            std::process::Command::new("explorer.exe")
                .arg(&folder)
                .spawn()
        })
        .map(drop)
        .map_err(|err| io_error("Could not open the backup folder", &err))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("keel-backup-{tag}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn write_tar_gz(path: &Path, entry: &str) {
        let encoder = GzEncoder::new(File::create(path).expect("file"), Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(2);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, entry, &b"hi"[..])
            .expect("entry");
        builder.into_inner().expect("tar").finish().expect("gzip");
    }

    #[test]
    fn volume_names_cannot_escape_the_backup_folder() {
        for name in ["pg_data", "my-app_db.1", "0a"] {
            assert_eq!(validate_volume_name(name).expect("valid"), name);
        }
        for name in [
            "", "a", "../x", "a/b", "a\\b", "C:x", ".hidden", "a b", "-x",
        ] {
            assert!(validate_volume_name(name).is_err(), "{name}");
        }
        let dir = temp_dir("resolve");
        for name in [
            "..\\x.tar.gz",
            "../x.tar.gz",
            "C:x.tar.gz",
            "x.txt",
            "no.tar.gz",
        ] {
            assert!(resolve_backup_file(&dir, name).is_err(), "{name}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn lists_newest_first_with_or_without_metadata_and_skips_unfinished_files() {
        let dir = temp_dir("list");
        let with_metadata = dir.join("pg_data_20261224-010203.tar.gz");
        fs::write(&with_metadata, b"x").expect("write");
        let metadata = BackupMetadata {
            volume_name: "pg_data".to_string(),
            created_at: 4_000_000_000,
            labels: HashMap::new(),
        };
        fs::write(
            metadata_path(&with_metadata),
            serde_json::to_string(&metadata).expect("json"),
        )
        .expect("write");
        fs::write(dir.join("my_app_db_20261223-010203.tar.gz"), b"xy").expect("write");
        fs::write(dir.join("half_20261224-010203.tar.gz.partial"), b"x").expect("write");

        let backups = list_backups_in(&dir);
        let names: Vec<&str> = backups.iter().map(|b| b.volume_name.as_str()).collect();
        assert_eq!(names, ["pg_data", "my_app_db"]);
        assert_eq!(backups[1].size_bytes, 2);
        assert_eq!(list_backups_in(&dir.join("missing")), Vec::new());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn only_keel_backups_pass_the_archive_check() {
        let dir = temp_dir("check");
        let good = dir.join("good.tar.gz");
        write_tar_gz(&good, "keel_import_vol/data.txt");
        assert!(check_archive(&good).is_ok());

        let foreign = dir.join("foreign.tar.gz");
        write_tar_gz(&foreign, "home/data.txt");
        assert_eq!(
            check_archive(&foreign).expect_err("foreign").code,
            "BACKUP_INVALID"
        );

        let garbage = dir.join("garbage.tar.gz");
        fs::write(&garbage, b"not gzip").expect("write");
        assert_eq!(
            check_archive(&garbage).expect_err("garbage").code,
            "BACKUP_INVALID"
        );
        let _ = fs::remove_dir_all(dir);
    }

    /// Runs the Docker CLI against Keel's engine and returns its trimmed output.
    fn docker(args: &[&str]) -> String {
        let out = std::process::Command::new("docker")
            .args(["-H", "npipe:////./pipe/keel_docker_engine"])
            .args(args)
            .output()
            .expect("docker CLI");
        assert!(
            out.status.success(),
            "docker {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Removes what the live test made, also when an assertion fails halfway.
    struct Cleanup(Vec<String>, String, PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            let docker = |args: &[&str]| {
                let _ = std::process::Command::new("docker")
                    .args(["-H", "npipe:////./pipe/keel_docker_engine"])
                    .args(args)
                    .output();
            };
            docker(&["rm", "-f", &self.1]);
            for volume in &self.0 {
                docker(&["volume", "rm", "-f", volume]);
            }
            let _ = fs::remove_dir_all(&self.2);
        }
    }

    #[tokio::test]
    #[ignore = "requires the running Keel engine with alpine:latest"]
    async fn live_backup_and_restore_keep_every_file_and_never_overwrite() {
        let id = Uuid::new_v4().simple().to_string();
        let name = |tag: &str| format!("keel-test-{tag}-{id}");
        let (source, copy, half, writer) = (name("src"), name("copy"), name("half"), name("run"));
        let folder = temp_dir("live");
        let _cleanup = Cleanup(
            vec![source.clone(), copy.clone(), half.clone()],
            writer.clone(),
            folder.clone(),
        );
        docker(&["volume", "create", "--label", "keel.test=yes", &source]);
        docker(&[
            "run", "-d", "--name", &writer, "-v", &format!("{source}:/d"), "alpine:latest", "sh",
            "-c",
            "echo hello >/d/a; chown 999:998 /d/a; chmod 600 /d/a; ln -s a /d/link; mkdir -p /d/sub/empty; dd if=/dev/urandom of=/d/big bs=1M count=40; touch /d/ready; while :; do echo x >>/d/tick; sleep 0.05; done",
        ]);
        while docker(&["exec", &writer, "ls", "/d"])
            .lines()
            .all(|l| l != "ready")
        {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        let config = crate::docker::DockerClientConfig::with_pipe("//./pipe/keel_docker_engine")
            .with_engine_mode(crate::contracts::EngineMode::KeelIsolated);
        let client = DockerClient::connect_and_ping(config)
            .await
            .expect("engine");
        let keep = CancellationToken::new();
        let since = Utc::now().timestamp().to_string();

        let saved = backup_volume_to(&client, &folder, &source, &keep, &|_| {})
            .await
            .expect("backup");
        assert_eq!(list_backups_in(&folder), vec![saved.clone()]);
        let until = (Utc::now().timestamp() + 1).to_string();
        let events = docker(&[
            "events",
            "--since",
            &since,
            "--until",
            &until,
            "--filter",
            &format!("container={writer}"),
            "--format",
            "{{.Action}}",
        ]);
        assert!(
            events.contains("pause") && events.contains("unpause"),
            "{events}"
        );
        let state = || docker(&["inspect", "-f", "{{.State.Status}}", &writer]);
        assert_eq!(state(), "running");

        let archive = folder.join(&saved.file_name);
        restore_volume_from(&client, &archive, &copy, &keep, &|_| {})
            .await
            .expect("restore");
        let fingerprint = |volume: &str| {
            docker(&[
                "run", "--rm", "-v", &format!("{volume}:/d:ro"), "alpine:latest", "sh", "-c",
                "cd /d && stat -c '%n %u:%g %a %F' . a link sub sub/empty big && sha256sum a big && readlink link",
            ])
        };
        assert_eq!(fingerprint(&source), fingerprint(&copy));

        let refused = restore_volume_from(&client, &archive, &copy, &keep, &|_| {}).await;
        assert_eq!(refused.expect_err("must refuse").code, "VOLUME_EXISTS");

        let cancel = CancellationToken::new();
        let cancel_now = |_| cancel.cancel();
        let stopped = backup_volume_to(&client, &folder, &source, &cancel, &cancel_now);
        assert_eq!(
            stopped.await.expect_err("cancelled").code,
            "BACKUP_CANCELLED"
        );
        assert_eq!(fs::read_dir(&folder).expect("folder").count(), 2);
        assert_eq!(state(), "running");

        let cancel = CancellationToken::new();
        let cancel_now = |_| cancel.cancel();
        let stopped = restore_volume_from(&client, &archive, &half, &cancel, &cancel_now);
        assert_eq!(
            stopped.await.expect_err("cancelled").code,
            "BACKUP_CANCELLED"
        );
        let left = docker(&["volume", "ls", "-q", "--filter", &format!("name={half}")]);
        assert_eq!(left, "");
        let helpers = docker(&[
            "ps",
            "-aq",
            "--filter",
            "name=keel-backup-",
            "--filter",
            "name=keel-restore-",
        ]);
        assert_eq!(helpers, "");

        let volumes = crate::docker::list_volumes(&client, true)
            .await
            .expect("volumes");
        let listed = volumes.iter().find(|v| v.name == source).expect("listed");
        assert_eq!(listed.used_by, vec![writer.clone()]);
        assert!(listed
            .size_bytes
            .is_some_and(|size| size > 40 * 1024 * 1024));
    }
}
