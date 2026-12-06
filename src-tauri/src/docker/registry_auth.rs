use crate::contracts::{KeelError, KeelResult, RegistryProfile};
use crate::docker::images_volumes::RegistryAuth;
use crate::state::AppState;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use bollard::auth::DockerCredentials;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::State;
use tracing::info;
use uuid::Uuid;

pub const KEYRING_SERVICE_NAME: &str = "keel.docker.registry";
pub const DOCKER_HUB_SERVER: &str = "https://index.docker.io/v1/";
const REGISTRIES_FILE_NAME: &str = "registries.json";

/// Input payload for signing into a container registry.
/// Custom `Debug` implementation guarantees the secret is never logged.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryLoginInput {
    pub server_address: String,
    pub username: String,
    pub secret: String,
    pub label: Option<String>,
}

impl std::fmt::Debug for RegistryLoginInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistryLoginInput")
            .field("server_address", &self.server_address)
            .field("username", &self.username)
            .field("secret", &"<redacted>")
            .field("label", &self.label)
            .finish()
    }
}

/// Persisted non-secret metadata record stored in `registries.json`.
/// Secrets are NEVER included in this struct or written to disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredRegistryMetadata {
    id: String,
    server_address: String,
    username: String,
    label: String,
}

/// Secret backend abstraction: backed by Windows Credential Manager (`keyring`) in production
/// and an in-memory store in headless CI unit tests.
pub trait RegistrySecretStore: Send + Sync {
    fn set_secret(&self, account: &str, secret: &str) -> KeelResult<()>;
    fn get_secret(&self, account: &str) -> KeelResult<Option<SecretString>>;
    fn delete_secret(&self, account: &str) -> KeelResult<()>;
}

/// Production secret store backed by OS Credential Manager (`keyring` / `WinCred` on Windows).
#[derive(Debug, Default, Clone)]
pub struct KeyringSecretStore {
    service: String,
}

impl KeyringSecretStore {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }

    fn entry(&self, account: &str) -> KeelResult<keyring::Entry> {
        keyring::Entry::new(&self.service, account).map_err(|err| {
            KeelError::with_detail(
                "KEYRING_INIT_FAILED",
                "Failed to access Windows Credential Manager entry",
                err.to_string(),
            )
        })
    }
}

impl RegistrySecretStore for KeyringSecretStore {
    fn set_secret(&self, account: &str, secret: &str) -> KeelResult<()> {
        let entry = self.entry(account)?;
        entry.set_password(secret).map_err(|err| {
            KeelError::with_detail(
                "KEYRING_WRITE_FAILED",
                "Failed to store registry credential in Windows Credential Manager",
                err.to_string(),
            )
        })
    }

    fn get_secret(&self, account: &str) -> KeelResult<Option<SecretString>> {
        let entry = self.entry(account)?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(SecretString::from(secret))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(KeelError::with_detail(
                "KEYRING_READ_FAILED",
                "Failed to read registry credential from Windows Credential Manager",
                err.to_string(),
            )),
        }
    }

    fn delete_secret(&self, account: &str) -> KeelResult<()> {
        let entry = self.entry(account)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(KeelError::with_detail(
                "KEYRING_DELETE_FAILED",
                "Failed to delete registry credential from Windows Credential Manager",
                err.to_string(),
            )),
        }
    }
}

/// In-memory secret store for deterministic headless CI tests.
#[derive(Debug, Default, Clone)]
pub struct InMemorySecretStore {
    secrets: Arc<Mutex<HashMap<String, SecretString>>>,
}

impl RegistrySecretStore for InMemorySecretStore {
    fn set_secret(&self, account: &str, secret: &str) -> KeelResult<()> {
        let mut guard = self.secrets.lock().map_err(|_| {
            KeelError::new(
                "KEYRING_LOCK_POISONED",
                "In-memory secret store lock was poisoned",
            )
        })?;
        guard.insert(account.to_string(), SecretString::from(secret));
        Ok(())
    }

    fn get_secret(&self, account: &str) -> KeelResult<Option<SecretString>> {
        let guard = self.secrets.lock().map_err(|_| {
            KeelError::new(
                "KEYRING_LOCK_POISONED",
                "In-memory secret store lock was poisoned",
            )
        })?;
        Ok(guard.get(account).cloned())
    }

    fn delete_secret(&self, account: &str) -> KeelResult<()> {
        let mut guard = self.secrets.lock().map_err(|_| {
            KeelError::new(
                "KEYRING_LOCK_POISONED",
                "In-memory secret store lock was poisoned",
            )
        })?;
        guard.remove(account);
        Ok(())
    }
}

/// Normalizes a user-provided registry host into a canonical server address.
pub fn normalize_server_address(raw: &str) -> KeelResult<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(KeelError::new(
            "INVALID_REGISTRY_SERVER",
            "Registry server address cannot be empty",
        ));
    }

    let lowered = trimmed.to_ascii_lowercase();
    if lowered == "docker.io"
        || lowered == "index.docker.io"
        || lowered == "registry-1.docker.io"
        || lowered == "https://index.docker.io/v1"
        || lowered == "https://registry-1.docker.io"
    {
        return Ok(DOCKER_HUB_SERVER.to_string());
    }

    let host_only = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);

    if host_only.is_empty() || host_only.chars().any(char::is_whitespace) {
        return Err(KeelError::new(
            "INVALID_REGISTRY_SERVER",
            "Registry server address contains invalid whitespace or empty host",
        ));
    }

    Ok(host_only.to_ascii_lowercase())
}

/// Derives a friendly display label when the user leaves the label blank.
pub fn default_registry_label(server_address: &str) -> String {
    if server_address == DOCKER_HUB_SERVER {
        return "Docker Hub".to_string();
    }
    if server_address.eq_ignore_ascii_case("ghcr.io") {
        return "GitHub Container Registry".to_string();
    }
    if server_address.eq_ignore_ascii_case("gcr.io") {
        return "Google Container Registry".to_string();
    }
    server_address.to_string()
}

/// Formats the `WinCred` account key for a profile.
pub fn keyring_account_key(profile_id: &str) -> String {
    format!("registry:{profile_id}")
}

/// Detects whether a Docker error indicates a 401 Unauthorized / registry auth failure.
pub fn is_registry_unauthorized_message(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    lowered.contains("unauthorized")
        || lowered.contains("authentication required")
        || lowered.contains("no basic auth credentials")
        || lowered.contains("pull access denied")
        || lowered.contains("denied: requested access to the resource is denied")
        || lowered.contains("status_code: 401")
        || lowered.contains("401 unauthorized")
}

/// Maps a 401/auth failure into a structured `KeelError` without ever including credentials.
pub fn map_registry_unauthorized_error(image_or_server: &str, detail: &str) -> KeelError {
    KeelError::with_detail(
        "REGISTRY_UNAUTHORIZED",
        format!(
            "Authentication required for '{image_or_server}'. Sign in via Settings -> Container Registries."
        ),
        detail,
    )
}

/// Encodes one or more [`RegistryAuth`] entries into Docker's base64-encoded `X-Registry-Config`
/// header value (`{ "<server>": { "username": ..., "password": ... } }`).
pub fn encode_registry_config_map(entries: &[RegistryAuth]) -> KeelResult<String> {
    let mut payload = HashMap::new();
    for entry in entries {
        let server = entry
            .server_address
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DOCKER_HUB_SERVER);

        payload.insert(
            server.to_string(),
            serde_json::json!({
                "username": entry.username,
                "password": entry.password,
                "identitytoken": entry.identity_token,
                "registrytoken": entry.registry_token,
            }),
        );
    }

    let serialized = serde_json::to_vec(&payload).map_err(|err| {
        KeelError::with_detail(
            "REGISTRY_AUTH_ENCODE_FAILED",
            "Failed to encode X-Registry-Config header",
            err.to_string(),
        )
    })?;
    Ok(BASE64_STANDARD.encode(serialized))
}

/// Manages non-secret registry profiles on disk + secrets in Windows Credential Manager.
pub struct RegistryAuthManager {
    data_dir: PathBuf,
    secret_store: Arc<dyn RegistrySecretStore>,
}

impl RegistryAuthManager {
    pub fn new_wincred(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            secret_store: Arc::new(KeyringSecretStore::new(KEYRING_SERVICE_NAME)),
        }
    }

    pub fn with_store(
        data_dir: impl Into<PathBuf>,
        secret_store: Arc<dyn RegistrySecretStore>,
    ) -> Self {
        Self {
            data_dir: data_dir.into(),
            secret_store,
        }
    }

    pub fn metadata_path(&self) -> PathBuf {
        self.data_dir.join(REGISTRIES_FILE_NAME)
    }

    fn load_metadata(&self) -> KeelResult<Vec<StoredRegistryMetadata>> {
        let path = self.metadata_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let raw = std::fs::read_to_string(&path).map_err(|err| {
            KeelError::with_detail(
                "REGISTRY_METADATA_READ_FAILED",
                "Failed to read registry profiles metadata",
                err.to_string(),
            )
        })?;
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        serde_json::from_str(&raw).map_err(|err| {
            KeelError::with_detail(
                "REGISTRY_METADATA_CORRUPT",
                "Registry profiles metadata file is malformed",
                err.to_string(),
            )
        })
    }

    fn save_metadata(&self, records: &[StoredRegistryMetadata]) -> KeelResult<()> {
        let path = self.metadata_path();
        let json = serde_json::to_string_pretty(records).map_err(|err| {
            KeelError::with_detail(
                "REGISTRY_METADATA_ENCODE_FAILED",
                "Failed to serialize registry profiles metadata",
                err.to_string(),
            )
        })?;
        crate::config::write_string_atomic(
            &path,
            &json,
            "REGISTRY_METADATA",
            "registry profiles metadata",
        )
    }

    /// Lists all configured registry profiles and checks whether each has a stored `WinCred` secret.
    pub fn list_profiles(&self) -> KeelResult<Vec<RegistryProfile>> {
        let records = self.load_metadata()?;
        let mut profiles = Vec::with_capacity(records.len());
        for rec in records {
            let account = keyring_account_key(&rec.id);
            let has_stored_secret = self
                .secret_store
                .get_secret(&account)
                .ok()
                .flatten()
                .is_some_and(|s| !s.expose_secret().is_empty());

            profiles.push(RegistryProfile {
                id: rec.id,
                server_address: rec.server_address,
                username: rec.username,
                label: rec.label,
                has_stored_secret,
            });
        }
        Ok(profiles)
    }

    /// Stores a registry credential in Windows Credential Manager and updates non-secret metadata.
    /// Never writes the password/PAT to disk or logs.
    pub fn login(&self, input: &RegistryLoginInput) -> KeelResult<RegistryProfile> {
        let server_address = normalize_server_address(&input.server_address)?;
        let username = input.username.trim().to_string();
        if username.is_empty() {
            return Err(KeelError::new(
                "INVALID_REGISTRY_USERNAME",
                "Registry username cannot be empty",
            ));
        }
        if input.secret.trim().is_empty() {
            return Err(KeelError::new(
                "INVALID_REGISTRY_SECRET",
                "Registry password or personal access token cannot be empty",
            ));
        }

        let label = input
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || default_registry_label(&server_address),
                ToString::to_string,
            );

        let mut records = self.load_metadata()?;
        let profile_id = if let Some(existing) = records.iter_mut().find(|r| {
            r.server_address.eq_ignore_ascii_case(&server_address)
                && r.username.eq_ignore_ascii_case(&username)
        }) {
            existing.label.clone_from(&label);
            existing.id.clone()
        } else {
            let new_id = Uuid::new_v4().to_string();
            records.push(StoredRegistryMetadata {
                id: new_id.clone(),
                server_address: server_address.clone(),
                username: username.clone(),
                label: label.clone(),
            });
            new_id
        };

        let account = keyring_account_key(&profile_id);
        self.secret_store.set_secret(&account, &input.secret)?;
        self.save_metadata(&records)?;

        info!(
            profile_id = %profile_id,
            server = %server_address,
            username = %username,
            "Stored registry credentials in OS credential manager"
        );

        Ok(RegistryProfile {
            id: profile_id,
            server_address,
            username,
            label,
            has_stored_secret: true,
        })
    }

    /// Deletes a registry credential from Windows Credential Manager and removes its profile.
    pub fn logout(&self, profile_id: &str) -> KeelResult<()> {
        let trimmed = profile_id.trim();
        if trimmed.is_empty() {
            return Err(KeelError::new(
                "INVALID_REGISTRY_ID",
                "Registry profile ID cannot be empty",
            ));
        }

        let mut records = self.load_metadata()?;
        let before_len = records.len();
        records.retain(|r| r.id != trimmed);

        let account = keyring_account_key(trimmed);
        self.secret_store.delete_secret(&account)?;

        if records.len() != before_len {
            self.save_metadata(&records)?;
        }

        info!(profile_id = %trimmed, "Removed registry credentials from OS credential manager");
        Ok(())
    }

    /// Resolves all stored credentials for injection into Docker `build_image` (`X-Registry-Config`).
    pub fn resolve_all_credentials(&self) -> KeelResult<HashMap<String, DockerCredentials>> {
        let records = self.load_metadata()?;
        let mut map = HashMap::new();
        for rec in records {
            let account = keyring_account_key(&rec.id);
            if let Some(secret) = self.secret_store.get_secret(&account)? {
                let raw_secret = secret.expose_secret();
                if !raw_secret.is_empty() {
                    let auth = RegistryAuth {
                        username: Some(rec.username.clone()),
                        password: Some(raw_secret.to_string()),
                        server_address: Some(rec.server_address.clone()),
                        identity_token: None,
                        registry_token: None,
                    };
                    map.insert(rec.server_address.clone(), auth.to_bollard_credentials());
                }
            }
        }
        Ok(map)
    }

    /// Resolves a single [`RegistryAuth`] matching an image reference or server address.
    pub fn resolve_auth_for_server(
        &self,
        server_or_image: &str,
    ) -> KeelResult<Option<RegistryAuth>> {
        let target_server = extract_registry_server(server_or_image);
        let records = self.load_metadata()?;
        let matched = records
            .into_iter()
            .find(|r| r.server_address.eq_ignore_ascii_case(&target_server));

        let Some(rec) = matched else {
            return Ok(None);
        };

        let account = keyring_account_key(&rec.id);
        let Some(secret) = self.secret_store.get_secret(&account)? else {
            return Ok(None);
        };
        let raw_secret = secret.expose_secret();
        if raw_secret.is_empty() {
            return Ok(None);
        }

        Ok(Some(RegistryAuth {
            username: Some(rec.username),
            password: Some(raw_secret.to_string()),
            server_address: Some(rec.server_address),
            identity_token: None,
            registry_token: None,
        }))
    }
}

/// Extracts the registry host from an image reference (e.g. `ghcr.io/org/app:1.0` -> `ghcr.io`,
/// `nginx:alpine` -> `https://index.docker.io/v1/`).
pub fn extract_registry_server(image_ref: &str) -> String {
    let trimmed = image_ref.trim();
    if let Some((first, _rest)) = trimmed.split_once('/') {
        if first.contains('.') || first.contains(':') || first == "localhost" {
            return normalize_server_address(first).unwrap_or_else(|_| first.to_ascii_lowercase());
        }
    }
    DOCKER_HUB_SERVER.to_string()
}

// ============================================================================
// Tauri IPC Commands
// ============================================================================

#[tauri::command]
pub async fn registry_list_profiles(
    state: State<'_, AppState>,
) -> KeelResult<Vec<RegistryProfile>> {
    let data_dir = state.data_dir.clone();
    tokio::task::spawn_blocking(move || RegistryAuthManager::new_wincred(&data_dir).list_profiles())
        .await
        .map_err(|err| {
            KeelError::with_detail(
                "REGISTRY_TASK_FAILED",
                "Failed to run registry profile list task",
                err.to_string(),
            )
        })?
}

#[tauri::command]
pub async fn registry_login(
    state: State<'_, AppState>,
    input: RegistryLoginInput,
) -> KeelResult<RegistryProfile> {
    let data_dir = state.data_dir.clone();
    tokio::task::spawn_blocking(move || RegistryAuthManager::new_wincred(&data_dir).login(&input))
        .await
        .map_err(|err| {
            KeelError::with_detail(
                "REGISTRY_TASK_FAILED",
                "Failed to run registry login task",
                err.to_string(),
            )
        })?
}

#[tauri::command]
pub async fn registry_logout(state: State<'_, AppState>, profile_id: String) -> KeelResult<()> {
    let data_dir = state.data_dir.clone();
    tokio::task::spawn_blocking(move || {
        RegistryAuthManager::new_wincred(&data_dir).logout(&profile_id)
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "REGISTRY_TASK_FAILED",
            "Failed to run registry logout task",
            err.to_string(),
        )
    })?
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(suffix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "keel-registry-auth-test-{}-{}",
            suffix,
            Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn login_get_logout_roundtrip_never_writes_secret_to_disk() {
        let dir = temp_test_dir("roundtrip");
        let store = Arc::new(InMemorySecretStore::default());
        let manager = RegistryAuthManager::with_store(&dir, store.clone());

        let secret_token = "ghp_superSecretToken_9988776655";
        let profile = manager
            .login(&RegistryLoginInput {
                server_address: "ghcr.io".to_string(),
                username: "octocat".to_string(),
                secret: secret_token.to_string(),
                label: None,
            })
            .expect("login succeeds");

        assert_eq!(profile.server_address, "ghcr.io");
        assert_eq!(profile.username, "octocat");
        assert_eq!(profile.label, "GitHub Container Registry");
        assert!(profile.has_stored_secret);

        // Verify registries.json on disk contains metadata but NEVER the secret
        let raw_json = std::fs::read_to_string(manager.metadata_path()).expect("read metadata");
        assert!(raw_json.contains("ghcr.io"));
        assert!(raw_json.contains("octocat"));
        assert!(
            !raw_json.contains(secret_token),
            "secret must never be persisted to JSON on disk"
        );

        // Verify resolve_auth_for_server retrieves the secret from the secret store
        let resolved = manager
            .resolve_auth_for_server("ghcr.io/my-org/api:latest")
            .expect("resolve auth")
            .expect("auth present");
        assert_eq!(resolved.username.as_deref(), Some("octocat"));
        assert_eq!(resolved.password.as_deref(), Some(secret_token));

        // Verify logout removes both secret and metadata
        manager.logout(&profile.id).expect("logout succeeds");
        let after_list = manager.list_profiles().expect("list profiles");
        assert_eq!(after_list, []);
        assert!(store
            .get_secret(&keyring_account_key(&profile.id))
            .expect("read store")
            .is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn debug_formatting_redacts_registry_secrets() {
        let input = RegistryLoginInput {
            server_address: "docker.io".to_string(),
            username: "devuser".to_string(),
            secret: "dckr_pat_doNotLeak12345".to_string(),
            label: Some("Docker Hub".to_string()),
        };
        let rendered = format!("{input:?}");
        assert!(rendered.contains("<redacted>"));
        assert!(!rendered.contains("dckr_pat_doNotLeak12345"));
    }

    #[test]
    fn normalizes_docker_hub_and_custom_registry_hosts() {
        assert_eq!(
            normalize_server_address("docker.io").expect("docker.io"),
            DOCKER_HUB_SERVER
        );
        assert_eq!(
            normalize_server_address("https://ghcr.io/").expect("ghcr.io"),
            "ghcr.io"
        );
        assert_eq!(
            normalize_server_address("registry.internal.local:5000").expect("custom"),
            "registry.internal.local:5000"
        );
        assert!(normalize_server_address("   ").is_err());
        assert!(normalize_server_address("bad host name").is_err());
    }

    #[test]
    fn extracts_registry_server_from_image_reference() {
        assert_eq!(extract_registry_server("nginx:alpine"), DOCKER_HUB_SERVER);
        assert_eq!(
            extract_registry_server("library/postgres:16"),
            DOCKER_HUB_SERVER
        );
        assert_eq!(
            extract_registry_server("ghcr.io/keel-dev/app:v2"),
            "ghcr.io"
        );
        assert_eq!(
            extract_registry_server("localhost:5000/my-service:dev"),
            "localhost:5000"
        );
    }

    #[test]
    fn encodes_x_registry_config_header_for_multiple_registries() {
        let header = encode_registry_config_map(&[
            RegistryAuth {
                username: Some("alice".to_string()),
                password: Some("pat-1".to_string()),
                server_address: Some("ghcr.io".to_string()),
                identity_token: None,
                registry_token: None,
            },
            RegistryAuth {
                username: Some("bob".to_string()),
                password: Some("pat-2".to_string()),
                server_address: None,
                identity_token: None,
                registry_token: None,
            },
        ])
        .expect("encode header");

        let decoded = BASE64_STANDARD.decode(&header).expect("decode base64");
        let parsed: serde_json::Value = serde_json::from_slice(&decoded).expect("parse json");
        assert_eq!(parsed["ghcr.io"]["username"], "alice");
        assert_eq!(parsed["ghcr.io"]["password"], "pat-1");
        assert_eq!(parsed[DOCKER_HUB_SERVER]["username"], "bob");
    }

    #[test]
    fn detects_registry_401_unauthorized_errors() {
        assert!(is_registry_unauthorized_message(
            "pull access denied for ghcr.io/org/private, repository does not exist or may require 'docker login': denied: requested access to the resource is denied"
        ));
        assert!(is_registry_unauthorized_message(
            "Head https://ghcr.io/v2/org/app/manifests/latest: unauthorized"
        ));
        assert!(!is_registry_unauthorized_message(
            "context deadline exceeded"
        ));

        let err = map_registry_unauthorized_error("ghcr.io/org/app", "401 unauthorized");
        assert_eq!(err.code, "REGISTRY_UNAUTHORIZED");
        assert!(err.message.contains("Settings -> Container Registries"));
    }
}
