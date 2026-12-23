use super::metadata::{
    get_table_structure_libsql, get_table_structure_mysql, get_table_structure_pg,
    get_table_structure_sqlite, quote_ident_mysql, quote_ident_pg, quote_ident_sqlite,
    redis_columns, validate_where_clause_for_engine, with_sqlx_timeout,
};
use super::{ActiveDbPool, DbRowQueryRequest, SortDirection};
use crate::contracts::{
    DbCellValue, DbColumnDef, DbEngine, DbRowPage, KeelError, KeelResult, RedisKeyEntry,
    RedisKeyType, RedisScanPage, RedisScanRequest,
};
use crate::databases::libsql_http::LibsqlClient;
use crate::databases::sql_console::decode_mysql_cell;
use serde::Serialize;
use sqlx::mysql::MySqlRow;
use sqlx::postgres::PgRow;
use sqlx::sqlite::SqliteRow;
use sqlx::{Column, MySqlPool, PgPool, Row, SqlitePool, TypeInfo, ValueRef};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::future::Future;
use std::time::Duration;

const MAX_PAGE_LIMIT: u32 = 1000;
const MAX_REDIS_PAGE_SIZE: u32 = 200;
const MAX_REDIS_SCAN_STEPS: usize = 25;
const REDIS_SAMPLE_LIMIT: usize = 50;
const REDIS_STREAM_SAMPLE_LIMIT: usize = 20;
const MAX_REDIS_PREVIEW_CHARS: usize = 2000;
const REDIS_OP_TIMEOUT: Duration = Duration::from_secs(8);

pub async fn query_rows(pool: &ActiveDbPool, req: &DbRowQueryRequest) -> KeelResult<DbRowPage> {
    let limit = req.limit.clamp(1, MAX_PAGE_LIMIT);
    let offset = req.offset;

    match pool {
        ActiveDbPool::Postgres(pg) => query_rows_pg(pg, req, limit, offset).await,
        ActiveDbPool::Mysql(my) => query_rows_mysql(my, req, limit, offset).await,
        ActiveDbPool::Sqlite(sq) => query_rows_sqlite(sq, req, limit, offset).await,
        ActiveDbPool::Libsql(client) => query_rows_libsql(client, req, limit, offset).await,
        ActiveDbPool::Mongodb(mongo) => {
            crate::databases::mongo_ops::query_documents(mongo, req, limit, offset).await
        }
        ActiveDbPool::Redis(client) => query_rows_redis(client, req, limit, offset).await,
    }
}

fn validate_sort_column<'a>(
    sort_col: Option<&'a str>,
    columns: &[DbColumnDef],
) -> KeelResult<Option<&'a str>> {
    let Some(col) = sort_col.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if columns.iter().any(|c| c.name == col) {
        Ok(Some(col))
    } else {
        Err(KeelError::new(
            "DB_INVALID_COLUMN",
            format!("Sort column '{col}' does not exist on this table."),
        ))
    }
}

async fn query_rows_pg(
    pool: &PgPool,
    req: &DbRowQueryRequest,
    limit: u32,
    offset: u32,
) -> KeelResult<DbRowPage> {
    let columns = get_table_structure_pg(pool, &req.schema, &req.table).await?;
    let has_primary_key = columns.iter().any(|c| c.is_primary_key);
    let sort_col = validate_sort_column(req.sort_column.as_deref(), &columns)?;
    let where_clause =
        validate_where_clause_for_engine(req.where_clause.as_deref(), DbEngine::Postgres)?;

    let fq_table = format!(
        "{}.{}",
        quote_ident_pg(&req.schema)?,
        quote_ident_pg(&req.table)?
    );

    let where_sql = match &where_clause {
        Some(expr) => format!(" WHERE {expr}"),
        None => String::new(),
    };

    let order_sql = match sort_col {
        Some(col) => {
            let dir = match req.sort_direction.unwrap_or(SortDirection::Asc) {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            format!(" ORDER BY {} {dir}", quote_ident_pg(col)?)
        }
        None => String::new(),
    };

    let count_sql = format!("SELECT COUNT(*)::bigint AS total FROM {fq_table}{where_sql}");
    let total_row = with_sqlx_timeout(
        sqlx::query(&count_sql).fetch_one(pool),
        "DB_QUERY_SYNTAX_ERROR",
        "Failed to evaluate table filter or count rows.",
        "Timed out counting PostgreSQL table rows.",
    )
    .await?;
    let total_count =
        u64::try_from(total_row.try_get::<i64, _>("total").unwrap_or(0).max(0)).unwrap_or(0);

    // Cast non-primitive types cleanly via text fallback while keeping native types intact
    let select_list = if columns.is_empty() {
        "*".to_string()
    } else {
        let mut parts = Vec::with_capacity(columns.len());
        for col in &columns {
            let q = quote_ident_pg(&col.name)?;
            let dt = col.data_type.to_ascii_lowercase();
            if matches!(
                dt.as_str(),
                "boolean"
                    | "smallint"
                    | "integer"
                    | "bigint"
                    | "real"
                    | "double precision"
                    | "text"
                    | "character varying"
                    | "character"
            ) {
                parts.push(q);
            } else {
                parts.push(format!("{q}::text AS {q}"));
            }
        }
        parts.join(", ")
    };

    let data_sql =
        format!("SELECT {select_list} FROM {fq_table}{where_sql}{order_sql} LIMIT $1 OFFSET $2");

    let raw_rows = with_sqlx_timeout(
        sqlx::query(&data_sql)
            .bind(i64::from(limit))
            .bind(i64::from(offset))
            .fetch_all(pool),
        "DB_QUERY_SYNTAX_ERROR",
        "Failed to fetch table rows.",
        "Timed out fetching PostgreSQL table rows.",
    )
    .await?;

    let mut rows = Vec::with_capacity(raw_rows.len());
    for raw in &raw_rows {
        rows.push(decode_pg_row(raw));
    }

    Ok(DbRowPage {
        schema: req.schema.clone(),
        table: req.table.clone(),
        columns,
        rows,
        total_count,
        limit,
        offset,
        has_primary_key,
    })
}

async fn query_rows_mysql(
    pool: &MySqlPool,
    req: &DbRowQueryRequest,
    limit: u32,
    offset: u32,
) -> KeelResult<DbRowPage> {
    let columns = get_table_structure_mysql(pool, &req.schema, &req.table).await?;
    let has_primary_key = columns.iter().any(|c| c.is_primary_key);
    let sort_col = validate_sort_column(req.sort_column.as_deref(), &columns)?;
    let where_clause =
        validate_where_clause_for_engine(req.where_clause.as_deref(), DbEngine::Mysql)?;

    let fq_table = format!(
        "{}.{}",
        quote_ident_mysql(&req.schema)?,
        quote_ident_mysql(&req.table)?
    );

    let where_sql = match &where_clause {
        Some(expr) => format!(" WHERE {expr}"),
        None => String::new(),
    };

    let order_sql = match sort_col {
        Some(col) => {
            let dir = match req.sort_direction.unwrap_or(SortDirection::Asc) {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            format!(" ORDER BY {} {dir}", quote_ident_mysql(col)?)
        }
        None => String::new(),
    };

    let count_sql = format!("SELECT COUNT(*) AS total FROM {fq_table}{where_sql}");
    let total_row = with_sqlx_timeout(
        sqlx::query(&count_sql).fetch_one(pool),
        "DB_QUERY_SYNTAX_ERROR",
        "Failed to evaluate table filter or count rows.",
        "Timed out counting MySQL table rows.",
    )
    .await?;
    let total_count =
        u64::try_from(total_row.try_get::<i64, _>("total").unwrap_or(0).max(0)).unwrap_or(0);

    let data_sql = format!("SELECT * FROM {fq_table}{where_sql}{order_sql} LIMIT ? OFFSET ?");
    let raw_rows = with_sqlx_timeout(
        sqlx::query(&data_sql)
            .bind(i64::from(limit))
            .bind(i64::from(offset))
            .fetch_all(pool),
        "DB_QUERY_SYNTAX_ERROR",
        "Failed to fetch table rows.",
        "Timed out fetching MySQL table rows.",
    )
    .await?;

    let mut rows = Vec::with_capacity(raw_rows.len());
    for raw in &raw_rows {
        rows.push(decode_mysql_row(raw, &columns));
    }

    Ok(DbRowPage {
        schema: req.schema.clone(),
        table: req.table.clone(),
        columns,
        rows,
        total_count,
        limit,
        offset,
        has_primary_key,
    })
}

async fn query_rows_sqlite(
    pool: &SqlitePool,
    req: &DbRowQueryRequest,
    limit: u32,
    offset: u32,
) -> KeelResult<DbRowPage> {
    let columns = get_table_structure_sqlite(pool, &req.table).await?;
    let has_primary_key = columns.iter().any(|c| c.is_primary_key);
    let sort_col = validate_sort_column(req.sort_column.as_deref(), &columns)?;
    let where_clause =
        validate_where_clause_for_engine(req.where_clause.as_deref(), DbEngine::Sqlite)?;

    let fq_table = quote_ident_sqlite(&req.table)?;
    let where_sql = match &where_clause {
        Some(expr) => format!(" WHERE {expr}"),
        None => String::new(),
    };
    let order_sql = match sort_col {
        Some(col) => {
            let dir = match req.sort_direction.unwrap_or(SortDirection::Asc) {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            format!(" ORDER BY {} {dir}", quote_ident_sqlite(col)?)
        }
        None => String::new(),
    };

    let count_sql = format!("SELECT COUNT(*) AS total FROM {fq_table}{where_sql}");
    let total_row = with_sqlx_timeout(
        sqlx::query(&count_sql).fetch_one(pool),
        "DB_QUERY_SYNTAX_ERROR",
        "Invalid WHERE filter or SQL syntax.",
        "Timed out counting SQLite table rows.",
    )
    .await?;
    let total_count =
        u64::try_from(total_row.try_get::<i64, _>("total").unwrap_or(0).max(0)).unwrap_or(0);

    let data_sql = format!("SELECT * FROM {fq_table}{where_sql}{order_sql} LIMIT ? OFFSET ?");
    let raw_rows = with_sqlx_timeout(
        sqlx::query(&data_sql)
            .bind(i64::from(limit))
            .bind(i64::from(offset))
            .fetch_all(pool),
        "DB_QUERY_SYNTAX_ERROR",
        "Failed to fetch SQLite rows.",
        "Timed out fetching SQLite rows.",
    )
    .await?;

    let mut rows = Vec::with_capacity(raw_rows.len());
    for raw in &raw_rows {
        rows.push(decode_sqlite_row(raw, &columns));
    }

    Ok(DbRowPage {
        schema: if req.schema.is_empty() {
            "main".to_string()
        } else {
            req.schema.clone()
        },
        table: req.table.clone(),
        columns,
        rows,
        total_count,
        limit,
        offset,
        has_primary_key,
    })
}

async fn query_rows_libsql(
    client: &LibsqlClient,
    req: &DbRowQueryRequest,
    limit: u32,
    offset: u32,
) -> KeelResult<DbRowPage> {
    let columns = get_table_structure_libsql(client, &req.table).await?;
    let has_primary_key = columns.iter().any(|c| c.is_primary_key);
    let sort_col = validate_sort_column(req.sort_column.as_deref(), &columns)?;
    let where_clause =
        validate_where_clause_for_engine(req.where_clause.as_deref(), DbEngine::Libsql)?;

    let fq_table = quote_ident_sqlite(&req.table)?;
    let where_sql = match &where_clause {
        Some(expr) => format!(" WHERE {expr}"),
        None => String::new(),
    };
    let order_sql = match sort_col {
        Some(col) => {
            let dir = match req.sort_direction.unwrap_or(SortDirection::Asc) {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            format!(" ORDER BY {} {dir}", quote_ident_sqlite(col)?)
        }
        None => String::new(),
    };

    let count_sql = format!("SELECT COUNT(*) AS total FROM {fq_table}{where_sql}");
    let cnt_res = client.execute(&count_sql, &[]).await?;
    let total_count = cnt_res
        .rows
        .first()
        .and_then(|r| r.first())
        .and_then(|cell| match cell {
            DbCellValue::Int(i) if *i >= 0 => u64::try_from(*i).ok(),
            _ => None,
        })
        .unwrap_or(0);

    let data_sql = format!("SELECT * FROM {fq_table}{where_sql}{order_sql} LIMIT ? OFFSET ?");
    let res = client
        .execute(
            &data_sql,
            &[
                DbCellValue::Int(i64::from(limit)),
                DbCellValue::Int(i64::from(offset)),
            ],
        )
        .await?;

    let rows = res.into_maps();
    Ok(DbRowPage {
        schema: if req.schema.is_empty() {
            "main".to_string()
        } else {
            req.schema.clone()
        },
        table: req.table.clone(),
        columns,
        rows,
        total_count,
        limit,
        offset,
        has_primary_key,
    })
}

/// Cursor-based `SCAN` pagination for Redis with pattern filtering and rich type sampling.
pub async fn scan_redis_keys(
    pool: &ActiveDbPool,
    req: &RedisScanRequest,
) -> KeelResult<RedisScanPage> {
    let ActiveDbPool::Redis(client) = pool else {
        return Err(KeelError::new(
            "DB_UNSUPPORTED_ENGINE",
            "Redis key scanning is only supported on Redis connections.",
        ));
    };

    let pattern = req
        .pattern
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("*");
    scan_redis_page(client, pattern, req.cursor, req.count).await
}

async fn run_redis_cmd<T>(
    fut: impl Future<Output = redis::RedisResult<T>>,
    code: &str,
    context: &str,
) -> KeelResult<T> {
    match tokio::time::timeout(REDIS_OP_TIMEOUT, fut).await {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(err)) => Err(KeelError::with_detail(
            code,
            format!("Redis {context} failed."),
            err.to_string(),
        )),
        Err(_) => Err(KeelError::new(
            "DB_QUERY_TIMEOUT",
            format!("Redis {context} timed out."),
        )),
    }
}

async fn scan_redis_page(
    client: &redis::Client,
    pattern: &str,
    start_cursor: u64,
    requested_count: u32,
) -> KeelResult<RedisScanPage> {
    let mut conn =
        match tokio::time::timeout(REDIS_OP_TIMEOUT, client.get_multiplexed_async_connection())
            .await
        {
            Ok(Ok(conn)) => conn,
            Ok(Err(err)) => {
                return Err(KeelError::with_detail(
                    "DB_CONNECT_FAILED",
                    "Failed to reach Redis.",
                    err.to_string(),
                ));
            }
            Err(_) => {
                return Err(KeelError::new(
                    "DB_CONNECT_TIMEOUT",
                    "Timed out connecting to Redis.",
                ));
            }
        };

    let page_limit = usize::try_from(requested_count.clamp(1, MAX_REDIS_PAGE_SIZE)).unwrap_or(50);
    let max_hard_cap = usize::try_from(MAX_REDIS_PAGE_SIZE).unwrap_or(200);
    let mut cursor = start_cursor;
    let mut keys: Vec<String> = Vec::with_capacity(page_limit);
    let mut seen: HashSet<String> = HashSet::with_capacity(page_limit);

    for _ in 0..MAX_REDIS_SCAN_STEPS {
        let batch_hint = page_limit.saturating_sub(keys.len()).clamp(10, 100);
        let (next_cursor, batch): (u64, Vec<String>) = run_redis_cmd(
            redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg(pattern)
                .arg("COUNT")
                .arg(batch_hint)
                .query_async(&mut conn),
            "DB_QUERY_ERROR",
            "SCAN",
        )
        .await?;

        for key in batch {
            if seen.insert(key.clone()) {
                keys.push(key);
            }
        }
        cursor = next_cursor;
        if cursor == 0 || keys.len() >= page_limit {
            break;
        }
    }
    keys.truncate(max_hard_cap);

    let mut entries = Vec::with_capacity(keys.len());
    for key in keys {
        entries.push(inspect_redis_key(&mut conn, key).await);
    }

    let total_dbsize = tokio::time::timeout(
        REDIS_OP_TIMEOUT,
        redis::cmd("DBSIZE").query_async::<i64>(&mut conn),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .and_then(|n| u64::try_from(n.max(0)).ok());

    Ok(RedisScanPage {
        keys: entries,
        next_cursor: cursor,
        has_more: cursor != 0,
        total_dbsize,
    })
}

async fn query_rows_redis(
    client: &redis::Client,
    req: &DbRowQueryRequest,
    limit: u32,
    offset: u32,
) -> KeelResult<DbRowPage> {
    let pattern = req
        .where_clause
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("*");

    let start_cursor = u64::from(offset);
    let mut page = scan_redis_page(client, pattern, start_cursor, limit).await?;

    if req.sort_direction == Some(SortDirection::Desc) {
        page.keys.sort_by(|a, b| b.key.cmp(&a.key));
    } else if req.sort_column.as_deref() == Some("key") {
        page.keys.sort_by(|a, b| a.key.cmp(&b.key));
    }

    let mut rows = Vec::with_capacity(page.keys.len());
    for entry in &page.keys {
        let mut map = HashMap::with_capacity(4);
        map.insert("key".to_string(), DbCellValue::String(entry.key.clone()));
        map.insert(
            "type".to_string(),
            DbCellValue::String(entry.key_type.as_str().to_string()),
        );
        map.insert(
            "value".to_string(),
            DbCellValue::String(entry.value_preview.clone()),
        );
        map.insert("ttl".to_string(), DbCellValue::Int(entry.ttl));
        rows.push(map);
    }

    let total_count = page
        .total_dbsize
        .unwrap_or_else(|| u64::try_from(rows.len()).unwrap_or(0));

    Ok(DbRowPage {
        schema: "redis".to_string(),
        table: "keys".to_string(),
        columns: redis_columns(),
        rows,
        total_count,
        limit,
        offset,
        has_primary_key: true,
    })
}

async fn inspect_redis_key(
    conn: &mut redis::aio::MultiplexedConnection,
    key: String,
) -> RedisKeyEntry {
    let raw_type = tokio::time::timeout(
        REDIS_OP_TIMEOUT,
        redis::cmd("TYPE").arg(&key).query_async::<String>(conn),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_else(|| "unknown".to_string());

    let key_type = RedisKeyType::from_redis_type(&raw_type);
    let ttl = tokio::time::timeout(
        REDIS_OP_TIMEOUT,
        redis::cmd("TTL").arg(&key).query_async::<i64>(conn),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(-1);

    let (value_preview, truncated) = match &key_type {
        RedisKeyType::String => read_redis_string_preview(conn, &key).await,
        RedisKeyType::List => read_redis_list_preview(conn, &key).await,
        RedisKeyType::Set => read_redis_set_preview(conn, &key).await,
        RedisKeyType::Zset => read_redis_zset_preview(conn, &key).await,
        RedisKeyType::Hash => read_redis_hash_preview(conn, &key).await,
        RedisKeyType::Stream => read_redis_stream_preview(conn, &key).await,
        RedisKeyType::None => ("<expired>".to_string(), false),
        RedisKeyType::Other(other) => (format!("<{other}>"), false),
    };

    RedisKeyEntry {
        key,
        key_type,
        value_preview,
        ttl,
        truncated,
    }
}

async fn read_redis_string_preview(
    conn: &mut redis::aio::MultiplexedConnection,
    key: &str,
) -> (String, bool) {
    let val = tokio::time::timeout(
        REDIS_OP_TIMEOUT,
        redis::cmd("GET").arg(key).query_async::<redis::Value>(conn),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(redis::Value::Nil);

    match val {
        redis::Value::Nil => (String::new(), false),
        other => truncate_preview(&redis_value_to_lossy_string(&other)),
    }
}

async fn read_redis_list_preview(
    conn: &mut redis::aio::MultiplexedConnection,
    key: &str,
) -> (String, bool) {
    let total = query_redis_len(conn, "LLEN", key).await;
    let end_idx = i64::try_from(REDIS_SAMPLE_LIMIT.saturating_sub(1)).unwrap_or(49);
    let raw = tokio::time::timeout(
        REDIS_OP_TIMEOUT,
        redis::cmd("LRANGE")
            .arg(key)
            .arg(0_i64)
            .arg(end_idx)
            .query_async::<Vec<redis::Value>>(conn),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default();

    let items: Vec<String> = raw.iter().map(redis_value_to_lossy_string).collect();
    format_collection_preview(&items, total, "items")
}

async fn read_redis_set_preview(
    conn: &mut redis::aio::MultiplexedConnection,
    key: &str,
) -> (String, bool) {
    let total = query_redis_len(conn, "SCARD", key).await;
    let (next_cur, raw): (u64, Vec<redis::Value>) = tokio::time::timeout(
        REDIS_OP_TIMEOUT,
        redis::cmd("SSCAN")
            .arg(key)
            .arg(0_u64)
            .arg("COUNT")
            .arg(REDIS_SAMPLE_LIMIT)
            .query_async(conn),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or((0, Vec::new()));

    let items: Vec<String> = raw
        .iter()
        .take(REDIS_SAMPLE_LIMIT)
        .map(redis_value_to_lossy_string)
        .collect();
    let (mut preview, mut truncated) = format_collection_preview(&items, total, "members");
    if next_cur != 0 && !truncated {
        truncated = true;
        preview.push_str(" … [sample]");
    }
    (preview, truncated)
}

async fn read_redis_hash_preview(
    conn: &mut redis::aio::MultiplexedConnection,
    key: &str,
) -> (String, bool) {
    let total = query_redis_len(conn, "HLEN", key).await;
    let (next_cur, raw): (u64, Vec<redis::Value>) = tokio::time::timeout(
        REDIS_OP_TIMEOUT,
        redis::cmd("HSCAN")
            .arg(key)
            .arg(0_u64)
            .arg("COUNT")
            .arg(REDIS_SAMPLE_LIMIT)
            .query_async(conn),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or((0, Vec::new()));

    let mut map = BTreeMap::new();
    for pair in raw.as_chunks::<2>().0.iter().take(REDIS_SAMPLE_LIMIT) {
        let field = redis_value_to_lossy_string(&pair[0]);
        let value = redis_value_to_lossy_string(&pair[1]);
        map.insert(field, value);
    }

    let json = serde_json::to_string(&map).unwrap_or_else(|_| "{}".to_string());
    let (mut preview, mut truncated) = truncate_preview(&json);
    let shown = u64::try_from(map.len()).unwrap_or(0);
    if let Some(t) = total {
        if t > shown {
            truncated = true;
            let _ = write!(preview, " … ({shown} of {t} fields)");
        }
    } else if next_cur != 0 {
        truncated = true;
        preview.push_str(" … [sample]");
    }
    (preview, truncated)
}

async fn read_redis_zset_preview(
    conn: &mut redis::aio::MultiplexedConnection,
    key: &str,
) -> (String, bool) {
    let total = query_redis_len(conn, "ZCARD", key).await;
    let end_idx = i64::try_from(REDIS_SAMPLE_LIMIT.saturating_sub(1)).unwrap_or(49);
    let raw = tokio::time::timeout(
        REDIS_OP_TIMEOUT,
        redis::cmd("ZRANGE")
            .arg(key)
            .arg(0_i64)
            .arg(end_idx)
            .arg("WITHSCORES")
            .query_async::<Vec<redis::Value>>(conn),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default();

    let pairs: Vec<(String, String)> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| {
            (
                redis_value_to_lossy_string(&chunk[0]),
                redis_value_to_lossy_string(&chunk[1]),
            )
        })
        .collect();
    format_zset_preview(&pairs, total)
}

async fn read_redis_stream_preview(
    conn: &mut redis::aio::MultiplexedConnection,
    key: &str,
) -> (String, bool) {
    let total = query_redis_len(conn, "XLEN", key).await;
    let raw = tokio::time::timeout(
        REDIS_OP_TIMEOUT,
        redis::cmd("XRANGE")
            .arg(key)
            .arg("-")
            .arg("+")
            .arg("COUNT")
            .arg(REDIS_STREAM_SAMPLE_LIMIT)
            .query_async::<redis::Value>(conn),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(redis::Value::Nil);

    format_stream_preview(&raw, total)
}

async fn query_redis_len(
    conn: &mut redis::aio::MultiplexedConnection,
    cmd_name: &str,
    key: &str,
) -> Option<u64> {
    tokio::time::timeout(
        REDIS_OP_TIMEOUT,
        redis::cmd(cmd_name).arg(key).query_async::<i64>(conn),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .and_then(|n| u64::try_from(n.max(0)).ok())
}

#[derive(Serialize)]
struct ZsetEntry<'a> {
    member: &'a str,
    score: &'a str,
}

#[derive(Serialize)]
struct StreamEntryPreview {
    id: String,
    fields: BTreeMap<String, String>,
}

pub(crate) fn format_zset_preview(
    pairs: &[(String, String)],
    total: Option<u64>,
) -> (String, bool) {
    let entries: Vec<ZsetEntry<'_>> = pairs
        .iter()
        .map(|(m, s)| ZsetEntry {
            member: m.as_str(),
            score: s.as_str(),
        })
        .collect();
    let json = serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string());
    let (mut preview, mut truncated) = truncate_preview(&json);
    let shown = u64::try_from(pairs.len()).unwrap_or(0);
    if let Some(t) = total {
        if t > shown {
            truncated = true;
            let _ = write!(preview, " … ({shown} of {t} members)");
        }
    }
    (preview, truncated)
}

pub(crate) fn format_stream_preview(val: &redis::Value, total: Option<u64>) -> (String, bool) {
    let entries = decode_stream_entries(val);
    let json = serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string());
    let (mut preview, mut truncated) = truncate_preview(&json);
    let shown = u64::try_from(entries.len()).unwrap_or(0);
    if let Some(t) = total {
        if t > shown {
            truncated = true;
            let _ = write!(preview, " … ({shown} of {t} entries)");
        }
    }
    (preview, truncated)
}

fn decode_stream_entries(val: &redis::Value) -> Vec<StreamEntryPreview> {
    let redis::Value::Array(items) = val else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let redis::Value::Array(pair) = item else {
            continue;
        };
        let Some(id_val) = pair.first() else {
            continue;
        };
        let id = redis_value_to_lossy_string(id_val);
        let mut fields = BTreeMap::new();
        if let Some(redis::Value::Array(kv)) = pair.get(1) {
            for chunk in kv.as_chunks::<2>().0 {
                fields.insert(
                    redis_value_to_lossy_string(&chunk[0]),
                    redis_value_to_lossy_string(&chunk[1]),
                );
            }
        }
        out.push(StreamEntryPreview { id, fields });
    }
    out
}

fn format_collection_preview(items: &[String], total: Option<u64>, unit: &str) -> (String, bool) {
    let json = serde_json::to_string(items).unwrap_or_else(|_| "[]".to_string());
    let (mut preview, mut truncated) = truncate_preview(&json);
    let shown = u64::try_from(items.len()).unwrap_or(0);
    if let Some(t) = total {
        if t > shown {
            truncated = true;
            let _ = write!(preview, " … ({shown} of {t} {unit})");
        }
    }
    (preview, truncated)
}

fn truncate_preview(raw: &str) -> (String, bool) {
    let mut chars = raw.char_indices();
    if let Some((idx, _)) = chars.nth(MAX_REDIS_PREVIEW_CHARS) {
        let slice = raw.get(..idx).unwrap_or(raw);
        (format!("{slice}… [truncated]"), true)
    } else {
        (raw.to_string(), false)
    }
}

fn redis_value_to_lossy_string(val: &redis::Value) -> String {
    match val {
        redis::Value::Nil => String::new(),
        redis::Value::Int(n) => n.to_string(),
        redis::Value::Double(f) => f.to_string(),
        redis::Value::Boolean(b) => b.to_string(),
        redis::Value::BulkString(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        redis::Value::SimpleString(s) => s.clone(),
        redis::Value::BigNumber(n) => n.to_string(),
        redis::Value::Okay => "OK".to_string(),
        redis::Value::VerbatimString { text, .. } => text.clone(),
        redis::Value::Array(items) | redis::Value::Set(items) => {
            let parts: Vec<String> = items.iter().map(redis_value_to_lossy_string).collect();
            format!("[{}]", parts.join(", "))
        }
        redis::Value::Map(entries) => {
            let parts: Vec<String> = entries
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{}: {}",
                        redis_value_to_lossy_string(k),
                        redis_value_to_lossy_string(v)
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
        redis::Value::Attribute { data, .. } => redis_value_to_lossy_string(data),
        redis::Value::Push { kind, data } => {
            let parts: Vec<String> = data.iter().map(redis_value_to_lossy_string).collect();
            format!("push({kind:?}): [{}]", parts.join(", "))
        }
        redis::Value::ServerError(err) => format!("<error: {}>", err.details().unwrap_or("redis")),
    }
}

fn decode_pg_row(row: &PgRow) -> HashMap<String, DbCellValue> {
    let mut map = HashMap::with_capacity(row.columns().len());
    for (idx, col) in row.columns().iter().enumerate() {
        let name = col.name().to_string();
        let is_null = row.try_get_raw(idx).map_or(true, |v| v.is_null());
        if is_null {
            map.insert(name, DbCellValue::Null);
            continue;
        }

        let type_name = col.type_info().name();
        let value = match type_name {
            "BOOL" => row
                .try_get::<bool, _>(idx)
                .map_or(DbCellValue::Null, DbCellValue::Bool),
            "INT2" => row
                .try_get::<i16, _>(idx)
                .map_or(DbCellValue::Null, |v| DbCellValue::Int(i64::from(v))),
            "INT4" => row
                .try_get::<i32, _>(idx)
                .map_or(DbCellValue::Null, |v| DbCellValue::Int(i64::from(v))),
            "INT8" => row
                .try_get::<i64, _>(idx)
                .map_or(DbCellValue::Null, DbCellValue::Int),
            "FLOAT4" => row
                .try_get::<f32, _>(idx)
                .map_or(DbCellValue::Null, |v| DbCellValue::Float(f64::from(v))),
            "FLOAT8" => row
                .try_get::<f64, _>(idx)
                .map_or(DbCellValue::Null, DbCellValue::Float),
            _ => row
                .try_get::<String, _>(idx)
                .map_or(DbCellValue::Null, DbCellValue::String),
        };
        map.insert(name, value);
    }
    map
}

fn decode_mysql_row(row: &MySqlRow, col_defs: &[DbColumnDef]) -> HashMap<String, DbCellValue> {
    let mut map = HashMap::with_capacity(row.columns().len());
    for (idx, col) in row.columns().iter().enumerate() {
        let name = col.name().to_string();
        let is_null = row.try_get_raw(idx).map_or(true, |v| v.is_null());
        if is_null {
            map.insert(name, DbCellValue::Null);
            continue;
        }

        let is_bool_def = col_defs.iter().find(|d| d.name == name).is_some_and(|d| {
            let lower = d.data_type.to_ascii_lowercase();
            lower == "tinyint(1)" || lower == "bool" || lower == "boolean"
        });

        let type_name = col.type_info().name();
        let value = if is_bool_def {
            row.try_get::<bool, _>(idx)
                .map(DbCellValue::Bool)
                .or_else(|_| row.try_get::<i8, _>(idx).map(|v| DbCellValue::Bool(v != 0)))
                .unwrap_or(DbCellValue::Null)
        } else {
            match type_name {
                "BOOLEAN" | "BOOL" => row
                    .try_get::<bool, _>(idx)
                    .map_or(DbCellValue::Null, DbCellValue::Bool),
                "TINYINT" | "SMALLINT" | "INT" | "BIGINT" | "MEDIUMINT" => row
                    .try_get::<i64, _>(idx)
                    .map(DbCellValue::Int)
                    .or_else(|_| {
                        row.try_get::<u64, _>(idx)
                            .map(|v| DbCellValue::String(v.to_string()))
                    })
                    .unwrap_or(DbCellValue::Null),
                "FLOAT" | "DOUBLE" => row
                    .try_get::<f64, _>(idx)
                    .map_or(DbCellValue::Null, DbCellValue::Float),
                _ => row
                    .try_get::<String, _>(idx)
                    .map(DbCellValue::String)
                    .or_else(|_| {
                        row.try_get::<Vec<u8>, _>(idx)
                            .map(|b| DbCellValue::String(String::from_utf8_lossy(&b).into_owned()))
                    })
                    // DECIMAL, DATETIME, JSON, UNSIGNED...: sqlx refuses them as text, and showing
                    // NULL would hide a stored value.
                    .unwrap_or_else(|_| decode_mysql_cell(row, idx, col)),
            }
        };
        map.insert(name, value);
    }
    map
}

fn decode_sqlite_row(row: &SqliteRow, col_defs: &[DbColumnDef]) -> HashMap<String, DbCellValue> {
    let mut map = HashMap::with_capacity(row.columns().len());
    for (idx, col) in row.columns().iter().enumerate() {
        let name = col.name().to_string();
        let is_null = row.try_get_raw(idx).map_or(true, |v| v.is_null());
        if is_null {
            map.insert(name, DbCellValue::Null);
            continue;
        }

        let is_bool_def = col_defs.iter().find(|d| d.name == name).is_some_and(|d| {
            let lower = d.data_type.to_ascii_lowercase();
            lower.contains("bool")
        });

        let type_name = col.type_info().name();
        let value = if is_bool_def {
            row.try_get::<bool, _>(idx)
                .map(DbCellValue::Bool)
                .or_else(|_| {
                    row.try_get::<i64, _>(idx)
                        .map(|v| DbCellValue::Bool(v != 0))
                })
                .unwrap_or(DbCellValue::Null)
        } else {
            match type_name {
                "BOOLEAN" => row
                    .try_get::<bool, _>(idx)
                    .map_or(DbCellValue::Null, DbCellValue::Bool),
                "INTEGER" | "INT" | "BIGINT" => row
                    .try_get::<i64, _>(idx)
                    .map(DbCellValue::Int)
                    .or_else(|_| row.try_get::<String, _>(idx).map(DbCellValue::String))
                    .unwrap_or(DbCellValue::Null),
                "REAL" | "FLOAT" | "DOUBLE" => row
                    .try_get::<f64, _>(idx)
                    .map(DbCellValue::Float)
                    .or_else(|_| row.try_get::<String, _>(idx).map(DbCellValue::String))
                    .unwrap_or(DbCellValue::Null),
                _ => row
                    .try_get::<String, _>(idx)
                    .map(DbCellValue::String)
                    .or_else(|_| row.try_get::<i64, _>(idx).map(DbCellValue::Int))
                    .or_else(|_| row.try_get::<f64, _>(idx).map(DbCellValue::Float))
                    .or_else(|_| {
                        row.try_get::<Vec<u8>, _>(idx)
                            .map(|b| DbCellValue::String(String::from_utf8_lossy(&b).into_owned()))
                    })
                    .unwrap_or(DbCellValue::Null),
            }
        };
        map.insert(name, value);
    }
    map
}

#[cfg(test)]
mod redis_tests {
    use super::*;

    #[test]
    fn redis_key_type_maps_known_and_unknown_without_error() {
        assert_eq!(
            RedisKeyType::from_redis_type("string"),
            RedisKeyType::String
        );
        assert_eq!(RedisKeyType::from_redis_type("ZSET"), RedisKeyType::Zset);
        assert_eq!(
            RedisKeyType::from_redis_type("stream"),
            RedisKeyType::Stream
        );
        assert_eq!(RedisKeyType::from_redis_type("none"), RedisKeyType::None);
        assert_eq!(
            RedisKeyType::from_redis_type("ReJSON-RL"),
            RedisKeyType::Other("ReJSON-RL".to_string())
        );
        assert_eq!(RedisKeyType::Stream.as_str(), "stream");
        assert_eq!(
            RedisKeyType::Other("ReJSON-RL".to_string()).as_str(),
            "ReJSON-RL"
        );
    }

    #[test]
    fn formats_zset_and_stream_previews_with_truncation_markers() {
        let pairs = vec![
            ("alice".to_string(), "10.5".to_string()),
            ("bob".to_string(), "25".to_string()),
        ];
        let (preview, truncated) = format_zset_preview(&pairs, Some(100));
        assert!(truncated);
        assert!(preview.contains(r#""member":"alice""#));
        assert!(preview.contains(r#""score":"10.5""#));
        assert!(preview.contains("2 of 100 members"));

        let stream_val = redis::Value::Array(vec![redis::Value::Array(vec![
            redis::Value::BulkString(b"1700000000000-0".to_vec()),
            redis::Value::Array(vec![
                redis::Value::BulkString(b"event".to_vec()),
                redis::Value::BulkString(b"order.created".to_vec()),
                redis::Value::BulkString(b"amount".to_vec()),
                redis::Value::BulkString(b"42".to_vec()),
            ]),
        ])]);

        let (stream_preview, stream_trunc) = format_stream_preview(&stream_val, Some(50));
        assert!(stream_trunc);
        assert!(stream_preview.contains("1700000000000-0"));
        assert!(stream_preview.contains("order.created"));
        assert!(stream_preview.contains("1 of 50 entries"));
    }

    #[test]
    fn truncates_oversized_redis_string_previews() {
        let long = "x".repeat(MAX_REDIS_PREVIEW_CHARS + 50);
        let (preview, truncated) = truncate_preview(&long);
        assert!(truncated);
        assert!(preview.ends_with("… [truncated]"));
    }
}
