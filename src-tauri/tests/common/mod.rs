pub mod bench;

use keel_lib::contracts::{DbConnectionProfile, DbEngine, SslMode};
use keel_lib::databases::schema_crud::{quote_ident_mysql, quote_ident_pg, ActiveDbPool};
use keel_lib::databases::secrets::{parse_connection_uri, DbSecretStore};
use keel_lib::databases::sql_console::{SqlExecuteRequest, TxMode};
use keel_lib::databases::{DatabaseManager, ManualConnectionInput};
use keel_lib::docker::InMemorySecretStore;
use secrecy::ExposeSecret;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use sysinfo::{get_current_pid, ProcessRefreshKind, ProcessesToUpdate, System};
use uuid::Uuid;

pub type TestError = Box<dyn std::error::Error + Send + Sync>;
pub type TestResult<T = ()> = Result<T, TestError>;

pub const TEST_TIMEOUT: Duration = Duration::from_secs(30);
pub const BENCH_TIMEOUT: Duration = Duration::from_secs(180);

/// RAII temporary directory that cleans itself up when dropped, even on test failure.
pub struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    pub fn new(prefix: &str) -> TestResult<Self> {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Generates a unique, valid SQL identifier (`<= 48` chars) for hermetic test isolation.
pub fn unique_ident(prefix: &str) -> String {
    let clean_prefix: String = prefix
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(16)
        .collect();
    let base = if clean_prefix.is_empty() {
        "keel"
    } else {
        clean_prefix.as_str()
    };
    format!("{base}_{}", Uuid::new_v4().simple())
        .chars()
        .take(48)
        .collect()
}

/// Creates an isolated `DatabaseManager` backed by an in-memory secret store
/// so tests never touch Windows Credential Manager or user profiles.
pub fn new_test_manager(data_dir: &Path) -> DatabaseManager {
    let store = DbSecretStore::with_backend(Arc::new(InMemorySecretStore::default()));
    DatabaseManager::with_secret_store(data_dir.to_string_lossy().into_owned(), store)
}

/// Creates an empty SQLite file on disk, registers it on `manager`, and connects.
pub async fn register_and_connect_sqlite_file(
    manager: &DatabaseManager,
    db_path: &Path,
    name: &str,
) -> TestResult<DbConnectionProfile> {
    let db_str = db_path.to_string_lossy().into_owned();
    let opts =
        SqliteConnectOptions::from_str(&format!("sqlite://{db_str}"))?.create_if_missing(true);
    let bootstrap = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await?;
    bootstrap.close().await;

    let profile = manager
        .save_manual_connection(ManualConnectionInput {
            id: None,
            name: name.to_string(),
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
    let connected = manager.connect(&profile.id).await?;
    Ok(connected)
}

/// Parses a connection URI, saves a manual profile on `manager`, and connects.
pub async fn register_and_connect_uri(
    manager: &DatabaseManager,
    name: &str,
    uri: &str,
) -> TestResult<DbConnectionProfile> {
    let parsed = parse_connection_uri(uri)?;
    let profile = manager
        .save_manual_connection(ManualConnectionInput {
            id: None,
            name: name.to_string(),
            engine: parsed.engine,
            host: parsed.host,
            port: parsed.port,
            database: parsed.database,
            username: parsed.username,
            password: parsed
                .password
                .as_ref()
                .map(|s| s.expose_secret().to_string()),
            ssl_mode: parsed.ssl_mode,
            ca_cert_path: parsed.ca_cert_path,
        })
        .await?;
    let connected = manager.connect(&profile.id).await?;
    Ok(connected)
}

pub fn sql_req(tab_id: &str, conn_id: &str, db_name: Option<&str>, sql: &str) -> SqlExecuteRequest {
    SqlExecuteRequest {
        tab_id: tab_id.to_string(),
        connection_id: conn_id.to_string(),
        db_name: db_name.map(str::to_string),
        sql: sql.to_string(),
        confirmed_destructive: false,
        row_limit: None,
        tx_mode: TxMode::Auto,
        timeout_secs: None,
    }
}

pub fn env_opt(var: &str) -> Option<String> {
    std::env::var(var)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn pg_test_url() -> String {
    env_opt("KEEL_TEST_PG_URL")
        .unwrap_or_else(|| "postgres://keel_test:keel_test@127.0.0.1:55432/keel_test".to_string())
}

pub fn mysql_test_url() -> String {
    env_opt("KEEL_TEST_MYSQL_URL")
        .unwrap_or_else(|| "mysql://keel_test:keel_test@127.0.0.1:53306/keel_test".to_string())
}

pub fn redis_test_url() -> String {
    env_opt("KEEL_TEST_REDIS_URL").unwrap_or_else(|| "redis://127.0.0.1:56379/0".to_string())
}

/// Creates a unique PostgreSQL schema, runs `test_fn`, and always drops the schema afterwards.
pub async fn with_pg_schema<F, Fut>(pool: &ActiveDbPool, test_fn: F) -> TestResult
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = TestResult>,
{
    let ActiveDbPool::Postgres(pg) = pool else {
        return Err("expected PostgreSQL pool".into());
    };
    let schema = unique_ident("keel_it");
    let q_schema = quote_ident_pg(&schema)?;
    sqlx::query(&format!("CREATE SCHEMA {q_schema}"))
        .execute(pg)
        .await?;

    let outcome = test_fn(schema.clone()).await;
    let cleanup = sqlx::query(&format!("DROP SCHEMA IF EXISTS {q_schema} CASCADE"))
        .execute(pg)
        .await;

    outcome?;
    cleanup?;
    Ok(())
}

/// Creates a unique MySQL table, runs `test_fn`, and always drops the table afterwards.
pub async fn with_mysql_table<F, Fut>(
    pool: &ActiveDbPool,
    create_table_sql_fn: impl FnOnce(&str) -> String,
    test_fn: F,
) -> TestResult
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = TestResult>,
{
    let ActiveDbPool::Mysql(my) = pool else {
        return Err("expected MySQL pool".into());
    };
    let table = unique_ident("keel_it");
    let q_table = quote_ident_mysql(&table)?;
    let ddl = create_table_sql_fn(&q_table);
    sqlx::query(&ddl).execute(my).await?;

    let outcome = test_fn(table.clone()).await;
    let cleanup = sqlx::query(&format!("DROP TABLE IF EXISTS {q_table}"))
        .execute(my)
        .await;

    outcome?;
    cleanup?;
    Ok(())
}

/// Samples current process resident set size (RSS) in MiB via `sysinfo`.
pub fn sample_rss_mb() -> f64 {
    let Ok(pid) = get_current_pid() else {
        return 0.0;
    };
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        false,
        ProcessRefreshKind::nothing().with_memory(),
    );
    sys.process(pid).map_or(0.0, |proc_info| {
        proc_info.memory() as f64 / (1024.0 * 1024.0)
    })
}

#[allow(
    clippy::print_stdout,
    reason = "benchmark suite prints measured performance metrics to stdout for report capture"
)]
pub fn emit_bench_line(line: &str) {
    println!("{line}");
}
