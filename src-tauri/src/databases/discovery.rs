use crate::contracts::{
    ContainerDetail, ContainerState, DbConnectionProfile, DbConnectionSource, DbEngine, EnvEntry,
    KeelResult, PortBinding, SslMode,
};
use crate::docker::{inspect_container, list_containers, DockerClient};
use std::collections::HashMap;
use std::fmt;
use tracing::{debug, warn};

/// Discovered database container paired with its optional secret password.
///
/// The password is kept out of `DbConnectionProfile` and is always redacted
/// in `Debug` output so credentials are never leaked to logs or UI summaries.
#[derive(Clone, PartialEq, Eq)]
pub struct DiscoveredConnection {
    pub profile: DbConnectionProfile,
    pub secret_password: Option<String>,
}

impl fmt::Debug for DiscoveredConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiscoveredConnection")
            .field("profile", &self.profile)
            .field(
                "secret_password",
                &self.secret_password.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Default TCP port for a given database engine (`0` for file-based SQLite).
pub fn default_port_for_engine(engine: DbEngine) -> u16 {
    match engine {
        DbEngine::Postgres => 5432,
        DbEngine::Mysql | DbEngine::Mariadb => 3306,
        DbEngine::Redis => 6379,
        DbEngine::Sqlite => 0,
        DbEngine::Libsql => 8080,
        DbEngine::Mongodb => 27017,
    }
}

/// Default administrative username when container environment omits one.
pub fn default_user_for_engine(engine: DbEngine) -> &'static str {
    match engine {
        DbEngine::Postgres => "postgres",
        DbEngine::Mysql | DbEngine::Mariadb => "root",
        DbEngine::Redis | DbEngine::Sqlite | DbEngine::Libsql | DbEngine::Mongodb => "",
    }
}

/// Default database name when container environment omits one.
pub fn default_database_for_engine(engine: DbEngine) -> &'static str {
    match engine {
        DbEngine::Postgres => "postgres",
        DbEngine::Mysql | DbEngine::Mariadb | DbEngine::Sqlite => "",
        DbEngine::Redis => "0",
        DbEngine::Libsql => "main",
        DbEngine::Mongodb => "admin",
    }
}

/// Detects a supported database engine from a Docker image reference.
///
/// Handles registry prefixes (`ghcr.io/...`, `docker.io/library/...`),
/// tags (`:16-alpine`), and digests (`@sha256:...`).
pub fn detect_engine_from_image(image: &str) -> Option<DbEngine> {
    let trimmed = image.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Strip digest and tag cleanly
    let without_digest = trimmed.split('@').next().unwrap_or(trimmed);
    let repo_path = match without_digest.rsplit_once(':') {
        Some((prefix, tag)) if !tag.contains('/') => prefix,
        _ => without_digest,
    };

    let lower = repo_path.to_ascii_lowercase();
    let leaf = lower.rsplit('/').next().unwrap_or(&lower);

    if leaf == "postgres"
        || leaf == "postgresql"
        || leaf == "postgis"
        || leaf == "timescaledb"
        || leaf == "pgvector"
        || leaf == "paradedb"
        || lower.contains("postgres")
        || lower.contains("postgis")
        || lower.contains("timescaledb")
        || lower.contains("pgvector")
    {
        return Some(DbEngine::Postgres);
    }

    if leaf == "mariadb" || lower.contains("mariadb") {
        return Some(DbEngine::Mariadb);
    }

    if leaf == "mysql"
        || leaf == "percona"
        || leaf == "percona-server"
        || lower.contains("/mysql")
        || lower.starts_with("mysql")
    {
        return Some(DbEngine::Mysql);
    }

    if leaf == "redis"
        || leaf == "redis-stack"
        || leaf == "redis-stack-server"
        || leaf == "valkey"
        || leaf == "dragonfly"
        || leaf == "keydb"
        || lower.contains("redis")
        || lower.contains("valkey")
    {
        return Some(DbEngine::Redis);
    }

    if leaf == "libsql-server"
        || leaf == "sqld"
        || leaf == "turso"
        || lower.contains("libsql")
        || lower.contains("sqld")
    {
        return Some(DbEngine::Libsql);
    }

    if !lower.contains("mongo-express")
        && (leaf == "mongo"
            || leaf == "mongodb"
            || leaf == "mongodb-community-server"
            || leaf == "mongodb-enterprise-server"
            || lower.contains("mongodb"))
    {
        return Some(DbEngine::Mongodb);
    }

    if leaf == "sqlite" || leaf == "sqlite3" || leaf == "datasette" {
        return Some(DbEngine::Sqlite);
    }

    None
}

/// Resolves the host address and published TCP port for a container.
fn resolve_host_and_port(ports: &[PortBinding], engine: DbEngine) -> (String, u16) {
    let default_port = default_port_for_engine(engine);
    if default_port == 0 {
        return ("localhost".to_string(), 0);
    }

    // Prefer an explicit port binding matching the engine's standard container port
    let matched = ports
        .iter()
        .find(|p| p.container_port == default_port && p.host_port.is_some())
        .or_else(|| ports.iter().find(|p| p.host_port.is_some()));

    if let Some(binding) = matched {
        let host = normalize_host_ip(&binding.host_ip);
        let port = binding.host_port.unwrap_or(default_port);
        return (host, port);
    }

    ("127.0.0.1".to_string(), default_port)
}

fn normalize_host_ip(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "0.0.0.0" || trimmed == "::" || trimmed == "[::]" {
        "127.0.0.1".to_string()
    } else {
        trimmed.to_string()
    }
}

fn env_lookup<'a>(env_map: &'a HashMap<String, &'a str>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(val) = env_map.get(*key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn build_env_map(entries: &[EnvEntry]) -> HashMap<String, &str> {
    let mut map = HashMap::with_capacity(entries.len());
    for entry in entries {
        map.insert(entry.key.to_ascii_uppercase(), entry.value.as_str());
    }
    map
}

fn parse_redis_requirepass_from_cmd(cmd: &[String]) -> Option<String> {
    let mut iter = cmd.iter();
    while let Some(arg) = iter.next() {
        if arg == "--requirepass" {
            if let Some(pass) = iter.next() {
                if !pass.trim().is_empty() {
                    return Some(pass.clone());
                }
            }
        } else if let Some(rest) = arg.strip_prefix("--requirepass=") {
            if !rest.trim().is_empty() {
                return Some(rest.to_string());
            }
        }
    }
    None
}

/// Builds a typed [`DiscoveredConnection`] from a Docker [`ContainerDetail`].
///
/// Returns `None` if the container is not a recognized database engine.
pub fn extract_connection_from_container(detail: &ContainerDetail) -> Option<DiscoveredConnection> {
    let engine = detail
        .labels
        .get("keel.db.engine")
        .and_then(|label| parse_engine_label(label))
        .or_else(|| detect_engine_from_image(&detail.summary.image))?;

    let env_map = build_env_map(&detail.env);
    let (host, port) = resolve_host_and_port(&detail.summary.ports, engine);

    let (username, secret_password, database) = match engine {
        DbEngine::Postgres => {
            let user = env_lookup(&env_map, &["POSTGRES_USER", "PGUSER"])
                .unwrap_or_else(|| default_user_for_engine(engine).to_string());
            let password = env_lookup(&env_map, &["POSTGRES_PASSWORD", "PGPASSWORD"]);
            let db = env_lookup(&env_map, &["POSTGRES_DB", "PGDATABASE"])
                .unwrap_or_else(|| user.clone());
            (user, password, db)
        }
        DbEngine::Mysql | DbEngine::Mariadb => {
            let custom_user = env_lookup(&env_map, &["MYSQL_USER", "MARIADB_USER"]);
            let custom_pass = env_lookup(&env_map, &["MYSQL_PASSWORD", "MARIADB_PASSWORD"]);
            let root_pass = env_lookup(&env_map, &["MYSQL_ROOT_PASSWORD", "MARIADB_ROOT_PASSWORD"]);

            let (user, password) = match (custom_user, custom_pass) {
                (Some(u), Some(p)) => (u, Some(p)),
                (Some(u), None) => (u, root_pass),
                (None, _) => (default_user_for_engine(engine).to_string(), root_pass),
            };
            let db = env_lookup(&env_map, &["MYSQL_DATABASE", "MARIADB_DATABASE"])
                .unwrap_or_else(|| default_database_for_engine(engine).to_string());
            (user, password, db)
        }
        DbEngine::Redis => {
            let password = env_lookup(
                &env_map,
                &["REDIS_PASSWORD", "REDISCLI_AUTH", "VALKEY_PASSWORD"],
            )
            .or_else(|| parse_redis_requirepass_from_cmd(&detail.command));
            (String::new(), password, "0".to_string())
        }
        DbEngine::Sqlite => {
            let db_path = env_lookup(&env_map, &["SQLITE_PATH", "DB_PATH", "DATABASE_PATH"])
                .or_else(|| {
                    detail.mounts.iter().find_map(|m| {
                        let is_sqlite =
                            std::path::Path::new(&m.source)
                                .extension()
                                .is_some_and(|ext| {
                                    ext.eq_ignore_ascii_case("db")
                                        || ext.eq_ignore_ascii_case("sqlite")
                                        || ext.eq_ignore_ascii_case("sqlite3")
                                });
                        if is_sqlite {
                            Some(m.source.clone())
                        } else {
                            None
                        }
                    })
                })
                .unwrap_or_default();
            (String::new(), None, db_path)
        }
        DbEngine::Libsql => {
            let token = env_lookup(
                &env_map,
                &["LIBSQL_AUTH_TOKEN", "TURSO_AUTH_TOKEN", "SQLD_AUTH_JWT_KEY"],
            );
            (String::new(), token, String::from("main"))
        }
        DbEngine::Mongodb => {
            let user = env_lookup(
                &env_map,
                &["MONGO_INITDB_ROOT_USERNAME", "MONGODB_USERNAME"],
            )
            .unwrap_or_default();
            let password = env_lookup(
                &env_map,
                &[
                    "MONGO_INITDB_ROOT_PASSWORD",
                    "MONGODB_PASSWORD",
                    "MONGODB_ROOT_PASSWORD",
                ],
            );
            let db = env_lookup(&env_map, &["MONGO_INITDB_DATABASE", "MONGODB_DATABASE"])
                .unwrap_or_else(|| default_database_for_engine(engine).to_string());
            (user, password, db)
        }
    };

    let clean_name = detail.summary.name.trim_start_matches('/').to_string();
    let display_name = if clean_name.is_empty() {
        detail.summary.id.chars().take(12).collect::<String>()
    } else {
        clean_name
    };

    let container_running = detail.summary.state == ContainerState::Running;
    let id = format!("docker:{}", detail.summary.id);
    let has_password = secret_password.as_ref().is_some_and(|p| !p.is_empty());

    Some(DiscoveredConnection {
        profile: DbConnectionProfile {
            id,
            name: display_name,
            engine,
            source: DbConnectionSource::Docker,
            host,
            port,
            database,
            username,
            container_id: Some(detail.summary.id.clone()),
            container_running,
            has_password,
            ssl_mode: SslMode::Prefer,
            ca_cert_path: None,
            read_only: false,
        },
        secret_password,
    })
}

fn parse_engine_label(label: &str) -> Option<DbEngine> {
    match label.trim().to_ascii_lowercase().as_str() {
        "postgres" | "postgresql" | "pg" => Some(DbEngine::Postgres),
        "mysql" => Some(DbEngine::Mysql),
        "mariadb" => Some(DbEngine::Mariadb),
        "redis" | "valkey" => Some(DbEngine::Redis),
        "sqlite" | "sqlite3" => Some(DbEngine::Sqlite),
        "libsql" | "turso" | "sqld" => Some(DbEngine::Libsql),
        "mongo" | "mongodb" => Some(DbEngine::Mongodb),
        _ => None,
    }
}

/// Discovers running and stopped database containers from the Docker Engine.
///
/// If Docker Engine is offline or unreachable, callers can handle the returned
/// error gracefully and still display saved manual connections.
pub async fn discover_docker_databases(
    client: &DockerClient,
) -> KeelResult<Vec<DiscoveredConnection>> {
    let summaries = list_containers(client, true).await?;
    let mut discovered = Vec::new();

    for summary in summaries {
        if detect_engine_from_image(&summary.image).is_none() {
            continue;
        }

        match inspect_container(client, &summary.id).await {
            Ok(detail) => {
                if let Some(conn) = extract_connection_from_container(&detail) {
                    debug!(
                        id = %conn.profile.id,
                        name = %conn.profile.name,
                        engine = ?conn.profile.engine,
                        running = conn.profile.container_running,
                        has_password = conn.profile.has_password,
                        "Discovered Docker database container"
                    );
                    discovered.push(conn);
                }
            }
            Err(err) => {
                warn!(
                    container_id = %summary.id,
                    error = %err,
                    "Failed to inspect candidate database container"
                );
            }
        }
    }

    // Sort running containers first, then alphabetically by name
    discovered.sort_by(|a, b| {
        b.profile
            .container_running
            .cmp(&a.profile.container_running)
            .then_with(|| {
                a.profile
                    .name
                    .to_ascii_lowercase()
                    .cmp(&b.profile.name.to_ascii_lowercase())
            })
    });

    Ok(discovered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::ContainerSummary;

    fn sample_detail(
        id: &str,
        name: &str,
        image: &str,
        state: ContainerState,
        env: Vec<(&str, &str)>,
        ports: Vec<PortBinding>,
    ) -> ContainerDetail {
        ContainerDetail {
            summary: ContainerSummary {
                id: id.to_string(),
                name: name.to_string(),
                image: image.to_string(),
                state,
                status: if state == ContainerState::Running {
                    "Up 2 hours".to_string()
                } else {
                    "Exited (0) 10 minutes ago".to_string()
                },
                compose_project: None,
                compose_service: None,
                ports,
                created_at: 1_764_670_000,
                cpu_pct: None,
                memory_mb: None,
                networks: vec!["bridge".to_string()],
            },
            command: Vec::new(),
            restart_policy: "unless-stopped".to_string(),
            env: env
                .into_iter()
                .map(|(k, v)| EnvEntry {
                    key: k.to_string(),
                    value: v.to_string(),
                    is_secret: k.to_ascii_uppercase().contains("PASSWORD"),
                })
                .collect(),
            mounts: Vec::new(),
            labels: HashMap::new(),
        }
    }

    #[test]
    fn detects_engines_from_various_image_refs() {
        assert_eq!(
            detect_engine_from_image("postgres:16-alpine"),
            Some(DbEngine::Postgres)
        );
        assert_eq!(
            detect_engine_from_image("pgvector/pgvector:pg16"),
            Some(DbEngine::Postgres)
        );
        assert_eq!(
            detect_engine_from_image("ghcr.io/postgis/postgis:16-3.4"),
            Some(DbEngine::Postgres)
        );
        assert_eq!(detect_engine_from_image("mysql:8.4"), Some(DbEngine::Mysql));
        assert_eq!(
            detect_engine_from_image("mariadb:11.4"),
            Some(DbEngine::Mariadb)
        );
        assert_eq!(
            detect_engine_from_image("redis:7-alpine"),
            Some(DbEngine::Redis)
        );
        assert_eq!(
            detect_engine_from_image("valkey/valkey:8"),
            Some(DbEngine::Redis)
        );
        assert_eq!(
            detect_engine_from_image("ghcr.io/tursodatabase/libsql-server:latest"),
            Some(DbEngine::Libsql)
        );
        assert_eq!(detect_engine_from_image("mongo:7"), Some(DbEngine::Mongodb));
        assert_eq!(detect_engine_from_image("mongo-express:1"), None);
        assert_eq!(detect_engine_from_image("nginx:latest"), None);
        assert_eq!(detect_engine_from_image("node:22-alpine"), None);
    }

    #[test]
    fn extracts_postgres_container_and_redacts_secret_in_debug() {
        let detail = sample_detail(
            "abc123def456",
            "/keel-pg-dev",
            "postgres:16-alpine",
            ContainerState::Running,
            vec![
                ("POSTGRES_USER", "keel_user"),
                ("POSTGRES_PASSWORD", "top-secret-pw"),
                ("POSTGRES_DB", "keel_app"),
            ],
            vec![PortBinding {
                host_ip: "0.0.0.0".to_string(),
                host_port: Some(5439),
                container_port: 5432,
                protocol: "tcp".to_string(),
            }],
        );

        let discovered = extract_connection_from_container(&detail);
        assert!(discovered.is_some());
        if let Some(conn) = discovered {
            assert_eq!(conn.profile.id, "docker:abc123def456");
            assert_eq!(conn.profile.name, "keel-pg-dev");
            assert_eq!(conn.profile.engine, DbEngine::Postgres);
            assert_eq!(conn.profile.source, DbConnectionSource::Docker);
            assert_eq!(conn.profile.host, "127.0.0.1");
            assert_eq!(conn.profile.port, 5439);
            assert_eq!(conn.profile.username, "keel_user");
            assert_eq!(conn.profile.database, "keel_app");
            assert!(conn.profile.container_running);
            assert!(conn.profile.has_password);
            assert_eq!(conn.secret_password.as_deref(), Some("top-secret-pw"));

            let debug_repr = format!("{conn:?}");
            assert!(!debug_repr.contains("top-secret-pw"));
            assert!(debug_repr.contains("<redacted>"));
        }
    }

    #[test]
    fn extracts_stopped_mysql_and_redis_containers() {
        let mysql_detail = sample_detail(
            "my001",
            "shop-mysql",
            "mysql:8.0",
            ContainerState::Exited,
            vec![
                ("MYSQL_ROOT_PASSWORD", "root-pass"),
                ("MYSQL_DATABASE", "shop"),
            ],
            vec![PortBinding {
                host_ip: "127.0.0.1".to_string(),
                host_port: Some(3307),
                container_port: 3306,
                protocol: "tcp".to_string(),
            }],
        );

        let mysql = extract_connection_from_container(&mysql_detail);
        assert!(mysql.is_some());
        if let Some(conn) = mysql {
            assert_eq!(conn.profile.engine, DbEngine::Mysql);
            assert!(!conn.profile.container_running);
            assert_eq!(conn.profile.port, 3307);
            assert_eq!(conn.profile.username, "root");
            assert_eq!(conn.profile.database, "shop");
            assert!(conn.profile.has_password);
        }

        let mut redis_detail = sample_detail(
            "rd001",
            "cache-redis",
            "redis:7-alpine",
            ContainerState::Running,
            vec![],
            vec![],
        );
        redis_detail.command = vec![
            "redis-server".to_string(),
            "--requirepass".to_string(),
            "redis-secret".to_string(),
        ];

        let redis = extract_connection_from_container(&redis_detail);
        assert!(redis.is_some());
        if let Some(conn) = redis {
            assert_eq!(conn.profile.engine, DbEngine::Redis);
            assert_eq!(conn.profile.port, 6379);
            assert!(conn.profile.has_password);
            assert_eq!(conn.secret_password.as_deref(), Some("redis-secret"));
        }
    }
}
