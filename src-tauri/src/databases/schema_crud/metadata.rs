use super::ActiveDbPool;
use crate::contracts::{DbCellValue, DbColumnDef, DbEngine, DbSchemaTable, KeelError, KeelResult};
use crate::databases::libsql_http::LibsqlClient;
use sqlx::{MySqlPool, PgPool, Row, SqlitePool};
use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

pub(super) const DB_QUERY_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) async fn with_sqlx_timeout<T>(
    fut: impl Future<Output = Result<T, sqlx::Error>>,
    code: &str,
    error_message: &str,
    timeout_message: &str,
) -> KeelResult<T> {
    match tokio::time::timeout(DB_QUERY_TIMEOUT, fut).await {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(err)) => Err(KeelError::with_detail(code, error_message, err.to_string())),
        Err(_) => Err(KeelError::new("DB_QUERY_TIMEOUT", timeout_message)),
    }
}

pub(super) async fn with_redis_timeout<T>(
    fut: impl Future<Output = redis::RedisResult<T>>,
    code: &str,
    error_message: &str,
    timeout_code: &str,
    timeout_message: &str,
) -> KeelResult<T> {
    match tokio::time::timeout(DB_QUERY_TIMEOUT, fut).await {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(err)) => Err(KeelError::with_detail(code, error_message, err.to_string())),
        Err(_) => Err(KeelError::new(timeout_code, timeout_message)),
    }
}

pub fn quote_ident_pg(ident: &str) -> KeelResult<String> {
    if ident.is_empty() || ident.contains('\0') {
        return Err(KeelError::new(
            "DB_INVALID_IDENTIFIER",
            "Identifier cannot be empty or contain NUL bytes.",
        ));
    }
    Ok(format!("\"{}\"", ident.replace('"', "\"\"")))
}

pub fn quote_ident_mysql(ident: &str) -> KeelResult<String> {
    if ident.is_empty() || ident.contains('\0') {
        return Err(KeelError::new(
            "DB_INVALID_IDENTIFIER",
            "Identifier cannot be empty or contain NUL bytes.",
        ));
    }
    Ok(format!("`{}`", ident.replace('`', "``")))
}

pub fn quote_ident_sqlite(ident: &str) -> KeelResult<String> {
    quote_ident_pg(ident)
}

/// Validates and normalizes an optional `WHERE` filter expression across SQL dialects.
///
/// Uses UTF-8-safe slicing, strips `--` / `/* */` comments, handles `'...'` (with `''` and
/// MySQL `\'`), `"..."`, `` `...` ``, and Postgres `$$...$$`, and rejects stacked `;` statements.
pub fn validate_where_clause(raw: Option<&str>) -> KeelResult<Option<String>> {
    let Some(normalized) = normalize_where_prefix(raw) else {
        return Ok(None);
    };
    let cleaned = scan_where_clause(normalized, false, true)?;
    // Also verify with MySQL backslash-escape semantics and without Postgres $$ quotes
    // so dialect-specific stacked query bypasses cannot slip through dialect-agnostic validation.
    let _ = scan_where_clause(normalized, true, false)?;
    Ok(cleaned)
}

/// Dialect-aware variant of [`validate_where_clause`] tuned for a specific [`DbEngine`].
pub(super) fn validate_where_clause_for_engine(
    raw: Option<&str>,
    engine: DbEngine,
) -> KeelResult<Option<String>> {
    let Some(normalized) = normalize_where_prefix(raw) else {
        return Ok(None);
    };
    match engine {
        DbEngine::Postgres => scan_where_clause(normalized, false, true),
        DbEngine::Mysql | DbEngine::Mariadb => scan_where_clause(normalized, true, false),
        DbEngine::Sqlite | DbEngine::Libsql | DbEngine::Redis | DbEngine::Mongodb => {
            scan_where_clause(normalized, false, false)
        }
    }
}

fn normalize_where_prefix(raw: Option<&str>) -> Option<&str> {
    let input = raw?;
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    let normalized = if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("where"))
        && trimmed
            .get(5..)
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_whitespace()))
    {
        trimmed.get(5..).map_or("", str::trim)
    } else {
        trimmed
    };

    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

pub(crate) fn match_dollar_tag(rest: &str) -> Option<&str> {
    let after_first = rest.strip_prefix('$')?;
    let end_dollar = after_first.find('$')?;
    let tag = after_first.get(..end_dollar)?;
    if !tag.is_empty() {
        let mut chars = tag.chars();
        let first = chars.next()?;
        if !(first.is_ascii_alphabetic() || first == '_')
            || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return None;
        }
    }
    rest.get(..end_dollar + 2)
}

fn scan_where_clause(
    normalized: &str,
    allow_backslash_escape: bool,
    allow_dollar_quotes: bool,
) -> KeelResult<Option<String>> {
    let mut cleaned = String::with_capacity(normalized.len());
    let mut idx = 0usize;

    while let Some(rest) = normalized.get(idx..) {
        let Some(ch) = rest.chars().next() else {
            break;
        };

        if ch == '\0' {
            return Err(KeelError::new(
                "DB_QUERY_SYNTAX_ERROR",
                "NUL bytes are not allowed in the WHERE filter.",
            ));
        }

        // Line comment: -- ... \n (strip comment so hidden quotes/semicolons cannot desync state)
        if rest.starts_with("--") {
            let after_dashes = rest.get(2..).unwrap_or("");
            if let Some(nl) = after_dashes.find('\n') {
                cleaned.push('\n');
                idx += 2 + nl + 1;
            } else {
                cleaned.push(' ');
                idx = normalized.len();
            }
            continue;
        }

        // Block comment: /* ... */ (reject MySQL conditional comments /*! and unterminated comments)
        if rest.starts_with("/*") {
            if rest.starts_with("/*!") {
                return Err(KeelError::new(
                    "DB_QUERY_SYNTAX_ERROR",
                    "MySQL conditional comments ('/*!') are not allowed in the WHERE filter.",
                ));
            }
            let after_open = rest.get(2..).unwrap_or("");
            let Some(close_pos) = after_open.find("*/") else {
                return Err(KeelError::new(
                    "DB_QUERY_SYNTAX_ERROR",
                    "Unterminated block comment ('/*') in the WHERE filter.",
                ));
            };
            cleaned.push(' ');
            idx += 2 + close_pos + 2;
            continue;
        }

        // Single-quoted string literal: '...' (handles '' and optional MySQL \')
        if ch == '\'' {
            let start = idx;
            idx += 1;
            let mut closed = false;
            while let Some(inner) = normalized.get(idx..) {
                let Some(c) = inner.chars().next() else {
                    break;
                };
                if c == '\0' {
                    return Err(KeelError::new(
                        "DB_QUERY_SYNTAX_ERROR",
                        "NUL bytes are not allowed in the WHERE filter.",
                    ));
                }
                if allow_backslash_escape && c == '\\' {
                    idx += 1;
                    if let Some(escaped) = normalized.get(idx..).and_then(|s| s.chars().next()) {
                        if escaped == '\0' {
                            return Err(KeelError::new(
                                "DB_QUERY_SYNTAX_ERROR",
                                "NUL bytes are not allowed in the WHERE filter.",
                            ));
                        }
                        idx += escaped.len_utf8();
                    }
                    continue;
                }
                if c == '\'' {
                    idx += 1;
                    if normalized.get(idx..).is_some_and(|s| s.starts_with('\'')) {
                        idx += 1;
                        continue;
                    }
                    closed = true;
                    break;
                }
                idx += c.len_utf8();
            }
            if !closed {
                return Err(KeelError::new(
                    "DB_QUERY_SYNTAX_ERROR",
                    "Unterminated string literal in the WHERE filter.",
                ));
            }
            if let Some(literal) = normalized.get(start..idx) {
                cleaned.push_str(literal);
            }
            continue;
        }

        // Double-quoted or backtick-quoted identifiers
        if ch == '"' || ch == '`' {
            let quote = ch;
            let start = idx;
            idx += 1;
            let mut closed = false;
            while let Some(inner) = normalized.get(idx..) {
                let Some(c) = inner.chars().next() else {
                    break;
                };
                if c == '\0' {
                    return Err(KeelError::new(
                        "DB_QUERY_SYNTAX_ERROR",
                        "NUL bytes are not allowed in the WHERE filter.",
                    ));
                }
                if c == quote {
                    idx += 1;
                    if normalized
                        .get(idx..)
                        .and_then(|s| s.chars().next())
                        .is_some_and(|next| next == quote)
                    {
                        idx += 1;
                        continue;
                    }
                    closed = true;
                    break;
                }
                idx += c.len_utf8();
            }
            if !closed {
                return Err(KeelError::new(
                    "DB_QUERY_SYNTAX_ERROR",
                    "Unterminated quoted identifier in the WHERE filter.",
                ));
            }
            if let Some(ident) = normalized.get(start..idx) {
                cleaned.push_str(ident);
            }
            continue;
        }

        // PostgreSQL dollar-quoted string literal: $$...$$ or $tag$...$tag$
        if allow_dollar_quotes && ch == '$' {
            if let Some(tag) = match_dollar_tag(rest) {
                let start = idx;
                let after_open = rest.get(tag.len()..).unwrap_or("");
                let Some(close_pos) = after_open.find(tag) else {
                    return Err(KeelError::new(
                        "DB_QUERY_SYNTAX_ERROR",
                        "Unterminated dollar-quoted string literal in the WHERE filter.",
                    ));
                };
                idx += tag.len() + close_pos + tag.len();
                if let Some(literal) = normalized.get(start..idx) {
                    cleaned.push_str(literal);
                }
                continue;
            }
        }

        if ch == ';' {
            return Err(KeelError::new(
                "DB_QUERY_SYNTAX_ERROR",
                "Multiple SQL statements (';') are not allowed in the WHERE filter.",
            ));
        }

        cleaned.push(ch);
        idx += ch.len_utf8();
    }

    let final_trimmed = cleaned.trim();
    if final_trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(final_trimmed.to_string()))
    }
}

pub async fn list_tables(pool: &ActiveDbPool) -> KeelResult<Vec<DbSchemaTable>> {
    match pool {
        ActiveDbPool::Postgres(pg) => list_tables_pg(pg).await,
        ActiveDbPool::Mysql(my) => list_tables_mysql(my).await,
        ActiveDbPool::Sqlite(sq) => list_tables_sqlite(sq).await,
        ActiveDbPool::Libsql(client) => list_tables_libsql(client).await,
        ActiveDbPool::Mongodb(mongo) => {
            crate::databases::mongo_ops::list_collections(mongo, mongo.default_database()).await
        }
        ActiveDbPool::Redis(client) => list_tables_redis(client).await,
    }
}

async fn list_tables_pg(pool: &PgPool) -> KeelResult<Vec<DbSchemaTable>> {
    let sql = r"
        SELECT
            t.table_schema::text AS schema_name,
            t.table_name::text AS table_name,
            t.table_type::text AS table_type,
            COALESCE(c.reltuples::bigint, -1) AS rel_tuples,
            COALESCE(s.n_live_tup, 0)::bigint AS live_tup,
            EXISTS (
                SELECT 1
                FROM information_schema.table_constraints tc
                WHERE tc.table_schema = t.table_schema
                  AND tc.table_name = t.table_name
                  AND tc.constraint_type = 'PRIMARY KEY'
            ) AS has_pk
        FROM information_schema.tables t
        LEFT JOIN pg_namespace n ON n.nspname = t.table_schema
        LEFT JOIN pg_class c ON c.relnamespace = n.oid AND c.relname = t.table_name
        LEFT JOIN pg_stat_user_tables s ON s.relid = c.oid
        WHERE t.table_schema NOT IN ('pg_catalog', 'information_schema')
          AND t.table_type IN ('BASE TABLE', 'VIEW')
        ORDER BY t.table_schema, t.table_name
    ";

    let rows = with_sqlx_timeout(
        sqlx::query(sql).fetch_all(pool),
        "DB_QUERY_ERROR",
        "Failed to list PostgreSQL tables.",
        "Timed out listing PostgreSQL tables.",
    )
    .await?;

    // Collect exact row counts in a single batched round-trip for unanalyzed / 0-stat BASE TABLEs.
    let mut needs_exact = false;
    let mut tables = Vec::with_capacity(rows.len());
    for row in rows {
        let schema: String = row
            .try_get("schema_name")
            .unwrap_or_else(|_| "public".to_string());
        let name: String = row.try_get("table_name").unwrap_or_default();
        let table_type: String = row.try_get("table_type").unwrap_or_default();
        let rel_tuples: i64 = row.try_get("rel_tuples").unwrap_or(-1);
        let live_tup: i64 = row.try_get("live_tup").unwrap_or(0);
        let has_pk: bool = row.try_get("has_pk").unwrap_or(false);

        let estimate = if live_tup > 0 || rel_tuples > 0 {
            Some(rel_tuples.max(live_tup).max(0))
        } else if table_type.eq_ignore_ascii_case("BASE TABLE") {
            needs_exact = true;
            None
        } else if rel_tuples >= 0 {
            Some(rel_tuples)
        } else {
            None
        };

        tables.push(DbSchemaTable {
            schema,
            name,
            row_estimate: estimate,
            has_primary_key: has_pk,
        });
    }

    if needs_exact {
        let exact_sql = r"
            SELECT
                t.table_schema::text AS schema_name,
                t.table_name::text AS table_name,
                (xpath('/row/cnt/text()', query_to_xml(
                    format('SELECT count(*) AS cnt FROM %I.%I', t.table_schema, t.table_name),
                    false, true, ''
                )))[1]::text::bigint AS exact_count
            FROM information_schema.tables t
            LEFT JOIN pg_namespace n ON n.nspname = t.table_schema
            LEFT JOIN pg_class c ON c.relnamespace = n.oid AND c.relname = t.table_name
            LEFT JOIN pg_stat_user_tables s ON s.relid = c.oid
            WHERE t.table_schema NOT IN ('pg_catalog', 'information_schema')
              AND t.table_type = 'BASE TABLE'
              AND COALESCE(c.reltuples, -1) <= 0
              AND COALESCE(s.n_live_tup, 0) = 0
            ORDER BY t.table_schema, t.table_name
            LIMIT 250
        ";

        if let Ok(Ok(exact_rows)) =
            tokio::time::timeout(DB_QUERY_TIMEOUT, sqlx::query(exact_sql).fetch_all(pool)).await
        {
            let mut exact_map: HashMap<(String, String), i64> =
                HashMap::with_capacity(exact_rows.len());
            for row in exact_rows {
                let schema: String = row
                    .try_get("schema_name")
                    .unwrap_or_else(|_| "public".to_string());
                let name: String = row.try_get("table_name").unwrap_or_default();
                if let Ok(cnt) = row.try_get::<i64, _>("exact_count") {
                    exact_map.insert((schema, name), cnt.max(0));
                }
            }
            for tbl in &mut tables {
                if tbl.row_estimate.is_none() {
                    if let Some(&cnt) = exact_map.get(&(tbl.schema.clone(), tbl.name.clone())) {
                        tbl.row_estimate = Some(cnt);
                    }
                }
            }
        }
    }

    Ok(tables)
}

async fn list_tables_mysql(pool: &MySqlPool) -> KeelResult<Vec<DbSchemaTable>> {
    let sql = r"
        SELECT
            CAST(t.table_schema AS CHAR) AS schema_name,
            CAST(t.table_name AS CHAR) AS table_name,
            CAST(COALESCE(t.table_rows, 0) AS SIGNED) AS row_estimate,
            EXISTS (
                SELECT 1
                FROM information_schema.table_constraints tc
                WHERE tc.table_schema = t.table_schema
                  AND tc.table_name = t.table_name
                  AND tc.constraint_type = 'PRIMARY KEY'
            ) AS has_pk
        FROM information_schema.tables t
        WHERE (
            (DATABASE() IS NOT NULL AND t.table_schema = DATABASE())
            OR (DATABASE() IS NULL AND t.table_schema NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys'))
        )
        ORDER BY t.table_schema, t.table_name
    ";

    let rows = with_sqlx_timeout(
        sqlx::query(sql).fetch_all(pool),
        "DB_QUERY_ERROR",
        "Failed to list MySQL tables.",
        "Timed out listing MySQL tables.",
    )
    .await?;

    let mut tables = Vec::with_capacity(rows.len());
    for row in rows {
        let schema: String = row.try_get("schema_name").unwrap_or_default();
        let name: String = row.try_get("table_name").unwrap_or_default();
        let row_est: i64 = row.try_get("row_estimate").unwrap_or(0);
        let has_pk_i64: i64 = row.try_get("has_pk").unwrap_or(0);
        tables.push(DbSchemaTable {
            schema,
            name,
            row_estimate: Some(row_est.max(0)),
            has_primary_key: has_pk_i64 != 0,
        });
    }
    Ok(tables)
}

async fn list_tables_sqlite(pool: &SqlitePool) -> KeelResult<Vec<DbSchemaTable>> {
    let rows = with_sqlx_timeout(
        sqlx::query(
            "SELECT name FROM sqlite_master WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .fetch_all(pool),
        "DB_QUERY_ERROR",
        "Failed to list SQLite tables.",
        "Timed out listing SQLite tables.",
    )
    .await?;

    let mut tables = Vec::with_capacity(rows.len());
    for row in rows {
        let name: String = row.try_get("name").unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let cols = get_table_structure_sqlite(pool, &name).await?;
        let has_pk = cols.iter().any(|c| c.is_primary_key);

        let quoted = quote_ident_sqlite(&name)?;
        let count_sql = format!("SELECT COUNT(*) AS cnt FROM {quoted}");
        let row_estimate =
            match tokio::time::timeout(DB_QUERY_TIMEOUT, sqlx::query(&count_sql).fetch_one(pool))
                .await
            {
                Ok(Ok(cnt_row)) => cnt_row.try_get::<i64, _>("cnt").ok(),
                Ok(Err(_)) | Err(_) => None,
            };

        tables.push(DbSchemaTable {
            schema: "main".to_string(),
            name,
            row_estimate,
            has_primary_key: has_pk,
        });
    }

    Ok(tables)
}

async fn list_tables_libsql(client: &LibsqlClient) -> KeelResult<Vec<DbSchemaTable>> {
    let res = client
        .execute(
            "SELECT name FROM sqlite_master WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' AND name NOT LIKE 'libsql_%' ORDER BY name",
            &[],
        )
        .await?;

    let mut tables = Vec::with_capacity(res.rows.len());
    for row in res.into_maps() {
        let name = match row.get("name") {
            Some(DbCellValue::String(s)) if !s.is_empty() => s.clone(),
            _ => continue,
        };
        let cols = get_table_structure_libsql(client, &name).await?;
        let has_pk = cols.iter().any(|c| c.is_primary_key);

        let quoted = quote_ident_sqlite(&name)?;
        let count_sql = format!("SELECT COUNT(*) AS cnt FROM {quoted}");
        let row_estimate =
            match client.execute(&count_sql, &[]).await {
                Ok(cnt_res) => cnt_res
                    .rows
                    .first()
                    .and_then(|r| r.first())
                    .and_then(|cell| match cell {
                        DbCellValue::Int(i) => Some(*i),
                        _ => None,
                    }),
                Err(_) => None,
            };

        tables.push(DbSchemaTable {
            schema: "main".to_string(),
            name,
            row_estimate,
            has_primary_key: has_pk,
        });
    }

    Ok(tables)
}

async fn list_tables_redis(client: &redis::Client) -> KeelResult<Vec<DbSchemaTable>> {
    let mut conn = with_redis_timeout(
        client.get_multiplexed_async_connection(),
        "DB_CONNECT_FAILED",
        "Failed to reach Redis.",
        "DB_CONNECT_TIMEOUT",
        "Timed out connecting to Redis.",
    )
    .await?;

    let dbsize: i64 = tokio::time::timeout(
        DB_QUERY_TIMEOUT,
        redis::cmd("DBSIZE").query_async(&mut conn),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(0);

    Ok(vec![DbSchemaTable {
        schema: "redis".to_string(),
        name: "keys".to_string(),
        row_estimate: Some(dbsize),
        has_primary_key: true,
    }])
}

pub async fn get_table_structure(
    pool: &ActiveDbPool,
    schema: &str,
    table: &str,
) -> KeelResult<Vec<DbColumnDef>> {
    match pool {
        ActiveDbPool::Postgres(pg) => get_table_structure_pg(pg, schema, table).await,
        ActiveDbPool::Mysql(my) => get_table_structure_mysql(my, schema, table).await,
        ActiveDbPool::Sqlite(sq) => get_table_structure_sqlite(sq, table).await,
        ActiveDbPool::Libsql(client) => get_table_structure_libsql(client, table).await,
        ActiveDbPool::Mongodb(mongo) => {
            crate::databases::mongo_ops::get_collection_columns(mongo, schema, table).await
        }
        ActiveDbPool::Redis(_) => Ok(redis_columns()),
    }
}

pub(super) fn redis_columns() -> Vec<DbColumnDef> {
    vec![
        DbColumnDef {
            name: "key".to_string(),
            data_type: "text".to_string(),
            nullable: false,
            is_primary_key: true,
            default_value: None,
        },
        DbColumnDef {
            name: "type".to_string(),
            data_type: "text".to_string(),
            nullable: false,
            is_primary_key: false,
            default_value: Some("string".to_string()),
        },
        DbColumnDef {
            name: "value".to_string(),
            data_type: "text".to_string(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
        },
        DbColumnDef {
            name: "ttl".to_string(),
            data_type: "integer".to_string(),
            nullable: true,
            is_primary_key: false,
            default_value: Some("-1".to_string()),
        },
    ]
}

pub(super) async fn get_table_structure_pg(
    pool: &PgPool,
    schema: &str,
    table: &str,
) -> KeelResult<Vec<DbColumnDef>> {
    let sql = r"
        SELECT
            c.column_name::text AS column_name,
            c.data_type::text AS data_type,
            (c.is_nullable = 'YES') AS is_nullable,
            c.column_default::text AS column_default,
            EXISTS (
                SELECT 1
                FROM information_schema.table_constraints tc
                JOIN information_schema.key_column_usage kcu
                  ON tc.constraint_name = kcu.constraint_name
                 AND tc.table_schema = kcu.table_schema
                 AND tc.table_name = kcu.table_name
                WHERE tc.constraint_type = 'PRIMARY KEY'
                  AND tc.table_schema = c.table_schema
                  AND tc.table_name = c.table_name
                  AND kcu.column_name = c.column_name
            ) AS is_pk
        FROM information_schema.columns c
        WHERE c.table_schema = $1
          AND c.table_name = $2
        ORDER BY c.ordinal_position
    ";

    let rows = with_sqlx_timeout(
        sqlx::query(sql).bind(schema).bind(table).fetch_all(pool),
        "DB_QUERY_ERROR",
        &format!("Failed to inspect structure for {schema}.{table}."),
        &format!("Timed out inspecting structure for {schema}.{table}."),
    )
    .await?;

    let mut cols = Vec::with_capacity(rows.len());
    for row in rows {
        cols.push(DbColumnDef {
            name: row.try_get("column_name").unwrap_or_default(),
            data_type: row
                .try_get("data_type")
                .unwrap_or_else(|_| "text".to_string()),
            nullable: row.try_get("is_nullable").unwrap_or(true),
            is_primary_key: row.try_get("is_pk").unwrap_or(false),
            default_value: row.try_get("column_default").ok().flatten(),
        });
    }
    Ok(cols)
}

pub(super) async fn get_table_structure_mysql(
    pool: &MySqlPool,
    schema: &str,
    table: &str,
) -> KeelResult<Vec<DbColumnDef>> {
    let sql = r"
        SELECT
            CAST(column_name AS CHAR) AS column_name,
            CAST(column_type AS CHAR) AS data_type,
            (is_nullable = 'YES') AS is_nullable,
            CAST(column_default AS CHAR) AS column_default,
            (column_key = 'PRI') AS is_pk
        FROM information_schema.columns
        WHERE table_schema = ?
          AND table_name = ?
        ORDER BY ordinal_position
    ";

    let rows = with_sqlx_timeout(
        sqlx::query(sql).bind(schema).bind(table).fetch_all(pool),
        "DB_QUERY_ERROR",
        &format!("Failed to inspect structure for {schema}.{table}."),
        &format!("Timed out inspecting structure for {schema}.{table}."),
    )
    .await?;

    let mut cols = Vec::with_capacity(rows.len());
    for row in rows {
        let is_nullable_i64: i64 = row.try_get("is_nullable").unwrap_or(1);
        let is_pk_i64: i64 = row.try_get("is_pk").unwrap_or(0);
        cols.push(DbColumnDef {
            name: row.try_get("column_name").unwrap_or_default(),
            data_type: row
                .try_get("data_type")
                .unwrap_or_else(|_| "text".to_string()),
            nullable: is_nullable_i64 != 0,
            is_primary_key: is_pk_i64 != 0,
            default_value: row.try_get("column_default").ok().flatten(),
        });
    }
    Ok(cols)
}

pub(super) async fn get_table_structure_sqlite(
    pool: &SqlitePool,
    table: &str,
) -> KeelResult<Vec<DbColumnDef>> {
    let quoted = quote_ident_sqlite(table)?;
    let sql = format!("PRAGMA table_info({quoted})");
    let rows = with_sqlx_timeout(
        sqlx::query(&sql).fetch_all(pool),
        "DB_QUERY_ERROR",
        &format!("Failed to inspect SQLite structure for {table}."),
        &format!("Timed out inspecting SQLite structure for {table}."),
    )
    .await?;

    let mut cols = Vec::with_capacity(rows.len());
    for row in rows {
        let name: String = row.try_get("name").unwrap_or_default();
        let data_type: String = row
            .try_get::<String, _>("type")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "TEXT".to_string());
        let notnull: i64 = row.try_get("notnull").unwrap_or(0);
        let pk: i64 = row.try_get("pk").unwrap_or(0);
        let default_value: Option<String> = row.try_get("dflt_value").ok().flatten();

        cols.push(DbColumnDef {
            name,
            data_type,
            nullable: notnull == 0 && pk == 0,
            is_primary_key: pk > 0,
            default_value,
        });
    }
    Ok(cols)
}

pub(super) async fn get_table_structure_libsql(
    client: &LibsqlClient,
    table: &str,
) -> KeelResult<Vec<DbColumnDef>> {
    let quoted = quote_ident_sqlite(table)?;
    let sql = format!("PRAGMA table_info({quoted})");
    let res = client.execute(&sql, &[]).await?;
    let mut cols = Vec::with_capacity(res.rows.len());
    for row in res.into_maps() {
        let name = match row.get("name") {
            Some(DbCellValue::String(s)) => s.clone(),
            _ => String::new(),
        };
        let data_type = match row.get("type") {
            Some(DbCellValue::String(s)) if !s.trim().is_empty() => s.clone(),
            _ => "TEXT".to_string(),
        };
        let notnull = match row.get("notnull") {
            Some(DbCellValue::Int(i)) => *i,
            _ => 0,
        };
        let pk = match row.get("pk") {
            Some(DbCellValue::Int(i)) => *i,
            _ => 0,
        };
        let default_value = match row.get("dflt_value") {
            Some(DbCellValue::String(s)) => Some(s.clone()),
            Some(DbCellValue::Int(i)) => Some(i.to_string()),
            Some(DbCellValue::Float(f)) => Some(f.to_string()),
            Some(DbCellValue::Bool(b)) => Some(b.to_string()),
            _ => None,
        };
        cols.push(DbColumnDef {
            name,
            data_type,
            nullable: notnull == 0 && pk == 0,
            is_primary_key: pk > 0,
            default_value,
        });
    }
    Ok(cols)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_where_clause_handles_multibyte_utf8_without_panicking() {
        let utf8_filter = "ééé = '日本語'";
        assert_eq!(
            validate_where_clause(Some(utf8_filter)).expect("valid utf8 filter"),
            Some(utf8_filter.to_string())
        );

        let with_prefix = "WHERE ééé = '🦀'";
        assert_eq!(
            validate_where_clause(Some(with_prefix)).expect("valid utf8 filter with WHERE"),
            Some("ééé = '🦀'".to_string())
        );

        assert_eq!(
            validate_where_clause(Some("where_id = 1")).expect("column starting with where"),
            Some("where_id = 1".to_string())
        );
    }

    #[test]
    fn validate_where_clause_blocks_comment_backslash_and_dollar_quote_sqli_bypasses() {
        assert!(validate_where_clause(Some("1=1 -- '\n; DROP TABLE users")).is_err());
        assert!(validate_where_clause(Some("1=1 /* ' */ ; DROP TABLE users")).is_err());
        assert!(validate_where_clause(Some("1=1 /*!50000 ; DROP TABLE users */")).is_err());
        assert!(validate_where_clause(Some("name = 'x\\''; DROP TABLE users")).is_err());
        assert!(validate_where_clause(Some("name = 'x\\'; DROP TABLE users; -- '")).is_err());
        assert!(validate_where_clause(Some("name = $$foo'bar$$; DROP TABLE users")).is_err());
        assert!(validate_where_clause(Some("1=1 OR $$''; DROP TABLE users; --$$")).is_err());
        assert!(validate_where_clause(Some("1=1 /* unterminated")).is_err());
        assert!(validate_where_clause(Some("name = 'unterminated")).is_err());
        assert!(validate_where_clause(Some("name = $$unterminated")).is_err());

        // Safe filters still work
        assert_eq!(
            validate_where_clause(Some("name = 'O''Brien' AND note = 'a;b'"))
                .expect("safe escaped quote and semicolon inside string"),
            Some("name = 'O''Brien' AND note = 'a;b'".to_string())
        );
        assert_eq!(
            validate_where_clause(Some("1=1 /* benign */ AND active = 1"))
                .expect("benign inline comment stripped"),
            Some("1=1   AND active = 1".to_string())
        );
        assert_eq!(
            validate_where_clause_for_engine(Some("payload = $$a;b$$"), DbEngine::Postgres)
                .expect("postgres dollar quote allowed on postgres"),
            Some("payload = $$a;b$$".to_string())
        );
    }
}
