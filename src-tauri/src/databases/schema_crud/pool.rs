use super::ActiveDbPool;
use crate::contracts::{DbConnectionProfile, DbEngine, KeelError, KeelResult, SslMode};
use crate::databases::libsql_http::LibsqlClient;
use crate::databases::secrets::redact_secret_text;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use redis::{Client as RedisClient, TlsCertificates};
use sqlx::mysql::{MySqlConnectOptions, MySqlPoolOptions, MySqlSslMode};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::Executor as _;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 8;
const HEALTH_CHECK_TIMEOUT_SECS: u64 = 3;
const REDIS_PREFER_PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
pub const MAX_CA_CERT_BYTES: u64 = 1024 * 1024;

pub(crate) fn is_unc_or_device_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.contains('\0') {
        return true;
    }
    if trimmed.starts_with(r"\??\") || trimmed.starts_with("/??/") {
        return true;
    }
    matches!(trimmed.as_bytes(), [b'\\' | b'/', b'\\' | b'/', ..])
}

pub const fn map_pg_ssl_mode(mode: SslMode) -> PgSslMode {
    match mode {
        SslMode::Disable => PgSslMode::Disable,
        SslMode::Prefer => PgSslMode::Prefer,
        SslMode::Require => PgSslMode::Require,
        SslMode::VerifyCa => PgSslMode::VerifyCa,
        SslMode::VerifyFull => PgSslMode::VerifyFull,
    }
}

pub const fn map_mysql_ssl_mode(mode: SslMode) -> MySqlSslMode {
    match mode {
        SslMode::Disable => MySqlSslMode::Disabled,
        SslMode::Prefer => MySqlSslMode::Preferred,
        SslMode::Require => MySqlSslMode::Required,
        SslMode::VerifyCa => MySqlSslMode::VerifyCa,
        SslMode::VerifyFull => MySqlSslMode::VerifyIdentity,
    }
}

/// Validates an optional CA certificate file path and reads its PEM bytes asynchronously.
///
/// Rejects missing paths, directories, empty/oversized files (> 1 MiB), and non-PEM content
/// before any network connection is attempted.
pub async fn validate_and_load_ca_cert(raw_path: Option<&str>) -> KeelResult<Option<Vec<u8>>> {
    let Some(trimmed) = raw_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if is_unc_or_device_path(trimmed) {
        return Err(KeelError::new(
            "DB_INVALID_CA_CERT",
            "UNC, Windows device, and NUL paths are not allowed for CA certificates.",
        ));
    }

    let path = Path::new(trimmed);
    let meta = tokio::fs::metadata(path).await.map_err(|err| {
        KeelError::with_detail(
            "DB_INVALID_CA_CERT",
            format!("CA certificate file could not be accessed: {trimmed}"),
            err.to_string(),
        )
    })?;

    if !meta.is_file() {
        return Err(KeelError::new(
            "DB_INVALID_CA_CERT",
            format!("CA certificate path is not a regular file: {trimmed}"),
        ));
    }
    if meta.len() == 0 {
        return Err(KeelError::new(
            "DB_INVALID_CA_CERT",
            "CA certificate file is empty.",
        ));
    }
    if meta.len() > MAX_CA_CERT_BYTES {
        return Err(KeelError::new(
            "DB_INVALID_CA_CERT",
            format!(
                "CA certificate file exceeds the {} KiB size limit.",
                MAX_CA_CERT_BYTES / 1024
            ),
        ));
    }

    let bytes = tokio::fs::read(path).await.map_err(|err| {
        KeelError::with_detail(
            "DB_INVALID_CA_CERT",
            format!("Failed to read CA certificate file: {trimmed}"),
            err.to_string(),
        )
    })?;

    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_CA_CERT_BYTES {
        return Err(KeelError::new(
            "DB_INVALID_CA_CERT",
            format!(
                "CA certificate file exceeds the {} KiB size limit.",
                MAX_CA_CERT_BYTES / 1024
            ),
        ));
    }

    validate_ca_pem_bytes(&bytes)?;
    Ok(Some(bytes))
}

/// Validates that `bytes` contains at least one valid PEM-encoded X.509 certificate block.
pub fn validate_ca_pem_bytes(bytes: &[u8]) -> KeelResult<()> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        KeelError::new(
            "DB_INVALID_CA_CERT",
            "CA certificate file must be UTF-8 PEM text.",
        )
    })?;

    let begin_marker = "-----BEGIN CERTIFICATE-----";
    let end_marker = "-----END CERTIFICATE-----";
    let mut cert_count = 0usize;
    let mut rest = text;

    while let Some(start_idx) = rest.find(begin_marker) {
        let after_begin = &rest[start_idx + begin_marker.len()..];
        let Some(end_idx) = after_begin.find(end_marker) else {
            return Err(KeelError::new(
                "DB_INVALID_CA_CERT",
                "CA certificate PEM block is missing an END CERTIFICATE marker.",
            ));
        };

        let body: String = after_begin[..end_idx]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if body.is_empty() {
            return Err(KeelError::new(
                "DB_INVALID_CA_CERT",
                "CA certificate PEM block is empty.",
            ));
        }

        let der = BASE64_STANDARD.decode(body.as_bytes()).map_err(|err| {
            KeelError::with_detail(
                "DB_INVALID_CA_CERT",
                "CA certificate contains invalid base64 PEM data.",
                err.to_string(),
            )
        })?;
        if der.first().copied() != Some(0x30) {
            return Err(KeelError::new(
                "DB_INVALID_CA_CERT",
                "CA certificate PEM block does not contain a valid DER X.509 structure.",
            ));
        }

        cert_count += 1;
        rest = &after_begin[end_idx + end_marker.len()..];
    }

    if cert_count == 0 {
        return Err(KeelError::new(
            "DB_INVALID_CA_CERT",
            "CA certificate file must contain at least one PEM CERTIFICATE block.",
        ));
    }

    Ok(())
}

/// Opens and verifies a database connection pool with a bounded timeout.
///
/// Failed pools are dropped/closed immediately and never leaked into state.
/// Passwords are never included in returned error messages.
pub async fn connect_pool(
    profile: &DbConnectionProfile,
    password: Option<&str>,
) -> KeelResult<ActiveDbPool> {
    let timeout = Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS);
    let read_only = profile.read_only;
    let pw = password.unwrap_or_default();
    let ca_pem = if profile.engine == DbEngine::Sqlite {
        None
    } else {
        validate_and_load_ca_cert(profile.ca_cert_path.as_deref()).await?
    };

    match profile.engine {
        DbEngine::Postgres => {
            let mut opts = PgConnectOptions::new()
                .host(if profile.host.trim().is_empty() {
                    "127.0.0.1"
                } else {
                    profile.host.trim()
                })
                .port(if profile.port == 0 {
                    5432
                } else {
                    profile.port
                })
                .username(if profile.username.trim().is_empty() {
                    "postgres"
                } else {
                    profile.username.trim()
                })
                .ssl_mode(map_pg_ssl_mode(profile.ssl_mode));

            if !profile.database.trim().is_empty() {
                opts = opts.database(profile.database.trim());
            }
            if !pw.is_empty() {
                opts = opts.password(pw);
            }
            if profile.ssl_mode != SslMode::Disable {
                if let Some(pem) = ca_pem {
                    opts = opts.ssl_root_cert_from_pem(pem);
                }
            }

            let pool_res = tokio::time::timeout(
                timeout,
                PgPoolOptions::new()
                    .max_connections(8)
                    .acquire_timeout(timeout)
                    .after_connect(move |conn, _| {
                        Box::pin(async move {
                            if read_only {
                                conn.execute("SET default_transaction_read_only = on")
                                    .await?;
                            }
                            Ok(())
                        })
                    })
                    .connect_with(opts),
            )
            .await;

            match pool_res {
                Ok(Ok(pool)) => Ok(ActiveDbPool::Postgres(pool)),
                Ok(Err(err)) => Err(classify_connect_error(
                    "PostgreSQL",
                    &err.to_string(),
                    password,
                )),
                Err(_) => Err(KeelError::new(
                    "DB_CONNECT_TIMEOUT",
                    format!(
                        "Timed out connecting to PostgreSQL at {}:{}",
                        profile.host, profile.port
                    ),
                )),
            }
        }
        DbEngine::Mysql | DbEngine::Mariadb => {
            let mut opts = MySqlConnectOptions::new()
                .host(if profile.host.trim().is_empty() {
                    "127.0.0.1"
                } else {
                    profile.host.trim()
                })
                .port(if profile.port == 0 {
                    3306
                } else {
                    profile.port
                })
                .username(if profile.username.trim().is_empty() {
                    "root"
                } else {
                    profile.username.trim()
                })
                .ssl_mode(map_mysql_ssl_mode(profile.ssl_mode));

            if !profile.database.trim().is_empty() {
                opts = opts.database(profile.database.trim());
            }
            if !pw.is_empty() {
                opts = opts.password(pw);
            }
            if profile.ssl_mode != SslMode::Disable {
                if let Some(pem) = ca_pem {
                    opts = opts.ssl_ca_from_pem(pem);
                }
            }

            let engine_label = if profile.engine == DbEngine::Mariadb {
                "MariaDB"
            } else {
                "MySQL"
            };

            let pool_res = tokio::time::timeout(
                timeout,
                MySqlPoolOptions::new()
                    .max_connections(8)
                    .acquire_timeout(timeout)
                    .after_connect(move |conn, _| {
                        Box::pin(async move {
                            if read_only {
                                conn.execute("SET SESSION TRANSACTION READ ONLY").await?;
                            }
                            Ok(())
                        })
                    })
                    .connect_with(opts),
            )
            .await;

            match pool_res {
                Ok(Ok(pool)) => Ok(ActiveDbPool::Mysql(pool)),
                Ok(Err(err)) => Err(classify_connect_error(
                    engine_label,
                    &err.to_string(),
                    password,
                )),
                Err(_) => Err(KeelError::new(
                    "DB_CONNECT_TIMEOUT",
                    format!(
                        "Timed out connecting to {engine_label} at {}:{}",
                        profile.host, profile.port
                    ),
                )),
            }
        }
        DbEngine::Sqlite => {
            let db_path = profile.database.trim();
            if db_path.is_empty() {
                return Err(KeelError::new(
                    "DB_INVALID_CONFIG",
                    "SQLite connection requires a database file path or ':memory:'.",
                ));
            }
            let lower = db_path.to_ascii_lowercase();
            let path_to_check = if lower.starts_with("sqlite://") {
                db_path.get(9..).unwrap_or("")
            } else if lower.starts_with("sqlite:") {
                db_path.get(7..).unwrap_or("")
            } else {
                db_path
            };
            if is_unc_or_device_path(db_path) || is_unc_or_device_path(path_to_check) {
                return Err(KeelError::new(
                    "DB_INVALID_CONFIG",
                    "UNC and Windows device paths are not allowed for SQLite databases.",
                ));
            }
            let conn_str = if db_path == ":memory:" || lower.starts_with("sqlite:") {
                db_path.to_string()
            } else {
                format!("sqlite://{db_path}")
            };

            let mut opts = SqliteConnectOptions::from_str(&conn_str)
                .map_err(|err| {
                    KeelError::with_detail(
                        "DB_INVALID_CONFIG",
                        "Invalid SQLite database path.",
                        redact_secret_text(&err.to_string(), password),
                    )
                })?
                .create_if_missing(false);
            if read_only {
                opts = opts.pragma("query_only", "ON");
            }

            let pool_res = tokio::time::timeout(
                timeout,
                SqlitePoolOptions::new()
                    .max_connections(4)
                    .acquire_timeout(timeout)
                    .connect_with(opts),
            )
            .await;

            match pool_res {
                Ok(Ok(pool)) => Ok(ActiveDbPool::Sqlite(pool)),
                Ok(Err(err)) => Err(classify_connect_error("SQLite", &err.to_string(), password)),
                Err(_) => Err(KeelError::new(
                    "DB_CONNECT_TIMEOUT",
                    "Timed out opening SQLite database.",
                )),
            }
        }
        DbEngine::Libsql => {
            let client = LibsqlClient::connect(
                &profile.host,
                profile.port,
                password,
                profile.ssl_mode,
                ca_pem,
            )
            .await?;
            Ok(ActiveDbPool::Libsql(client))
        }
        DbEngine::Mongodb => {
            let pool = crate::databases::mongo_ops::connect_mongo(profile, password).await?;
            Ok(ActiveDbPool::Mongodb(pool))
        }
        DbEngine::Redis => connect_redis_pool(profile, password, ca_pem, timeout).await,
    }
}

async fn connect_redis_pool(
    profile: &DbConnectionProfile,
    password: Option<&str>,
    ca_pem: Option<Vec<u8>>,
    timeout: Duration,
) -> KeelResult<ActiveDbPool> {
    let host = if profile.host.trim().is_empty() {
        "127.0.0.1"
    } else {
        profile.host.trim()
    };
    let port = if profile.port == 0 {
        6379
    } else {
        profile.port
    };
    let db_index: i64 = profile.database.trim().parse().unwrap_or(0);
    let pw = password.unwrap_or_default();
    let redis_auth = redis::RedisConnectionInfo {
        db: db_index,
        username: if profile.username.trim().is_empty() {
            None
        } else {
            Some(profile.username.trim().to_string())
        },
        password: if pw.is_empty() {
            None
        } else {
            Some(pw.to_string())
        },
        protocol: redis::ProtocolVersion::RESP2,
    };

    match profile.ssl_mode {
        SslMode::Disable => {
            try_redis_connect(
                host, port, redis_auth, false, false, None, password, timeout,
            )
            .await
        }
        SslMode::Prefer => {
            // Local Docker/loopback Redis instances almost always serve plaintext RESP;
            // probe plaintext first so connect and SELECT DB switches avoid an 8s TLS timeout.
            if crate::databases::mongo_ops::is_local_mongo_host(host) {
                let plain_attempt = try_redis_connect(
                    host,
                    port,
                    redis_auth.clone(),
                    false,
                    false,
                    None,
                    password,
                    timeout,
                )
                .await;
                match plain_attempt {
                    Ok(pool) => Ok(pool),
                    Err(err) if err.code == "DB_AUTH_FAILED" => Err(err),
                    Err(_) => {
                        try_redis_connect(
                            host,
                            port,
                            redis_auth,
                            true,
                            false,
                            ca_pem,
                            password,
                            REDIS_PREFER_PROBE_TIMEOUT,
                        )
                        .await
                    }
                }
            } else {
                let tls_attempt = try_redis_connect(
                    host,
                    port,
                    redis_auth.clone(),
                    true,
                    false,
                    ca_pem,
                    password,
                    REDIS_PREFER_PROBE_TIMEOUT,
                )
                .await;
                match tls_attempt {
                    Ok(pool) => Ok(pool),
                    Err(err) if err.code == "DB_AUTH_FAILED" => Err(err),
                    Err(_) => {
                        try_redis_connect(
                            host, port, redis_auth, false, false, None, password, timeout,
                        )
                        .await
                    }
                }
            }
        }
        SslMode::Require => {
            let insecure = ca_pem.is_none();
            try_redis_connect(
                host, port, redis_auth, true, insecure, ca_pem, password, timeout,
            )
            .await
        }
        SslMode::VerifyCa | SslMode::VerifyFull => {
            try_redis_connect(
                host, port, redis_auth, true, false, ca_pem, password, timeout,
            )
            .await
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal Redis TLS/plain builder helper keeps SSL mode branches flat"
)]
async fn try_redis_connect(
    host: &str,
    port: u16,
    redis_auth: redis::RedisConnectionInfo,
    use_tls: bool,
    insecure: bool,
    ca_pem: Option<Vec<u8>>,
    password: Option<&str>,
    timeout: Duration,
) -> KeelResult<ActiveDbPool> {
    let addr = if use_tls {
        redis::ConnectionAddr::TcpTls {
            host: host.to_string(),
            port,
            insecure,
            tls_params: None,
        }
    } else {
        redis::ConnectionAddr::Tcp(host.to_string(), port)
    };

    let info = redis::ConnectionInfo {
        addr,
        redis: redis_auth,
    };

    let client = if use_tls && ca_pem.is_some() {
        RedisClient::build_with_tls(
            info,
            TlsCertificates {
                client_tls: None,
                root_cert: ca_pem,
            },
        )
    } else {
        RedisClient::open(info)
    }
    .map_err(|err| {
        KeelError::with_detail(
            "DB_INVALID_CONFIG",
            "Invalid Redis connection configuration.",
            redact_secret_text(&err.to_string(), password),
        )
    })?;

    let ping_res = tokio::time::timeout(timeout, async {
        let mut conn = client.get_multiplexed_async_connection().await?;
        let _: String = redis::cmd("PING").query_async(&mut conn).await?;
        Ok::<(), redis::RedisError>(())
    })
    .await;

    match ping_res {
        Ok(Ok(())) => Ok(ActiveDbPool::Redis(client)),
        Ok(Err(err)) => Err(classify_connect_error("Redis", &err.to_string(), password)),
        Err(_) => Err(KeelError::new(
            "DB_CONNECT_TIMEOUT",
            format!("Timed out connecting to Redis at {host}:{port}"),
        )),
    }
}

/// Performs a lightweight bounded health check against an active pool.
pub async fn ping_pool(pool: &ActiveDbPool) -> KeelResult<()> {
    let timeout = Duration::from_secs(HEALTH_CHECK_TIMEOUT_SECS);
    match pool {
        ActiveDbPool::Postgres(pg) => {
            if pg.is_closed() {
                return Err(KeelError::new(
                    "DB_CONNECTION_LOST",
                    "PostgreSQL connection pool is closed.",
                ));
            }
            match tokio::time::timeout(timeout, sqlx::query("SELECT 1").execute(pg)).await {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(err)) => Err(KeelError::with_detail(
                    "DB_CONNECTION_LOST",
                    "PostgreSQL connection health check failed.",
                    redact_secret_text(&err.to_string(), None),
                )),
                Err(_) => Err(KeelError::new(
                    "DB_CONNECTION_LOST",
                    "PostgreSQL connection health check timed out.",
                )),
            }
        }
        ActiveDbPool::Mysql(my) => {
            if my.is_closed() {
                return Err(KeelError::new(
                    "DB_CONNECTION_LOST",
                    "MySQL connection pool is closed.",
                ));
            }
            match tokio::time::timeout(timeout, sqlx::query("SELECT 1").execute(my)).await {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(err)) => Err(KeelError::with_detail(
                    "DB_CONNECTION_LOST",
                    "MySQL connection health check failed.",
                    redact_secret_text(&err.to_string(), None),
                )),
                Err(_) => Err(KeelError::new(
                    "DB_CONNECTION_LOST",
                    "MySQL connection health check timed out.",
                )),
            }
        }
        ActiveDbPool::Sqlite(sq) => {
            if sq.is_closed() {
                return Err(KeelError::new(
                    "DB_CONNECTION_LOST",
                    "SQLite connection pool is closed.",
                ));
            }
            match tokio::time::timeout(timeout, sqlx::query("SELECT 1").execute(sq)).await {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(err)) => Err(KeelError::with_detail(
                    "DB_CONNECTION_LOST",
                    "SQLite connection health check failed.",
                    redact_secret_text(&err.to_string(), None),
                )),
                Err(_) => Err(KeelError::new(
                    "DB_CONNECTION_LOST",
                    "SQLite connection health check timed out.",
                )),
            }
        }
        ActiveDbPool::Libsql(client) => client.ping().await,
        ActiveDbPool::Mongodb(pool) => crate::databases::mongo_ops::ping_mongo(pool).await,
        ActiveDbPool::Redis(client) => {
            let ping_res = tokio::time::timeout(timeout, async {
                let mut conn = client.get_multiplexed_async_connection().await?;
                let _: String = redis::cmd("PING").query_async(&mut conn).await?;
                Ok::<(), redis::RedisError>(())
            })
            .await;
            match ping_res {
                Ok(Ok(())) => Ok(()),
                Ok(Err(err)) => Err(KeelError::with_detail(
                    "DB_CONNECTION_LOST",
                    "Redis connection health check failed.",
                    redact_secret_text(&err.to_string(), None),
                )),
                Err(_) => Err(KeelError::new(
                    "DB_CONNECTION_LOST",
                    "Redis connection health check timed out.",
                )),
            }
        }
    }
}

pub fn classify_connect_error(engine: &str, raw: &str, password: Option<&str>) -> KeelError {
    let safe_raw = redact_secret_text(raw, password);
    let lower = safe_raw.to_ascii_lowercase();

    if lower.contains("password authentication failed")
        || lower.contains("access denied for user")
        || lower.contains("wrongpass")
        || lower.contains("noauth")
        || lower.contains("authentication failed")
    {
        return KeelError::with_detail(
            "DB_AUTH_FAILED",
            format!("{engine} authentication failed. Verify username and password."),
            safe_raw,
        );
    }

    if lower.contains("tls")
        || lower.contains("ssl")
        || lower.contains("certificate")
        || lower.contains("handshake")
        || lower.contains("unknown ca")
        || lower.contains("self-signed")
        || lower.contains("self signed")
        || lower.contains("invalid peer")
        || lower.contains("does not support ssl")
        || lower.contains("server refused ssl")
    {
        return KeelError::with_detail(
            "DB_TLS_ERROR",
            format!("{engine} TLS/SSL connection failed. Check SSL mode and CA certificate."),
            safe_raw,
        );
    }

    if lower.contains("timed out") || lower.contains("timeout") {
        return KeelError::with_detail(
            "DB_CONNECT_TIMEOUT",
            format!("Timed out connecting to {engine}."),
            safe_raw,
        );
    }

    KeelError::with_detail(
        "DB_CONNECT_FAILED",
        format!("Failed to connect to {engine}."),
        safe_raw,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn ssl_mode_maps_exhaustively_for_pg_and_mysql() {
        assert!(matches!(
            map_pg_ssl_mode(SslMode::Disable),
            PgSslMode::Disable
        ));
        assert!(matches!(
            map_pg_ssl_mode(SslMode::Prefer),
            PgSslMode::Prefer
        ));
        assert!(matches!(
            map_pg_ssl_mode(SslMode::Require),
            PgSslMode::Require
        ));
        assert!(matches!(
            map_pg_ssl_mode(SslMode::VerifyCa),
            PgSslMode::VerifyCa
        ));
        assert!(matches!(
            map_pg_ssl_mode(SslMode::VerifyFull),
            PgSslMode::VerifyFull
        ));

        assert!(matches!(
            map_mysql_ssl_mode(SslMode::Disable),
            MySqlSslMode::Disabled
        ));
        assert!(matches!(
            map_mysql_ssl_mode(SslMode::Prefer),
            MySqlSslMode::Preferred
        ));
        assert!(matches!(
            map_mysql_ssl_mode(SslMode::Require),
            MySqlSslMode::Required
        ));
        assert!(matches!(
            map_mysql_ssl_mode(SslMode::VerifyCa),
            MySqlSslMode::VerifyCa
        ));
        assert!(matches!(
            map_mysql_ssl_mode(SslMode::VerifyFull),
            MySqlSslMode::VerifyIdentity
        ));
    }

    #[tokio::test]
    async fn ca_cert_validation_rejects_missing_corrupt_and_oversized_files() {
        let missing = std::env::temp_dir().join(format!("keel-missing-ca-{}.pem", Uuid::new_v4()));
        let missing_err = validate_and_load_ca_cert(missing.to_str()).await;
        assert!(matches!(missing_err, Err(ref e) if e.code == "DB_INVALID_CA_CERT"));

        let corrupt = std::env::temp_dir().join(format!("keel-corrupt-ca-{}.pem", Uuid::new_v4()));
        std::fs::write(&corrupt, b"not a pem certificate").expect("write corrupt cert");
        let corrupt_err = validate_and_load_ca_cert(corrupt.to_str()).await;
        let _ = std::fs::remove_file(&corrupt);
        assert!(matches!(corrupt_err, Err(ref e) if e.code == "DB_INVALID_CA_CERT"));

        let oversized =
            std::env::temp_dir().join(format!("keel-oversized-ca-{}.pem", Uuid::new_v4()));
        let big = vec![b'A'; usize::try_from(MAX_CA_CERT_BYTES).expect("u64 fits") + 64];
        std::fs::write(&oversized, &big).expect("write oversized cert");
        let oversized_err = validate_and_load_ca_cert(oversized.to_str()).await;
        let _ = std::fs::remove_file(&oversized);
        assert!(matches!(oversized_err, Err(ref e) if e.code == "DB_INVALID_CA_CERT"));

        let valid = std::env::temp_dir().join(format!("keel-valid-ca-{}.pem", Uuid::new_v4()));
        // Minimal valid base64 encoding of DER SEQUENCE (0x30, 0x03, 0x02, 0x01, 0x00)
        let sample_pem = b"-----BEGIN CERTIFICATE-----\nMAMCAQA=\n-----END CERTIFICATE-----\n";
        std::fs::write(&valid, sample_pem).expect("write valid cert");
        let loaded = validate_and_load_ca_cert(valid.to_str()).await;
        let _ = std::fs::remove_file(&valid);
        assert!(matches!(loaded, Ok(Some(bytes)) if bytes == sample_pem));
    }

    #[test]
    fn classify_connect_error_detects_tls_auth_timeout_and_scrubs_secrets() {
        let tls_err = classify_connect_error(
            "PostgreSQL",
            "server refused SSL connection for postgres://user:my_secret_pw@db:5432/app",
            Some("my_secret_pw"),
        );
        assert_eq!(tls_err.code, "DB_TLS_ERROR");
        assert!(!tls_err.detail.unwrap_or_default().contains("my_secret_pw"));

        let auth_err = classify_connect_error(
            "MySQL",
            "Access denied for user 'root'@'localhost' using password my_secret_pw",
            Some("my_secret_pw"),
        );
        assert_eq!(auth_err.code, "DB_AUTH_FAILED");
        assert!(!auth_err.detail.unwrap_or_default().contains("my_secret_pw"));

        let timeout_err = classify_connect_error("Redis", "operation timed out", None);
        assert_eq!(timeout_err.code, "DB_CONNECT_TIMEOUT");
    }

    #[test]
    fn redis_prefer_uses_fast_probe_and_identifies_local_hosts() {
        assert!(REDIS_PREFER_PROBE_TIMEOUT < Duration::from_secs(2));
        assert!(crate::databases::mongo_ops::is_local_mongo_host(
            "127.0.0.1"
        ));
        assert!(crate::databases::mongo_ops::is_local_mongo_host(
            "localhost"
        ));
        assert!(crate::databases::mongo_ops::is_local_mongo_host("::1"));
        assert!(!crate::databases::mongo_ops::is_local_mongo_host(
            "redis.prod.internal"
        ));
    }

    #[tokio::test]
    async fn rejects_unc_and_device_paths_for_ca_certs_and_sqlite() {
        for bad in [
            r"\\attacker.example\share\ca.pem",
            "//attacker.example/share/ca.pem",
            r"\\?\C:\temp\ca.pem",
            r"\\.\pipe\docker_engine",
        ] {
            let err = validate_and_load_ca_cert(Some(bad))
                .await
                .expect_err("UNC/device CA cert must fail");
            assert_eq!(err.code, "DB_INVALID_CA_CERT");
        }

        for bad_db in [
            r"\\attacker.example\share\evil.db",
            "//attacker.example/share/evil.db",
            r"\\?\C:\evil.db",
            r"\\.\PhysicalDrive0",
            "sqlite:////attacker.example/share/evil.db",
            r"sqlite://\\attacker.example\share\evil.db",
        ] {
            let profile = DbConnectionProfile {
                id: "sqlite-unc".to_string(),
                name: "UNC test".to_string(),
                engine: DbEngine::Sqlite,
                source: crate::contracts::DbConnectionSource::Manual,
                host: "localhost".to_string(),
                port: 0,
                database: bad_db.to_string(),
                username: String::new(),
                container_id: None,
                container_running: true,
                has_password: false,
                ssl_mode: SslMode::Disable,
                ca_cert_path: None,
                read_only: false,
            };
            let err = connect_pool(&profile, None)
                .await
                .err()
                .expect("UNC/device SQLite path must fail");
            assert_eq!(err.code, "DB_INVALID_CONFIG");
        }
    }
}
