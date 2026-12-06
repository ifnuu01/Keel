use crate::contracts::{KeelError, KeelResult};
use crate::docker::client::{map_bollard_error, DockerClient};
use crate::docker::registry_auth::{
    extract_registry_server, is_registry_unauthorized_message, map_registry_unauthorized_error,
    RegistryAuthManager, DOCKER_HUB_SERVER,
};
use bollard::auth::DockerCredentials;
use bollard::image::{PushImageOptions, TagImageOptions};
use futures_util::StreamExt;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};
use uuid::Uuid;

/// Event channel emitted while pushing an image via `push_image`.
pub const DOCKER_PUSH_PROGRESS_EVENT: &str = "docker:push-progress";

/// Timeout for tagging a local image before pushing.
const TAG_IMAGE_TIMEOUT: Duration = Duration::from_secs(30);

/// Heartbeat timeout between push stream chunks from `dockerd`.
const PUSH_STREAM_CHUNK_TIMEOUT: Duration = Duration::from_secs(120);

/// Minimum interval between progress events for the same layer (throttling).
const PROGRESS_THROTTLE_INTERVAL: Duration = Duration::from_millis(120);

/// Hard upper bound on tracked layer throttle entries in memory.
const MAX_TRACKED_LAYERS: usize = 256;

/// Request payload for `push_image` IPC command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushImageRequest {
    pub source_image: String,
    pub target_repository: String,
    pub target_tag: String,
    pub registry_profile_id: Option<String>,
    pub push_id: Option<String>,
}

/// Incremental progress update emitted while pushing an image to a registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushProgressEvent {
    pub push_id: String,
    pub id: Option<String>,
    pub status: String,
    pub progress: Option<String>,
    pub current: Option<i64>,
    pub total: Option<i64>,
}

/// Final summary returned when `push_image` completes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushImageResult {
    pub source_image: String,
    pub target_ref: String,
    pub digest: Option<String>,
    pub events_received: usize,
}

/// Resolved push credentials keeping the secret inside [`SecretString`].
/// Custom `Debug` ensures credentials are never printed.
#[derive(Clone)]
pub struct ResolvedPushAuth {
    pub username: Option<String>,
    pub secret: Option<SecretString>,
    pub server_address: Option<String>,
}

impl fmt::Debug for ResolvedPushAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedPushAuth")
            .field("username", &self.username)
            .field("secret", &self.secret.as_ref().map(|_| "<redacted>"))
            .field("server_address", &self.server_address)
            .finish()
    }
}

impl ResolvedPushAuth {
    pub fn to_bollard_credentials(&self) -> DockerCredentials {
        DockerCredentials {
            username: self.username.clone(),
            password: self.secret.as_ref().map(|s| s.expose_secret().to_string()),
            serveraddress: self.server_address.clone(),
            ..Default::default()
        }
    }
}

/// Tracks active push [`CancellationToken`]s by `push_id`.
/// Lock is strictly synchronous and NEVER held across `.await`.
#[derive(Debug, Default)]
pub struct PushCancellationRegistry {
    active: Mutex<HashMap<String, CancellationToken>>,
}

impl PushCancellationRegistry {
    pub fn register(&self, push_id: &str) -> CancellationToken {
        let token = CancellationToken::new();
        if let Ok(mut guard) = self.active.lock() {
            if let Some(prev) = guard.insert(push_id.to_string(), token.clone()) {
                prev.cancel();
            }
        }
        token
    }

    pub fn cancel(&self, push_id: &str) -> bool {
        let token = self
            .active
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(push_id));
        if let Some(tok) = token {
            tok.cancel();
            true
        } else {
            false
        }
    }

    pub fn unregister(&self, push_id: &str) {
        if let Ok(mut guard) = self.active.lock() {
            guard.remove(push_id);
        }
    }

    pub fn cancel_all(&self) {
        let tokens: Vec<CancellationToken> = self
            .active
            .lock()
            .ok()
            .map_or_default(|mut guard| guard.drain().map(|(_, tok)| tok).collect());
        for tok in tokens {
            tok.cancel();
        }
    }
}

/// Validates an OCI repository or tag token (non-empty, no whitespace or control characters).
pub fn validate_image_token<'a>(field: &str, raw: &'a str) -> KeelResult<&'a str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(KeelError::new(
            "INVALID_IMAGE_REF",
            format!("{field} cannot be empty"),
        ));
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(KeelError::new(
            "INVALID_IMAGE_REF",
            format!("{field} cannot contain whitespace or control characters"),
        ));
    }
    Ok(trimmed)
}

/// Maps Docker daemon push failures into explicit, actionable [`KeelError`] codes
/// without ever exposing credentials.
pub fn map_push_error(target_ref: &str, raw_message: &str) -> KeelError {
    let lowered = raw_message.to_ascii_lowercase();

    if lowered.contains("server gave http response to https client") {
        let server = extract_registry_server(target_ref);
        return KeelError::with_detail(
            "REGISTRY_HTTPS_REQUIRED",
            format!(
                "Registry '{server}' responded with HTTP instead of HTTPS. Add '{server}' to insecure-registries in Settings -> Docker Daemon & Local Registries."
            ),
            raw_message.trim(),
        );
    }

    if lowered.contains("x509:")
        || lowered.contains("certificate signed by unknown authority")
        || lowered.contains("unknown authority")
        || lowered.contains("tls: failed to verify certificate")
        || lowered.contains("certificate is not valid")
        || lowered.contains("certificate has expired")
    {
        let server = extract_registry_server(target_ref);
        return KeelError::with_detail(
            "REGISTRY_CERT_UNTRUSTED",
            format!(
                "TLS certificate for registry '{server}' is not trusted. Upload its CA certificate in Settings -> Docker Daemon & Local Registries."
            ),
            raw_message.trim(),
        );
    }

    if is_registry_unauthorized_message(raw_message)
        || lowered.contains("status_code: 403")
        || lowered.contains("403 forbidden")
        || lowered.contains("insufficient_scope")
        || lowered.contains("unauthorized: ")
    {
        return map_registry_unauthorized_error(target_ref, raw_message.trim());
    }

    KeelError::with_detail(
        "IMAGE_PUSH_FAILED",
        format!("Failed to push '{target_ref}' to registry"),
        raw_message.trim(),
    )
}

/// Resolves stored credentials for a push target using [`RegistryAuthManager`].
/// Secrets are immediately wrapped in [`SecretString`] and never sent back to the frontend.
pub fn resolve_push_credentials(
    auth_manager: &RegistryAuthManager,
    target_repository: &str,
    registry_profile_id: Option<&str>,
) -> KeelResult<Option<ResolvedPushAuth>> {
    let lookup_server = if let Some(profile_id) = registry_profile_id
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != "auto" && *id != "anonymous")
    {
        let profiles = auth_manager.list_profiles()?;
        let Some(profile) = profiles.into_iter().find(|p| p.id == profile_id) else {
            return Ok(None);
        };
        if profile.server_address == DOCKER_HUB_SERVER {
            "library/_".to_string()
        } else {
            format!("{}/_", profile.server_address)
        }
    } else {
        target_repository.to_string()
    };

    let Some(resolved) = auth_manager.resolve_auth_for_server(&lookup_server)? else {
        return Ok(None);
    };

    Ok(Some(ResolvedPushAuth {
        username: resolved.username,
        secret: resolved.password.map(SecretString::from),
        server_address: resolved.server_address,
    }))
}

/// Tags a local Docker image with `target_repository:target_tag`.
pub async fn tag_image(
    client: &DockerClient,
    source_image: &str,
    target_repository: &str,
    target_tag: &str,
) -> KeelResult<String> {
    let valid_source = validate_image_token("Source image", source_image)?;
    let valid_repo = validate_image_token("Target repository", target_repository)?;
    let valid_tag = validate_image_token("Target tag", target_tag)?;

    let options = TagImageOptions {
        repo: valid_repo.to_string(),
        tag: valid_tag.to_string(),
    };

    tokio::time::timeout(
        TAG_IMAGE_TIMEOUT,
        client.docker().tag_image(valid_source, Some(options)),
    )
    .await
    .map_err(|_| {
        KeelError::new(
            "IMAGE_TAG_TIMEOUT",
            format!(
                "Timed out tagging '{valid_source}' as '{valid_repo}:{valid_tag}' after {}s",
                TAG_IMAGE_TIMEOUT.as_secs()
            ),
        )
    })?
    .map_err(|err| map_bollard_error("tag_image", err))?;

    let target_ref = format!("{valid_repo}:{valid_tag}");
    info!(source = %valid_source, target = %target_ref, "Tagged Docker image");
    Ok(target_ref)
}

struct ThrottleState {
    last_emit: HashMap<String, (Instant, String)>,
}

impl ThrottleState {
    fn new() -> Self {
        Self {
            last_emit: HashMap::new(),
        }
    }

    fn should_emit(&mut self, layer_id: Option<&str>, status: &str) -> bool {
        let Some(id) = layer_id else {
            return true;
        };

        let lower = status.to_ascii_lowercase();
        let is_terminal = lower.contains("pushed")
            || lower.contains("mounted")
            || lower.contains("already exists")
            || lower.contains("digest:");

        let now = Instant::now();
        if let Some((prev_time, prev_status)) = self.last_emit.get(id) {
            if !is_terminal
                && prev_status == status
                && now.duration_since(*prev_time) < PROGRESS_THROTTLE_INTERVAL
            {
                return false;
            }
        }

        if self.last_emit.len() >= MAX_TRACKED_LAYERS && !self.last_emit.contains_key(id) {
            self.last_emit.clear();
        }
        self.last_emit
            .insert(id.to_string(), (now, status.to_string()));
        true
    }
}

/// Tags (when needed) and pushes a local image to a container registry via `bollard`,
/// streaming throttled layer progress updates and supporting timeout + cancellation.
pub async fn push_image<F>(
    client: &DockerClient,
    request: &PushImageRequest,
    auth: Option<&ResolvedPushAuth>,
    cancel_token: CancellationToken,
    mut on_progress: F,
) -> KeelResult<PushImageResult>
where
    F: FnMut(PushProgressEvent),
{
    let valid_source = validate_image_token("Source image", &request.source_image)?;
    let valid_repo = validate_image_token("Target repository", &request.target_repository)?;
    let valid_tag = validate_image_token("Target tag", &request.target_tag)?;
    let target_ref = format!("{valid_repo}:{valid_tag}");
    let push_id = request
        .push_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| Uuid::new_v4().to_string(), ToString::to_string);

    if valid_source != target_ref {
        tag_image(client, valid_source, valid_repo, valid_tag).await?;
    }

    // Docker Engine requires X-Registry-Auth header on push (empty JSON {} for anonymous LAN registries).
    let credentials = Some(auth.map_or_else(
        DockerCredentials::default,
        ResolvedPushAuth::to_bollard_credentials,
    ));

    let options = PushImageOptions {
        tag: valid_tag.to_string(),
    };

    let mut stream = client
        .docker()
        .push_image(valid_repo, Some(options), credentials);

    let mut events_received = 0usize;
    let mut digest: Option<String> = None;
    let mut throttle = ThrottleState::new();

    loop {
        let next_item = tokio::select! {
            () = cancel_token.cancelled() => {
                debug!(target = %target_ref, "Image push cancelled via CancellationToken");
                return Err(KeelError::new(
                    "IMAGE_PUSH_CANCELLED",
                    format!("Image push for '{target_ref}' was cancelled"),
                ));
            }
            chunk = tokio::time::timeout(PUSH_STREAM_CHUNK_TIMEOUT, stream.next()) => {
                match chunk {
                    Ok(item) => item,
                    Err(_) => {
                        return Err(KeelError::new(
                            "IMAGE_PUSH_TIMEOUT",
                            format!(
                                "Timed out waiting for registry response while pushing '{target_ref}'"
                            ),
                        ));
                    }
                }
            }
        };

        let Some(item) = next_item else {
            break;
        };

        let info_msg = item.map_err(|err| map_push_error(&target_ref, &err.to_string()))?;

        if let Some(stream_err) = info_msg.error {
            return Err(map_push_error(&target_ref, &stream_err));
        }

        events_received += 1;

        let status = info_msg.status.unwrap_or_default();
        if digest.is_none() {
            if let Some(idx) = status.find("digest: ") {
                let after = &status[idx + "digest: ".len()..];
                if let Some(tok) = after.split_whitespace().next() {
                    if !tok.is_empty() {
                        digest = Some(tok.to_string());
                    }
                }
            }
        }

        let layer_key = if status.is_empty() {
            None
        } else {
            Some(status.as_str())
        };
        if throttle.should_emit(layer_key, &status) {
            let (current, total) = info_msg
                .progress_detail
                .map_or((None, None), |d| (d.current, d.total));

            on_progress(PushProgressEvent {
                push_id: push_id.clone(),
                id: None,
                status,
                progress: info_msg.progress,
                current,
                total,
            });
        }
    }

    info!(
        source = %valid_source,
        target = %target_ref,
        events_received,
        "Completed image push"
    );

    Ok(PushImageResult {
        source_image: valid_source.to_string(),
        target_ref,
        digest,
        events_received,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::registry_auth::{InMemorySecretStore, RegistryLoginInput};
    use std::sync::Arc;

    #[test]
    fn maps_https_required_cert_untrusted_and_unauthorized_errors() {
        let https_err = map_push_error(
            "192.168.1.50:5000/oms-api:v1.2.3",
            "Get \"https://192.168.1.50:5000/v2/\": http: server gave HTTP response to HTTPS client",
        );
        assert_eq!(https_err.code, "REGISTRY_HTTPS_REQUIRED");
        assert!(https_err.message.contains("192.168.1.50:5000"));
        assert!(https_err.message.contains("insecure-registries"));

        let cert_err = map_push_error(
            "registry.office.local:5000/oms-api:v1.2.3",
            "Post \"https://registry.office.local:5000/v2/\": tls: failed to verify certificate: x509: certificate signed by unknown authority",
        );
        assert_eq!(cert_err.code, "REGISTRY_CERT_UNTRUSTED");
        assert!(cert_err.message.contains("registry.office.local:5000"));

        let auth_err = map_push_error(
            "ghcr.io/org/oms-api:v1.2.3",
            "unauthorized: authentication required",
        );
        assert_eq!(auth_err.code, "REGISTRY_UNAUTHORIZED");
        assert!(auth_err
            .message
            .contains("Settings -> Container Registries"));

        let generic_err = map_push_error("192.168.1.50:5000/oms-api:v1", "connection refused");
        assert_eq!(generic_err.code, "IMAGE_PUSH_FAILED");
    }

    #[test]
    fn resolved_push_auth_redacts_secret_in_debug_and_resolves_from_manager() {
        let dir = std::env::temp_dir().join(format!("keel-push-auth-test-{}", Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&dir);
        let store = Arc::new(InMemorySecretStore::default());
        let manager = RegistryAuthManager::with_store(&dir, store);

        let secret_val = "super_secret_oms_push_token_9876";
        let profile = manager
            .login(&RegistryLoginInput {
                server_address: "192.168.1.50:5000".to_string(),
                username: "oms-deployer".to_string(),
                secret: secret_val.to_string(),
                label: Some("OMS LAN Registry".to_string()),
            })
            .expect("login ok");

        let resolved = resolve_push_credentials(&manager, "192.168.1.50:5000/oms-api", None)
            .expect("resolve ok")
            .expect("credentials found");

        let dbg = format!("{resolved:?}");
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains(secret_val));
        assert_eq!(resolved.username.as_deref(), Some("oms-deployer"));

        let by_id = resolve_push_credentials(
            &manager,
            "other.local:5000/oms-api",
            Some(profile.id.as_str()),
        )
        .expect("resolve by id ok")
        .expect("credentials found by id");
        assert_eq!(by_id.server_address.as_deref(), Some("192.168.1.50:5000"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validates_image_tokens_rejecting_empty_whitespace_and_control_chars() {
        assert_eq!(
            validate_image_token("Repo", " 192.168.1.50:5000/oms-api ").expect("valid"),
            "192.168.1.50:5000/oms-api"
        );
        assert!(validate_image_token("Repo", "").is_err());
        assert!(validate_image_token("Repo", "bad repo").is_err());
        assert!(validate_image_token("Tag", "v1\n2").is_err());
    }

    #[test]
    fn cancellation_registry_registers_and_cancels_tokens() {
        let reg = PushCancellationRegistry::default();
        let token = reg.register("push-1");
        assert!(!token.is_cancelled());
        assert!(reg.cancel("push-1"));
        assert!(token.is_cancelled());
        assert!(!reg.cancel("push-1"));
    }
}
