mod commands;
pub mod discovery;
pub mod import;
pub mod libsql_http;
pub mod mongo_ops;
mod read_only;
pub mod schema_crud;
pub mod secrets;
pub mod sql_console;
pub mod wsl_tunnel;

use crate::contracts::{
    DbCellValue, DbConnectionProfile, DbConnectionSource, DbEngine, DbHealthStatus, KeelError,
    KeelResult, SslMode,
};
use crate::databases::discovery::{
    default_port_for_engine, discover_docker_databases, DiscoveredConnection,
};
use crate::databases::import::ImportCancelRegistry;
use crate::databases::schema_crud::{
    connect_pool, ping_pool, validate_and_load_ca_cert, ActiveDbPool, SortDirection,
};
use crate::databases::secrets::DbSecretStore;
use crate::databases::sql_console::{SqlHistoryStore, SqlSessionRegistry};
use crate::databases::wsl_tunnel::{
    is_tcp_directly_reachable, start_container_db_tunnel, DbContainerTunnel,
};
use crate::docker::{
    active_wsl_bridge_distro, discover_docker_wsl_distro, start_container, DockerClient,
};
pub use commands::*;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::RwLock;
use tracing::{info, warn};
use uuid::Uuid;

const MANUAL_CONNECTIONS_FILE: &str = "db_connections.json";
const CONTAINER_START_POLL_ATTEMPTS: u32 = 15;
const CONTAINER_START_POLL_DELAY_MS: u64 = 1000;

/// Outcome of resolving an active pool after running a lightweight health check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolHealthOutcome {
    Healthy,
    Reconnected,
}

/// Payload for creating or updating a manual database connection profile.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualConnectionInput {
    pub id: Option<String>,
    pub name: String,
    pub engine: DbEngine,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub username: String,
    pub password: Option<String>,
    #[serde(default)]
    pub ssl_mode: SslMode,
    #[serde(default)]
    pub ca_cert_path: Option<String>,
}

impl fmt::Debug for ManualConnectionInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManualConnectionInput")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("engine", &self.engine)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("ssl_mode", &self.ssl_mode)
            .field("ca_cert_path", &self.ca_cert_path)
            .finish()
    }
}

/// Request payload for inserting a new row via Draft-Before-Commit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbInsertRowRequest {
    pub connection_id: String,
    pub schema: String,
    pub table: String,
    pub values: HashMap<String, DbCellValue>,
}

/// Request payload for updating an existing row keyed by primary key(s).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbUpdateRowRequest {
    pub connection_id: String,
    pub schema: String,
    pub table: String,
    pub primary_keys: HashMap<String, DbCellValue>,
    pub updates: HashMap<String, DbCellValue>,
}

/// Request payload for deleting an existing row keyed by primary key(s).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbDeleteRowRequest {
    pub connection_id: String,
    pub schema: String,
    pub table: String,
    pub primary_keys: HashMap<String, DbCellValue>,
}

/// Request payload for atomically deleting multiple rows keyed by their primary key(s).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbBulkDeleteRowsRequest {
    pub connection_id: String,
    pub schema: String,
    pub table: String,
    pub rows: Vec<HashMap<String, DbCellValue>>,
}

/// Request payload for exporting rows to RFC 4180 CSV.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbExportCsvRequest {
    pub connection_id: String,
    pub schema: String,
    pub table: String,
    pub where_clause: Option<String>,
    pub sort_column: Option<String>,
    pub sort_direction: Option<SortDirection>,
    pub limit: Option<u32>,
}

/// Runtime manager for Database Studio connections, secrets, and active pools.
///
/// Secrets are kept in an isolated map with redacted `Debug` output and are
/// never serialized into `DbConnectionProfile` or written to logs.
pub struct DatabaseManager {
    data_dir: String,
    manual_profiles: RwLock<Vec<DbConnectionProfile>>,
    discovered_profiles: RwLock<Vec<DbConnectionProfile>>,
    secrets: RwLock<HashMap<String, SecretString>>,
    secret_store: DbSecretStore,
    active_pools: RwLock<HashMap<String, Arc<ActiveDbPool>>>,
    active_tunnels: StdMutex<HashMap<String, DbContainerTunnel>>,
    reconnect_lock: tokio::sync::Mutex<()>,
    read_only_keys: RwLock<HashSet<String>>,
    pub sql_sessions: SqlSessionRegistry,
    pub sql_history: SqlHistoryStore,
    pub import_cancels: ImportCancelRegistry,
}

impl fmt::Debug for DatabaseManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatabaseManager")
            .field("data_dir", &self.data_dir)
            .field("secrets", &"<redacted>")
            .field("secret_store", &self.secret_store)
            .finish_non_exhaustive()
    }
}

impl DatabaseManager {
    pub fn new(data_dir: String) -> Self {
        Self::with_secret_store(data_dir, DbSecretStore::new_wincred())
    }

    pub fn with_secret_store(data_dir: String, secret_store: DbSecretStore) -> Self {
        let read_only_keys = read_only::load_keys(&data_dir);
        let mut loaded = load_manual_profiles_from_disk(&data_dir);
        for profile in &mut loaded {
            profile.read_only = read_only_keys.contains(&read_only::stable_key(profile));
        }
        let sql_history = SqlHistoryStore::new(&data_dir);
        Self {
            data_dir,
            manual_profiles: RwLock::new(loaded),
            discovered_profiles: RwLock::new(Vec::new()),
            secrets: RwLock::new(HashMap::new()),
            secret_store,
            active_pools: RwLock::new(HashMap::new()),
            active_tunnels: StdMutex::new(HashMap::new()),
            reconnect_lock: tokio::sync::Mutex::new(()),
            read_only_keys: RwLock::new(read_only_keys),
            sql_sessions: SqlSessionRegistry::new(),
            sql_history,
            import_cancels: ImportCancelRegistry::new(),
        }
    }

    /// Refreshes auto-discovered Docker DB containers and merges with saved manual profiles.
    pub async fn list_connections(
        &self,
        docker_client: Option<&DockerClient>,
    ) -> KeelResult<Vec<DbConnectionProfile>> {
        let docker_discovered = self.refresh_docker_discovery(docker_client).await;
        let manual = self.manual_profiles.read().await.clone();

        let mut all = Vec::with_capacity(docker_discovered.len() + manual.len());
        all.extend(docker_discovered);
        all.extend(manual);
        Ok(all)
    }

    async fn refresh_docker_discovery(
        &self,
        docker_client: Option<&DockerClient>,
    ) -> Vec<DbConnectionProfile> {
        let Some(client) = docker_client else {
            warn!("Docker Engine unavailable during DB discovery; returning cached and manual connections only");
            return self.discovered_profiles.read().await.clone();
        };

        match discover_docker_databases(client).await {
            Ok(discovered) => self.ingest_discovered(discovered).await,
            Err(err) => {
                warn!(error = %err, "Failed to discover Docker database containers");
                self.discovered_profiles.read().await.clone()
            }
        }
    }

    async fn ingest_discovered(
        &self,
        discovered: Vec<DiscoveredConnection>,
    ) -> Vec<DbConnectionProfile> {
        let mut profiles = Vec::with_capacity(discovered.len());
        let read_only_keys = self.read_only_keys.read().await.clone();
        let mut secrets = self.secrets.write().await;

        for mut item in discovered {
            item.profile.read_only = read_only_keys.contains(&read_only::stable_key(&item.profile));
            if let Some(pw) = item.secret_password {
                if !pw.is_empty() {
                    secrets.insert(item.profile.id.clone(), SecretString::from(pw));
                }
            }
            profiles.push(item.profile);
        }

        drop(secrets);
        let mut guard = self.discovered_profiles.write().await;
        (*guard).clone_from(&profiles);
        profiles
    }

    /// Saves or updates a manual connection profile.
    pub async fn save_manual_connection(
        &self,
        input: ManualConnectionInput,
    ) -> KeelResult<DbConnectionProfile> {
        let name = input.name.trim().to_string();
        if name.is_empty() {
            return Err(KeelError::new(
                "DB_INVALID_CONFIG",
                "Connection name cannot be empty.",
            ));
        }

        let id = input
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("manual:{}", Uuid::new_v4()), String::from);

        let port = if input.port == 0 && input.engine != DbEngine::Sqlite {
            default_port_for_engine(input.engine)
        } else {
            input.port
        };

        let host = if input.engine == DbEngine::Sqlite {
            "localhost".to_string()
        } else if input.host.trim().is_empty() {
            "127.0.0.1".to_string()
        } else {
            input.host.trim().to_string()
        };

        let ca_cert_path = if input.engine == DbEngine::Sqlite {
            None
        } else {
            input
                .ca_cert_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        };
        if let Some(ref cert_path) = ca_cert_path {
            let _ = validate_and_load_ca_cert(Some(cert_path)).await?;
        }

        let ssl_mode = if input.engine == DbEngine::Sqlite {
            SslMode::Disable
        } else {
            input.ssl_mode
        };

        let existing_had_password = self
            .manual_profiles
            .read()
            .await
            .iter()
            .find(|p| p.id == id)
            .is_some_and(|p| p.has_password);

        let has_password = match input.password {
            Some(ref pw) if !pw.is_empty() => {
                let secret = SecretString::from(pw.clone());
                self.secret_store.set_secret(&id, secret.clone()).await?;
                self.secrets.write().await.insert(id.clone(), secret);
                true
            }
            Some(_) => {
                self.secret_store.delete_secret(&id).await?;
                self.secrets.write().await.remove(&id);
                false
            }
            None => {
                let cached = self.secrets.read().await.contains_key(&id);
                if cached {
                    true
                } else if existing_had_password {
                    if let Some(stored) = self.secret_store.get_secret(&id).await? {
                        self.secrets.write().await.insert(id.clone(), stored);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
        };

        let read_only = self.read_only_keys.read().await.contains(&id);
        let profile = DbConnectionProfile {
            id: id.clone(),
            name,
            engine: input.engine,
            source: DbConnectionSource::Manual,
            host,
            port,
            database: input.database.trim().to_string(),
            username: input.username.trim().to_string(),
            container_id: None,
            container_running: true,
            has_password,
            ssl_mode,
            ca_cert_path,
            read_only,
        };

        let profiles_snapshot = {
            let mut profiles = self.manual_profiles.write().await;
            if let Some(existing) = profiles.iter_mut().find(|p| p.id == id) {
                *existing = profile.clone();
            } else {
                profiles.push(profile.clone());
            }
            profiles.clone()
        };

        let data_dir = self.data_dir.clone();
        match tokio::task::spawn_blocking(move || {
            persist_manual_profiles_to_disk(&data_dir, &profiles_snapshot)
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                warn!(error = %err, "Failed to persist manual DB connections to disk");
            }
            Err(err) => {
                warn!(error = %err, "Manual DB persistence task panicked");
            }
        }

        info!(id = %profile.id, engine = ?profile.engine, "Saved manual database connection");
        Ok(profile)
    }

    /// Deletes a manual connection profile, its stored Credential Manager secret, and any active pool.
    pub async fn delete_manual_connection(&self, connection_id: &str) -> KeelResult<()> {
        let has_stored_secret = self
            .manual_profiles
            .read()
            .await
            .iter()
            .find(|p| p.id == connection_id)
            .is_some_and(|p| p.has_password);

        self.disconnect(connection_id).await?;
        if has_stored_secret {
            self.secret_store.delete_secret(connection_id).await?;
        }
        self.secrets.write().await.remove(connection_id);

        let profiles_snapshot = {
            let mut profiles = self.manual_profiles.write().await;
            let before = profiles.len();
            profiles.retain(|p| p.id != connection_id);
            if profiles.len() == before {
                return Err(KeelError::new(
                    "DB_NOT_FOUND",
                    format!("Manual connection '{connection_id}' was not found."),
                ));
            }
            profiles.clone()
        };

        let data_dir = self.data_dir.clone();
        match tokio::task::spawn_blocking(move || {
            persist_manual_profiles_to_disk(&data_dir, &profiles_snapshot)
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                warn!(error = %err, "Failed to persist manual DB connections after delete");
            }
            Err(err) => {
                warn!(error = %err, "Manual DB persistence task panicked after delete");
            }
        }
        Ok(())
    }

    async fn find_profile(&self, connection_id: &str) -> Option<DbConnectionProfile> {
        if let Some(p) = self
            .discovered_profiles
            .read()
            .await
            .iter()
            .find(|p| p.id == connection_id)
            .cloned()
        {
            return Some(p);
        }
        self.manual_profiles
            .read()
            .await
            .iter()
            .find(|p| p.id == connection_id)
            .cloned()
    }

    /// Turns read-only mode on or off and remembers it, also when a container is recreated.
    ///
    /// An active connection is reopened, because its sessions carry the old setting.
    pub async fn set_read_only(
        &self,
        connection_id: &str,
        read_only: bool,
        docker_client: Option<&DockerClient>,
    ) -> KeelResult<DbConnectionProfile> {
        let mut profile = self.require_profile(connection_id).await?;
        let key = read_only::stable_key(&profile);
        {
            let mut keys = self.read_only_keys.write().await;
            let mut next = keys.clone();
            if read_only {
                next.insert(key);
            } else {
                next.remove(&key);
            }
            read_only::save_keys(&self.data_dir, &next)?;
            *keys = next;
        }
        for profiles in [&self.discovered_profiles, &self.manual_profiles] {
            if let Some(item) = profiles
                .write()
                .await
                .iter_mut()
                .find(|p| p.id == connection_id)
            {
                item.read_only = read_only;
            }
        }
        profile.read_only = read_only;
        info!(id = %profile.id, read_only, "Changed read-only mode of a database connection");

        let connected = self.active_pools.read().await.contains_key(connection_id);
        if connected {
            return self.connect_with_client(connection_id, docker_client).await;
        }
        Ok(profile)
    }

    /// Fails when the connection is read-only. Every command that changes data calls this.
    pub async fn ensure_writable(&self, connection_id: &str, action: &str) -> KeelResult<()> {
        if self.require_profile(connection_id).await?.read_only {
            return Err(read_only::blocked(action));
        }
        Ok(())
    }

    /// Fails when a read-only connection would run anything but reads.
    pub async fn ensure_console_input_allowed(
        &self,
        connection_id: &str,
        sql: &str,
    ) -> KeelResult<()> {
        let profile = self.require_profile(connection_id).await?;
        if !profile.read_only {
            return Ok(());
        }
        read_only::check_console_input(profile.engine, sql)
    }

    async fn require_profile(&self, connection_id: &str) -> KeelResult<DbConnectionProfile> {
        self.find_profile(connection_id).await.ok_or_else(|| {
            KeelError::new(
                "DB_NOT_FOUND",
                format!("Database connection '{connection_id}' was not found."),
            )
        })
    }

    /// Connects to a database profile and caches its pool handle.
    ///
    /// On failure, any previous pool handle for this ID is cleaned up immediately.
    pub async fn connect(&self, connection_id: &str) -> KeelResult<DbConnectionProfile> {
        self.connect_with_client(connection_id, None).await
    }

    pub async fn connect_with_client(
        &self,
        connection_id: &str,
        docker_client: Option<&DockerClient>,
    ) -> KeelResult<DbConnectionProfile> {
        let profile = if let Some(p) = self.find_profile(connection_id).await {
            p
        } else {
            // Attempt one refresh in case a container just appeared
            let _ = self.refresh_docker_discovery(docker_client).await;
            self.find_profile(connection_id).await.ok_or_else(|| {
                KeelError::new(
                    "DB_NOT_FOUND",
                    format!("Database connection '{connection_id}' was not found."),
                )
            })?
        };

        if profile.source == DbConnectionSource::Docker && !profile.container_running {
            return Err(KeelError::new(
                "DB_CONTAINER_STOPPED",
                format!(
                    "Container '{}' is stopped. Start the container before connecting.",
                    profile.name
                ),
            ));
        }

        let password = self.resolve_secret_for_profile(&profile).await?;

        // Clean up any existing pool and tunnel before creating fresh ones
        self.disconnect(connection_id).await?;

        let mut effective_profile = profile.clone();
        let mut opened_tunnel = false;

        if profile.source == DbConnectionSource::Docker && profile.engine != DbEngine::Sqlite {
            let direct_ok =
                is_tcp_directly_reachable(&profile.host, profile.port, Duration::from_millis(350))
                    .await;

            if !direct_ok {
                match self
                    .try_open_container_tunnel(&profile, docker_client)
                    .await
                {
                    Ok(tunnel) => {
                        effective_profile.host = "127.0.0.1".to_string();
                        effective_profile.port = tunnel.local_port;
                        if let Ok(mut guard) = self.active_tunnels.lock() {
                            guard.insert(connection_id.to_string(), tunnel);
                        }
                        opened_tunnel = true;
                    }
                    Err(reason) => {
                        return Err(KeelError::with_detail(
                            "DB_PORT_UNREACHABLE",
                            format!(
                                "Container '{}' is not reachable on {}:{} from Windows.",
                                profile.name, profile.host, profile.port
                            ),
                            format!(
                                "Ensure the container has an active published port (or recreate the Compose stack). WSL2 tunnel fallback detail: {reason}"
                            ),
                        ));
                    }
                }
            }
        }

        let pool = match connect_pool(
            &effective_profile,
            password.as_ref().map(ExposeSecret::expose_secret),
        )
        .await
        {
            Ok(pool) => pool,
            Err(err) => {
                if opened_tunnel {
                    if let Ok(mut guard) = self.active_tunnels.lock() {
                        guard.remove(connection_id);
                    }
                }
                return Err(err);
            }
        };

        self.active_pools
            .write()
            .await
            .insert(connection_id.to_string(), Arc::new(pool));

        info!(
            id = %profile.id,
            engine = ?profile.engine,
            tunneled = opened_tunnel,
            "Connected to database profile"
        );
        Ok(profile)
    }

    async fn try_open_container_tunnel(
        &self,
        profile: &DbConnectionProfile,
        docker_client: Option<&DockerClient>,
    ) -> KeelResult<DbContainerTunnel> {
        let container_id = profile
            .container_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| KeelError::new("INVALID_INPUT", "Container ID missing on profile"))?;
        let client = docker_client.ok_or_else(|| {
            KeelError::new(
                "DOCKER_ENGINE_OFFLINE",
                "Docker Engine client unavailable to inspect container PID",
            )
        })?;

        let inspected = client
            .docker()
            .inspect_container(
                container_id,
                None::<bollard::container::InspectContainerOptions>,
            )
            .await
            .map_err(|err| {
                KeelError::with_detail(
                    "DOCKER_INSPECT_FAILED",
                    format!("Failed inspecting container '{container_id}'"),
                    err.to_string(),
                )
            })?;

        let pid_i64 = inspected
            .state
            .and_then(|s| s.pid)
            .filter(|&p| p > 0)
            .ok_or_else(|| {
                KeelError::new("DB_CONTAINER_STOPPED", "Container has no running Linux PID")
            })?;
        let pid = u32::try_from(pid_i64).map_err(|_| {
            KeelError::new(
                "DB_CONTAINER_PID_INVALID",
                format!("Container PID '{pid_i64}' is out of u32 range"),
            )
        })?;

        let distro = match active_wsl_bridge_distro() {
            Some(d) => d,
            None => tokio::task::spawn_blocking(discover_docker_wsl_distro)
                .await
                .map_err(|err| {
                    KeelError::with_detail(
                        "WSL2_DISCOVERY_FAILED",
                        "WSL2 discovery task failed",
                        err.to_string(),
                    )
                })?
                .ok_or_else(|| {
                    KeelError::new(
                        "WSL2_OFFLINE",
                        "No running Docker-capable WSL2 distro found",
                    )
                })?,
        };

        let container_port = match default_port_for_engine(profile.engine) {
            0 => profile.port,
            p => p,
        };
        start_container_db_tunnel(&distro, pid, container_port).await
    }

    /// Rewrites `profile.host`/`profile.port` to an active local WSL2 tunnel if one is open.
    pub fn apply_tunnel_endpoint(&self, connection_id: &str, profile: &mut DbConnectionProfile) {
        if let Ok(guard) = self.active_tunnels.lock() {
            if let Some(tunnel) = guard.get(connection_id) {
                profile.host = "127.0.0.1".to_string();
                profile.port = tunnel.local_port;
            }
        }
    }

    /// Stops all open WSL2 DB container tunnels cleanly (used on Quit Keel).
    pub fn stop_all_tunnels(&self) {
        if let Ok(mut guard) = self.active_tunnels.lock() {
            for (_, tunnel) in guard.drain() {
                tunnel.stop();
            }
        }
    }

    pub async fn get_profile(&self, connection_id: &str) -> Option<DbConnectionProfile> {
        self.find_profile(connection_id).await
    }

    pub async fn get_secret(&self, connection_id: &str) -> Option<SecretString> {
        if let Some(cached) = self.secrets.read().await.get(connection_id).cloned() {
            return Some(cached);
        }
        let profile = self.find_profile(connection_id).await?;
        self.resolve_secret_for_profile(&profile)
            .await
            .ok()
            .flatten()
    }

    async fn resolve_secret_for_profile(
        &self,
        profile: &DbConnectionProfile,
    ) -> KeelResult<Option<SecretString>> {
        if let Some(cached) = self.secrets.read().await.get(&profile.id).cloned() {
            return Ok(Some(cached));
        }
        if profile.source == DbConnectionSource::Manual && profile.has_password {
            if let Some(stored) = self.secret_store.get_secret(&profile.id).await? {
                self.secrets
                    .write()
                    .await
                    .insert(profile.id.clone(), stored.clone());
                return Ok(Some(stored));
            }
            return Err(KeelError::new(
                "DB_CREDENTIAL_MISSING",
                format!(
                    "Stored password for '{}' was not found in Windows Credential Manager. Edit the connection to re-enter it.",
                    profile.name
                ),
            ));
        }
        Ok(None)
    }

    /// Disconnects and closes an active database pool and any associated WSL2 netns tunnel.
    pub async fn disconnect(&self, connection_id: &str) -> KeelResult<()> {
        // Drop any per-tab pinned PoolConnections BEFORE closing the pool, otherwise
        // `sqlx::Pool::close().await` waits forever for checked-out connections to return.
        self.sql_sessions
            .clear_connection_pools(connection_id)
            .await;
        let removed = self.active_pools.write().await.remove(connection_id);
        if let Some(arc_pool) = removed {
            if let Ok(pool) = Arc::try_unwrap(arc_pool) {
                pool.close().await;
            }
        }
        if let Ok(mut guard) = self.active_tunnels.lock() {
            if let Some(tunnel) = guard.remove(connection_id) {
                tunnel.stop();
            }
        }
        Ok(())
    }

    /// Switches the active database/catalog on an existing connection while preserving any open WSL2 tunnel.
    pub async fn switch_database(
        &self,
        connection_id: &str,
        database: &str,
    ) -> KeelResult<DbConnectionProfile> {
        let mut profile = self.find_profile(connection_id).await.ok_or_else(|| {
            KeelError::new(
                "DB_NOT_FOUND",
                format!("Database connection '{connection_id}' was not found."),
            )
        })?;

        let target_db = database.trim().to_string();
        profile.database = target_db.clone();

        // MongoDB shares a single Client handle across all databases; switching DBs
        // requires zero TCP reconnect or TLS re-negotiation.
        if profile.engine == DbEngine::Mongodb {
            let switched_pool = {
                let guard = self.active_pools.read().await;
                guard.get(connection_id).and_then(|arc| match arc.as_ref() {
                    ActiveDbPool::Mongodb(mongo) => {
                        Some(ActiveDbPool::Mongodb(mongo.with_database(&target_db)))
                    }
                    _ => None,
                })
            };
            if let Some(new_pool) = switched_pool {
                self.active_pools
                    .write()
                    .await
                    .insert(connection_id.to_string(), Arc::new(new_pool));
                {
                    let mut discovered = self.discovered_profiles.write().await;
                    if let Some(item) = discovered.iter_mut().find(|p| p.id == connection_id) {
                        item.database.clone_from(&target_db);
                    }
                }
                {
                    let mut manual = self.manual_profiles.write().await;
                    if let Some(item) = manual.iter_mut().find(|p| p.id == connection_id) {
                        item.database = target_db;
                    }
                }
                return Ok(profile);
            }
        }

        let mut connect_profile = profile.clone();
        self.apply_tunnel_endpoint(connection_id, &mut connect_profile);
        let password = self.resolve_secret_for_profile(&profile).await?;

        let new_pool = connect_pool(
            &connect_profile,
            password.as_ref().map(ExposeSecret::expose_secret),
        )
        .await?;

        let previous = self
            .active_pools
            .write()
            .await
            .insert(connection_id.to_string(), Arc::new(new_pool));
        if let Some(arc_pool) = previous {
            if let Ok(pool) = Arc::try_unwrap(arc_pool) {
                pool.close().await;
            }
        }

        {
            let mut discovered = self.discovered_profiles.write().await;
            if let Some(item) = discovered.iter_mut().find(|p| p.id == connection_id) {
                item.database.clone_from(&target_db);
            }
        }
        {
            let mut manual = self.manual_profiles.write().await;
            if let Some(item) = manual.iter_mut().find(|p| p.id == connection_id) {
                item.database = target_db;
            }
        }

        Ok(profile)
    }

    /// Starts a stopped Docker database container, waits until reachable, and connects.
    pub async fn start_container_and_connect(
        &self,
        connection_id: &str,
        docker_client: &DockerClient,
    ) -> KeelResult<DbConnectionProfile> {
        let profile = self.find_profile(connection_id).await.ok_or_else(|| {
            KeelError::new(
                "DB_NOT_FOUND",
                format!("Database connection '{connection_id}' was not found."),
            )
        })?;

        let container_id = profile.container_id.clone().ok_or_else(|| {
            KeelError::new(
                "DB_NOT_A_CONTAINER",
                "Only Docker-managed database connections can be started as containers.",
            )
        })?;

        start_container(docker_client, &container_id).await?;

        // Poll until the newly started container is running and accepting DB connections
        let mut last_err: Option<KeelError> = None;
        for _ in 0..CONTAINER_START_POLL_ATTEMPTS {
            let _ = self.refresh_docker_discovery(Some(docker_client)).await;
            match self
                .connect_with_client(connection_id, Some(docker_client))
                .await
            {
                Ok(connected_profile) => return Ok(connected_profile),
                Err(err) => {
                    last_err = Some(err);
                    tokio::time::sleep(Duration::from_millis(CONTAINER_START_POLL_DELAY_MS)).await;
                }
            }
        }

        Err(last_err.unwrap_or_else(|| {
            KeelError::new(
                "DB_CONNECT_TIMEOUT",
                format!(
                    "Container '{}' started, but database did not become ready in time.",
                    profile.name
                ),
            )
        }))
    }

    pub async fn get_pool(&self, connection_id: &str) -> KeelResult<Arc<ActiveDbPool>> {
        self.get_pool_with_status(connection_id, None)
            .await
            .map(|(pool, _)| pool)
    }

    /// Returns a healthy active pool, transparently running a lightweight health check
    /// and re-establishing the pool once if the underlying connection was lost.
    pub async fn get_pool_with_status(
        &self,
        connection_id: &str,
        docker_client: Option<&DockerClient>,
    ) -> KeelResult<(Arc<ActiveDbPool>, PoolHealthOutcome)> {
        let pool = self
            .active_pools
            .read()
            .await
            .get(connection_id)
            .cloned()
            .ok_or_else(|| {
                KeelError::new(
                    "DB_NOT_CONNECTED",
                    "Database connection is not active. Connect first.",
                )
            })?;

        if ping_pool(&pool).await.is_ok() {
            return Ok((pool, PoolHealthOutcome::Healthy));
        }

        warn!(
            id = %connection_id,
            "Database pool health check failed; attempting automatic reconnect"
        );

        let _reconnect_guard = self.reconnect_lock.lock().await;
        if let Some(current) = self.active_pools.read().await.get(connection_id).cloned() {
            if !Arc::ptr_eq(&current, &pool) && ping_pool(&current).await.is_ok() {
                return Ok((current, PoolHealthOutcome::Reconnected));
            }
        }

        match self.connect_with_client(connection_id, docker_client).await {
            Ok(_) => {
                let reconnected_pool = self
                    .active_pools
                    .read()
                    .await
                    .get(connection_id)
                    .cloned()
                    .ok_or_else(|| {
                    KeelError::new(
                        "DB_CONNECTION_LOST",
                        "Database connection was lost during reconnect.",
                    )
                })?;
                info!(
                    id = %connection_id,
                    code = "DB_RECONNECTED",
                    "Database connection pool restored after health check failure"
                );
                Ok((reconnected_pool, PoolHealthOutcome::Reconnected))
            }
            Err(err) => {
                let _ = self.disconnect(connection_id).await;
                Err(KeelError::with_detail(
                    "DB_CONNECTION_LOST",
                    format!(
                        "Database connection was lost and could not be restored: {}",
                        err.message
                    ),
                    err.detail.unwrap_or(err.message),
                ))
            }
        }
    }

    /// Explicitly checks pool health and attempts a single automatic reconnect if dead.
    pub async fn check_health(
        &self,
        connection_id: &str,
        docker_client: Option<&DockerClient>,
    ) -> KeelResult<DbHealthStatus> {
        let (_, outcome) = self
            .get_pool_with_status(connection_id, docker_client)
            .await?;
        let status = match outcome {
            PoolHealthOutcome::Healthy => DbHealthStatus {
                connection_id: connection_id.to_string(),
                healthy: true,
                reconnected: false,
                code: "DB_HEALTHY".to_string(),
                message: "Database connection is healthy.".to_string(),
            },
            PoolHealthOutcome::Reconnected => DbHealthStatus {
                connection_id: connection_id.to_string(),
                healthy: true,
                reconnected: true,
                code: "DB_RECONNECTED".to_string(),
                message: "Lost database connection was restored.".to_string(),
            },
        };
        Ok(status)
    }
}

fn manual_profiles_path(data_dir: &str) -> PathBuf {
    PathBuf::from(data_dir).join(MANUAL_CONNECTIONS_FILE)
}

fn load_manual_profiles_from_disk(data_dir: &str) -> Vec<DbConnectionProfile> {
    let path = manual_profiles_path(data_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<DbConnectionProfile>>(&raw).unwrap_or_else(|err| {
        warn!(error = %err, "Saved DB connections file is damaged; recovering");
        crate::config::quarantine_and_read_backup(&path)
            .and_then(|backup| serde_json::from_str(&backup).ok())
            .unwrap_or_default()
    })
}

fn persist_manual_profiles_to_disk(
    data_dir: &str,
    profiles: &[DbConnectionProfile],
) -> KeelResult<()> {
    let path = manual_profiles_path(data_dir);
    let json = serde_json::to_string_pretty(profiles).map_err(|err| {
        KeelError::with_detail(
            "DB_PROFILES_SERIALIZE_FAILED",
            "Failed to serialize manual DB connections",
            err.to_string(),
        )
    })?;
    crate::config::backup_before_overwrite(&path);
    crate::config::write_string_atomic(&path, &json, "DB_PROFILES", "manual DB connections file")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::databases::schema_crud::list_tables;
    use crate::docker::InMemorySecretStore;
    use crate::state::AppState;
    use std::str::FromStr;

    #[tokio::test]
    async fn manual_connection_masks_secret_and_persists_cleanly(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = std::env::temp_dir().join(format!("keel-db-test-{}", Uuid::new_v4()));
        let store = DbSecretStore::with_backend(Arc::new(InMemorySecretStore::default()));
        let manager =
            DatabaseManager::with_secret_store(temp_dir.to_string_lossy().into_owned(), store);

        let saved = manager
            .save_manual_connection(ManualConnectionInput {
                id: None,
                name: "Local SQLite".to_string(),
                engine: DbEngine::Sqlite,
                host: String::new(),
                port: 0,
                database: ":memory:".to_string(),
                username: String::new(),
                password: Some("never-log-this".to_string()),
                ssl_mode: SslMode::Disable,
                ca_cert_path: None,
            })
            .await?;

        assert!(saved.has_password);
        assert_eq!(saved.source, DbConnectionSource::Manual);

        let mgr_debug = format!("{manager:?}");
        assert!(!mgr_debug.contains("never-log-this"));

        // Connect to in-memory SQLite via manager
        let connected = manager.connect(&saved.id).await?;
        assert_eq!(connected.id, saved.id);

        // Delete cleans up pool and profile
        manager.delete_manual_connection(&saved.id).await?;
        let pool_after = manager.get_pool(&saved.id).await;
        assert!(pool_after.is_err());

        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[tokio::test]
    async fn manual_secret_persists_across_restart_preserves_on_edit_and_deletes_cleanly(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = std::env::temp_dir().join(format!("keel-db-restart-{}", Uuid::new_v4()));
        let shared_backend = Arc::new(InMemorySecretStore::default());
        let data_dir = temp_dir.to_string_lossy().into_owned();
        let secret_pw = "s3cr3t-p@ss/🔥#%&?";

        let saved_id = {
            let mgr1 = DatabaseManager::with_secret_store(
                data_dir.clone(),
                DbSecretStore::with_backend(shared_backend.clone()),
            );
            let saved = mgr1
                .save_manual_connection(ManualConnectionInput {
                    id: None,
                    name: "Prod Postgres".to_string(),
                    engine: DbEngine::Postgres,
                    host: "db.internal".to_string(),
                    port: 5432,
                    database: "app".to_string(),
                    username: "keel_user".to_string(),
                    password: Some(secret_pw.to_string()),
                    ssl_mode: SslMode::VerifyFull,
                    ca_cert_path: None,
                })
                .await?;
            assert!(saved.has_password);
            assert_eq!(saved.ssl_mode, SslMode::VerifyFull);
            saved.id
        };

        // Plaintext password must NEVER be written to db_connections.json on disk
        let disk_json = std::fs::read_to_string(manual_profiles_path(&data_dir))?;
        assert!(!disk_json.contains(secret_pw));
        assert!(disk_json.contains("verify-full"));

        // Simulated restart: fresh DatabaseManager with empty in-memory cache
        let mgr2 = DatabaseManager::with_secret_store(
            data_dir.clone(),
            DbSecretStore::with_backend(shared_backend.clone()),
        );
        let reloaded = mgr2
            .get_profile(&saved_id)
            .await
            .ok_or("missing reloaded profile")?;
        assert!(reloaded.has_password);
        assert_eq!(reloaded.ssl_mode, SslMode::VerifyFull);

        let resolved = mgr2
            .get_secret(&saved_id)
            .await
            .ok_or("secret should resolve from store after restart")?;
        assert_eq!(resolved.expose_secret(), secret_pw);

        // Edit without supplying password (None) must preserve existing secret
        let edited = mgr2
            .save_manual_connection(ManualConnectionInput {
                id: Some(saved_id.clone()),
                name: "Prod Postgres Renamed".to_string(),
                engine: DbEngine::Postgres,
                host: "db.internal".to_string(),
                port: 5433,
                database: "app".to_string(),
                username: "keel_user".to_string(),
                password: None,
                ssl_mode: SslMode::Require,
                ca_cert_path: None,
            })
            .await?;
        assert!(edited.has_password);
        assert_eq!(edited.ssl_mode, SslMode::Require);
        let after_edit = mgr2
            .get_secret(&saved_id)
            .await
            .ok_or("secret must remain after edit")?;
        assert_eq!(after_edit.expose_secret(), secret_pw);

        // Deleting profile removes the secret from the store
        mgr2.delete_manual_connection(&saved_id).await?;
        let store_check = DbSecretStore::with_backend(shared_backend);
        assert!(store_check.get_secret(&saved_id).await?.is_none());

        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[tokio::test]
    async fn read_only_blocks_changes_and_survives_a_restart(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = std::env::temp_dir().join(format!("keel-db-readonly-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir)?;
        let data_dir = temp_dir.to_string_lossy().into_owned();
        let db_str = temp_dir.join("ro.sqlite").to_string_lossy().into_owned();
        let options = sqlx::sqlite::SqliteConnectOptions::from_str(&format!("sqlite://{db_str}"))?
            .create_if_missing(true);
        let setup = sqlx::SqlitePool::connect_with(options).await?;
        sqlx::query("CREATE TABLE t (id INTEGER PRIMARY KEY)")
            .execute(&setup)
            .await?;
        setup.close().await;

        let secrets = || DbSecretStore::with_backend(Arc::new(InMemorySecretStore::default()));
        let manager = DatabaseManager::with_secret_store(data_dir.clone(), secrets());
        let input = ManualConnectionInput {
            id: None,
            name: "Read only".to_string(),
            engine: DbEngine::Sqlite,
            host: String::new(),
            port: 0,
            database: db_str,
            username: String::new(),
            password: None,
            ssl_mode: SslMode::Disable,
            ca_cert_path: None,
        };
        let id = manager.save_manual_connection(input.clone()).await?.id;
        manager.connect(&id).await?;
        assert!(manager.set_read_only(&id, true, None).await?.read_only);

        let blocked = manager.ensure_writable(&id, "insert row").await;
        assert_eq!(blocked.err().map(|e| e.code), Some("DB_READ_ONLY".into()));
        let insert = "INSERT INTO t (id) VALUES (1)";
        assert!(manager
            .ensure_console_input_allowed(&id, insert)
            .await
            .is_err());
        assert!(manager
            .ensure_console_input_allowed(&id, "SELECT * FROM t")
            .await
            .is_ok());
        // The reopened session refuses the write by itself too.
        let pool = manager.get_pool(&id).await?;
        let ActiveDbPool::Sqlite(sqlite) = pool.as_ref() else {
            return Err("expected SQLite".into());
        };
        assert!(sqlx::query(insert).execute(sqlite).await.is_err());

        // Editing the connection must not switch the protection off.
        let edited = ManualConnectionInput {
            id: Some(id.clone()),
            ..input
        };
        assert!(manager.save_manual_connection(edited).await?.read_only);
        drop(pool);
        manager.disconnect(&id).await?;

        let restarted = DatabaseManager::with_secret_store(data_dir, secrets());
        assert!(restarted.ensure_writable(&id, "insert row").await.is_err());
        restarted.set_read_only(&id, false, None).await?;
        restarted.connect(&id).await?;
        assert!(restarted.ensure_writable(&id, "insert row").await.is_ok());
        let pool = restarted.get_pool(&id).await?;
        if let ActiveDbPool::Sqlite(sqlite) = pool.as_ref() {
            sqlx::query(insert).execute(sqlite).await?;
        }
        drop(pool);
        restarted.disconnect(&id).await?;
        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[tokio::test]
    async fn dead_pool_is_detected_and_reconnected_or_reports_connection_lost(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = std::env::temp_dir().join(format!("keel-db-health-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir)?;
        let db_file = temp_dir.join("health.sqlite");
        let db_str = db_file.to_string_lossy().into_owned();

        // Create empty SQLite file so create_if_missing(false) succeeds
        {
            let conn = sqlx::sqlite::SqliteConnectOptions::from_str(&format!("sqlite://{db_str}"))?
                .create_if_missing(true);
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(conn)
                .await?;
            pool.close().await;
        }

        let store = DbSecretStore::with_backend(Arc::new(InMemorySecretStore::default()));
        let manager =
            DatabaseManager::with_secret_store(temp_dir.to_string_lossy().into_owned(), store);
        let saved = manager
            .save_manual_connection(ManualConnectionInput {
                id: None,
                name: "Health SQLite".to_string(),
                engine: DbEngine::Sqlite,
                host: String::new(),
                port: 0,
                database: db_str,
                username: String::new(),
                password: None,
                ssl_mode: SslMode::Disable,
                ca_cert_path: None,
            })
            .await?;

        manager.connect(&saved.id).await?;
        let (_, outcome_ok) = manager.get_pool_with_status(&saved.id, None).await?;
        assert_eq!(outcome_ok, PoolHealthOutcome::Healthy);

        // Simulate dead pool by closing the underlying SqlitePool directly
        let dead_pool = manager.get_pool(&saved.id).await?;
        if let ActiveDbPool::Sqlite(ref sq) = *dead_pool {
            sq.close().await;
        }
        drop(dead_pool);

        // Next call detects dead pool and transparently reconnects
        let status = manager.check_health(&saved.id, None).await?;
        assert!(status.healthy);
        assert!(status.reconnected);
        assert_eq!(status.code, "DB_RECONNECTED");

        // Now simulate dead pool + unreachable DB (remove file and close pool) -> DB_CONNECTION_LOST
        let pool2 = manager.get_pool(&saved.id).await?;
        if let ActiveDbPool::Sqlite(ref sq) = *pool2 {
            sq.close().await;
        }
        drop(pool2);
        std::fs::remove_file(&db_file)?;

        let lost_err = manager.get_pool_with_status(&saved.id, None).await;
        assert!(matches!(lost_err, Err(ref e) if e.code == "DB_CONNECTION_LOST"));

        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires live WSL2 Docker Engine with local Postgres/Redis containers"]
    #[allow(
        clippy::print_stdout,
        reason = "diagnostic output in ignored live integration test"
    )]
    async fn live_tunnel_connects_to_running_docker_postgres_and_redis(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = std::env::temp_dir().join(format!("keel-live-db-{}", Uuid::new_v4()));
        let state = AppState::new(temp_dir.to_string_lossy().into_owned());
        let status = state.start_and_connect().await?;
        assert!(
            status.connected,
            "expected Docker engine connected: {status:?}"
        );

        let client = state.get_docker_client().await?;
        let profiles = state.databases.list_connections(Some(&client)).await?;
        let running_dbs: Vec<_> = profiles
            .into_iter()
            .filter(|p| {
                p.source == DbConnectionSource::Docker
                    && p.container_running
                    && matches!(p.engine, DbEngine::Postgres | DbEngine::Redis)
            })
            .collect();
        assert!(
            !running_dbs.is_empty(),
            "expected at least one running Postgres/Redis container"
        );

        for profile in running_dbs {
            let connected = state
                .databases
                .connect_with_client(&profile.id, Some(&client))
                .await?;
            let pool = state.databases.get_pool(&connected.id).await?;
            let tables = list_tables(&pool).await?;
            println!(
                "LIVE_DB_OK engine={:?} name={} db={} tables={}",
                connected.engine,
                connected.name,
                connected.database,
                tables.len()
            );

            if connected.engine == DbEngine::Postgres {
                if let Some(cat) = tables.iter().find(|t| t.name == "categories") {
                    println!("LIVE_PG_CATEGORIES_ROW_EST={:?}", cat.row_estimate);
                    assert_eq!(
                        cat.row_estimate,
                        Some(18),
                        "expected exact row count 18 for unanalyzed categories table"
                    );
                }

                let switched_pg = state
                    .databases
                    .switch_database(&connected.id, "postgres")
                    .await?;
                let pg_pool = state.databases.get_pool(&switched_pg.id).await?;
                let pg_tables = list_tables(&pg_pool).await?;
                println!(
                    "LIVE_PG_SWITCH_DB={} tables={}",
                    switched_pg.database,
                    pg_tables.len()
                );
                assert_ne!(
                    tables.len(),
                    pg_tables.len(),
                    "switching from mekarsari to postgres DB must query distinct database catalog"
                );
            }

            state.databases.disconnect(&connected.id).await?;
        }

        crate::docker::stop_wsl_docker_bridge();
        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[tokio::test]
    async fn disconnect_clears_pinned_tab_connections_before_closing_pool_without_deadlock(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = std::env::temp_dir().join(format!("keel-db-disconnect-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir)?;
        let db_file = temp_dir.join("pinned.sqlite");
        let db_str = db_file.to_string_lossy().into_owned();

        {
            let conn = sqlx::sqlite::SqliteConnectOptions::from_str(&format!("sqlite://{db_str}"))?
                .create_if_missing(true);
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(conn)
                .await?;
            pool.close().await;
        }

        let store = DbSecretStore::with_backend(Arc::new(InMemorySecretStore::default()));
        let manager =
            DatabaseManager::with_secret_store(temp_dir.to_string_lossy().into_owned(), store);
        let saved = manager
            .save_manual_connection(ManualConnectionInput {
                id: None,
                name: "Pinned SQLite".to_string(),
                engine: DbEngine::Sqlite,
                host: String::new(),
                port: 0,
                database: db_str,
                username: String::new(),
                password: None,
                ssl_mode: SslMode::Disable,
                ca_cert_path: None,
            })
            .await?;

        manager.connect(&saved.id).await?;
        let tx_resp = crate::databases::sql_console::execute_sql_in_tab(
            &manager,
            crate::databases::sql_console::SqlExecuteRequest {
                tab_id: "tab-pinned-disconnect".to_string(),
                connection_id: saved.id.clone(),
                db_name: None,
                sql: "BEGIN;".to_string(),
                confirmed_destructive: false,
                row_limit: None,
                tx_mode: crate::databases::sql_console::TxMode::Auto,
                timeout_secs: None,
            },
        )
        .await?;
        assert!(tx_resp.error.is_none());

        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            manager.disconnect(&saved.id),
        )
        .await
        .map_err(|_| "DatabaseManager::disconnect deadlocked with pinned tab connection")??;

        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }
}
