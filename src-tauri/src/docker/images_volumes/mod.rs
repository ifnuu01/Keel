pub mod push;

pub use push::{
    map_push_error, push_image, resolve_push_credentials, tag_image, validate_image_token,
    PushCancellationRegistry, PushImageRequest, PushImageResult, PushProgressEvent,
    ResolvedPushAuth, DOCKER_PUSH_PROGRESS_EVENT,
};

use crate::contracts::{ImageSummary, KeelError, KeelResult, VolumeSummary};
use crate::docker::client::{map_bollard_error, DockerClient};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use bollard::auth::DockerCredentials;
use bollard::container::{ListContainersOptions, PruneContainersOptions};
use bollard::errors::Error as BollardError;
use bollard::image::{
    CreateImageOptions, ListImagesOptions, PruneImagesOptions, RemoveImageOptions,
};
use bollard::models::{ImageSummary as BollardImageSummary, Volume as BollardVolume};
use bollard::volume::{ListVolumesOptions, PruneVolumesOptions, RemoveVolumeOptions};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use tracing::info;

const VOLUME_SIZE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Registry credentials passed to `pull_image` and encoded for `X-Registry-Config` hooks.
/// Custom `Debug` implementation redacts all credential secrets.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryAuth {
    pub username: Option<String>,
    pub password: Option<String>,
    pub server_address: Option<String>,
    pub identity_token: Option<String>,
    pub registry_token: Option<String>,
}

impl std::fmt::Debug for RegistryAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistryAuth")
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("server_address", &self.server_address)
            .field(
                "identity_token",
                &self.identity_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "registry_token",
                &self.registry_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl RegistryAuth {
    /// Converts into `bollard::auth::DockerCredentials` for authenticated pulls.
    pub fn to_bollard_credentials(&self) -> DockerCredentials {
        DockerCredentials {
            username: self.username.clone(),
            password: self.password.clone(),
            serveraddress: self.server_address.clone(),
            identitytoken: self.identity_token.clone(),
            registrytoken: self.registry_token.clone(),
            ..Default::default()
        }
    }

    /// Encodes credentials as a base64 JSON payload compatible with Docker's `X-Registry-Config`
    /// header (keyed by server address, defaulting to `https://index.docker.io/v1/`).
    pub fn encode_registry_config_header(&self) -> KeelResult<String> {
        let server = self
            .server_address
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("https://index.docker.io/v1/");

        let mut payload = HashMap::new();
        payload.insert(
            server,
            serde_json::json!({
                "username": self.username,
                "password": self.password,
                "identitytoken": self.identity_token,
                "registrytoken": self.registry_token,
            }),
        );

        let serialized = serde_json::to_vec(&payload).map_err(|err| {
            KeelError::with_detail(
                "REGISTRY_AUTH_ENCODE_FAILED",
                "Failed to serialize X-Registry-Config payload",
                err.to_string(),
            )
        })?;
        Ok(BASE64_STANDARD.encode(serialized))
    }
}

/// Incremental progress update emitted while pulling an image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullProgressEvent {
    pub id: Option<String>,
    pub status: String,
    pub progress: Option<String>,
    pub current: Option<i64>,
    pub total: Option<i64>,
}

/// Final summary returned when `pull_image` completes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullImageResult {
    pub image: String,
    pub tag: String,
    pub digest: Option<String>,
    pub events_received: usize,
}

/// Controls which Docker resource categories are pruned by `prune_reclaimable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PruneOptions {
    pub prune_containers: bool,
    pub prune_images: bool,
    pub prune_all_unused_images: bool,
    pub prune_volumes: bool,
}

impl Default for PruneOptions {
    fn default() -> Self {
        Self {
            prune_containers: true,
            prune_images: true,
            prune_all_unused_images: false,
            prune_volumes: false,
        }
    }
}

/// Aggregated space reclamation statistics from `prune_reclaimable`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PruneSummary {
    pub containers_deleted: usize,
    pub images_deleted: usize,
    pub volumes_deleted: usize,
    pub space_reclaimed_bytes: u64,
}

// ============================================================================
// Pure Parsers & Normalizers
// ============================================================================

/// Normalizes a `bollard` image summary into Keel's [`ImageSummary`].
/// Empty or `<none>:<none>` repo tags are mapped cleanly to `["<none>"]` with `dangling = true`.
pub fn normalize_image_summary(
    raw: &BollardImageSummary,
    in_use_image_ids: &HashSet<String>,
) -> ImageSummary {
    let cleaned_tags: Vec<String> = raw
        .repo_tags
        .iter()
        .filter(|tag| !tag.trim().is_empty() && tag.as_str() != "<none>:<none>")
        .cloned()
        .collect();

    let (repo_tags, dangling) = if cleaned_tags.is_empty() {
        (vec!["<none>".to_string()], true)
    } else {
        (cleaned_tags, false)
    };

    let size_bytes = u64::try_from(raw.size).unwrap_or(0);
    let in_use = raw.containers > 0 || in_use_image_ids.contains(&raw.id);

    ImageSummary {
        id: raw.id.clone(),
        repo_tags,
        size_bytes,
        created_at: raw.created,
        in_use,
        dangling,
    }
}

/// Normalizes a `bollard` volume into Keel's [`VolumeSummary`].
pub fn normalize_volume_summary(
    raw: &BollardVolume,
    containers_by_volume: &HashMap<String, Vec<String>>,
    measured_sizes: &HashMap<String, u64>,
) -> VolumeSummary {
    let usage = raw.usage_data.as_ref();
    let size_bytes = measured_sizes
        .get(&raw.name)
        .copied()
        .or_else(|| usage.and_then(|u| u64::try_from(u.size).ok()));
    let ref_in_use = usage.is_some_and(|u| u.ref_count > 0);
    let used_by = containers_by_volume
        .get(&raw.name)
        .cloned()
        .unwrap_or_default();
    let in_use = ref_in_use || !used_by.is_empty();

    VolumeSummary {
        name: raw.name.clone(),
        driver: raw.driver.clone(),
        mountpoint: raw.mountpoint.clone(),
        size_bytes,
        in_use,
        created_at: raw.created_at.clone(),
        used_by,
    }
}

/// Extracts container IDs or names mentioned in Docker `409 Conflict` image-removal messages.
pub fn extract_blocking_containers(message: &str) -> Vec<String> {
    let mut containers = Vec::new();
    let tokens: Vec<&str> = message.split_whitespace().collect();

    for window in tokens.windows(2) {
        let prev = window[0]
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_ascii_lowercase();
        if prev == "container" || prev == "containers" {
            let candidate = window[1]
                .trim_matches(|c: char| {
                    c == '"'
                        || c == '\''
                        || c == ','
                        || c == '.'
                        || c == ')'
                        || c == '('
                        || c == '['
                        || c == ']'
                })
                .trim_start_matches('/');
            if !candidate.is_empty() && !containers.iter().any(|c| c == candidate) {
                containers.push(candidate.to_string());
            }
        }
    }

    containers
}

fn classify_image_409_message(image_id: &str, message: &str) -> KeelError {
    let lower = message.to_ascii_lowercase();
    if lower.contains("referenced in multiple repositories") {
        return KeelError::with_detail(
            "IMAGE_MULTI_TAGGED",
            format!("Image '{image_id}' is referenced in multiple repositories"),
            message.to_string(),
        );
    }

    let blockers = extract_blocking_containers(message);
    let detail = if blockers.is_empty() {
        message.to_string()
    } else {
        format!(
            "Blocking container(s): {} ({})",
            blockers.join(", "),
            message
        )
    };

    KeelError::with_detail(
        "IMAGE_IN_USE",
        format!(
            "Image '{image_id}' cannot be removed because it is in use by one or more containers"
        ),
        detail,
    )
}

/// Parses a `bollard` error from `remove_image`, classifying HTTP `409 Conflict` responses into
/// `IMAGE_MULTI_TAGGED` (multiple repo tags) or `IMAGE_IN_USE` (naming blocking container(s)).
pub fn parse_image_remove_conflict(image_id: &str, err: BollardError) -> KeelError {
    match &err {
        BollardError::DockerResponseServerError {
            status_code: 409,
            message,
        } => classify_image_409_message(image_id, message),
        other => {
            let text = other.to_string();
            let lower = text.to_ascii_lowercase();
            if lower.contains("referenced in multiple repositories")
                || lower.contains("image is being used by")
                || (lower.contains("409") && lower.contains("conflict"))
            {
                classify_image_409_message(image_id, &text)
            } else {
                map_bollard_error("remove_image", err)
            }
        }
    }
}

/// Parses a `bollard` error from `remove_volume`, converting HTTP `409 Conflict` into `VOLUME_IN_USE`.
pub fn parse_volume_remove_conflict(volume_name: &str, err: BollardError) -> KeelError {
    match &err {
        BollardError::DockerResponseServerError {
            status_code: 409,
            message,
        } => {
            let blockers = extract_blocking_containers(message);
            let detail = if blockers.is_empty() {
                message.clone()
            } else {
                format!(
                    "Blocking container(s): {} ({})",
                    blockers.join(", "),
                    message
                )
            };
            KeelError::with_detail(
                "VOLUME_IN_USE",
                format!("Volume '{volume_name}' is currently in use and cannot be removed"),
                detail,
            )
        }
        _ => map_bollard_error("remove_volume", err),
    }
}

// ============================================================================
// Docker Engine Image & Volume Operations
// ============================================================================

pub async fn list_images(client: &DockerClient) -> KeelResult<Vec<ImageSummary>> {
    let containers = client
        .docker()
        .list_containers(Some(ListContainersOptions::<String> {
            all: true,
            ..Default::default()
        }))
        .await
        .map_err(|err| map_bollard_error("list_images:containers", err))?;

    let in_use_image_ids: HashSet<String> =
        containers.into_iter().filter_map(|c| c.image_id).collect();

    let raw_images = client
        .docker()
        .list_images(Some(ListImagesOptions::<String> {
            all: false,
            digests: true,
            ..Default::default()
        }))
        .await
        .map_err(|err| map_bollard_error("list_images", err))?;

    let mut images: Vec<ImageSummary> = raw_images
        .iter()
        .map(|img| normalize_image_summary(img, &in_use_image_ids))
        .collect();
    images.sort_by_key(|image| std::cmp::Reverse(image.created_at));
    Ok(images)
}

/// Pulls an image from a registry, streaming progress updates via `on_progress` and
/// optionally passing registry credentials (`X-Registry-Auth` / `X-Registry-Config`).
pub async fn pull_image<F>(
    client: &DockerClient,
    image: &str,
    tag: Option<&str>,
    auth: Option<&RegistryAuth>,
    mut on_progress: F,
) -> KeelResult<PullImageResult>
where
    F: FnMut(PullProgressEvent),
{
    let trimmed_image = image.trim();
    if trimmed_image.is_empty() {
        return Err(KeelError::new(
            "INVALID_IMAGE_REF",
            "Image reference cannot be empty",
        ));
    }

    let resolved_tag = tag
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or("latest")
        .to_string();

    let options = CreateImageOptions {
        from_image: trimmed_image.to_string(),
        tag: resolved_tag.clone(),
        ..Default::default()
    };

    let credentials = auth.map(RegistryAuth::to_bollard_credentials);
    let mut stream = client
        .docker()
        .create_image(Some(options), None, credentials);

    let mut events_received = 0usize;
    let mut digest: Option<String> = None;

    while let Some(item) = stream.next().await {
        let info_msg = item.map_err(|err| map_bollard_error("pull_image", err))?;
        events_received += 1;

        let status = info_msg.status.unwrap_or_default();
        if let Some(found_digest) = status.strip_prefix("Digest: ") {
            digest = Some(found_digest.trim().to_string());
        }

        let (current, total) = info_msg
            .progress_detail
            .map_or((None, None), |d| (d.current, d.total));

        on_progress(PullProgressEvent {
            id: info_msg.id,
            status,
            progress: info_msg.progress,
            current,
            total,
        });
    }

    info!(
        image = %trimmed_image,
        tag = %resolved_tag,
        events_received,
        "Completed image pull"
    );

    Ok(PullImageResult {
        image: trimmed_image.to_string(),
        tag: resolved_tag,
        digest,
        events_received,
    })
}

pub async fn remove_image(
    client: &DockerClient,
    image_id: &str,
    force: bool,
    noprune: bool,
) -> KeelResult<Vec<String>> {
    let options = RemoveImageOptions { force, noprune };
    let responses = client
        .docker()
        .remove_image(image_id, Some(options), None)
        .await
        .map_err(|err| parse_image_remove_conflict(image_id, err))?;

    let mut deleted = Vec::new();
    for item in responses {
        if let Some(untagged) = item.untagged {
            deleted.push(format!("untagged:{untagged}"));
        }
        if let Some(removed) = item.deleted {
            deleted.push(format!("deleted:{removed}"));
        }
    }
    Ok(deleted)
}

/// Untags each specified repository tag sequentially (`force=false`) so the underlying image is
/// deleted cleanly once its final tag is removed.
pub async fn remove_image_tags(
    client: &DockerClient,
    tags: &[String],
    noprune: bool,
) -> KeelResult<Vec<String>> {
    let mut entries = Vec::new();
    for raw_tag in tags {
        let trimmed = raw_tag.trim();
        if trimmed.is_empty() || trimmed == "<none>" || trimmed == "<none>:<none>" {
            continue;
        }
        let responses = client
            .docker()
            .remove_image(
                trimmed,
                Some(RemoveImageOptions {
                    force: false,
                    noprune,
                }),
                None,
            )
            .await
            .map_err(|err| parse_image_remove_conflict(trimmed, err))?;
        for item in responses {
            if let Some(untagged) = item.untagged {
                entries.push(format!("untagged:{untagged}"));
            }
            if let Some(removed) = item.deleted {
                entries.push(format!("deleted:{removed}"));
            }
        }
    }
    Ok(entries)
}

/// Volume sizes, which Docker only reports together with its whole disk usage. That walks every
/// volume, so it is best effort and only done on request.
async fn measure_volume_sizes(client: &DockerClient) -> HashMap<String, u64> {
    let usage = match tokio::time::timeout(VOLUME_SIZE_TIMEOUT, client.docker().df()).await {
        Ok(Ok(usage)) => usage,
        failed => {
            tracing::warn!(
                timed_out = failed.is_err(),
                "Could not measure volume sizes"
            );
            return HashMap::new();
        }
    };
    usage
        .volumes
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| Some((v.name, u64::try_from(v.usage_data?.size).ok()?)))
        .collect()
}

pub async fn list_volumes(
    client: &DockerClient,
    with_sizes: bool,
) -> KeelResult<Vec<VolumeSummary>> {
    let docker = client.docker();
    let (containers, response, sizes) = tokio::join!(
        docker.list_containers(Some(ListContainersOptions::<String> {
            all: true,
            ..Default::default()
        })),
        docker.list_volumes(Some(ListVolumesOptions::<String>::default())),
        async {
            if with_sizes {
                measure_volume_sizes(client).await
            } else {
                HashMap::new()
            }
        },
    );

    let containers = containers.map_err(|err| map_bollard_error("list_volumes:containers", err))?;
    let mut containers_by_volume: HashMap<String, Vec<String>> = HashMap::new();
    for container in containers {
        let name = container
            .names
            .and_then(|names| names.first().map(|n| n.trim_start_matches('/').to_string()))
            .or(container.id)
            .unwrap_or_default();
        let mounts = container.mounts.unwrap_or_default();
        for volume in mounts.into_iter().filter_map(|mount| mount.name) {
            let users = containers_by_volume.entry(volume).or_default();
            if !users.contains(&name) {
                users.push(name.clone());
            }
        }
    }

    let mut volumes: Vec<VolumeSummary> = response
        .map_err(|err| map_bollard_error("list_volumes", err))?
        .volumes
        .unwrap_or_default()
        .iter()
        .map(|v| normalize_volume_summary(v, &containers_by_volume, &sizes))
        .collect();
    volumes.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(volumes)
}

pub async fn remove_volume(client: &DockerClient, name: &str, force: bool) -> KeelResult<()> {
    client
        .docker()
        .remove_volume(name, Some(RemoveVolumeOptions { force }))
        .await
        .map_err(|err| parse_volume_remove_conflict(name, err))
}

pub async fn prune_reclaimable(
    client: &DockerClient,
    opts: PruneOptions,
) -> KeelResult<PruneSummary> {
    let mut summary = PruneSummary::default();

    if opts.prune_containers {
        let res = client
            .docker()
            .prune_containers(Some(PruneContainersOptions::<String>::default()))
            .await
            .map_err(|err| map_bollard_error("prune_containers", err))?;
        summary.containers_deleted = res.containers_deleted.map_or(0, |v| v.len());
        summary.space_reclaimed_bytes = summary.space_reclaimed_bytes.saturating_add(
            res.space_reclaimed
                .and_then(|v| u64::try_from(v).ok())
                .unwrap_or(0),
        );
    }

    if opts.prune_images {
        let mut filters: HashMap<String, Vec<String>> = HashMap::new();
        if opts.prune_all_unused_images {
            filters.insert("dangling".to_string(), vec!["false".to_string()]);
        } else {
            filters.insert("dangling".to_string(), vec!["true".to_string()]);
        }
        let res = client
            .docker()
            .prune_images(Some(PruneImagesOptions { filters }))
            .await
            .map_err(|err| map_bollard_error("prune_images", err))?;
        summary.images_deleted = res.images_deleted.map_or(0, |v| v.len());
        summary.space_reclaimed_bytes = summary.space_reclaimed_bytes.saturating_add(
            res.space_reclaimed
                .and_then(|v| u64::try_from(v).ok())
                .unwrap_or(0),
        );
    }

    if opts.prune_volumes {
        let res = client
            .docker()
            .prune_volumes(Some(PruneVolumesOptions::<String>::default()))
            .await
            .map_err(|err| map_bollard_error("prune_volumes", err))?;
        summary.volumes_deleted = res.volumes_deleted.map_or(0, |v| v.len());
        summary.space_reclaimed_bytes = summary.space_reclaimed_bytes.saturating_add(
            res.space_reclaimed
                .and_then(|v| u64::try_from(v).ok())
                .unwrap_or(0),
        );
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_409_conflict_image_in_use_with_blocking_container_names() {
        let bollard_err = BollardError::DockerResponseServerError {
            status_code: 409,
            message: "conflict: unable to delete sha256:abc123 (must be forced) - image is being used by stopped container 9f8e7d6c5b4a".to_string(),
        };

        let keel_err = parse_image_remove_conflict("sha256:abc123", bollard_err);
        assert_eq!(keel_err.code, "IMAGE_IN_USE");
        let detail = keel_err.detail.unwrap_or_default();
        assert!(detail.contains("9f8e7d6c5b4a"));
    }

    #[test]
    fn parses_409_conflict_with_running_container_name() {
        let bollard_err = BollardError::DockerResponseServerError {
            status_code: 409,
            message: "conflict: unable to remove repository reference \"postgres:16\" (must force) - container abc123 is using its referenced image".to_string(),
        };

        let keel_err = parse_image_remove_conflict("postgres:16", bollard_err);
        assert_eq!(keel_err.code, "IMAGE_IN_USE");
        let detail = keel_err.detail.unwrap_or_default();
        assert!(detail.contains("abc123"));
    }

    #[test]
    fn parses_409_conflict_for_multi_tagged_image_as_image_multi_tagged() {
        let bollard_err = BollardError::DockerResponseServerError {
            status_code: 409,
            message: "unable to delete 02d1d9aaa63e (must be forced) - image is referenced in multiple repositories".to_string(),
        };

        let keel_err = parse_image_remove_conflict("02d1d9aaa63e", bollard_err);
        assert_eq!(keel_err.code, "IMAGE_MULTI_TAGGED");
        let detail = keel_err.detail.unwrap_or_default();
        assert!(detail.contains("referenced in multiple repositories"));
    }

    #[test]
    fn normalizes_dangling_none_none_images_cleanly() {
        let raw_empty = BollardImageSummary {
            id: "sha256:111".to_string(),
            parent_id: String::new(),
            repo_tags: Vec::new(),
            repo_digests: Vec::new(),
            created: 1_700_000_000,
            size: 12_345,
            shared_size: 0,
            virtual_size: None,
            labels: HashMap::new(),
            containers: 0,
            manifests: None,
        };
        let raw_none = BollardImageSummary {
            repo_tags: vec!["<none>:<none>".to_string()],
            ..raw_empty.clone()
        };

        let in_use = HashSet::new();
        let norm_empty = normalize_image_summary(&raw_empty, &in_use);
        let norm_none = normalize_image_summary(&raw_none, &in_use);

        assert_eq!(norm_empty.repo_tags, vec!["<none>"]);
        assert!(norm_empty.dangling);
        assert!(!norm_empty.in_use);

        assert_eq!(norm_none.repo_tags, vec!["<none>"]);
        assert!(norm_none.dangling);

        let serialized = serde_json::to_string(&norm_none);
        assert!(serialized.is_ok());
    }

    #[test]
    fn registry_auth_redacts_secrets_in_debug_and_encodes_header() {
        let auth = RegistryAuth {
            username: Some("keel-user".to_string()),
            password: Some("top-secret-password".to_string()),
            server_address: Some("ghcr.io".to_string()),
            identity_token: None,
            registry_token: Some("tok-999".to_string()),
        };

        let dbg = format!("{auth:?}");
        assert!(!dbg.contains("top-secret-password"));
        assert!(!dbg.contains("tok-999"));
        assert!(dbg.contains("<redacted>"));

        let encoded = auth.encode_registry_config_header();
        assert!(encoded.is_ok());
        if let Ok(b64) = encoded {
            assert_ne!(b64, "");
        }
    }
}
