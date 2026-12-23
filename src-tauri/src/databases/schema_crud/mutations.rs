use super::metadata::{
    get_table_structure, quote_ident_mysql, quote_ident_pg, quote_ident_sqlite, with_redis_timeout,
    with_sqlx_timeout, DB_QUERY_TIMEOUT,
};
use super::ActiveDbPool;
use crate::contracts::{DbCellValue, DbColumnDef, KeelError, KeelResult};
use std::collections::HashMap;

/// Maximum rows allowed in a single atomic bulk delete operation.
pub const MAX_BULK_DELETE_ROWS: usize = 500;

/// Binds every PostgreSQL value as text; [`pg_param`] casts it to the column's own type.
///
/// sqlx declares a concrete parameter type in the `Parse` message, so binding a string straight
/// into a `uuid`, `jsonb`, `numeric`, enum or array column is rejected by the server.
fn bind_pg<'q>(
    query: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    val: &DbCellValue,
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    query.bind(match val {
        DbCellValue::Null => None,
        DbCellValue::Bool(b) => Some(b.to_string()),
        DbCellValue::Int(i) => Some(i.to_string()),
        DbCellValue::Float(f) => Some(f.to_string()),
        DbCellValue::String(s) => Some(s.clone()),
    })
}

/// Reads the cast target of every column as `PostgreSQL` itself spells it (quoted and
/// schema-qualified where needed), so the result is safe to embed in SQL.
///
/// Type modifiers are left out on purpose: `$1::varchar(3)` would silently truncate, whereas
/// assigning an over-long value to the column is an error.
async fn pg_column_types(
    pool: &sqlx::PgPool,
    schema: &str,
    table: &str,
) -> KeelResult<HashMap<String, String>> {
    let rows: Vec<(String, String)> = with_sqlx_timeout(
        sqlx::query_as(
            r"
            SELECT a.attname::text, pg_catalog.format_type(a.atttypid, -1)
            FROM pg_catalog.pg_attribute a
            JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
            JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped
            ",
        )
        .bind(schema)
        .bind(table)
        .fetch_all(pool),
        "DB_QUERY_ERROR",
        "Failed to read PostgreSQL column types.",
        "Timed out reading PostgreSQL column types.",
    )
    .await?;
    Ok(rows.into_iter().collect())
}

fn pg_param(idx: usize, column: &str, types: &HashMap<String, String>) -> String {
    types
        .get(column)
        .map_or_else(|| format!("${idx}"), |ty| format!("${idx}::text::{ty}"))
}

/// Integers outside JavaScript's exact range travel as strings; turn them back into numbers for
/// integer columns so the database compares integers and not text or rounded doubles.
fn exact_integer_cell(columns: &[DbColumnDef], name: &str, val: &DbCellValue) -> DbCellValue {
    if let DbCellValue::String(raw) = val {
        let is_integer = columns
            .iter()
            .any(|col| col.name == name && is_integer_type(&col.data_type));
        if is_integer {
            if let Ok(parsed) = raw.trim().parse::<i64>() {
                return DbCellValue::Int(parsed);
            }
        }
    }
    val.clone()
}

fn is_integer_type(data_type: &str) -> bool {
    let lower = data_type.to_ascii_lowercase();
    lower.contains("int") && !lower.contains("point") && !lower.contains("interval")
}

fn bind_mysql<'q>(
    query: sqlx::query::Query<'q, sqlx::MySql, sqlx::mysql::MySqlArguments>,
    columns: &[DbColumnDef],
    name: &str,
    val: &DbCellValue,
) -> sqlx::query::Query<'q, sqlx::MySql, sqlx::mysql::MySqlArguments> {
    match exact_integer_cell(columns, name, val) {
        DbCellValue::Null => query.bind(Option::<String>::None),
        DbCellValue::Bool(b) => query.bind(b),
        DbCellValue::Int(i) => query.bind(i),
        DbCellValue::Float(f) => query.bind(f),
        DbCellValue::String(s) => {
            // BIGINT UNSIGNED above i64::MAX: a string operand would be compared as a double and
            // could match a neighbouring row.
            let unsigned = columns
                .iter()
                .any(|col| col.name == name && is_integer_type(&col.data_type))
                .then(|| s.trim().parse::<u64>().ok())
                .flatten();
            match unsigned {
                Some(big) => query.bind(big),
                None => query.bind(s),
            }
        }
    }
}

fn bind_sqlite<'q>(
    query: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>>,
    columns: &[DbColumnDef],
    name: &str,
    val: &DbCellValue,
) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>> {
    match exact_integer_cell(columns, name, val) {
        DbCellValue::Null => query.bind(Option::<String>::None),
        DbCellValue::Bool(b) => query.bind(b),
        DbCellValue::Int(i) => query.bind(i),
        DbCellValue::Float(f) => query.bind(f),
        DbCellValue::String(s) => query.bind(s),
    }
}

fn validate_column_keys(keys: &[&String], columns: &[DbColumnDef]) -> KeelResult<()> {
    for key in keys {
        if !columns.iter().any(|c| &c.name == *key) {
            return Err(KeelError::new(
                "DB_INVALID_COLUMN",
                format!("Column '{key}' does not exist on this table."),
            ));
        }
    }
    Ok(())
}

/// Inserts a new row using strictly parameterized queries.
pub async fn insert_row(
    pool: &ActiveDbPool,
    schema: &str,
    table: &str,
    values: &HashMap<String, DbCellValue>,
) -> KeelResult<u64> {
    if values.is_empty() {
        return Err(KeelError::new(
            "DB_EMPTY_INSERT",
            "Provide at least one column value to insert a row.",
        ));
    }

    if let ActiveDbPool::Redis(client) = pool {
        let key = match values.get("key") {
            Some(DbCellValue::String(k)) if !k.trim().is_empty() => k.clone(),
            _ => {
                return Err(KeelError::new(
                    "DB_INVALID_COLUMN",
                    "Redis insert requires a non-empty 'key' string.",
                ));
            }
        };
        let val = match values.get("value") {
            Some(DbCellValue::String(s)) => s.clone(),
            Some(DbCellValue::Int(i)) => i.to_string(),
            Some(DbCellValue::Float(f)) => f.to_string(),
            Some(DbCellValue::Bool(b)) => b.to_string(),
            _ => String::new(),
        };
        let mut conn = with_redis_timeout(
            client.get_multiplexed_async_connection(),
            "DB_CONNECT_FAILED",
            "Failed to reach Redis.",
            "DB_CONNECT_TIMEOUT",
            "Timed out connecting to Redis.",
        )
        .await?;
        let _: String = with_redis_timeout(
            redis::cmd("SET").arg(&key).arg(&val).query_async(&mut conn),
            "DB_INSERT_FAILED",
            "Failed to set Redis key.",
            "DB_QUERY_TIMEOUT",
            "Timed out setting Redis key.",
        )
        .await?;
        return Ok(1);
    }

    let columns = get_table_structure(pool, schema, table).await?;
    let mut ordered_keys: Vec<&String> = values.keys().collect();
    ordered_keys.sort();
    validate_column_keys(&ordered_keys, &columns)?;

    match pool {
        ActiveDbPool::Postgres(pg) => {
            let fq_table = format!("{}.{}", quote_ident_pg(schema)?, quote_ident_pg(table)?);
            let types = pg_column_types(pg, schema, table).await?;
            let mut quoted_cols = Vec::with_capacity(ordered_keys.len());
            let mut placeholders = Vec::with_capacity(ordered_keys.len());
            for (idx, key) in ordered_keys.iter().enumerate() {
                quoted_cols.push(quote_ident_pg(key)?);
                placeholders.push(pg_param(idx + 1, key, &types));
            }
            let sql = format!(
                "INSERT INTO {fq_table} ({}) VALUES ({})",
                quoted_cols.join(", "),
                placeholders.join(", ")
            );
            let mut q = sqlx::query(&sql);
            for key in &ordered_keys {
                if let Some(val) = values.get(*key) {
                    q = bind_pg(q, val);
                }
            }
            let res = with_sqlx_timeout(
                q.execute(pg),
                "DB_INSERT_FAILED",
                "Failed to insert row.",
                "Timed out inserting PostgreSQL row.",
            )
            .await?;
            Ok(res.rows_affected())
        }
        ActiveDbPool::Mysql(my) => {
            let fq_table = format!(
                "{}.{}",
                quote_ident_mysql(schema)?,
                quote_ident_mysql(table)?
            );
            let mut quoted_cols = Vec::with_capacity(ordered_keys.len());
            let placeholders = vec!["?"; ordered_keys.len()];
            for key in &ordered_keys {
                quoted_cols.push(quote_ident_mysql(key)?);
            }
            let sql = format!(
                "INSERT INTO {fq_table} ({}) VALUES ({})",
                quoted_cols.join(", "),
                placeholders.join(", ")
            );
            let mut q = sqlx::query(&sql);
            for key in &ordered_keys {
                if let Some(val) = values.get(*key) {
                    q = bind_mysql(q, &columns, key, val);
                }
            }
            let res = with_sqlx_timeout(
                q.execute(my),
                "DB_INSERT_FAILED",
                "Failed to insert row.",
                "Timed out inserting MySQL row.",
            )
            .await?;
            Ok(res.rows_affected())
        }
        ActiveDbPool::Sqlite(sq) => {
            let fq_table = quote_ident_sqlite(table)?;
            let mut quoted_cols = Vec::with_capacity(ordered_keys.len());
            let placeholders = vec!["?"; ordered_keys.len()];
            for key in &ordered_keys {
                quoted_cols.push(quote_ident_sqlite(key)?);
            }
            let sql = format!(
                "INSERT INTO {fq_table} ({}) VALUES ({})",
                quoted_cols.join(", "),
                placeholders.join(", ")
            );
            let mut q = sqlx::query(&sql);
            for key in &ordered_keys {
                if let Some(val) = values.get(*key) {
                    q = bind_sqlite(q, &columns, key, val);
                }
            }
            let res = with_sqlx_timeout(
                q.execute(sq),
                "DB_INSERT_FAILED",
                "Failed to insert row.",
                "Timed out inserting SQLite row.",
            )
            .await?;
            Ok(res.rows_affected())
        }
        ActiveDbPool::Libsql(client) => {
            let fq_table = quote_ident_sqlite(table)?;
            let mut quoted_cols = Vec::with_capacity(ordered_keys.len());
            let placeholders = vec!["?"; ordered_keys.len()];
            for key in &ordered_keys {
                quoted_cols.push(quote_ident_sqlite(key)?);
            }
            let sql = format!(
                "INSERT INTO {fq_table} ({}) VALUES ({})",
                quoted_cols.join(", "),
                placeholders.join(", ")
            );
            let args: Vec<DbCellValue> = ordered_keys
                .iter()
                .filter_map(|key| {
                    values
                        .get(*key)
                        .map(|val| exact_integer_cell(&columns, key, val))
                })
                .collect();
            let res = client.execute(&sql, &args).await?;
            Ok(res.affected_row_count)
        }
        ActiveDbPool::Mongodb(mongo) => {
            crate::databases::mongo_ops::insert_document(mongo, schema, table, values).await
        }
        ActiveDbPool::Redis(_) => Ok(0),
    }
}

/// Updates an existing row identified by its primary key(s) using parameterized queries.
///
/// Rejects tables without a primary key (`DB_READ_ONLY_NO_PK`).
pub async fn update_row(
    pool: &ActiveDbPool,
    schema: &str,
    table: &str,
    primary_keys: &HashMap<String, DbCellValue>,
    updates: &HashMap<String, DbCellValue>,
) -> KeelResult<u64> {
    if updates.is_empty() {
        return Ok(0);
    }

    if let ActiveDbPool::Redis(client) = pool {
        let key = match primary_keys.get("key") {
            Some(DbCellValue::String(k)) if !k.trim().is_empty() => k.clone(),
            _ => {
                return Err(KeelError::new(
                    "DB_MISSING_PRIMARY_KEY",
                    "Redis update requires primary key 'key'.",
                ));
            }
        };
        let val = match updates.get("value") {
            Some(DbCellValue::String(s)) => s.clone(),
            Some(DbCellValue::Int(i)) => i.to_string(),
            Some(DbCellValue::Float(f)) => f.to_string(),
            Some(DbCellValue::Bool(b)) => b.to_string(),
            _ => String::new(),
        };
        let mut conn = with_redis_timeout(
            client.get_multiplexed_async_connection(),
            "DB_CONNECT_FAILED",
            "Failed to reach Redis.",
            "DB_CONNECT_TIMEOUT",
            "Timed out connecting to Redis.",
        )
        .await?;
        let _: String = with_redis_timeout(
            redis::cmd("SET").arg(&key).arg(&val).query_async(&mut conn),
            "DB_UPDATE_FAILED",
            "Failed to update Redis key.",
            "DB_QUERY_TIMEOUT",
            "Timed out updating Redis key.",
        )
        .await?;
        return Ok(1);
    }

    if let ActiveDbPool::Mongodb(mongo) = pool {
        return crate::databases::mongo_ops::update_document(
            mongo,
            schema,
            table,
            primary_keys,
            updates,
        )
        .await;
    }

    let columns = get_table_structure(pool, schema, table).await?;
    let pk_cols: Vec<&DbColumnDef> = columns.iter().filter(|c| c.is_primary_key).collect();
    if pk_cols.is_empty() {
        return Err(KeelError::new(
            "DB_READ_ONLY_NO_PK",
            "Table has no primary key; inline row updates are disabled.",
        ));
    }

    for pk in &pk_cols {
        if !primary_keys.contains_key(&pk.name) {
            return Err(KeelError::new(
                "DB_MISSING_PRIMARY_KEY",
                format!("Missing primary key value for column '{}'.", pk.name),
            ));
        }
    }

    let mut update_keys: Vec<&String> = updates.keys().collect();
    update_keys.sort();
    validate_column_keys(&update_keys, &columns)?;

    match pool {
        ActiveDbPool::Postgres(pg) => {
            let fq_table = format!("{}.{}", quote_ident_pg(schema)?, quote_ident_pg(table)?);
            let types = pg_column_types(pg, schema, table).await?;
            let mut set_parts = Vec::with_capacity(update_keys.len());
            let mut param_idx = 1usize;
            for key in &update_keys {
                set_parts.push(format!(
                    "{} = {}",
                    quote_ident_pg(key)?,
                    pg_param(param_idx, key, &types)
                ));
                param_idx += 1;
            }
            let mut where_parts = Vec::with_capacity(pk_cols.len());
            for pk in &pk_cols {
                where_parts.push(format!(
                    "{} = {}",
                    quote_ident_pg(&pk.name)?,
                    pg_param(param_idx, &pk.name, &types)
                ));
                param_idx += 1;
            }
            let sql = format!(
                "UPDATE {fq_table} SET {} WHERE {}",
                set_parts.join(", "),
                where_parts.join(" AND ")
            );
            let mut q = sqlx::query(&sql);
            for key in &update_keys {
                if let Some(val) = updates.get(*key) {
                    q = bind_pg(q, val);
                }
            }
            for pk in &pk_cols {
                if let Some(val) = primary_keys.get(&pk.name) {
                    q = bind_pg(q, val);
                }
            }
            let res = with_sqlx_timeout(
                q.execute(pg),
                "DB_UPDATE_FAILED",
                "Failed to update row.",
                "Timed out updating PostgreSQL row.",
            )
            .await?;
            Ok(res.rows_affected())
        }
        ActiveDbPool::Mysql(my) => {
            let fq_table = format!(
                "{}.{}",
                quote_ident_mysql(schema)?,
                quote_ident_mysql(table)?
            );
            let mut set_parts = Vec::with_capacity(update_keys.len());
            for key in &update_keys {
                set_parts.push(format!("{} = ?", quote_ident_mysql(key)?));
            }
            let mut where_parts = Vec::with_capacity(pk_cols.len());
            for pk in &pk_cols {
                where_parts.push(format!("{} = ?", quote_ident_mysql(&pk.name)?));
            }
            let sql = format!(
                "UPDATE {fq_table} SET {} WHERE {}",
                set_parts.join(", "),
                where_parts.join(" AND ")
            );
            let mut q = sqlx::query(&sql);
            for key in &update_keys {
                if let Some(val) = updates.get(*key) {
                    q = bind_mysql(q, &columns, key, val);
                }
            }
            for pk in &pk_cols {
                if let Some(val) = primary_keys.get(&pk.name) {
                    q = bind_mysql(q, &columns, &pk.name, val);
                }
            }
            let res = with_sqlx_timeout(
                q.execute(my),
                "DB_UPDATE_FAILED",
                "Failed to update row.",
                "Timed out updating MySQL row.",
            )
            .await?;
            Ok(res.rows_affected())
        }
        ActiveDbPool::Sqlite(sq) => {
            let fq_table = quote_ident_sqlite(table)?;
            let mut set_parts = Vec::with_capacity(update_keys.len());
            for key in &update_keys {
                set_parts.push(format!("{} = ?", quote_ident_sqlite(key)?));
            }
            let mut where_parts = Vec::with_capacity(pk_cols.len());
            for pk in &pk_cols {
                where_parts.push(format!("{} = ?", quote_ident_sqlite(&pk.name)?));
            }
            let sql = format!(
                "UPDATE {fq_table} SET {} WHERE {}",
                set_parts.join(", "),
                where_parts.join(" AND ")
            );
            let mut q = sqlx::query(&sql);
            for key in &update_keys {
                if let Some(val) = updates.get(*key) {
                    q = bind_sqlite(q, &columns, key, val);
                }
            }
            for pk in &pk_cols {
                if let Some(val) = primary_keys.get(&pk.name) {
                    q = bind_sqlite(q, &columns, &pk.name, val);
                }
            }
            let res = with_sqlx_timeout(
                q.execute(sq),
                "DB_UPDATE_FAILED",
                "Failed to update row.",
                "Timed out updating SQLite row.",
            )
            .await?;
            Ok(res.rows_affected())
        }
        ActiveDbPool::Libsql(client) => {
            let fq_table = quote_ident_sqlite(table)?;
            let mut set_parts = Vec::with_capacity(update_keys.len());
            let mut args = Vec::with_capacity(update_keys.len() + pk_cols.len());
            for key in &update_keys {
                if let Some(val) = updates.get(*key) {
                    set_parts.push(format!("{} = ?", quote_ident_sqlite(key)?));
                    args.push(exact_integer_cell(&columns, key, val));
                }
            }
            let mut where_parts = Vec::with_capacity(pk_cols.len());
            for pk in &pk_cols {
                if let Some(val) = primary_keys.get(&pk.name) {
                    where_parts.push(format!("{} = ?", quote_ident_sqlite(&pk.name)?));
                    args.push(exact_integer_cell(&columns, &pk.name, val));
                }
            }
            let sql = format!(
                "UPDATE {fq_table} SET {} WHERE {}",
                set_parts.join(", "),
                where_parts.join(" AND ")
            );
            let res = client.execute(&sql, &args).await?;
            Ok(res.affected_row_count)
        }
        ActiveDbPool::Redis(_) | ActiveDbPool::Mongodb(_) => Ok(0),
    }
}

fn redis_pk_key(primary_keys: &HashMap<String, DbCellValue>, op_label: &str) -> KeelResult<String> {
    match primary_keys.get("key") {
        Some(DbCellValue::String(k)) if !k.trim().is_empty() => Ok(k.clone()),
        _ => Err(KeelError::new(
            "DB_MISSING_PRIMARY_KEY",
            format!("Redis {op_label} requires primary key 'key'."),
        )),
    }
}

fn collect_pk_columns<'a>(
    columns: &'a [DbColumnDef],
    no_pk_code: &str,
    no_pk_message: &str,
) -> KeelResult<Vec<&'a DbColumnDef>> {
    let pk_cols: Vec<&DbColumnDef> = columns.iter().filter(|c| c.is_primary_key).collect();
    if pk_cols.is_empty() {
        return Err(KeelError::new(no_pk_code, no_pk_message));
    }
    Ok(pk_cols)
}

fn validate_row_pks(
    primary_keys: &HashMap<String, DbCellValue>,
    pk_cols: &[&DbColumnDef],
) -> KeelResult<()> {
    for pk in pk_cols {
        if !primary_keys.contains_key(&pk.name) {
            return Err(KeelError::new(
                "DB_MISSING_PRIMARY_KEY",
                format!("Missing primary key value for column '{}'.", pk.name),
            ));
        }
    }
    Ok(())
}

fn build_delete_sql_pg(
    schema: &str,
    table: &str,
    pk_cols: &[&DbColumnDef],
    types: &HashMap<String, String>,
) -> KeelResult<String> {
    let fq_table = format!("{}.{}", quote_ident_pg(schema)?, quote_ident_pg(table)?);
    let mut where_parts = Vec::with_capacity(pk_cols.len());
    for (idx, pk) in pk_cols.iter().enumerate() {
        where_parts.push(format!(
            "{} = {}",
            quote_ident_pg(&pk.name)?,
            pg_param(idx + 1, &pk.name, types)
        ));
    }
    Ok(format!(
        "DELETE FROM {fq_table} WHERE {}",
        where_parts.join(" AND ")
    ))
}

fn build_delete_sql_mysql(
    schema: &str,
    table: &str,
    pk_cols: &[&DbColumnDef],
) -> KeelResult<String> {
    let fq_table = format!(
        "{}.{}",
        quote_ident_mysql(schema)?,
        quote_ident_mysql(table)?
    );
    let mut where_parts = Vec::with_capacity(pk_cols.len());
    for pk in pk_cols {
        where_parts.push(format!("{} = ?", quote_ident_mysql(&pk.name)?));
    }
    Ok(format!(
        "DELETE FROM {fq_table} WHERE {}",
        where_parts.join(" AND ")
    ))
}

fn build_delete_sql_sqlite(table: &str, pk_cols: &[&DbColumnDef]) -> KeelResult<String> {
    let fq_table = quote_ident_sqlite(table)?;
    let mut where_parts = Vec::with_capacity(pk_cols.len());
    for pk in pk_cols {
        where_parts.push(format!("{} = ?", quote_ident_sqlite(&pk.name)?));
    }
    Ok(format!(
        "DELETE FROM {fq_table} WHERE {}",
        where_parts.join(" AND ")
    ))
}

/// Deletes an existing row identified by its primary key(s) using parameterized queries.
///
/// Rejects tables without a primary key (`DB_READ_ONLY_NO_PK`).
pub async fn delete_row(
    pool: &ActiveDbPool,
    schema: &str,
    table: &str,
    primary_keys: &HashMap<String, DbCellValue>,
) -> KeelResult<u64> {
    if let ActiveDbPool::Redis(client) = pool {
        let key = redis_pk_key(primary_keys, "delete")?;
        let mut conn = with_redis_timeout(
            client.get_multiplexed_async_connection(),
            "DB_CONNECT_FAILED",
            "Failed to reach Redis.",
            "DB_CONNECT_TIMEOUT",
            "Timed out connecting to Redis.",
        )
        .await?;
        let deleted: u64 = with_redis_timeout(
            redis::cmd("DEL").arg(&key).query_async(&mut conn),
            "DB_DELETE_FAILED",
            "Failed to delete Redis key.",
            "DB_QUERY_TIMEOUT",
            "Timed out deleting Redis key.",
        )
        .await?;
        return Ok(deleted);
    }

    if let ActiveDbPool::Mongodb(mongo) = pool {
        return crate::databases::mongo_ops::delete_document(mongo, schema, table, primary_keys)
            .await;
    }

    let columns = get_table_structure(pool, schema, table).await?;
    let pk_cols = collect_pk_columns(
        &columns,
        "DB_READ_ONLY_NO_PK",
        "Table has no primary key; row deletion is disabled.",
    )?;
    validate_row_pks(primary_keys, &pk_cols)?;

    match pool {
        ActiveDbPool::Postgres(pg) => {
            let types = pg_column_types(pg, schema, table).await?;
            let sql = build_delete_sql_pg(schema, table, &pk_cols, &types)?;
            let mut q = sqlx::query(&sql);
            for pk in &pk_cols {
                if let Some(val) = primary_keys.get(&pk.name) {
                    q = bind_pg(q, val);
                }
            }
            let res = with_sqlx_timeout(
                q.execute(pg),
                "DB_DELETE_FAILED",
                "Failed to delete row.",
                "Timed out deleting PostgreSQL row.",
            )
            .await?;
            Ok(res.rows_affected())
        }
        ActiveDbPool::Mysql(my) => {
            let sql = build_delete_sql_mysql(schema, table, &pk_cols)?;
            let mut q = sqlx::query(&sql);
            for pk in &pk_cols {
                if let Some(val) = primary_keys.get(&pk.name) {
                    q = bind_mysql(q, &columns, &pk.name, val);
                }
            }
            let res = with_sqlx_timeout(
                q.execute(my),
                "DB_DELETE_FAILED",
                "Failed to delete row.",
                "Timed out deleting MySQL row.",
            )
            .await?;
            Ok(res.rows_affected())
        }
        ActiveDbPool::Sqlite(sq) => {
            let sql = build_delete_sql_sqlite(table, &pk_cols)?;
            let mut q = sqlx::query(&sql);
            for pk in &pk_cols {
                if let Some(val) = primary_keys.get(&pk.name) {
                    q = bind_sqlite(q, &columns, &pk.name, val);
                }
            }
            let res = with_sqlx_timeout(
                q.execute(sq),
                "DB_DELETE_FAILED",
                "Failed to delete row.",
                "Timed out deleting SQLite row.",
            )
            .await?;
            Ok(res.rows_affected())
        }
        ActiveDbPool::Libsql(client) => {
            let sql = build_delete_sql_sqlite(table, &pk_cols)?;
            let mut args = Vec::with_capacity(pk_cols.len());
            for pk in &pk_cols {
                if let Some(val) = primary_keys.get(&pk.name) {
                    args.push(exact_integer_cell(&columns, &pk.name, val));
                }
            }
            let res = client.execute(&sql, &args).await?;
            Ok(res.affected_row_count)
        }
        ActiveDbPool::Redis(_) | ActiveDbPool::Mongodb(_) => Ok(0),
    }
}

/// Atomically deletes up to [`MAX_BULK_DELETE_ROWS`] rows in a single transaction.
///
/// Any failure rolls back the entire batch. Rejects tables without a primary key
/// (`DB_NO_PRIMARY_KEY`) and batches over [`MAX_BULK_DELETE_ROWS`] (`DB_BULK_LIMIT_EXCEEDED`).
pub async fn delete_rows_bulk(
    pool: &ActiveDbPool,
    schema: &str,
    table: &str,
    rows_pks: &[HashMap<String, DbCellValue>],
) -> KeelResult<u64> {
    if rows_pks.len() > MAX_BULK_DELETE_ROWS {
        return Err(KeelError::new(
            "DB_BULK_LIMIT_EXCEEDED",
            format!(
                "Cannot delete more than {MAX_BULK_DELETE_ROWS} rows in a single bulk operation."
            ),
        ));
    }
    if rows_pks.is_empty() {
        return Ok(0);
    }

    if let ActiveDbPool::Redis(client) = pool {
        let mut keys = Vec::with_capacity(rows_pks.len());
        for row_pks in rows_pks {
            keys.push(redis_pk_key(row_pks, "bulk delete")?);
        }
        let mut conn = with_redis_timeout(
            client.get_multiplexed_async_connection(),
            "DB_CONNECT_FAILED",
            "Failed to reach Redis.",
            "DB_CONNECT_TIMEOUT",
            "Timed out connecting to Redis.",
        )
        .await?;
        let deleted: u64 = with_redis_timeout(
            redis::cmd("DEL").arg(&keys).query_async(&mut conn),
            "DB_DELETE_FAILED",
            "Failed to delete Redis keys.",
            "DB_QUERY_TIMEOUT",
            "Timed out deleting Redis keys.",
        )
        .await?;
        return Ok(deleted);
    }

    if let ActiveDbPool::Mongodb(mongo) = pool {
        return crate::databases::mongo_ops::delete_documents_bulk(mongo, schema, table, rows_pks)
            .await;
    }

    let columns = get_table_structure(pool, schema, table).await?;
    let pk_cols = collect_pk_columns(
        &columns,
        "DB_NO_PRIMARY_KEY",
        "Table has no primary key; bulk row deletion is disabled.",
    )?;
    for row_pks in rows_pks {
        validate_row_pks(row_pks, &pk_cols)?;
    }

    match pool {
        ActiveDbPool::Postgres(pg) => {
            let types = pg_column_types(pg, schema, table).await?;
            let sql = build_delete_sql_pg(schema, table, &pk_cols, &types)?;
            tokio::time::timeout(DB_QUERY_TIMEOUT, async {
                let mut tx = pg.begin().await.map_err(|err| {
                    KeelError::with_detail(
                        "DB_DELETE_FAILED",
                        "Failed to start bulk delete transaction.",
                        err.to_string(),
                    )
                })?;
                let mut total_deleted: u64 = 0;
                for row_pks in rows_pks {
                    let mut q = sqlx::query(&sql);
                    for pk in &pk_cols {
                        if let Some(val) = row_pks.get(&pk.name) {
                            q = bind_pg(q, val);
                        }
                    }
                    let res = q.execute(&mut *tx).await.map_err(|err| {
                        KeelError::with_detail(
                            "DB_DELETE_FAILED",
                            "Bulk delete failed; all changes were rolled back.",
                            err.to_string(),
                        )
                    })?;
                    total_deleted = total_deleted.saturating_add(res.rows_affected());
                }
                tx.commit().await.map_err(|err| {
                    KeelError::with_detail(
                        "DB_DELETE_FAILED",
                        "Failed to commit bulk delete transaction.",
                        err.to_string(),
                    )
                })?;
                Ok(total_deleted)
            })
            .await
            .map_err(|_| {
                KeelError::new(
                    "DB_QUERY_TIMEOUT",
                    "Bulk delete timed out; transaction was rolled back.",
                )
            })?
        }
        ActiveDbPool::Mysql(my) => {
            let sql = build_delete_sql_mysql(schema, table, &pk_cols)?;
            tokio::time::timeout(DB_QUERY_TIMEOUT, async {
                let mut tx = my.begin().await.map_err(|err| {
                    KeelError::with_detail(
                        "DB_DELETE_FAILED",
                        "Failed to start bulk delete transaction.",
                        err.to_string(),
                    )
                })?;
                let mut total_deleted: u64 = 0;
                for row_pks in rows_pks {
                    let mut q = sqlx::query(&sql);
                    for pk in &pk_cols {
                        if let Some(val) = row_pks.get(&pk.name) {
                            q = bind_mysql(q, &columns, &pk.name, val);
                        }
                    }
                    let res = q.execute(&mut *tx).await.map_err(|err| {
                        KeelError::with_detail(
                            "DB_DELETE_FAILED",
                            "Bulk delete failed; all changes were rolled back.",
                            err.to_string(),
                        )
                    })?;
                    total_deleted = total_deleted.saturating_add(res.rows_affected());
                }
                tx.commit().await.map_err(|err| {
                    KeelError::with_detail(
                        "DB_DELETE_FAILED",
                        "Failed to commit bulk delete transaction.",
                        err.to_string(),
                    )
                })?;
                Ok(total_deleted)
            })
            .await
            .map_err(|_| {
                KeelError::new(
                    "DB_QUERY_TIMEOUT",
                    "Bulk delete timed out; transaction was rolled back.",
                )
            })?
        }
        ActiveDbPool::Sqlite(sq) => {
            let sql = build_delete_sql_sqlite(table, &pk_cols)?;
            tokio::time::timeout(DB_QUERY_TIMEOUT, async {
                let mut tx = sq.begin().await.map_err(|err| {
                    KeelError::with_detail(
                        "DB_DELETE_FAILED",
                        "Failed to start bulk delete transaction.",
                        err.to_string(),
                    )
                })?;
                let mut total_deleted: u64 = 0;
                for row_pks in rows_pks {
                    let mut q = sqlx::query(&sql);
                    for pk in &pk_cols {
                        if let Some(val) = row_pks.get(&pk.name) {
                            q = bind_sqlite(q, &columns, &pk.name, val);
                        }
                    }
                    let res = q.execute(&mut *tx).await.map_err(|err| {
                        KeelError::with_detail(
                            "DB_DELETE_FAILED",
                            "Bulk delete failed; all changes were rolled back.",
                            err.to_string(),
                        )
                    })?;
                    total_deleted = total_deleted.saturating_add(res.rows_affected());
                }
                tx.commit().await.map_err(|err| {
                    KeelError::with_detail(
                        "DB_DELETE_FAILED",
                        "Failed to commit bulk delete transaction.",
                        err.to_string(),
                    )
                })?;
                Ok(total_deleted)
            })
            .await
            .map_err(|_| {
                KeelError::new(
                    "DB_QUERY_TIMEOUT",
                    "Bulk delete timed out; transaction was rolled back.",
                )
            })?
        }
        ActiveDbPool::Libsql(client) => {
            let sql = build_delete_sql_sqlite(table, &pk_cols)?;
            let mut stmts = Vec::with_capacity(rows_pks.len());
            for row_pks in rows_pks {
                let mut args = Vec::with_capacity(pk_cols.len());
                for pk in &pk_cols {
                    if let Some(val) = row_pks.get(&pk.name) {
                        args.push(exact_integer_cell(&columns, &pk.name, val));
                    }
                }
                stmts.push((sql.clone(), args));
            }
            let results = client.execute_batch(&stmts, true).await?;
            let total_deleted = results
                .into_iter()
                .fold(0u64, |acc, res| acc.saturating_add(res.affected_row_count));
            Ok(total_deleted)
        }
        ActiveDbPool::Redis(_) | ActiveDbPool::Mongodb(_) => Ok(0),
    }
}
