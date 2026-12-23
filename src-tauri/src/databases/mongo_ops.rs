use crate::contracts::{
    DbCellValue, DbColumnDef, DbConnectionProfile, DbConnectionSource, DbEngine, DbIndexInfo,
    DbRowPage, DbSchemaTable, DbTableStructure, KeelError, KeelResult, SslMode,
    MAX_SAFE_JS_INTEGER,
};
use crate::databases::schema_crud::{validate_and_load_ca_cert, DbRowQueryRequest, SortDirection};
use crate::databases::secrets::redact_secret_text;
use crate::databases::sql_console::{DestructiveSqlKind, DestructiveSqlWarning};
use futures_util::stream::TryStreamExt;
use mongodb::bson::{self, doc, oid::ObjectId, Bson, Document};
use mongodb::options::{ClientOptions, Credential, Tls, TlsOptions};
use mongodb::Client;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::{self, Write};
use std::path::PathBuf;
use std::time::Duration;

const MONGO_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const MONGO_PREFER_PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
const MONGO_OP_TIMEOUT: Duration = Duration::from_secs(15);
const SCHEMA_SAMPLE_LIMIT: i64 = 100;

/// Cloneable `MongoDB` connection pool wrapper holding the underlying `mongodb::Client`
/// and active database name for Browser / Studio / Query Console operations.
#[derive(Clone)]
pub struct MongoPool {
    client: Client,
    default_database: String,
}

impl fmt::Debug for MongoPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MongoPool")
            .field("default_database", &self.default_database)
            .finish_non_exhaustive()
    }
}

impl MongoPool {
    pub fn default_database(&self) -> &str {
        &self.default_database
    }

    /// Returns a lightweight clone pointing at `db_name` without opening new TCP connections.
    #[must_use]
    pub fn with_database(&self, db_name: &str) -> Self {
        let trimmed = db_name.trim();
        Self {
            client: self.client.clone(),
            default_database: if trimmed.is_empty() {
                "admin".to_string()
            } else {
                trimmed.to_string()
            },
        }
    }

    pub fn effective_database<'a>(&'a self, candidate: &'a str) -> &'a str {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            self.default_database.as_str()
        } else {
            trimmed
        }
    }
}

/// Outcome returned by `execute_mongo_console` for the Keel Query Console.
#[derive(Debug, Clone)]
pub struct MongoConsoleOutcome {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<DbCellValue>>,
    pub truncated: bool,
    pub affected_rows: Option<u64>,
    pub message: Option<String>,
    pub destructive_warning: Option<DestructiveSqlWarning>,
}

/// Returns `true` if `name` is one of `MongoDB`'s protected internal system databases.
pub fn is_mongo_system_database(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "admin" | "local" | "config"
    )
}

fn build_mongo_uri(profile: &DbConnectionProfile) -> (String, bool) {
    let raw_host = profile.host.trim();
    if raw_host.starts_with("mongodb+srv://") {
        return (raw_host.to_string(), true);
    }
    if raw_host.starts_with("mongodb://") {
        return (raw_host.to_string(), false);
    }
    let host = if raw_host.is_empty() {
        "127.0.0.1"
    } else {
        raw_host
    };
    let port = if profile.port == 0 {
        27017
    } else {
        profile.port
    };
    let formatted_host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    (format!("mongodb://{formatted_host}:{port}"), false)
}

fn resolve_target_db(profile: &DbConnectionProfile) -> String {
    let trimmed = profile.database.trim();
    if trimmed.is_empty() {
        "admin".to_string()
    } else {
        trimmed.to_string()
    }
}

fn apply_tls_mode(options: &mut ClientOptions, ssl_mode: SslMode, ca_path: Option<PathBuf>) {
    match ssl_mode {
        SslMode::Disable => {
            options.tls = Some(Tls::Disabled);
        }
        SslMode::Require | SslMode::Prefer => {
            let mut tls_opts = TlsOptions::default();
            tls_opts.allow_invalid_certificates = Some(ca_path.is_none());
            tls_opts.ca_file_path = ca_path;
            options.tls = Some(Tls::Enabled(tls_opts));
        }
        SslMode::VerifyCa | SslMode::VerifyFull => {
            let mut tls_opts = TlsOptions::default();
            tls_opts.allow_invalid_certificates = Some(false);
            tls_opts.ca_file_path = ca_path;
            options.tls = Some(Tls::Enabled(tls_opts));
        }
    }
}

fn is_auth_error(err_text: &str) -> bool {
    let lower = err_text.to_ascii_lowercase();
    lower.contains("authentication failed")
        || lower.contains("auth failed")
        || lower.contains("unauthorized")
        || lower.contains("command ping requires authentication")
        || lower.contains("mechanism")
}

fn classify_mongo_error(op_label: &str, raw: &str, password: Option<&str>) -> KeelError {
    let safe_raw = redact_secret_text(raw, password);
    let lower = safe_raw.to_ascii_lowercase();
    if is_auth_error(&lower) {
        return KeelError::with_detail(
            "DB_AUTH_FAILED",
            format!("{op_label}: MongoDB authentication failed. Verify username and password."),
            safe_raw,
        );
    }
    if lower.contains("timed out") || lower.contains("server selection") {
        return KeelError::with_detail(
            "DB_CONNECT_TIMEOUT",
            format!("{op_label}: Timed out connecting to MongoDB server."),
            safe_raw,
        );
    }
    if lower.contains("certificate")
        || lower.contains("tls")
        || lower.contains("ssl")
        || lower.contains("webpki")
    {
        return KeelError::with_detail(
            "DB_TLS_ERROR",
            format!("{op_label}: MongoDB TLS handshake failed."),
            safe_raw,
        );
    }
    KeelError::with_detail("DB_CONNECT_FAILED", format!("{op_label} failed."), safe_raw)
}

/// Returns `true` if `host` refers to a loopback address (`127.0.0.1`, `localhost`, `::1`).
pub fn is_local_mongo_host(raw_host: &str) -> bool {
    let trimmed = raw_host.trim();
    if trimmed.is_empty() {
        return true;
    }
    let without_scheme = trimmed
        .strip_prefix("mongodb+srv://")
        .or_else(|| trimmed.strip_prefix("mongodb://"))
        .unwrap_or(trimmed);
    let authority = without_scheme
        .split(['/', '?'])
        .next()
        .unwrap_or(without_scheme);
    let host_part = authority.rsplit('@').next().unwrap_or(authority);
    let host_only = if let Some(rest) = host_part.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else if host_part.parse::<std::net::IpAddr>().is_ok() {
        host_part
    } else {
        host_part.split(':').next().unwrap_or(host_part)
    };
    matches!(
        host_only.trim().to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1" | "host.docker.internal"
    )
}

/// Sorts `MongoDB` database names with user databases first and system DBs (`admin`, `config`, `local`) last.
pub fn sort_mongo_databases(mut names: Vec<String>) -> Vec<String> {
    names.sort_by(|a, b| {
        let a_sys = is_mongo_system_database(a);
        let b_sys = is_mongo_system_database(b);
        a_sys
            .cmp(&b_sys)
            .then_with(|| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()))
            .then_with(|| a.cmp(b))
    });
    names
}

async fn try_build_and_ping(
    base_uri: &str,
    is_srv: bool,
    profile: &DbConnectionProfile,
    password: Option<&str>,
    ssl_mode: SslMode,
    ca_path: Option<PathBuf>,
    timeout: Duration,
) -> Result<MongoPool, KeelError> {
    let mut options = ClientOptions::parse(base_uri).await.map_err(|err| {
        classify_mongo_error(
            "Invalid MongoDB connection options",
            &err.to_string(),
            password,
        )
    })?;

    options.connect_timeout = Some(timeout);
    options.server_selection_timeout = Some(timeout);
    let default_database = resolve_target_db(profile);
    options.default_database = Some(default_database.clone());
    if !is_srv {
        options.direct_connection = Some(true);
    }

    let trimmed_user = profile.username.trim();
    let pw = password.unwrap_or_default();
    if !trimmed_user.is_empty() || !pw.is_empty() {
        options.credential = Some(
            Credential::builder()
                .username((!trimmed_user.is_empty()).then(|| trimmed_user.to_string()))
                .password((!pw.is_empty()).then(|| pw.to_string()))
                .source(Some("admin".to_string()))
                .build(),
        );
    }

    apply_tls_mode(&mut options, ssl_mode, ca_path);

    let client = Client::with_options(options).map_err(|err| {
        classify_mongo_error("Initialize MongoDB client", &err.to_string(), password)
    })?;
    let pool = MongoPool {
        client,
        default_database,
    };
    ping_mongo_with_timeout(&pool, timeout)
        .await
        .map_err(|err| {
            let detail = err.detail.unwrap_or(err.message);
            classify_mongo_error("MongoDB connection", &detail, password)
        })?;
    Ok(pool)
}

/// Connects to a `MongoDB` instance, validates TLS/CA config, and executes an immediate `ping`.
///
/// Under `SslMode::Prefer`, local/Docker endpoints try plaintext first for sub-50ms startup and
/// fall back to TLS if rejected; remote endpoints probe TLS quickly before plaintext fallback.
/// Never falls back under `Require`, `VerifyCa`, or `VerifyFull`.
pub async fn connect_mongo(
    profile: &DbConnectionProfile,
    password: Option<&str>,
) -> KeelResult<MongoPool> {
    let ca_validated = validate_and_load_ca_cert(profile.ca_cert_path.as_deref()).await?;
    let ca_path = ca_validated
        .and(profile.ca_cert_path.as_deref())
        .map(|p| PathBuf::from(p.trim()));
    let (uri, is_srv) = build_mongo_uri(profile);

    match profile.ssl_mode {
        SslMode::Prefer
            if ca_path.is_none()
                && !is_srv
                && (profile.source == DbConnectionSource::Docker
                    || is_local_mongo_host(&profile.host)) =>
        {
            match try_build_and_ping(
                &uri,
                false,
                profile,
                password,
                SslMode::Disable,
                None,
                MONGO_PREFER_PROBE_TIMEOUT,
            )
            .await
            {
                Ok(pool) => Ok(pool),
                Err(plain_err) if plain_err.code != "DB_AUTH_FAILED" => try_build_and_ping(
                    &uri,
                    false,
                    profile,
                    password,
                    SslMode::Prefer,
                    None,
                    MONGO_CONNECT_TIMEOUT,
                )
                .await
                .map_err(|_| plain_err),
                Err(err) => Err(err),
            }
        }
        SslMode::Prefer => {
            match try_build_and_ping(
                &uri,
                is_srv,
                profile,
                password,
                SslMode::Prefer,
                ca_path.clone(),
                MONGO_PREFER_PROBE_TIMEOUT,
            )
            .await
            {
                Ok(pool) => Ok(pool),
                Err(tls_err)
                    if tls_err.code != "DB_AUTH_FAILED" && !is_srv && ca_path.is_none() =>
                {
                    try_build_and_ping(
                        &uri,
                        false,
                        profile,
                        password,
                        SslMode::Disable,
                        None,
                        MONGO_CONNECT_TIMEOUT,
                    )
                    .await
                    .map_err(|_| tls_err)
                }
                Err(err) => Err(err),
            }
        }
        mode => {
            try_build_and_ping(
                &uri,
                is_srv,
                profile,
                password,
                mode,
                ca_path,
                MONGO_CONNECT_TIMEOUT,
            )
            .await
        }
    }
}

async fn ping_mongo_with_timeout(pool: &MongoPool, timeout: Duration) -> KeelResult<()> {
    let db = pool.client.database(&pool.default_database);
    match tokio::time::timeout(timeout, db.run_command(doc! { "ping": 1 })).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(err)) => Err(KeelError::with_detail(
            "DB_CONNECTION_LOST",
            "MongoDB connection health check failed.",
            redact_secret_text(&err.to_string(), None),
        )),
        Err(_) => Err(KeelError::new(
            "DB_CONNECTION_LOST",
            "MongoDB connection health check timed out.",
        )),
    }
}

/// Runs `{ ping: 1 }` against the active `MongoDB` database to verify pool health.
pub async fn ping_mongo(pool: &MongoPool) -> KeelResult<()> {
    ping_mongo_with_timeout(pool, MONGO_CONNECT_TIMEOUT).await
}

/// Lists all visible database names on the connected `MongoDB` server, with user DBs before system DBs.
pub async fn list_databases(pool: &MongoPool) -> KeelResult<Vec<String>> {
    match tokio::time::timeout(MONGO_OP_TIMEOUT, pool.client.list_database_names()).await {
        Ok(Ok(names)) => Ok(sort_mongo_databases(names)),
        Ok(Err(err)) => Err(KeelError::with_detail(
            "DB_QUERY_ERROR",
            "Failed to list MongoDB databases.",
            redact_secret_text(&err.to_string(), None),
        )),
        Err(_) => Err(KeelError::new(
            "DB_QUERY_TIMEOUT",
            "Timed out listing MongoDB databases.",
        )),
    }
}

/// Lists collections in `db_name` along with estimated document counts.
pub async fn list_collections(pool: &MongoPool, db_name: &str) -> KeelResult<Vec<DbSchemaTable>> {
    let target_db = pool.effective_database(db_name).to_string();
    let db = pool.client.database(&target_db);

    let mut names = match tokio::time::timeout(MONGO_OP_TIMEOUT, db.list_collection_names()).await {
        Ok(Ok(names)) => names,
        Ok(Err(err)) => {
            return Err(KeelError::with_detail(
                "DB_QUERY_ERROR",
                format!("Failed to list collections in '{target_db}'."),
                redact_secret_text(&err.to_string(), None),
            ));
        }
        Err(_) => {
            return Err(KeelError::new(
                "DB_QUERY_TIMEOUT",
                "Timed out listing MongoDB collections.",
            ));
        }
    };

    names.retain(|n| !n.starts_with("system."));
    names.sort();

    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let coll = db.collection::<Document>(&name);
        let est = tokio::time::timeout(MONGO_CONNECT_TIMEOUT, coll.estimated_document_count())
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|n| i64::try_from(n).ok());
        out.push(DbSchemaTable {
            schema: target_db.clone(),
            name,
            row_estimate: est,
            has_primary_key: true,
        });
    }
    Ok(out)
}

/// Returns the canonical human-readable BSON type name for UI schema/structure panels.
pub fn bson_type_label(val: &Bson) -> &'static str {
    match val {
        Bson::Double(_) => "double",
        Bson::String(_) => "string",
        Bson::Array(_) => "array",
        Bson::Document(_) => "object",
        Bson::Boolean(_) => "bool",
        Bson::Null => "null",
        Bson::RegularExpression(_) => "regex",
        Bson::Int32(_) => "int32",
        Bson::Timestamp(_) => "timestamp",
        Bson::Int64(_) => "int64",
        Bson::Decimal128(_) => "decimal128",
        Bson::ObjectId(_) => "objectId",
        Bson::DateTime(_) => "date",
        Bson::Binary(_) => "binary",
        _ => "bson",
    }
}

/// Converts a `Bson` field value into Keel's JSON-safe [`DbCellValue`].
///
/// Nested documents and arrays are serialized into compact JSON strings so they render cleanly in
/// `DataGrid` cells and inspect/edit smoothly inside `RowInspector`.
pub fn bson_to_cell_value(val: &Bson) -> DbCellValue {
    match val {
        Bson::Null | Bson::Undefined => DbCellValue::Null,
        Bson::Boolean(b) => DbCellValue::Bool(*b),
        Bson::Int32(n) => DbCellValue::Int(i64::from(*n)),
        Bson::Int64(n) => DbCellValue::Int(*n),
        Bson::Double(f) => {
            if f.is_finite() {
                DbCellValue::Float(*f)
            } else {
                DbCellValue::Null
            }
        }
        Bson::String(s) => DbCellValue::String(s.clone()),
        Bson::ObjectId(oid) => DbCellValue::String(oid.to_hex()),
        Bson::DateTime(dt) => {
            let formatted = dt
                .try_to_rfc3339_string()
                .unwrap_or_else(|_| dt.timestamp_millis().to_string());
            DbCellValue::String(formatted)
        }
        Bson::Decimal128(dec) => DbCellValue::String(dec.to_string()),
        Bson::Document(_) | Bson::Array(_) => {
            let json_val = val.clone().into_relaxed_extjson();
            DbCellValue::String(
                serde_json::to_string(&json_val).unwrap_or_else(|_| "{...}".to_string()),
            )
        }
        other => {
            let json_val = other.clone().into_relaxed_extjson();
            DbCellValue::String(
                serde_json::to_string(&json_val).unwrap_or_else(|_| format!("{other:?}")),
            )
        }
    }
}

/// Converts a user-supplied [`DbCellValue`] into a [`Bson`] value when inserting or updating documents.
pub fn cell_value_to_bson(val: &DbCellValue) -> Bson {
    match val {
        DbCellValue::Null => Bson::Null,
        DbCellValue::Bool(b) => Bson::Boolean(*b),
        DbCellValue::Int(n) => i32::try_from(*n).map_or(Bson::Int64(*n), Bson::Int32),
        DbCellValue::Float(f) => Bson::Double(*f),
        DbCellValue::String(s) => {
            let trimmed = s.trim();
            if (trimmed.starts_with('{') && trimmed.ends_with('}'))
                || (trimmed.starts_with('[') && trimmed.ends_with(']'))
            {
                if let Ok(json_val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                    if let Ok(bson_val) = bson::to_bson(&json_val) {
                        return bson_val;
                    }
                }
            }
            Bson::String(s.clone())
        }
    }
}

/// Parses an `_id` cell value back into the matching MongoDB `_id` BSON value
/// (converting 24-character hex strings into `ObjectId` cleanly, with string fallback).
pub fn parse_mongo_id_bson(val: &DbCellValue) -> KeelResult<Bson> {
    match val {
        DbCellValue::String(raw) => {
            let trimmed = raw.trim();
            if trimmed.len() == 24 {
                if let Ok(oid) = ObjectId::parse_str(trimmed) {
                    return Ok(Bson::ObjectId(oid));
                }
            }
            Ok(Bson::String(raw.clone()))
        }
        DbCellValue::Int(n) => Ok(Bson::Int64(*n)),
        DbCellValue::Bool(b) => Ok(Bson::Boolean(*b)),
        DbCellValue::Float(f) => Ok(Bson::Double(*f)),
        DbCellValue::Null => Err(KeelError::new(
            "DB_INVALID_PRIMARY_KEY",
            "Document _id cannot be null.",
        )),
    }
}

/// `_id` values a grid cell may stand for. A 64-bit integer too large for JavaScript arrives as a
/// string, so the stored `Int64` has to be tried next to the literal string.
fn mongo_id_candidates(val: &DbCellValue) -> KeelResult<Vec<Bson>> {
    let mut ids = vec![parse_mongo_id_bson(val)?];
    if let DbCellValue::String(raw) = val {
        if let Ok(n) = raw.parse::<i64>() {
            if n.unsigned_abs() > MAX_SAFE_JS_INTEGER.unsigned_abs() {
                ids.push(Bson::Int64(n));
            }
        }
    }
    Ok(ids)
}

/// Converts an edited cell while keeping the field's stored BSON type when the grid can only show
/// that type as text. Anything that no longer parses as that type is stored as the user typed it.
fn cell_value_to_bson_like(existing: Option<&Bson>, val: &DbCellValue) -> Bson {
    if let DbCellValue::String(raw) = val {
        let trimmed = raw.trim();
        let same_type = match existing {
            Some(Bson::Int64(_)) => trimmed.parse::<i64>().ok().map(Bson::Int64),
            Some(Bson::Decimal128(_)) => trimmed
                .parse::<bson::Decimal128>()
                .ok()
                .map(Bson::Decimal128),
            Some(Bson::DateTime(_)) => bson::DateTime::parse_rfc3339_str(trimmed)
                .ok()
                .map(Bson::DateTime),
            Some(Bson::ObjectId(_)) => ObjectId::parse_str(trimmed).ok().map(Bson::ObjectId),
            _ => None,
        };
        if let Some(converted) = same_type {
            return converted;
        }
    }
    cell_value_to_bson(val)
}

/// Parses an optional JSON filter string into a `bson::Document`.
pub fn parse_mongo_filter_json(raw: Option<&str>) -> KeelResult<Document> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(doc! {});
    };
    let json_val: serde_json::Value = serde_json::from_str(trimmed).map_err(|err| {
        KeelError::with_detail(
            "DB_QUERY_SYNTAX_ERROR",
            "MongoDB filter must be a valid JSON object (e.g. {\"category\": \"hardware\"}).",
            err.to_string(),
        )
    })?;
    let serde_json::Value::Object(_) = json_val else {
        return Err(KeelError::new(
            "DB_QUERY_SYNTAX_ERROR",
            "MongoDB filter must be a JSON object (e.g. {\"status\": \"active\"}).",
        ));
    };
    bson::to_document(&json_val).map_err(|err| {
        KeelError::with_detail(
            "DB_QUERY_SYNTAX_ERROR",
            "Failed to convert JSON filter into MongoDB query document.",
            err.to_string(),
        )
    })
}

/// Computes deterministic ordered [`DbColumnDef`] metadata from a slice of BSON documents,
/// always pinning `_id` first and marking it primary key.
pub fn infer_columns_from_docs(docs: &[Document]) -> Vec<DbColumnDef> {
    let mut keys = BTreeSet::new();
    let mut types_by_key: BTreeMap<String, &'static str> = BTreeMap::new();
    let mut nullable_keys = BTreeSet::new();

    for d in docs {
        for (k, v) in d {
            keys.insert(k.clone());
            if matches!(v, Bson::Null | Bson::Undefined) {
                nullable_keys.insert(k.clone());
            } else {
                types_by_key
                    .entry(k.clone())
                    .or_insert_with(|| bson_type_label(v));
            }
        }
    }

    for k in &keys {
        for d in docs {
            if !d.contains_key(k) {
                nullable_keys.insert(k.clone());
                break;
            }
        }
    }

    let mut cols = Vec::with_capacity(keys.len().max(1));
    if docs.is_empty() || keys.contains("_id") {
        cols.push(DbColumnDef {
            name: "_id".to_string(),
            data_type: types_by_key
                .get("_id")
                .copied()
                .unwrap_or("objectId")
                .to_string(),
            nullable: false,
            is_primary_key: true,
            default_value: None,
        });
    }

    for k in keys {
        if k == "_id" {
            continue;
        }
        cols.push(DbColumnDef {
            data_type: types_by_key.get(&k).copied().unwrap_or("mixed").to_string(),
            nullable: nullable_keys.contains(&k),
            is_primary_key: false,
            default_value: None,
            name: k,
        });
    }
    cols
}

fn docs_to_row_maps(
    docs: &[Document],
    columns: &[DbColumnDef],
) -> Vec<HashMap<String, DbCellValue>> {
    docs.iter()
        .map(|d| {
            let mut map = HashMap::with_capacity(columns.len());
            for col in columns {
                let cell = d
                    .get(&col.name)
                    .map_or(DbCellValue::Null, bson_to_cell_value);
                map.insert(col.name.clone(), cell);
            }
            map
        })
        .collect()
}

fn docs_to_tabular_rows(docs: &[Document], columns: &[DbColumnDef]) -> Vec<Vec<DbCellValue>> {
    docs.iter()
        .map(|d| {
            columns
                .iter()
                .map(|col| {
                    d.get(&col.name)
                        .map_or(DbCellValue::Null, bson_to_cell_value)
                })
                .collect()
        })
        .collect()
}

async fn sample_collection_docs(
    pool: &MongoPool,
    db_name: &str,
    collection: &str,
) -> KeelResult<Vec<Document>> {
    let target_db = pool.effective_database(db_name);
    let coll = pool
        .client
        .database(target_db)
        .collection::<Document>(collection);
    let mut cursor = tokio::time::timeout(
        MONGO_OP_TIMEOUT,
        coll.find(doc! {}).limit(SCHEMA_SAMPLE_LIMIT),
    )
    .await
    .map_err(|_| {
        KeelError::new(
            "DB_QUERY_TIMEOUT",
            "Timed out sampling MongoDB collection schema.",
        )
    })?
    .map_err(|err| {
        KeelError::with_detail(
            "DB_QUERY_ERROR",
            format!("Failed to sample collection '{collection}'."),
            redact_secret_text(&err.to_string(), None),
        )
    })?;

    let mut docs = Vec::new();
    while let Some(doc_item) = cursor.try_next().await.map_err(|err| {
        KeelError::with_detail(
            "DB_QUERY_ERROR",
            format!("Failed reading document stream for '{collection}'."),
            redact_secret_text(&err.to_string(), None),
        )
    })? {
        docs.push(doc_item);
    }
    Ok(docs)
}

/// Infers collection field columns by sampling up to 100 documents.
pub async fn get_collection_columns(
    pool: &MongoPool,
    db_name: &str,
    collection: &str,
) -> KeelResult<Vec<DbColumnDef>> {
    let docs = sample_collection_docs(pool, db_name, collection).await?;
    Ok(infer_columns_from_docs(&docs))
}

/// Inspects sampled fields, indexes, and summary command syntax for a `MongoDB` collection.
pub async fn inspect_collection(
    pool: &MongoPool,
    db_name: &str,
    collection: &str,
) -> KeelResult<DbTableStructure> {
    let target_db = pool.effective_database(db_name).to_string();
    let columns = get_collection_columns(pool, &target_db, collection).await?;
    let coll = pool
        .client
        .database(&target_db)
        .collection::<Document>(collection);

    let mut idx_cursor = tokio::time::timeout(MONGO_OP_TIMEOUT, coll.list_indexes())
        .await
        .map_err(|_| {
            KeelError::new(
                "DB_QUERY_TIMEOUT",
                "Timed out inspecting MongoDB collection indexes.",
            )
        })?
        .map_err(|err| {
            KeelError::with_detail(
                "DB_QUERY_ERROR",
                format!("Failed to list indexes for '{collection}'."),
                redact_secret_text(&err.to_string(), None),
            )
        })?;

    let mut indexes = Vec::new();
    while let Some(idx) = idx_cursor.try_next().await.map_err(|err| {
        KeelError::with_detail(
            "DB_QUERY_ERROR",
            format!("Failed reading index metadata for '{collection}'."),
            redact_secret_text(&err.to_string(), None),
        )
    })? {
        let name = idx
            .options
            .as_ref()
            .and_then(|o| o.name.clone())
            .unwrap_or_else(|| "unnamed_index".to_string());
        let is_primary = name == "_id_";
        let is_unique = is_primary || idx.options.as_ref().and_then(|o| o.unique).unwrap_or(false);
        let cols = idx
            .keys
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>();
        let predicate = idx
            .options
            .as_ref()
            .and_then(|o| o.partial_filter_expression.as_ref())
            .map(|doc_val| {
                serde_json::to_string(&Bson::Document(doc_val.clone()).into_relaxed_extjson())
                    .unwrap_or_default()
            });
        let definition =
            serde_json::to_string(&Bson::Document(idx.keys.clone()).into_relaxed_extjson()).ok();
        indexes.push(DbIndexInfo {
            name,
            columns: cols,
            is_unique,
            is_primary,
            method: "btree".to_string(),
            predicate,
            definition,
        });
    }

    let mut ddl = String::new();
    let _ = writeln!(ddl, "// MongoDB collection: {target_db}.{collection}");
    let _ = writeln!(
        ddl,
        "db.createCollection({});",
        serde_json::to_string(collection).unwrap_or_else(|_| format!("\"{collection}\""))
    );
    for idx in &indexes {
        if !idx.is_primary {
            if let Some(ref def) = idx.definition {
                let _ = writeln!(
                    ddl,
                    "db.getCollection({}).createIndex({def});",
                    serde_json::to_string(collection)
                        .unwrap_or_else(|_| format!("\"{collection}\""))
                );
            }
        }
    }

    Ok(DbTableStructure {
        schema: target_db,
        table: collection.to_string(),
        engine: DbEngine::Mongodb,
        columns,
        indexes,
        foreign_keys: Vec::new(),
        constraints: Vec::new(),
        ddl,
        truncated: false,
    })
}

/// Executes a paginated query against a `MongoDB` collection with JSON filtering and sorting.
pub async fn query_documents(
    pool: &MongoPool,
    req: &DbRowQueryRequest,
    limit: u32,
    offset: u32,
) -> KeelResult<DbRowPage> {
    let target_db = pool.effective_database(&req.schema).to_string();
    let coll = pool
        .client
        .database(&target_db)
        .collection::<Document>(&req.table);

    let filter = parse_mongo_filter_json(req.where_clause.as_deref())?;
    let total_count = tokio::time::timeout(MONGO_OP_TIMEOUT, coll.count_documents(filter.clone()))
        .await
        .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "Timed out counting MongoDB documents."))?
        .map_err(|err| {
            KeelError::with_detail(
                "DB_QUERY_ERROR",
                format!("Failed counting documents in '{}'.", req.table),
                redact_secret_text(&err.to_string(), None),
            )
        })?;

    let mut find = coll
        .find(filter)
        .skip(u64::from(offset))
        .limit(i64::from(limit));

    if let Some(sort_col) = req
        .sort_column
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let dir = match req.sort_direction.unwrap_or(SortDirection::Asc) {
            SortDirection::Asc => 1_i32,
            SortDirection::Desc => -1_i32,
        };
        find = find.sort(doc! { sort_col: dir });
    }

    let mut cursor = tokio::time::timeout(MONGO_OP_TIMEOUT, find)
        .await
        .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "Timed out querying MongoDB documents."))?
        .map_err(|err| {
            KeelError::with_detail(
                "DB_QUERY_ERROR",
                format!("Failed querying documents in '{}'.", req.table),
                redact_secret_text(&err.to_string(), None),
            )
        })?;

    let mut docs = Vec::new();
    while let Some(doc_item) = cursor.try_next().await.map_err(|err| {
        KeelError::with_detail(
            "DB_QUERY_ERROR",
            format!("Failed reading documents from '{}'.", req.table),
            redact_secret_text(&err.to_string(), None),
        )
    })? {
        docs.push(doc_item);
    }

    let columns = infer_columns_from_docs(&docs);
    let rows = docs_to_row_maps(&docs, &columns);

    Ok(DbRowPage {
        schema: target_db,
        table: req.table.clone(),
        columns,
        rows,
        total_count,
        limit,
        offset,
        has_primary_key: true,
    })
}

/// Inserts a new document into a `MongoDB` collection.
pub async fn insert_document(
    pool: &MongoPool,
    db_name: &str,
    collection: &str,
    values: &HashMap<String, DbCellValue>,
) -> KeelResult<u64> {
    let target_db = pool.effective_database(db_name);
    let coll = pool
        .client
        .database(target_db)
        .collection::<Document>(collection);
    let mut doc_to_insert = Document::new();
    for (k, v) in values {
        if k == "_id" {
            if matches!(v, DbCellValue::Null)
                || matches!(v, DbCellValue::String(s) if s.trim().is_empty())
            {
                continue;
            }
            doc_to_insert.insert("_id", parse_mongo_id_bson(v)?);
        } else {
            doc_to_insert.insert(k, cell_value_to_bson(v));
        }
    }

    tokio::time::timeout(MONGO_OP_TIMEOUT, coll.insert_one(doc_to_insert))
        .await
        .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "Timed out inserting MongoDB document."))?
        .map_err(|err| {
            KeelError::with_detail(
                "DB_INSERT_FAILED",
                "Failed to insert MongoDB document.",
                redact_secret_text(&err.to_string(), None),
            )
        })?;
    Ok(1)
}

/// Updates an existing `MongoDB` document matched by `_id` via `$set`.
pub async fn update_document(
    pool: &MongoPool,
    db_name: &str,
    collection: &str,
    primary_keys: &HashMap<String, DbCellValue>,
    updates: &HashMap<String, DbCellValue>,
) -> KeelResult<u64> {
    let pk_cell = primary_keys.get("_id").ok_or_else(|| {
        KeelError::new(
            "DB_MISSING_PRIMARY_KEY",
            "Document update requires the '_id' field.",
        )
    })?;
    let id_filter = doc! { "_id": { "$in": mongo_id_candidates(pk_cell)? } };
    let edited: Vec<(&String, &DbCellValue)> =
        updates.iter().filter(|(k, _)| *k != "_id").collect();
    if edited.is_empty() {
        return Ok(0);
    }

    let target_db = pool.effective_database(db_name);
    let coll = pool
        .client
        .database(target_db)
        .collection::<Document>(collection);
    let stored = tokio::time::timeout(MONGO_OP_TIMEOUT, coll.find_one(id_filter.clone()))
        .await
        .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "Timed out reading MongoDB document."))?
        .map_err(|err| {
            KeelError::with_detail(
                "DB_UPDATE_FAILED",
                "Failed to read the MongoDB document before updating it.",
                redact_secret_text(&err.to_string(), None),
            )
        })?;
    let Some(stored) = stored else {
        return Ok(0);
    };
    let mut set_doc = Document::new();
    for (k, v) in edited {
        set_doc.insert(k, cell_value_to_bson_like(stored.get(k), v));
    }
    let res = tokio::time::timeout(
        MONGO_OP_TIMEOUT,
        coll.update_one(id_filter, doc! { "$set": set_doc }),
    )
    .await
    .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "Timed out updating MongoDB document."))?
    .map_err(|err| {
        KeelError::with_detail(
            "DB_UPDATE_FAILED",
            "Failed to update MongoDB document.",
            redact_secret_text(&err.to_string(), None),
        )
    })?;
    Ok(res.modified_count.max(res.matched_count))
}

/// Deletes a single `MongoDB` document keyed by `_id`.
pub async fn delete_document(
    pool: &MongoPool,
    db_name: &str,
    collection: &str,
    primary_keys: &HashMap<String, DbCellValue>,
) -> KeelResult<u64> {
    let pk_cell = primary_keys.get("_id").ok_or_else(|| {
        KeelError::new(
            "DB_MISSING_PRIMARY_KEY",
            "Document delete requires the '_id' field.",
        )
    })?;
    let id_filter = doc! { "_id": { "$in": mongo_id_candidates(pk_cell)? } };
    let target_db = pool.effective_database(db_name);
    let coll = pool
        .client
        .database(target_db)
        .collection::<Document>(collection);
    let res = tokio::time::timeout(MONGO_OP_TIMEOUT, coll.delete_one(id_filter))
        .await
        .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "Timed out deleting MongoDB document."))?
        .map_err(|err| {
            KeelError::with_detail(
                "DB_DELETE_FAILED",
                "Failed to delete MongoDB document.",
                redact_secret_text(&err.to_string(), None),
            )
        })?;
    Ok(res.deleted_count)
}

/// Deletes multiple `MongoDB` documents in a single `delete_many` `{ _id: { $in: [...] } }` call.
pub async fn delete_documents_bulk(
    pool: &MongoPool,
    db_name: &str,
    collection: &str,
    rows_pks: &[HashMap<String, DbCellValue>],
) -> KeelResult<u64> {
    let mut ids = Vec::with_capacity(rows_pks.len());
    for row_pks in rows_pks {
        let pk_cell = row_pks.get("_id").ok_or_else(|| {
            KeelError::new(
                "DB_MISSING_PRIMARY_KEY",
                "Bulk delete requires '_id' for every selected document.",
            )
        })?;
        ids.extend(mongo_id_candidates(pk_cell)?);
    }
    if ids.is_empty() {
        return Ok(0);
    }
    let target_db = pool.effective_database(db_name);
    let coll = pool
        .client
        .database(target_db)
        .collection::<Document>(collection);
    let res = tokio::time::timeout(
        MONGO_OP_TIMEOUT,
        coll.delete_many(doc! { "_id": { "$in": ids } }),
    )
    .await
    .map_err(|_| {
        KeelError::new(
            "DB_QUERY_TIMEOUT",
            "Timed out bulk deleting MongoDB documents.",
        )
    })?
    .map_err(|err| {
        KeelError::with_detail(
            "DB_DELETE_FAILED",
            "Failed to delete selected MongoDB documents.",
            redact_secret_text(&err.to_string(), None),
        )
    })?;
    Ok(res.deleted_count)
}

/// Materializes a new `MongoDB` database by creating an initial `_keel_init` collection.
pub async fn create_database(pool: &MongoPool, db_name: &str) -> KeelResult<String> {
    let trimmed = db_name.trim();
    if is_mongo_system_database(trimmed) {
        return Err(KeelError::new(
            "DB_SYSTEM_PROTECTED",
            format!("System database '{trimmed}' is protected and cannot be created."),
        ));
    }
    let db = pool.client.database(trimmed);
    tokio::time::timeout(MONGO_OP_TIMEOUT, db.create_collection("_keel_init"))
        .await
        .map_err(|_| KeelError::new("DB_DDL_TIMEOUT", "Timed out creating MongoDB database."))?
        .map_err(|err| {
            KeelError::with_detail(
                "DB_DDL_ERROR",
                format!("Failed to create MongoDB database '{trimmed}'."),
                redact_secret_text(&err.to_string(), None),
            )
        })?;
    Ok(format!(
        "use {trimmed};\ndb.createCollection(\"_keel_init\");"
    ))
}

/// Drops a `MongoDB` database after validating system database protection.
pub async fn drop_database(pool: &MongoPool, db_name: &str) -> KeelResult<String> {
    let trimmed = db_name.trim();
    if is_mongo_system_database(trimmed) {
        return Err(KeelError::new(
            "DB_SYSTEM_PROTECTED",
            format!("System database '{trimmed}' is protected and cannot be dropped."),
        ));
    }
    let db = pool.client.database(trimmed);
    tokio::time::timeout(MONGO_OP_TIMEOUT, db.drop())
        .await
        .map_err(|_| KeelError::new("DB_DDL_TIMEOUT", "Timed out dropping MongoDB database."))?
        .map_err(|err| {
            KeelError::with_detail(
                "DB_DDL_ERROR",
                format!("Failed to drop MongoDB database '{trimmed}'."),
                redact_secret_text(&err.to_string(), None),
            )
        })?;
    Ok(format!("use {trimmed};\ndb.dropDatabase();"))
}

/// Creates a new schemaless collection inside the target `MongoDB` database.
pub async fn create_collection(
    pool: &MongoPool,
    db_name: &str,
    collection: &str,
) -> KeelResult<String> {
    let trimmed = collection.trim();
    let target_db = pool.effective_database(db_name);
    let db = pool.client.database(target_db);
    tokio::time::timeout(MONGO_OP_TIMEOUT, db.create_collection(trimmed))
        .await
        .map_err(|_| KeelError::new("DB_DDL_TIMEOUT", "Timed out creating MongoDB collection."))?
        .map_err(|err| {
            KeelError::with_detail(
                "DB_DDL_ERROR",
                format!("Failed to create collection '{trimmed}'."),
                redact_secret_text(&err.to_string(), None),
            )
        })?;
    let q_name = serde_json::to_string(trimmed).unwrap_or_else(|_| format!("\"{trimmed}\""));
    Ok(format!("db.createCollection({q_name});"))
}

/// Truncates a `MongoDB` collection by deleting all documents (`deleteMany({})`).
pub async fn truncate_collection(
    pool: &MongoPool,
    db_name: &str,
    collection: &str,
) -> KeelResult<String> {
    let trimmed = collection.trim();
    let target_db = pool.effective_database(db_name);
    let coll = pool
        .client
        .database(target_db)
        .collection::<Document>(trimmed);
    tokio::time::timeout(MONGO_OP_TIMEOUT, coll.delete_many(doc! {}))
        .await
        .map_err(|_| KeelError::new("DB_DDL_TIMEOUT", "Timed out truncating collection."))?
        .map_err(|err| {
            KeelError::with_detail(
                "DB_DDL_ERROR",
                format!("Failed to truncate collection '{trimmed}'."),
                redact_secret_text(&err.to_string(), None),
            )
        })?;
    let q_name = serde_json::to_string(trimmed).unwrap_or_else(|_| format!("\"{trimmed}\""));
    Ok(format!("db.getCollection({q_name}).deleteMany({{}});"))
}

/// Drops a `MongoDB` collection and its indexes.
pub async fn drop_collection(
    pool: &MongoPool,
    db_name: &str,
    collection: &str,
) -> KeelResult<String> {
    let trimmed = collection.trim();
    let target_db = pool.effective_database(db_name);
    let coll = pool
        .client
        .database(target_db)
        .collection::<Document>(trimmed);
    tokio::time::timeout(MONGO_OP_TIMEOUT, coll.drop())
        .await
        .map_err(|_| KeelError::new("DB_DDL_TIMEOUT", "Timed out dropping collection."))?
        .map_err(|err| {
            KeelError::with_detail(
                "DB_DDL_ERROR",
                format!("Failed to drop collection '{trimmed}'."),
                redact_secret_text(&err.to_string(), None),
            )
        })?;
    let q_name = serde_json::to_string(trimmed).unwrap_or_else(|_| format!("\"{trimmed}\""));
    Ok(format!("db.getCollection({q_name}).drop();"))
}

/// Checks whether a parsed JSON MongoDB command requires destructive confirmation.
pub fn detect_destructive_mongo_command(
    obj: &serde_json::Map<String, serde_json::Value>,
    raw_preview: &str,
) -> Option<DestructiveSqlWarning> {
    let preview = raw_preview.chars().take(120).collect::<String>();
    if obj.get("dropDatabase").and_then(serde_json::Value::as_bool) == Some(true) {
        return Some(DestructiveSqlWarning {
            kind: DestructiveSqlKind::Drop,
            reason: "This command permanently drops the entire MongoDB database.".to_string(),
            statement_preview: preview,
        });
    }
    if obj.get("drop").and_then(serde_json::Value::as_bool) == Some(true) {
        return Some(DestructiveSqlWarning {
            kind: DestructiveSqlKind::Drop,
            reason: "This command permanently drops the MongoDB collection and all indexes."
                .to_string(),
            statement_preview: preview,
        });
    }
    if obj.contains_key("deleteMany") {
        return Some(DestructiveSqlWarning {
            kind: DestructiveSqlKind::UnfilteredDelete,
            reason: "deleteMany removes all matching documents and cannot be rolled back."
                .to_string(),
            statement_preview: preview,
        });
    }
    if obj.contains_key("deleteOne") {
        return Some(DestructiveSqlWarning {
            kind: DestructiveSqlKind::UnfilteredDelete,
            reason: "deleteOne permanently removes a matching document and cannot be rolled back."
                .to_string(),
            statement_preview: preview,
        });
    }
    if let Some(upd_obj) = obj.get("updateMany").and_then(serde_json::Value::as_object) {
        let is_empty_filter = upd_obj
            .get("filter")
            .and_then(serde_json::Value::as_object)
            .is_some_and(serde_json::Map::is_empty);
        if is_empty_filter {
            return Some(DestructiveSqlWarning {
                kind: DestructiveSqlKind::UnfilteredUpdate,
                reason: "updateMany with an empty filter {} will modify every document in the collection."
                    .to_string(),
                statement_preview: preview,
            });
        }
    }
    None
}

fn json_value_to_doc(val: &serde_json::Value, context: &str) -> KeelResult<Document> {
    let serde_json::Value::Object(_) = val else {
        return Err(KeelError::new(
            "SQL_SYNTAX_ERROR",
            format!("'{context}' must be a JSON object."),
        ));
    };
    bson::to_document(val).map_err(|err| {
        KeelError::with_detail(
            "SQL_SYNTAX_ERROR",
            format!("Invalid BSON document in '{context}'."),
            err.to_string(),
        )
    })
}

/// Strips JavaScript `//` line comments and `/* ... */` block comments outside strings,
/// then trims outer whitespace and trailing semicolons.
fn strip_js_comments_and_trailing_semi(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut quote: Option<char> = None;

    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            out.push(ch);
            if ch == '\\' && i + 1 < chars.len() {
                i += 1;
                out.push(chars[i]);
            } else if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }

        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            out.push(ch);
            i += 1;
            continue;
        }

        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }

        out.push(ch);
        i += 1;
    }

    let mut trimmed = out.trim().to_string();
    while trimmed.ends_with(';') {
        trimmed.pop();
        trimmed = trimmed.trim_end().to_string();
    }
    trimmed
}

/// Converts relaxed JS/mongosh object notation (unquoted keys, `'single'` strings,
/// trailing commas) into strict JSON suitable for `serde_json`.
fn normalize_relaxed_json(input: &str) -> KeelResult<String> {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 16);
    let mut i = 0;
    let mut prev_sig = '{';

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            out.push(ch);
            i += 1;
            continue;
        }

        if ch == '"' {
            out.push('"');
            i += 1;
            let mut closed = false;
            while i < chars.len() {
                let c = chars[i];
                out.push(c);
                if c == '\\' && i + 1 < chars.len() {
                    i += 1;
                    out.push(chars[i]);
                } else if c == '"' {
                    closed = true;
                    i += 1;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(KeelError::new(
                    "SQL_SYNTAX_ERROR",
                    "Unterminated double-quoted string in MongoDB query.",
                ));
            }
            prev_sig = '"';
            continue;
        }

        if ch == '\'' {
            out.push('"');
            i += 1;
            let mut closed = false;
            while i < chars.len() {
                let c = chars[i];
                if c == '\\' && i + 1 < chars.len() {
                    let next = chars[i + 1];
                    if next == '\'' {
                        out.push('\'');
                    } else if next == '"' {
                        out.push_str("\\\"");
                    } else {
                        out.push('\\');
                        out.push(next);
                    }
                    i += 2;
                    continue;
                }
                if c == '\'' {
                    closed = true;
                    i += 1;
                    break;
                }
                if c == '"' {
                    out.push_str("\\\"");
                } else {
                    out.push(c);
                }
                i += 1;
            }
            if !closed {
                return Err(KeelError::new(
                    "SQL_SYNTAX_ERROR",
                    "Unterminated single-quoted string in MongoDB query.",
                ));
            }
            out.push('"');
            prev_sig = '"';
            continue;
        }

        if ch == ',' {
            let mut look = i + 1;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            if look < chars.len() && matches!(chars[look], '}' | ']') {
                i += 1;
                continue;
            }
            out.push(',');
            prev_sig = ',';
            i += 1;
            continue;
        }

        if matches!(prev_sig, '{' | ',') && (ch.is_ascii_alphabetic() || ch == '_' || ch == '$') {
            let mut end = i + 1;
            while end < chars.len()
                && (chars[end].is_ascii_alphanumeric() || matches!(chars[end], '_' | '$' | '.'))
            {
                end += 1;
            }
            let mut after = end;
            while after < chars.len() && chars[after].is_whitespace() {
                after += 1;
            }
            if after < chars.len() && chars[after] == ':' {
                out.push('"');
                for &k in &chars[i..end] {
                    out.push(k);
                }
                out.push('"');
                prev_sig = '"';
                i = end;
                continue;
            }
        }

        out.push(ch);
        prev_sig = ch;
        i += 1;
    }

    Ok(out)
}

fn parse_relaxed_json_value(raw: &str, context: &str) -> KeelResult<serde_json::Value> {
    let normalized = normalize_relaxed_json(raw)?;
    serde_json::from_str(&normalized).map_err(|err| {
        KeelError::with_detail(
            "SQL_SYNTAX_ERROR",
            format!("Invalid MongoDB argument in {context}."),
            err.to_string(),
        )
    })
}

fn find_matching_paren(input: &str, open_idx: usize) -> KeelResult<usize> {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut paren_depth: usize = 0;

    for (offset, ch) in input.get(open_idx..).unwrap_or("").char_indices() {
        let abs = open_idx + offset;
        if let Some(q) = quote {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }

        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            continue;
        }

        if ch == '(' {
            paren_depth += 1;
        } else if ch == ')' {
            paren_depth = paren_depth.saturating_sub(1);
            if paren_depth == 0 {
                return Ok(abs);
            }
        }
    }

    Err(KeelError::new(
        "SQL_SYNTAX_ERROR",
        "Unclosed '(' in MongoDB shell expression.",
    ))
}

fn split_top_level_comma(args: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut depth: usize = 0;
    let mut start = 0;

    for (idx, ch) in args.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }

        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            continue;
        }

        match ch {
            '{' | '[' | '(' => depth += 1,
            '}' | ']' | ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                if let Some(slice) = args.get(start..idx) {
                    out.push(slice.trim());
                }
                start = idx + 1;
            }
            _ => {}
        }
    }

    if let Some(tail) = args.get(start..) {
        let trimmed = tail.trim();
        if !trimmed.is_empty() {
            out.push(trimmed);
        }
    }

    out
}

fn parse_mongo_shell_chain(
    cleaned: &str,
) -> KeelResult<serde_json::Map<String, serde_json::Value>> {
    let rest = cleaned.strip_prefix("db.").ok_or_else(|| {
        KeelError::new(
            "SQL_SYNTAX_ERROR",
            "MongoDB Query Console expects mongosh syntax (e.g. db.products.find({}).limit(25)) or a JSON command object.",
        )
    })?;

    if rest.trim_start().starts_with("dropDatabase") {
        let after = rest
            .trim_start()
            .strip_prefix("dropDatabase")
            .unwrap_or("")
            .trim();
        if after.starts_with('(') && after.ends_with(')') {
            let inner = after.get(1..after.len() - 1).unwrap_or("").trim();
            if inner.is_empty() {
                let mut cmd = serde_json::Map::new();
                cmd.insert("dropDatabase".to_string(), serde_json::Value::Bool(true));
                return Ok(cmd);
            }
        }
    }

    let (collection_name, mut tail) = if let Some(_after_get) = rest.strip_prefix("getCollection(")
    {
        let close = find_matching_paren(rest, "getCollection".len())?;
        let arg = rest.get("getCollection(".len()..close).unwrap_or("").trim();
        let val = parse_relaxed_json_value(arg, "getCollection(...)")?;
        let coll = val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                KeelError::new(
                    "SQL_SYNTAX_ERROR",
                    "db.getCollection(\"name\") requires a non-empty string collection name.",
                )
            })?
            .to_string();
        let rem = rest.get(close + 1..).unwrap_or("").trim_start();
        (coll, rem)
    } else if let Some((coll, rem)) = rest.split_once('.') {
        let coll_trimmed = coll.trim();
        if coll_trimmed.is_empty() {
            return Err(KeelError::new(
                "SQL_SYNTAX_ERROR",
                "Expected collection name after 'db.' (e.g. db.products.find({})).",
            ));
        }
        (coll_trimmed.to_string(), rem)
    } else {
        return Err(KeelError::new(
            "SQL_SYNTAX_ERROR",
            "Expected a collection method (e.g. db.products.find({})).",
        ));
    };

    let mut calls: Vec<(String, String)> = Vec::new();
    loop {
        let stripped = tail
            .trim_start()
            .strip_prefix('.')
            .unwrap_or_else(|| tail.trim_start());
        let Some(open_rel) = stripped.find('(') else {
            if stripped.is_empty() {
                break;
            }
            return Err(KeelError::new(
                "SQL_SYNTAX_ERROR",
                format!("Expected '(...)' after method '{stripped}'."),
            ));
        };
        let method = stripped.get(..open_rel).unwrap_or("").trim();
        if method.is_empty() {
            return Err(KeelError::new(
                "SQL_SYNTAX_ERROR",
                "Unexpected '(' without a MongoDB method name.",
            ));
        }
        let close_rel = find_matching_paren(stripped, open_rel)?;
        let inner = stripped
            .get(open_rel + 1..close_rel)
            .unwrap_or("")
            .trim()
            .to_string();
        calls.push((method.to_string(), inner));
        tail = stripped.get(close_rel + 1..).unwrap_or("").trim_start();
        if tail.is_empty() {
            break;
        }
    }

    let Some((first_method, first_args)) = calls.first() else {
        return Err(KeelError::new(
            "SQL_SYNTAX_ERROR",
            "Expected a collection method such as .find({}), .aggregate([...]), or .countDocuments({}).",
        ));
    };

    let mut cmd = serde_json::Map::new();
    cmd.insert(
        "collection".to_string(),
        serde_json::Value::String(collection_name),
    );

    match first_method.as_str() {
        "find" | "findOne" => {
            let parts = split_top_level_comma(first_args);
            let filter_val = match parts.first() {
                Some(raw) if !raw.is_empty() => {
                    parse_relaxed_json_value(raw, &format!(".{first_method}(filter)"))?
                }
                _ => serde_json::Value::Object(serde_json::Map::new()),
            };
            cmd.insert("find".to_string(), filter_val);
            if first_method == "findOne" {
                cmd.insert("limit".to_string(), serde_json::Value::from(1));
            }
            for (chained, c_args) in calls.iter().skip(1) {
                match chained.as_str() {
                    "limit" => {
                        let lim: u64 = c_args.trim().parse().map_err(|_| {
                            KeelError::new(
                                "SQL_SYNTAX_ERROR",
                                ".limit(n) requires a positive integer.",
                            )
                        })?;
                        cmd.insert("limit".to_string(), serde_json::Value::from(lim));
                    }
                    "skip" => {
                        let skip_n: u64 = c_args.trim().parse().map_err(|_| {
                            KeelError::new(
                                "SQL_SYNTAX_ERROR",
                                ".skip(n) requires a non-negative integer.",
                            )
                        })?;
                        cmd.insert("skip".to_string(), serde_json::Value::from(skip_n));
                    }
                    "sort" => {
                        let sort_val = parse_relaxed_json_value(c_args, ".sort(...)")?;
                        cmd.insert("sort".to_string(), sort_val);
                    }
                    other => {
                        return Err(KeelError::new(
                            "SQL_SYNTAX_ERROR",
                            format!("Unsupported chained method '.{other}()'. Supported chains: .sort(), .skip(), .limit()."),
                        ));
                    }
                }
            }
        }
        "aggregate" => {
            let pipeline = if first_args.is_empty() {
                serde_json::Value::Array(Vec::new())
            } else {
                parse_relaxed_json_value(first_args, ".aggregate([...])")?
            };
            cmd.insert("aggregate".to_string(), pipeline);
        }
        "countDocuments" | "count" | "estimatedDocumentCount" => {
            let filter = if first_args.is_empty() {
                serde_json::Value::Object(serde_json::Map::new())
            } else {
                parse_relaxed_json_value(first_args, &format!(".{first_method}(filter)"))?
            };
            cmd.insert("count".to_string(), filter);
        }
        "insertOne" => {
            let doc_val = parse_relaxed_json_value(first_args, ".insertOne(doc)")?;
            cmd.insert("insertOne".to_string(), doc_val);
        }
        "insertMany" => {
            let docs_val = parse_relaxed_json_value(first_args, ".insertMany([...])")?;
            cmd.insert("insertMany".to_string(), docs_val);
        }
        "updateOne" | "updateMany" => {
            let parts = split_top_level_comma(first_args);
            if parts.len() < 2 {
                return Err(KeelError::new(
                    "SQL_SYNTAX_ERROR",
                    format!(".{first_method}(filter, update) requires two arguments."),
                ));
            }
            let filter =
                parse_relaxed_json_value(parts[0], &format!(".{first_method}(filter, ...)"))?;
            let update =
                parse_relaxed_json_value(parts[1], &format!(".{first_method}(..., update)"))?;
            let mut inner = serde_json::Map::new();
            inner.insert("filter".to_string(), filter);
            inner.insert("update".to_string(), update);
            cmd.insert(first_method.clone(), serde_json::Value::Object(inner));
        }
        "deleteOne" | "deleteMany" => {
            let filter = if first_args.is_empty() {
                serde_json::Value::Object(serde_json::Map::new())
            } else {
                parse_relaxed_json_value(first_args, &format!(".{first_method}(filter)"))?
            };
            cmd.insert(first_method.clone(), filter);
        }
        "drop" => {
            cmd.insert("drop".to_string(), serde_json::Value::Bool(true));
        }
        other => {
            return Err(KeelError::new(
                "SQL_SYNTAX_ERROR",
                format!("Unsupported MongoDB method '.{other}()'. Supported: find, findOne, aggregate, countDocuments, insertOne, insertMany, updateOne, updateMany, deleteOne, deleteMany, drop."),
            ));
        }
    }

    Ok(cmd)
}

/// Parses either a `mongosh`-style expression (`db.products.find({}).limit(25)` / `show collections`)
/// or a structured JSON command object (`{"collection": "products", "find": {}}`).
pub fn parse_mongo_console_input(
    script: &str,
) -> KeelResult<serde_json::Map<String, serde_json::Value>> {
    let cleaned = strip_js_comments_and_trailing_semi(script);
    if cleaned.is_empty() {
        return Ok(serde_json::Map::new());
    }

    let lower = cleaned.to_ascii_lowercase();
    if lower == "show dbs" || lower == "show databases" {
        let mut cmd = serde_json::Map::new();
        cmd.insert(
            "_keelShow".to_string(),
            serde_json::Value::String("dbs".to_string()),
        );
        return Ok(cmd);
    }
    if lower == "show collections" || lower == "show tables" {
        let mut cmd = serde_json::Map::new();
        cmd.insert(
            "_keelShow".to_string(),
            serde_json::Value::String("collections".to_string()),
        );
        return Ok(cmd);
    }

    if cleaned.starts_with('{') {
        let normalized = normalize_relaxed_json(&cleaned)?;
        let parsed: serde_json::Value = serde_json::from_str(&normalized).map_err(|err| {
            KeelError::with_detail(
                "SQL_SYNTAX_ERROR",
                "Invalid MongoDB JSON command. Example: db.products.find({}).limit(25) or {\"collection\": \"products\", \"find\": {}}.",
                err.to_string(),
            )
        })?;
        let Some(obj) = parsed.as_object() else {
            return Err(KeelError::new(
                "SQL_SYNTAX_ERROR",
                "MongoDB JSON command must be an object.",
            ));
        };
        return Ok(obj.clone());
    }

    parse_mongo_shell_chain(&cleaned)
}

/// Executes a `mongosh` expression or structured JSON command against `MongoDB`.
pub async fn execute_mongo_console(
    pool: &MongoPool,
    db_name: &str,
    script: &str,
    row_limit: u32,
    confirmed_destructive: bool,
) -> KeelResult<MongoConsoleOutcome> {
    let obj = parse_mongo_console_input(script)?;
    if obj.is_empty() {
        return Ok(MongoConsoleOutcome {
            columns: Vec::new(),
            rows: Vec::new(),
            truncated: false,
            affected_rows: None,
            message: Some("Nothing to execute.".to_string()),
            destructive_warning: None,
        });
    }

    let trimmed = script.trim();

    if !confirmed_destructive {
        if let Some(warning) = detect_destructive_mongo_command(&obj, trimmed) {
            return Ok(MongoConsoleOutcome {
                columns: Vec::new(),
                rows: Vec::new(),
                truncated: false,
                affected_rows: None,
                message: None,
                destructive_warning: Some(warning),
            });
        }
    }

    let target_db = pool.effective_database(db_name);

    if let Some(show_kind) = obj.get("_keelShow").and_then(serde_json::Value::as_str) {
        return match show_kind {
            "dbs" => {
                let dbs = list_databases(pool).await?;
                let rows = dbs
                    .into_iter()
                    .map(|name| vec![DbCellValue::String(name)])
                    .collect();
                Ok(MongoConsoleOutcome {
                    columns: vec!["database".to_string()],
                    rows,
                    truncated: false,
                    affected_rows: None,
                    message: None,
                    destructive_warning: None,
                })
            }
            "collections" => {
                let colls = list_collections(pool, target_db).await?;
                let rows = colls
                    .into_iter()
                    .map(|tbl| {
                        vec![
                            DbCellValue::String(tbl.name),
                            tbl.row_estimate.map_or(DbCellValue::Null, DbCellValue::Int),
                        ]
                    })
                    .collect();
                Ok(MongoConsoleOutcome {
                    columns: vec!["collection".to_string(), "documents".to_string()],
                    rows,
                    truncated: false,
                    affected_rows: None,
                    message: None,
                    destructive_warning: None,
                })
            }
            _ => Err(KeelError::new(
                "SQL_SYNTAX_ERROR",
                "Unsupported MongoDB show command. Use 'show dbs' or 'show collections'.",
            )),
        };
    }

    if obj.get("dropDatabase").and_then(serde_json::Value::as_bool) == Some(true) {
        let _ = drop_database(pool, target_db).await?;
        return Ok(MongoConsoleOutcome {
            columns: Vec::new(),
            rows: Vec::new(),
            truncated: false,
            affected_rows: Some(1),
            message: Some(format!("Dropped database '{target_db}'.")),
            destructive_warning: None,
        });
    }

    let collection_name = obj
        .get("collection")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            KeelError::new(
                "SQL_SYNTAX_ERROR",
                "MongoDB JSON command requires a non-empty \"collection\" field.",
            )
        })?;

    let coll = pool
        .client
        .database(target_db)
        .collection::<Document>(collection_name);

    if let Some(find_val) = obj.get("find") {
        let filter = json_value_to_doc(find_val, "find")?;
        let requested_limit = obj
            .get("limit")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(u64::from(row_limit));
        let cap = requested_limit.min(u64::from(row_limit)).max(1);
        let fetch_limit = i64::try_from(cap.saturating_add(1)).unwrap_or(i64::MAX);
        let skip = obj
            .get("skip")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);

        let mut find_act = coll.find(filter).skip(skip).limit(fetch_limit);
        if let Some(sort_val) = obj.get("sort") {
            let sort_doc = json_value_to_doc(sort_val, "sort")?;
            find_act = find_act.sort(sort_doc);
        }

        let mut cursor = tokio::time::timeout(MONGO_OP_TIMEOUT, find_act)
            .await
            .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "MongoDB find query timed out."))?
            .map_err(|err| {
                KeelError::with_detail(
                    "DB_QUERY_ERROR",
                    "MongoDB find query failed.",
                    redact_secret_text(&err.to_string(), None),
                )
            })?;

        let mut docs = Vec::new();
        while let Some(doc_item) = cursor.try_next().await.map_err(|err| {
            KeelError::with_detail(
                "DB_QUERY_ERROR",
                "Failed reading MongoDB cursor.",
                redact_secret_text(&err.to_string(), None),
            )
        })? {
            docs.push(doc_item);
        }

        let cap_usize = usize::try_from(cap).unwrap_or(usize::MAX);
        let truncated = docs.len() > cap_usize;
        if truncated {
            docs.truncate(cap_usize);
        }
        let columns = infer_columns_from_docs(&docs);
        let rows = docs_to_tabular_rows(&docs, &columns);
        let col_names = columns.into_iter().map(|c| c.name).collect();
        return Ok(MongoConsoleOutcome {
            columns: col_names,
            rows,
            truncated,
            affected_rows: None,
            message: None,
            destructive_warning: None,
        });
    }

    if let Some(agg_val) = obj.get("aggregate") {
        let Some(stages) = agg_val.as_array() else {
            return Err(KeelError::new(
                "SQL_SYNTAX_ERROR",
                "\"aggregate\" must be a JSON array of pipeline stage objects.",
            ));
        };
        let mut pipeline = Vec::with_capacity(stages.len());
        for (i, stage) in stages.iter().enumerate() {
            pipeline.push(json_value_to_doc(stage, &format!("aggregate[{i}]"))?);
        }
        let mut cursor = tokio::time::timeout(MONGO_OP_TIMEOUT, coll.aggregate(pipeline))
            .await
            .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "MongoDB aggregate timed out."))?
            .map_err(|err| {
                KeelError::with_detail(
                    "DB_QUERY_ERROR",
                    "MongoDB aggregate pipeline failed.",
                    redact_secret_text(&err.to_string(), None),
                )
            })?;

        let cap_usize = usize::try_from(row_limit).unwrap_or(1000);
        let mut docs = Vec::new();
        let mut truncated = false;
        while let Some(doc_item) = cursor.try_next().await.map_err(|err| {
            KeelError::with_detail(
                "DB_QUERY_ERROR",
                "Failed reading aggregate results.",
                redact_secret_text(&err.to_string(), None),
            )
        })? {
            if docs.len() >= cap_usize {
                truncated = true;
                break;
            }
            docs.push(doc_item);
        }

        let columns = infer_columns_from_docs(&docs);
        let rows = docs_to_tabular_rows(&docs, &columns);
        let col_names = columns.into_iter().map(|c| c.name).collect();
        return Ok(MongoConsoleOutcome {
            columns: col_names,
            rows,
            truncated,
            affected_rows: None,
            message: None,
            destructive_warning: None,
        });
    }

    if let Some(count_val) = obj.get("count") {
        let filter = json_value_to_doc(count_val, "count")?;
        let count = tokio::time::timeout(MONGO_OP_TIMEOUT, coll.count_documents(filter))
            .await
            .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "MongoDB count timed out."))?
            .map_err(|err| {
                KeelError::with_detail(
                    "DB_QUERY_ERROR",
                    "MongoDB count failed.",
                    redact_secret_text(&err.to_string(), None),
                )
            })?;
        let count_i64 = i64::try_from(count).unwrap_or(i64::MAX);
        return Ok(MongoConsoleOutcome {
            columns: vec!["count".to_string()],
            rows: vec![vec![DbCellValue::Int(count_i64)]],
            truncated: false,
            affected_rows: None,
            message: None,
            destructive_warning: None,
        });
    }

    if let Some(insert_val) = obj.get("insertOne") {
        let doc_to_insert = json_value_to_doc(insert_val, "insertOne")?;
        let res = tokio::time::timeout(MONGO_OP_TIMEOUT, coll.insert_one(doc_to_insert))
            .await
            .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "MongoDB insertOne timed out."))?
            .map_err(|err| {
                KeelError::with_detail(
                    "DB_INSERT_FAILED",
                    "MongoDB insertOne failed.",
                    redact_secret_text(&err.to_string(), None),
                )
            })?;
        return Ok(MongoConsoleOutcome {
            columns: vec!["insertedId".to_string()],
            rows: vec![vec![bson_to_cell_value(&res.inserted_id)]],
            truncated: false,
            affected_rows: Some(1),
            message: Some("Inserted 1 document.".to_string()),
            destructive_warning: None,
        });
    }

    if let Some(update_val) = obj.get("updateOne") {
        let Some(upd_obj) = update_val.as_object() else {
            return Err(KeelError::new(
                "SQL_SYNTAX_ERROR",
                "\"updateOne\" must contain \"filter\" and \"update\" JSON objects.",
            ));
        };
        let filter = upd_obj
            .get("filter")
            .ok_or_else(|| KeelError::new("SQL_SYNTAX_ERROR", "\"updateOne.filter\" is required."))
            .and_then(|v| json_value_to_doc(v, "updateOne.filter"))?;
        let update = upd_obj
            .get("update")
            .ok_or_else(|| KeelError::new("SQL_SYNTAX_ERROR", "\"updateOne.update\" is required."))
            .and_then(|v| json_value_to_doc(v, "updateOne.update"))?;
        let res = tokio::time::timeout(MONGO_OP_TIMEOUT, coll.update_one(filter, update))
            .await
            .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "MongoDB updateOne timed out."))?
            .map_err(|err| {
                KeelError::with_detail(
                    "DB_UPDATE_FAILED",
                    "MongoDB updateOne failed.",
                    redact_secret_text(&err.to_string(), None),
                )
            })?;
        return Ok(MongoConsoleOutcome {
            columns: Vec::new(),
            rows: Vec::new(),
            truncated: false,
            affected_rows: Some(res.modified_count),
            message: Some(format!(
                "Matched {} document(s), modified {} document(s).",
                res.matched_count, res.modified_count
            )),
            destructive_warning: None,
        });
    }

    if let Some(insert_many_val) = obj.get("insertMany") {
        let Some(items) = insert_many_val.as_array() else {
            return Err(KeelError::new(
                "SQL_SYNTAX_ERROR",
                "\"insertMany\" must be a JSON array of document objects.",
            ));
        };
        let mut docs = Vec::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            docs.push(json_value_to_doc(item, &format!("insertMany[{idx}]"))?);
        }
        let res = tokio::time::timeout(MONGO_OP_TIMEOUT, coll.insert_many(docs))
            .await
            .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "MongoDB insertMany timed out."))?
            .map_err(|err| {
                KeelError::with_detail(
                    "DB_INSERT_FAILED",
                    "MongoDB insertMany failed.",
                    redact_secret_text(&err.to_string(), None),
                )
            })?;
        let inserted = u64::try_from(res.inserted_ids.len()).unwrap_or(0);
        return Ok(MongoConsoleOutcome {
            columns: Vec::new(),
            rows: Vec::new(),
            truncated: false,
            affected_rows: Some(inserted),
            message: Some(format!("Inserted {inserted} document(s).")),
            destructive_warning: None,
        });
    }

    if let Some(update_val) = obj.get("updateMany") {
        let Some(upd_obj) = update_val.as_object() else {
            return Err(KeelError::new(
                "SQL_SYNTAX_ERROR",
                "\"updateMany\" must contain \"filter\" and \"update\" JSON objects.",
            ));
        };
        let filter = upd_obj
            .get("filter")
            .ok_or_else(|| KeelError::new("SQL_SYNTAX_ERROR", "\"updateMany.filter\" is required."))
            .and_then(|v| json_value_to_doc(v, "updateMany.filter"))?;
        let update = upd_obj
            .get("update")
            .ok_or_else(|| KeelError::new("SQL_SYNTAX_ERROR", "\"updateMany.update\" is required."))
            .and_then(|v| json_value_to_doc(v, "updateMany.update"))?;
        let res = tokio::time::timeout(MONGO_OP_TIMEOUT, coll.update_many(filter, update))
            .await
            .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "MongoDB updateMany timed out."))?
            .map_err(|err| {
                KeelError::with_detail(
                    "DB_UPDATE_FAILED",
                    "MongoDB updateMany failed.",
                    redact_secret_text(&err.to_string(), None),
                )
            })?;
        return Ok(MongoConsoleOutcome {
            columns: Vec::new(),
            rows: Vec::new(),
            truncated: false,
            affected_rows: Some(res.modified_count),
            message: Some(format!(
                "Matched {} document(s), modified {} document(s).",
                res.matched_count, res.modified_count
            )),
            destructive_warning: None,
        });
    }

    if let Some(del_one_val) = obj.get("deleteOne") {
        let filter = json_value_to_doc(del_one_val, "deleteOne")?;
        let res = tokio::time::timeout(MONGO_OP_TIMEOUT, coll.delete_one(filter))
            .await
            .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "MongoDB deleteOne timed out."))?
            .map_err(|err| {
                KeelError::with_detail(
                    "DB_DELETE_FAILED",
                    "MongoDB deleteOne failed.",
                    redact_secret_text(&err.to_string(), None),
                )
            })?;
        return Ok(MongoConsoleOutcome {
            columns: Vec::new(),
            rows: Vec::new(),
            truncated: false,
            affected_rows: Some(res.deleted_count),
            message: Some(format!("Deleted {} document(s).", res.deleted_count)),
            destructive_warning: None,
        });
    }

    if let Some(del_val) = obj.get("deleteMany") {
        let filter = json_value_to_doc(del_val, "deleteMany")?;
        let res = tokio::time::timeout(MONGO_OP_TIMEOUT, coll.delete_many(filter))
            .await
            .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "MongoDB deleteMany timed out."))?
            .map_err(|err| {
                KeelError::with_detail(
                    "DB_DELETE_FAILED",
                    "MongoDB deleteMany failed.",
                    redact_secret_text(&err.to_string(), None),
                )
            })?;
        return Ok(MongoConsoleOutcome {
            columns: Vec::new(),
            rows: Vec::new(),
            truncated: false,
            affected_rows: Some(res.deleted_count),
            message: Some(format!("Deleted {} document(s).", res.deleted_count)),
            destructive_warning: None,
        });
    }

    if obj.get("drop").and_then(serde_json::Value::as_bool) == Some(true) {
        let _ = drop_collection(pool, target_db, collection_name).await?;
        return Ok(MongoConsoleOutcome {
            columns: Vec::new(),
            rows: Vec::new(),
            truncated: false,
            affected_rows: Some(1),
            message: Some(format!("Dropped collection '{collection_name}'.")),
            destructive_warning: None,
        });
    }

    Err(KeelError::new(
        "SQL_SYNTAX_ERROR",
        "Unsupported MongoDB command. Include one of: find, aggregate, count, insertOne, updateOne, deleteMany, drop, or dropDatabase.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edited_cells_keep_their_stored_bson_type() {
        let text = |s: &str| DbCellValue::String(s.to_string());
        assert_eq!(
            cell_value_to_bson_like(Some(&Bson::Int64(1)), &text("9007199254740993")),
            Bson::Int64(9_007_199_254_740_993)
        );
        assert!(matches!(
            cell_value_to_bson_like(
                Some(&Bson::Decimal128("1.10".parse().unwrap())),
                &text("12.30")
            ),
            Bson::Decimal128(d) if d.to_string() == "12.30"
        ));
        assert_eq!(
            cell_value_to_bson_like(
                Some(&Bson::String("1".to_string())),
                &text("9007199254740993")
            ),
            Bson::String("9007199254740993".to_string()),
            "a digit-only string field stays a string"
        );
        assert_eq!(
            mongo_id_candidates(&text("9007199254740993")).unwrap(),
            vec![
                Bson::String("9007199254740993".to_string()),
                Bson::Int64(9_007_199_254_740_993)
            ]
        );
        assert_eq!(mongo_id_candidates(&text("42")).unwrap().len(), 1);
    }

    #[test]
    fn parses_object_id_hex_and_string_fallback() {
        let oid_hex = "6600a1b2c3d4e5f600000001";
        let parsed_oid = parse_mongo_id_bson(&DbCellValue::String(oid_hex.to_string()))
            .expect("parse hex ObjectId");
        assert!(matches!(parsed_oid, Bson::ObjectId(_)));

        let parsed_str = parse_mongo_id_bson(&DbCellValue::String("custom-slug-id".to_string()))
            .expect("parse string _id");
        assert_eq!(parsed_str, Bson::String("custom-slug-id".to_string()));
    }

    #[test]
    fn infers_id_first_and_serializes_nested_bson() {
        let oid = ObjectId::new();
        let docs = vec![
            doc! { "sku": "KEEL-1", "_id": oid, "tags": ["fast", "dev"] },
            doc! { "sku": "KEEL-2", "_id": ObjectId::new(), "meta": { "tier": "pro" } },
        ];
        let cols = infer_columns_from_docs(&docs);
        assert_eq!(cols[0].name, "_id");
        assert!(cols[0].is_primary_key);

        let rows = docs_to_row_maps(&docs, &cols);
        assert_eq!(rows[0].get("_id"), Some(&DbCellValue::String(oid.to_hex())));
        assert_eq!(
            rows[0].get("tags"),
            Some(&DbCellValue::String("[\"fast\",\"dev\"]".to_string()))
        );
        assert_eq!(
            rows[1].get("meta"),
            Some(&DbCellValue::String("{\"tier\":\"pro\"}".to_string()))
        );
        assert_eq!(rows[0].get("meta"), Some(&DbCellValue::Null));
    }

    #[test]
    fn parses_valid_json_filter_and_rejects_non_object_or_malformed_json() {
        let empty = parse_mongo_filter_json(Some("   ")).expect("empty filter");
        assert!(empty.is_empty());

        let valid = parse_mongo_filter_json(Some("{\"category\":\"hardware\"}"))
            .expect("valid JSON filter");
        assert_eq!(valid.get_str("category").ok(), Some("hardware"));

        assert!(parse_mongo_filter_json(Some("[1, 2]")).is_err());
        assert!(parse_mongo_filter_json(Some("{bad json")).is_err());
    }

    #[test]
    fn detects_destructive_mongo_console_commands() {
        let del: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str("{\"collection\":\"products\",\"deleteMany\":{}}")
                .expect("json map");
        let w = detect_destructive_mongo_command(
            &del,
            "{\"collection\":\"products\",\"deleteMany\":{}}",
        );
        assert!(w.is_some());

        let find: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str("{\"collection\":\"products\",\"find\":{}}").expect("json map");
        assert!(detect_destructive_mongo_command(&find, "{}").is_none());
    }

    #[test]
    fn sorts_user_databases_ahead_of_mongo_system_databases() {
        let sorted = sort_mongo_databases(vec![
            "admin".to_string(),
            "local".to_string(),
            "zebra_db".to_string(),
            "config".to_string(),
            "store_db".to_string(),
        ]);
        assert_eq!(
            sorted,
            vec!["store_db", "zebra_db", "admin", "config", "local"]
        );
    }

    #[test]
    fn identifies_local_vs_remote_mongo_hosts() {
        assert!(is_local_mongo_host("127.0.0.1"));
        assert!(is_local_mongo_host("localhost"));
        assert!(is_local_mongo_host("::1"));
        assert!(is_local_mongo_host("mongodb://127.0.0.1:27017/store_db"));
        assert!(!is_local_mongo_host("cluster0.abcd.mongodb.net"));
        assert!(!is_local_mongo_host("db.internal.company.com"));
    }

    #[tokio::test]
    async fn mongo_pool_with_database_updates_default_without_reconnecting() {
        let client = Client::with_options(ClientOptions::default()).expect("mongo client");
        let pool = MongoPool {
            client,
            default_database: "admin".to_string(),
        };
        let switched = pool.with_database("store_db");
        assert_eq!(switched.default_database(), "store_db");
        assert_eq!(pool.with_database("   ").default_database(), "admin");
    }

    #[test]
    fn parses_mongosh_find_sort_limit_with_comments_and_unquoted_keys() {
        let script = r"
            // Find hardware products sorted by price descending
            db.products.find({ category: 'hardware', price: { $gte: 100 } }).sort({ price: -1 }).skip(5).limit(25);
        ";
        let parsed = parse_mongo_console_input(script).expect("mongosh find");
        assert_eq!(
            parsed.get("collection").and_then(serde_json::Value::as_str),
            Some("products")
        );
        assert_eq!(
            parsed.get("limit").and_then(serde_json::Value::as_u64),
            Some(25)
        );
        assert_eq!(
            parsed.get("skip").and_then(serde_json::Value::as_u64),
            Some(5)
        );
        let filter = parsed
            .get("find")
            .and_then(serde_json::Value::as_object)
            .expect("find object");
        assert_eq!(
            filter.get("category").and_then(serde_json::Value::as_str),
            Some("hardware")
        );
    }

    #[test]
    fn parses_mongosh_show_aggregate_update_and_relaxed_json_commands() {
        let show_colls = parse_mongo_console_input("show collections;").expect("show collections");
        assert_eq!(
            show_colls
                .get("_keelShow")
                .and_then(serde_json::Value::as_str),
            Some("collections")
        );

        let agg = parse_mongo_console_input(
            r#"db.getCollection("products").aggregate([{ $match: { inStock: true } }, { $limit: 5 }])"#,
        )
        .expect("aggregate");
        assert_eq!(
            agg.get("collection").and_then(serde_json::Value::as_str),
            Some("products")
        );
        assert!(agg
            .get("aggregate")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|s| s.len() == 2));

        let upd =
            parse_mongo_console_input("db.products.updateMany({}, { $set: { featured: true } })")
                .expect("updateMany");
        assert!(detect_destructive_mongo_command(&upd, "updateMany").is_some());

        let json_cmd = parse_mongo_console_input(
            "/* comment */\n{ collection: \"reviews\", find: { rating: 5 }, limit: 10 }",
        )
        .expect("relaxed json cmd");
        assert_eq!(
            json_cmd
                .get("collection")
                .and_then(serde_json::Value::as_str),
            Some("reviews")
        );
    }
}
