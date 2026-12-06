use super::ddl::{build_redis_ddl, build_table_ddl, map_pg_fk_action};
use super::metadata::{
    get_table_structure_libsql, get_table_structure_mysql, get_table_structure_pg,
    get_table_structure_sqlite, quote_ident_sqlite, redis_columns,
};
use super::ActiveDbPool;
use crate::contracts::{
    ConstraintKind, DbCellValue, DbColumnDef, DbConstraintInfo, DbEngine, DbForeignKeyInfo,
    DbIndexInfo, DbTableStructure, KeelError, KeelResult,
};
use crate::databases::libsql_http::LibsqlClient;
use sqlx::{MySqlPool, PgPool, Row, SqlitePool};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::time::Duration;

pub(crate) const MAX_INSPECTOR_ITEMS: usize = 250;
const INSPECTOR_QUERY_TIMEOUT: Duration = Duration::from_secs(10);

async fn run_catalog_query<T>(
    fut: impl Future<Output = Result<T, sqlx::Error>>,
    context: &str,
) -> KeelResult<T> {
    match tokio::time::timeout(INSPECTOR_QUERY_TIMEOUT, fut).await {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(err)) => Err(KeelError::with_detail(
            "DB_QUERY_ERROR",
            format!("Failed to inspect {context}."),
            err.to_string(),
        )),
        Err(_) => Err(KeelError::new(
            "DB_QUERY_TIMEOUT",
            format!("Timed out inspecting {context}."),
        )),
    }
}

/// Inspects full table structure (columns, indexes, foreign keys, constraints, and DDL).
pub async fn inspect_table_structure(
    pool: &ActiveDbPool,
    schema: &str,
    table: &str,
) -> KeelResult<DbTableStructure> {
    match pool {
        ActiveDbPool::Postgres(pg) => inspect_pg_table(pg, schema, table).await,
        ActiveDbPool::Mysql(my) => inspect_mysql_table(my, schema, table).await,
        ActiveDbPool::Sqlite(sq) => inspect_sqlite_table(sq, schema, table).await,
        ActiveDbPool::Libsql(client) => inspect_libsql_table(client, schema, table).await,
        ActiveDbPool::Mongodb(mongo) => {
            crate::databases::mongo_ops::inspect_collection(mongo, schema, table).await
        }
        ActiveDbPool::Redis(_) => Ok(DbTableStructure {
            schema: if schema.trim().is_empty() {
                "redis".to_string()
            } else {
                schema.to_string()
            },
            table: if table.trim().is_empty() {
                "keys".to_string()
            } else {
                table.to_string()
            },
            engine: DbEngine::Redis,
            columns: redis_columns(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            constraints: Vec::new(),
            ddl: build_redis_ddl("redis", "keys"),
            truncated: false,
        }),
    }
}

// ============================================================================
// PostgreSQL Catalog Inspection (pg_catalog + information_schema)
// ============================================================================

#[derive(Debug, Clone)]
pub(crate) struct RawPgIndexRow {
    pub index_name: String,
    pub is_unique: bool,
    pub is_primary: bool,
    pub method: String,
    pub predicate: Option<String>,
    pub definition: Option<String>,
    pub columns_json: String,
}

#[derive(Debug, Clone)]
pub(crate) struct RawPgFkRow {
    pub fk_name: String,
    pub ref_schema: String,
    pub ref_table: String,
    pub del_action: String,
    pub upd_action: String,
    pub local_cols_json: String,
    pub ref_cols_json: String,
}

#[derive(Debug, Clone)]
pub(crate) struct RawPgConstraintRow {
    pub name: String,
    pub contype: String,
    pub definition: Option<String>,
    pub cols_json: String,
}

pub(crate) fn parse_pg_index_rows(rows: Vec<RawPgIndexRow>) -> (Vec<DbIndexInfo>, bool) {
    let truncated = rows.len() > MAX_INSPECTOR_ITEMS;
    let indexes = rows
        .into_iter()
        .take(MAX_INSPECTOR_ITEMS)
        .map(|row| {
            let columns = serde_json::from_str::<Vec<String>>(&row.columns_json)
                .unwrap_or_default()
                .into_iter()
                .filter(|c| !c.trim().is_empty())
                .collect();
            DbIndexInfo {
                name: row.index_name,
                columns,
                is_unique: row.is_unique,
                is_primary: row.is_primary,
                method: row.method,
                predicate: row.predicate.filter(|p| !p.trim().is_empty()),
                definition: row.definition.filter(|d| !d.trim().is_empty()),
            }
        })
        .collect();
    (indexes, truncated)
}

pub(crate) fn parse_pg_fk_rows(rows: Vec<RawPgFkRow>) -> (Vec<DbForeignKeyInfo>, bool) {
    let truncated = rows.len() > MAX_INSPECTOR_ITEMS;
    let fks = rows
        .into_iter()
        .take(MAX_INSPECTOR_ITEMS)
        .map(|row| DbForeignKeyInfo {
            name: row.fk_name,
            columns: serde_json::from_str::<Vec<String>>(&row.local_cols_json).unwrap_or_default(),
            referenced_schema: row.ref_schema,
            referenced_table: row.ref_table,
            referenced_columns: serde_json::from_str::<Vec<String>>(&row.ref_cols_json)
                .unwrap_or_default(),
            on_delete: map_pg_fk_action(&row.del_action).to_string(),
            on_update: map_pg_fk_action(&row.upd_action).to_string(),
        })
        .collect();
    (fks, truncated)
}

pub(crate) fn parse_pg_constraint_rows(
    rows: Vec<RawPgConstraintRow>,
) -> (Vec<DbConstraintInfo>, bool) {
    let truncated = rows.len() > MAX_INSPECTOR_ITEMS;
    let constraints = rows
        .into_iter()
        .take(MAX_INSPECTOR_ITEMS)
        .map(|row| DbConstraintInfo {
            name: row.name,
            kind: ConstraintKind::from_catalog(&row.contype),
            columns: serde_json::from_str::<Vec<String>>(&row.cols_json).unwrap_or_default(),
            expression: row.definition.filter(|d| !d.trim().is_empty()),
        })
        .collect();
    (constraints, truncated)
}

async fn inspect_pg_table(
    pool: &PgPool,
    schema: &str,
    table: &str,
) -> KeelResult<DbTableStructure> {
    let target_schema = if schema.trim().is_empty() {
        "public"
    } else {
        schema.trim()
    };
    let columns = tokio::time::timeout(
        INSPECTOR_QUERY_TIMEOUT,
        get_table_structure_pg(pool, target_schema, table),
    )
    .await
    .map_err(|_| {
        KeelError::new(
            "DB_QUERY_TIMEOUT",
            "Timed out inspecting PostgreSQL columns.",
        )
    })??;

    let limit_param = i64::try_from(MAX_INSPECTOR_ITEMS + 1).unwrap_or(251);

    let idx_sql = r"
        SELECT
            i.relname::text AS index_name,
            ix.indisunique AS is_unique,
            ix.indisprimary AS is_primary,
            COALESCE(am.amname, 'btree')::text AS method,
            pg_get_expr(ix.indpred, ix.indrelid)::text AS predicate,
            pg_get_indexdef(ix.indexrelid)::text AS definition,
            COALESCE(
                (
                    SELECT json_agg(pg_get_indexdef(ix.indexrelid, s.pos, true) ORDER BY s.pos)::text
                    FROM generate_series(1, COALESCE(array_length(ix.indkey::int2[], 1), 0)) AS s(pos)
                ),
                '[]'
            ) AS columns_json
        FROM pg_catalog.pg_namespace n
        JOIN pg_catalog.pg_class t ON t.relnamespace = n.oid
        JOIN pg_catalog.pg_index ix ON ix.indrelid = t.oid
        JOIN pg_catalog.pg_class i ON i.oid = ix.indexrelid
        LEFT JOIN pg_catalog.pg_am am ON am.oid = i.relam
        WHERE n.nspname = $1
          AND t.relname = $2
        ORDER BY ix.indisprimary DESC, i.relname ASC
        LIMIT $3
    ";

    let idx_rows = run_catalog_query(
        sqlx::query(idx_sql)
            .bind(target_schema)
            .bind(table)
            .bind(limit_param)
            .fetch_all(pool),
        "PostgreSQL indexes",
    )
    .await?;

    let raw_idx: Vec<RawPgIndexRow> = idx_rows
        .into_iter()
        .map(|row| RawPgIndexRow {
            index_name: row.try_get("index_name").unwrap_or_default(),
            is_unique: row.try_get("is_unique").unwrap_or(false),
            is_primary: row.try_get("is_primary").unwrap_or(false),
            method: row
                .try_get("method")
                .unwrap_or_else(|_| "btree".to_string()),
            predicate: row.try_get("predicate").ok().flatten(),
            definition: row.try_get("definition").ok().flatten(),
            columns_json: row
                .try_get("columns_json")
                .unwrap_or_else(|_| "[]".to_string()),
        })
        .collect();
    let (indexes, idx_trunc) = parse_pg_index_rows(raw_idx);

    let fk_sql = r"
        SELECT
            c.conname::text AS fk_name,
            rn.nspname::text AS ref_schema,
            rt.relname::text AS ref_table,
            c.confdeltype::text AS del_action,
            c.confupdtype::text AS upd_action,
            COALESCE(
                (
                    SELECT json_agg(la.attname::text ORDER BY u.ord)::text
                    FROM unnest(c.conkey) WITH ORDINALITY AS u(attnum, ord)
                    JOIN pg_catalog.pg_attribute la
                      ON la.attrelid = c.conrelid AND la.attnum = u.attnum
                ),
                '[]'
            ) AS local_cols_json,
            COALESCE(
                (
                    SELECT json_agg(ra.attname::text ORDER BY u.ord)::text
                    FROM unnest(c.confkey) WITH ORDINALITY AS u(attnum, ord)
                    JOIN pg_catalog.pg_attribute ra
                      ON ra.attrelid = c.confrelid AND ra.attnum = u.attnum
                ),
                '[]'
            ) AS ref_cols_json
        FROM pg_catalog.pg_constraint c
        JOIN pg_catalog.pg_class t ON t.oid = c.conrelid
        JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace
        JOIN pg_catalog.pg_class rt ON rt.oid = c.confrelid
        JOIN pg_catalog.pg_namespace rn ON rn.oid = rt.relnamespace
        WHERE n.nspname = $1
          AND t.relname = $2
          AND c.contype = 'f'
        ORDER BY c.conname ASC
        LIMIT $3
    ";

    let fk_rows = run_catalog_query(
        sqlx::query(fk_sql)
            .bind(target_schema)
            .bind(table)
            .bind(limit_param)
            .fetch_all(pool),
        "PostgreSQL foreign keys",
    )
    .await?;

    let raw_fks: Vec<RawPgFkRow> = fk_rows
        .into_iter()
        .map(|row| RawPgFkRow {
            fk_name: row.try_get("fk_name").unwrap_or_default(),
            ref_schema: row.try_get("ref_schema").unwrap_or_default(),
            ref_table: row.try_get("ref_table").unwrap_or_default(),
            del_action: row
                .try_get("del_action")
                .unwrap_or_else(|_| "a".to_string()),
            upd_action: row
                .try_get("upd_action")
                .unwrap_or_else(|_| "a".to_string()),
            local_cols_json: row
                .try_get("local_cols_json")
                .unwrap_or_else(|_| "[]".to_string()),
            ref_cols_json: row
                .try_get("ref_cols_json")
                .unwrap_or_else(|_| "[]".to_string()),
        })
        .collect();
    let (foreign_keys, fk_trunc) = parse_pg_fk_rows(raw_fks);

    let con_sql = r"
        SELECT
            c.conname::text AS constraint_name,
            c.contype::text AS contype,
            pg_get_constraintdef(c.oid, true)::text AS definition,
            COALESCE(
                (
                    SELECT json_agg(a.attname::text ORDER BY u.ord)::text
                    FROM unnest(c.conkey) WITH ORDINALITY AS u(attnum, ord)
                    JOIN pg_catalog.pg_attribute a
                      ON a.attrelid = c.conrelid AND a.attnum = u.attnum
                ),
                '[]'
            ) AS cols_json
        FROM pg_catalog.pg_constraint c
        JOIN pg_catalog.pg_class t ON t.oid = c.conrelid
        JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace
        WHERE n.nspname = $1
          AND t.relname = $2
        ORDER BY
            CASE c.contype WHEN 'p' THEN 0 WHEN 'u' THEN 1 WHEN 'f' THEN 2 WHEN 'c' THEN 3 ELSE 4 END,
            c.conname ASC
        LIMIT $3
    ";

    let con_rows = run_catalog_query(
        sqlx::query(con_sql)
            .bind(target_schema)
            .bind(table)
            .bind(limit_param)
            .fetch_all(pool),
        "PostgreSQL constraints",
    )
    .await?;

    let raw_cons: Vec<RawPgConstraintRow> = con_rows
        .into_iter()
        .map(|row| RawPgConstraintRow {
            name: row.try_get("constraint_name").unwrap_or_default(),
            contype: row.try_get("contype").unwrap_or_default(),
            definition: row.try_get("definition").ok().flatten(),
            cols_json: row
                .try_get("cols_json")
                .unwrap_or_else(|_| "[]".to_string()),
        })
        .collect();
    let (constraints, con_trunc) = parse_pg_constraint_rows(raw_cons);

    let ddl = build_table_ddl(
        DbEngine::Postgres,
        target_schema,
        table,
        &columns,
        &indexes,
        &foreign_keys,
        &constraints,
    )?;

    Ok(DbTableStructure {
        schema: target_schema.to_string(),
        table: table.to_string(),
        engine: DbEngine::Postgres,
        columns,
        indexes,
        foreign_keys,
        constraints,
        ddl,
        truncated: idx_trunc || fk_trunc || con_trunc,
    })
}

// ============================================================================
// MySQL / MariaDB Catalog Inspection (information_schema)
// ============================================================================

#[derive(Debug, Clone)]
pub(crate) struct RawMysqlStatRow {
    pub index_name: String,
    pub non_unique: i64,
    pub index_type: String,
    pub column_name: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawMysqlFkRow {
    pub fk_name: String,
    pub column_name: String,
    pub ref_schema: String,
    pub ref_table: String,
    pub ref_column: String,
    pub delete_rule: String,
    pub update_rule: String,
}

#[derive(Debug, Clone)]
pub(crate) struct RawMysqlConstraintRow {
    pub name: String,
    pub constraint_type: String,
    pub column_name: Option<String>,
}

pub(crate) fn aggregate_mysql_indexes(rows: Vec<RawMysqlStatRow>) -> (Vec<DbIndexInfo>, bool) {
    let mut ordered_names: Vec<String> = Vec::new();
    let mut grouped: HashMap<String, DbIndexInfo> = HashMap::new();
    let mut truncated = false;

    for row in rows {
        if !grouped.contains_key(&row.index_name) {
            if ordered_names.len() >= MAX_INSPECTOR_ITEMS {
                truncated = true;
                continue;
            }
            ordered_names.push(row.index_name.clone());
            grouped.insert(
                row.index_name.clone(),
                DbIndexInfo {
                    name: row.index_name.clone(),
                    columns: Vec::new(),
                    is_unique: row.non_unique == 0,
                    is_primary: row.index_name == "PRIMARY",
                    method: row.index_type.to_ascii_lowercase(),
                    predicate: None,
                    definition: None,
                },
            );
        }
        if let Some(entry) = grouped.get_mut(&row.index_name) {
            let col_label = row
                .column_name
                .filter(|c| !c.trim().is_empty())
                .unwrap_or_else(|| "<expression>".to_string());
            entry.columns.push(col_label);
        }
    }

    let indexes = ordered_names
        .into_iter()
        .filter_map(|name| grouped.remove(&name))
        .collect();
    (indexes, truncated)
}

pub(crate) fn aggregate_mysql_fks(rows: Vec<RawMysqlFkRow>) -> (Vec<DbForeignKeyInfo>, bool) {
    let mut ordered_names: Vec<String> = Vec::new();
    let mut grouped: HashMap<String, DbForeignKeyInfo> = HashMap::new();
    let mut truncated = false;

    for row in rows {
        if !grouped.contains_key(&row.fk_name) {
            if ordered_names.len() >= MAX_INSPECTOR_ITEMS {
                truncated = true;
                continue;
            }
            ordered_names.push(row.fk_name.clone());
            grouped.insert(
                row.fk_name.clone(),
                DbForeignKeyInfo {
                    name: row.fk_name.clone(),
                    columns: Vec::new(),
                    referenced_schema: row.ref_schema,
                    referenced_table: row.ref_table,
                    referenced_columns: Vec::new(),
                    on_delete: row.delete_rule,
                    on_update: row.update_rule,
                },
            );
        }
        if let Some(entry) = grouped.get_mut(&row.fk_name) {
            entry.columns.push(row.column_name);
            entry.referenced_columns.push(row.ref_column);
        }
    }

    let fks = ordered_names
        .into_iter()
        .filter_map(|name| grouped.remove(&name))
        .collect();
    (fks, truncated)
}

pub(crate) fn aggregate_mysql_constraints(
    rows: Vec<RawMysqlConstraintRow>,
    check_exprs: &HashMap<String, String>,
) -> (Vec<DbConstraintInfo>, bool) {
    let mut ordered_names: Vec<String> = Vec::new();
    let mut grouped: HashMap<String, DbConstraintInfo> = HashMap::new();
    let mut truncated = false;

    for row in rows {
        if !grouped.contains_key(&row.name) {
            if ordered_names.len() >= MAX_INSPECTOR_ITEMS {
                truncated = true;
                continue;
            }
            ordered_names.push(row.name.clone());
            let kind = ConstraintKind::from_catalog(&row.constraint_type);
            let expression = check_exprs.get(&row.name).cloned();
            grouped.insert(
                row.name.clone(),
                DbConstraintInfo {
                    name: row.name.clone(),
                    kind,
                    columns: Vec::new(),
                    expression,
                },
            );
        }
        if let (Some(entry), Some(col)) = (grouped.get_mut(&row.name), row.column_name) {
            if !col.trim().is_empty() && !entry.columns.contains(&col) {
                entry.columns.push(col);
            }
        }
    }

    let constraints = ordered_names
        .into_iter()
        .filter_map(|name| grouped.remove(&name))
        .collect();
    (constraints, truncated)
}

async fn inspect_mysql_table(
    pool: &MySqlPool,
    schema: &str,
    table: &str,
) -> KeelResult<DbTableStructure> {
    let columns = tokio::time::timeout(
        INSPECTOR_QUERY_TIMEOUT,
        get_table_structure_mysql(pool, schema, table),
    )
    .await
    .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "Timed out inspecting MySQL columns."))??;

    let stats_sql = r"
        SELECT
            CAST(index_name AS CHAR) AS index_name,
            CAST(non_unique AS SIGNED) AS non_unique,
            CAST(COALESCE(index_type, 'BTREE') AS CHAR) AS index_type,
            CAST(column_name AS CHAR) AS column_name
        FROM information_schema.STATISTICS
        WHERE table_schema = ?
          AND table_name = ?
        ORDER BY (index_name = 'PRIMARY') DESC, index_name ASC, seq_in_index ASC
    ";

    let stat_rows = run_catalog_query(
        sqlx::query(stats_sql)
            .bind(schema)
            .bind(table)
            .fetch_all(pool),
        "MySQL indexes",
    )
    .await?;

    let raw_stats: Vec<RawMysqlStatRow> = stat_rows
        .into_iter()
        .map(|row| RawMysqlStatRow {
            index_name: row.try_get("index_name").unwrap_or_default(),
            non_unique: row.try_get("non_unique").unwrap_or(1),
            index_type: row
                .try_get("index_type")
                .unwrap_or_else(|_| "BTREE".to_string()),
            column_name: row.try_get("column_name").ok().flatten(),
        })
        .collect();
    let (indexes, idx_trunc) = aggregate_mysql_indexes(raw_stats);

    let fk_sql = r"
        SELECT
            CAST(kcu.constraint_name AS CHAR) AS fk_name,
            CAST(kcu.column_name AS CHAR) AS column_name,
            CAST(kcu.referenced_table_schema AS CHAR) AS ref_schema,
            CAST(kcu.referenced_table_name AS CHAR) AS ref_table,
            CAST(kcu.referenced_column_name AS CHAR) AS ref_column,
            CAST(COALESCE(rc.delete_rule, 'NO ACTION') AS CHAR) AS delete_rule,
            CAST(COALESCE(rc.update_rule, 'NO ACTION') AS CHAR) AS update_rule
        FROM information_schema.KEY_COLUMN_USAGE kcu
        LEFT JOIN information_schema.REFERENTIAL_CONSTRAINTS rc
          ON rc.constraint_schema = kcu.constraint_schema
         AND rc.constraint_name = kcu.constraint_name
         AND rc.table_name = kcu.table_name
        WHERE kcu.table_schema = ?
          AND kcu.table_name = ?
          AND kcu.referenced_table_name IS NOT NULL
        ORDER BY kcu.constraint_name ASC, kcu.ordinal_position ASC
    ";

    let fk_rows = run_catalog_query(
        sqlx::query(fk_sql).bind(schema).bind(table).fetch_all(pool),
        "MySQL foreign keys",
    )
    .await?;

    let raw_fks: Vec<RawMysqlFkRow> = fk_rows
        .into_iter()
        .map(|row| RawMysqlFkRow {
            fk_name: row.try_get("fk_name").unwrap_or_default(),
            column_name: row.try_get("column_name").unwrap_or_default(),
            ref_schema: row.try_get("ref_schema").unwrap_or_default(),
            ref_table: row.try_get("ref_table").unwrap_or_default(),
            ref_column: row.try_get("ref_column").unwrap_or_default(),
            delete_rule: row
                .try_get("delete_rule")
                .unwrap_or_else(|_| "NO ACTION".to_string()),
            update_rule: row
                .try_get("update_rule")
                .unwrap_or_else(|_| "NO ACTION".to_string()),
        })
        .collect();
    let (foreign_keys, fk_trunc) = aggregate_mysql_fks(raw_fks);

    let con_sql = r"
        SELECT
            CAST(tc.constraint_name AS CHAR) AS constraint_name,
            CAST(tc.constraint_type AS CHAR) AS constraint_type,
            CAST(kcu.column_name AS CHAR) AS column_name
        FROM information_schema.TABLE_CONSTRAINTS tc
        LEFT JOIN information_schema.KEY_COLUMN_USAGE kcu
          ON kcu.constraint_schema = tc.constraint_schema
         AND kcu.constraint_name = tc.constraint_name
         AND kcu.table_name = tc.table_name
        WHERE tc.table_schema = ?
          AND tc.table_name = ?
        ORDER BY tc.constraint_name ASC, kcu.ordinal_position ASC
    ";

    let con_rows = run_catalog_query(
        sqlx::query(con_sql)
            .bind(schema)
            .bind(table)
            .fetch_all(pool),
        "MySQL constraints",
    )
    .await?;

    // Best-effort CHECK_CONSTRAINTS lookup (unavailable on MySQL 5.7 / older MariaDB)
    let mut check_exprs = HashMap::new();
    let check_sql = r"
        SELECT
            CAST(cc.constraint_name AS CHAR) AS constraint_name,
            CAST(cc.check_clause AS CHAR) AS check_clause
        FROM information_schema.CHECK_CONSTRAINTS cc
        JOIN information_schema.TABLE_CONSTRAINTS tc
          ON tc.constraint_schema = cc.constraint_schema
         AND tc.constraint_name = cc.constraint_name
        WHERE tc.table_schema = ?
          AND tc.table_name = ?
          AND tc.constraint_type = 'CHECK'
    ";
    if let Ok(Ok(chk_rows)) = tokio::time::timeout(
        INSPECTOR_QUERY_TIMEOUT,
        sqlx::query(check_sql)
            .bind(schema)
            .bind(table)
            .fetch_all(pool),
    )
    .await
    {
        for row in chk_rows {
            if let (Ok(name), Ok(clause)) = (
                row.try_get::<String, _>("constraint_name"),
                row.try_get::<String, _>("check_clause"),
            ) {
                check_exprs.insert(name, clause);
            }
        }
    }

    let raw_cons: Vec<RawMysqlConstraintRow> = con_rows
        .into_iter()
        .map(|row| RawMysqlConstraintRow {
            name: row.try_get("constraint_name").unwrap_or_default(),
            constraint_type: row.try_get("constraint_type").unwrap_or_default(),
            column_name: row.try_get("column_name").ok().flatten(),
        })
        .collect();
    let (constraints, con_trunc) = aggregate_mysql_constraints(raw_cons, &check_exprs);

    let ddl = build_table_ddl(
        DbEngine::Mysql,
        schema,
        table,
        &columns,
        &indexes,
        &foreign_keys,
        &constraints,
    )?;

    Ok(DbTableStructure {
        schema: schema.to_string(),
        table: table.to_string(),
        engine: DbEngine::Mysql,
        columns,
        indexes,
        foreign_keys,
        constraints,
        ddl,
        truncated: idx_trunc || fk_trunc || con_trunc,
    })
}

// ============================================================================
// SQLite Inspection (PRAGMA index_list / index_info / foreign_key_list)
// ============================================================================

async fn inspect_sqlite_table(
    pool: &SqlitePool,
    schema: &str,
    table: &str,
) -> KeelResult<DbTableStructure> {
    let effective_schema = if schema.trim().is_empty() {
        "main"
    } else {
        schema.trim()
    };
    let columns = tokio::time::timeout(
        INSPECTOR_QUERY_TIMEOUT,
        get_table_structure_sqlite(pool, table),
    )
    .await
    .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "Timed out inspecting SQLite columns."))??;

    let quoted_table = quote_ident_sqlite(table)?;
    let (indexes, idx_trunc) = inspect_sqlite_indexes(pool, &quoted_table).await?;
    let (foreign_keys, fk_trunc) = inspect_sqlite_fks(pool, &quoted_table, table).await?;

    let table_ddl_row = run_catalog_query(
        sqlx::query("SELECT sql FROM sqlite_master WHERE type IN ('table', 'view') AND name = ?")
            .bind(table)
            .fetch_optional(pool),
        "SQLite table DDL",
    )
    .await?;
    let master_table_sql: Option<String> =
        table_ddl_row.and_then(|r| r.try_get::<Option<String>, _>("sql").ok().flatten());

    let constraints = build_sqlite_constraints(
        table,
        &columns,
        &indexes,
        &foreign_keys,
        master_table_sql.as_deref(),
    );

    let index_ddls: Vec<String> = indexes
        .iter()
        .filter_map(|idx| idx.definition.clone())
        .map(|s| format!("{};", s.trim().trim_end_matches(';')))
        .collect();

    let ddl = if let Some(base_sql) = master_table_sql.filter(|s| !s.trim().is_empty()) {
        let mut parts = vec![format!("{};", base_sql.trim().trim_end_matches(';'))];
        parts.extend(index_ddls);
        parts.join("\n\n")
    } else {
        build_table_ddl(
            DbEngine::Sqlite,
            effective_schema,
            table,
            &columns,
            &indexes,
            &foreign_keys,
            &constraints,
        )?
    };

    Ok(DbTableStructure {
        schema: effective_schema.to_string(),
        table: table.to_string(),
        engine: DbEngine::Sqlite,
        columns,
        indexes,
        foreign_keys,
        constraints,
        ddl,
        truncated: idx_trunc || fk_trunc,
    })
}

async fn inspect_libsql_table(
    client: &LibsqlClient,
    schema: &str,
    table: &str,
) -> KeelResult<DbTableStructure> {
    let effective_schema = if schema.trim().is_empty() {
        "main"
    } else {
        schema.trim()
    };
    let columns = get_table_structure_libsql(client, table).await?;
    let quoted_table = quote_ident_sqlite(table)?;

    let idx_res = client
        .execute(&format!("PRAGMA index_list({quoted_table})"), &[])
        .await?;
    let idx_rows = idx_res.into_maps();
    let idx_trunc = idx_rows.len() > MAX_INSPECTOR_ITEMS;
    let mut indexes = Vec::with_capacity(idx_rows.len().min(MAX_INSPECTOR_ITEMS));

    for row in idx_rows.into_iter().take(MAX_INSPECTOR_ITEMS) {
        let idx_name = match row.get("name") {
            Some(DbCellValue::String(s)) if !s.is_empty() => s.clone(),
            _ => continue,
        };
        let is_unique = matches!(row.get("unique"), Some(DbCellValue::Int(i)) if *i != 0);
        let origin = match row.get("origin") {
            Some(DbCellValue::String(s)) => s.clone(),
            _ => String::new(),
        };
        let is_partial = matches!(row.get("partial"), Some(DbCellValue::Int(i)) if *i != 0);

        let q_idx = quote_ident_sqlite(&idx_name)?;
        let info_res = client
            .execute(&format!("PRAGMA index_info({q_idx})"), &[])
            .await?;
        let cols: Vec<String> = info_res
            .into_maps()
            .into_iter()
            .map(|col_row| match col_row.get("name") {
                Some(DbCellValue::String(s)) if !s.is_empty() => s.clone(),
                _ => "<expression>".to_string(),
            })
            .collect();

        let def_res = client
            .execute(
                "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?",
                &[DbCellValue::String(idx_name.clone())],
            )
            .await?;
        let definition = def_res.rows.first().and_then(|r| match r.first() {
            Some(DbCellValue::String(s)) if !s.trim().is_empty() => Some(s.clone()),
            _ => None,
        });
        let predicate = if is_partial {
            definition.as_deref().and_then(extract_sqlite_where_clause)
        } else {
            None
        };

        indexes.push(DbIndexInfo {
            name: idx_name,
            columns: cols,
            is_unique,
            is_primary: origin == "pk",
            method: "btree".to_string(),
            predicate,
            definition,
        });
    }

    let fk_res = client
        .execute(&format!("PRAGMA foreign_key_list({quoted_table})"), &[])
        .await?;
    let mut grouped: BTreeMap<i64, Vec<SqliteFkColEntry>> = BTreeMap::new();
    for row in fk_res.into_maps() {
        let id = match row.get("id") {
            Some(DbCellValue::Int(i)) => *i,
            _ => 0,
        };
        let seq = match row.get("seq") {
            Some(DbCellValue::Int(i)) => *i,
            _ => 0,
        };
        let ref_table = match row.get("table") {
            Some(DbCellValue::String(s)) => s.clone(),
            _ => String::new(),
        };
        let from_col = match row.get("from") {
            Some(DbCellValue::String(s)) => s.clone(),
            _ => String::new(),
        };
        let to_col = match row.get("to") {
            Some(DbCellValue::String(s)) => s.clone(),
            _ => String::new(),
        };
        let on_update = match row.get("on_update") {
            Some(DbCellValue::String(s)) => s.clone(),
            _ => "NO ACTION".to_string(),
        };
        let on_delete = match row.get("on_delete") {
            Some(DbCellValue::String(s)) => s.clone(),
            _ => "NO ACTION".to_string(),
        };
        grouped.entry(id).or_default().push(SqliteFkColEntry {
            seq,
            ref_table,
            from_col,
            to_col,
            on_delete,
            on_update,
        });
    }
    let fk_trunc = grouped.len() > MAX_INSPECTOR_ITEMS;
    let mut foreign_keys = Vec::with_capacity(grouped.len().min(MAX_INSPECTOR_ITEMS));
    for (id, mut entries) in grouped.into_iter().take(MAX_INSPECTOR_ITEMS) {
        entries.sort_by_key(|e| e.seq);
        let Some(first) = entries.first() else {
            continue;
        };
        let ref_table = first.ref_table.clone();
        let on_delete = first.on_delete.clone();
        let on_update = first.on_update.clone();
        let from_cols: Vec<String> = entries.iter().map(|e| e.from_col.clone()).collect();
        let to_cols: Vec<String> = entries
            .iter()
            .map(|e| e.to_col.clone())
            .filter(|c| !c.is_empty())
            .collect();
        foreign_keys.push(DbForeignKeyInfo {
            name: format!("fk_{table}_{id}"),
            columns: from_cols,
            referenced_schema: effective_schema.to_string(),
            referenced_table: ref_table,
            referenced_columns: to_cols,
            on_delete,
            on_update,
        });
    }

    let tbl_def = client
        .execute(
            "SELECT sql FROM sqlite_master WHERE type IN ('table', 'view') AND name = ?",
            &[DbCellValue::String(table.to_string())],
        )
        .await?;
    let master_table_sql = tbl_def.rows.first().and_then(|r| match r.first() {
        Some(DbCellValue::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        _ => None,
    });

    let constraints = build_sqlite_constraints(
        table,
        &columns,
        &indexes,
        &foreign_keys,
        master_table_sql.as_deref(),
    );

    let index_ddls: Vec<String> = indexes
        .iter()
        .filter_map(|idx| idx.definition.clone())
        .map(|s| format!("{};", s.trim().trim_end_matches(';')))
        .collect();

    let ddl = if let Some(base_sql) = master_table_sql {
        let mut parts = vec![format!("{};", base_sql.trim().trim_end_matches(';'))];
        parts.extend(index_ddls);
        parts.join("\n\n")
    } else {
        build_table_ddl(
            DbEngine::Libsql,
            effective_schema,
            table,
            &columns,
            &indexes,
            &foreign_keys,
            &constraints,
        )?
    };

    Ok(DbTableStructure {
        schema: effective_schema.to_string(),
        table: table.to_string(),
        engine: DbEngine::Libsql,
        columns,
        indexes,
        foreign_keys,
        constraints,
        ddl,
        truncated: idx_trunc || fk_trunc,
    })
}

async fn inspect_sqlite_indexes(
    pool: &SqlitePool,
    quoted_table: &str,
) -> KeelResult<(Vec<DbIndexInfo>, bool)> {
    let list_sql = format!("PRAGMA index_list({quoted_table})");
    let rows = run_catalog_query(sqlx::query(&list_sql).fetch_all(pool), "SQLite indexes").await?;

    let truncated = rows.len() > MAX_INSPECTOR_ITEMS;
    let mut indexes = Vec::with_capacity(rows.len().min(MAX_INSPECTOR_ITEMS));

    for row in rows.into_iter().take(MAX_INSPECTOR_ITEMS) {
        let idx_name: String = row.try_get("name").unwrap_or_default();
        if idx_name.is_empty() {
            continue;
        }
        let is_unique = row.try_get::<i64, _>("unique").unwrap_or(0) != 0;
        let origin: String = row.try_get("origin").unwrap_or_default();
        let is_partial = row.try_get::<i64, _>("partial").unwrap_or(0) != 0;

        let q_idx = quote_ident_sqlite(&idx_name)?;
        let info_sql = format!("PRAGMA index_info({q_idx})");
        let info_rows = run_catalog_query(
            sqlx::query(&info_sql).fetch_all(pool),
            "SQLite index columns",
        )
        .await?;

        let mut cols = Vec::with_capacity(info_rows.len());
        for col_row in info_rows {
            let col_name: Option<String> = col_row.try_get("name").ok().flatten();
            cols.push(col_name.unwrap_or_else(|| "<expression>".to_string()));
        }

        let def_row = run_catalog_query(
            sqlx::query("SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?")
                .bind(&idx_name)
                .fetch_optional(pool),
            "SQLite index DDL",
        )
        .await?;
        let definition: Option<String> =
            def_row.and_then(|r| r.try_get::<Option<String>, _>("sql").ok().flatten());
        let predicate = if is_partial {
            definition.as_deref().and_then(extract_sqlite_where_clause)
        } else {
            None
        };

        indexes.push(DbIndexInfo {
            name: idx_name,
            columns: cols,
            is_unique,
            is_primary: origin == "pk",
            method: "btree".to_string(),
            predicate,
            definition,
        });
    }

    Ok((indexes, truncated))
}

struct SqliteFkColEntry {
    seq: i64,
    ref_table: String,
    from_col: String,
    to_col: String,
    on_delete: String,
    on_update: String,
}

async fn inspect_sqlite_fks(
    pool: &SqlitePool,
    quoted_table: &str,
    table: &str,
) -> KeelResult<(Vec<DbForeignKeyInfo>, bool)> {
    let fk_sql = format!("PRAGMA foreign_key_list({quoted_table})");
    let rows =
        run_catalog_query(sqlx::query(&fk_sql).fetch_all(pool), "SQLite foreign keys").await?;

    let mut grouped: BTreeMap<i64, Vec<SqliteFkColEntry>> = BTreeMap::new();
    for row in rows {
        let id: i64 = row.try_get("id").unwrap_or(0);
        let seq: i64 = row.try_get("seq").unwrap_or(0);
        let ref_table: String = row.try_get("table").unwrap_or_default();
        let from_col: String = row.try_get("from").unwrap_or_default();
        let to_col: String = row
            .try_get::<Option<String>, _>("to")
            .ok()
            .flatten()
            .unwrap_or_default();
        let on_update: String = row
            .try_get("on_update")
            .unwrap_or_else(|_| "NO ACTION".to_string());
        let on_delete: String = row
            .try_get("on_delete")
            .unwrap_or_else(|_| "NO ACTION".to_string());

        grouped.entry(id).or_default().push(SqliteFkColEntry {
            seq,
            ref_table,
            from_col,
            to_col,
            on_delete,
            on_update,
        });
    }

    let truncated = grouped.len() > MAX_INSPECTOR_ITEMS;
    let mut fks = Vec::with_capacity(grouped.len().min(MAX_INSPECTOR_ITEMS));

    for (id, mut entries) in grouped.into_iter().take(MAX_INSPECTOR_ITEMS) {
        entries.sort_by_key(|e| e.seq);
        let Some(first) = entries.first() else {
            continue;
        };
        let ref_table = first.ref_table.clone();
        let on_delete = first.on_delete.clone();
        let on_update = first.on_update.clone();
        let columns = entries.iter().map(|e| e.from_col.clone()).collect();
        let referenced_columns = entries
            .iter()
            .map(|e| e.to_col.clone())
            .filter(|c| !c.is_empty())
            .collect();

        fks.push(DbForeignKeyInfo {
            name: format!("fk_{table}_{id}"),
            columns,
            referenced_schema: "main".to_string(),
            referenced_table: ref_table,
            referenced_columns,
            on_delete,
            on_update,
        });
    }

    Ok((fks, truncated))
}

fn build_sqlite_constraints(
    table: &str,
    columns: &[DbColumnDef],
    indexes: &[DbIndexInfo],
    foreign_keys: &[DbForeignKeyInfo],
    table_sql: Option<&str>,
) -> Vec<DbConstraintInfo> {
    let mut out = Vec::new();
    let pk_cols: Vec<String> = columns
        .iter()
        .filter(|c| c.is_primary_key)
        .map(|c| c.name.clone())
        .collect();
    if !pk_cols.is_empty() {
        out.push(DbConstraintInfo {
            name: format!("pk_{table}"),
            kind: ConstraintKind::PrimaryKey,
            columns: pk_cols,
            expression: None,
        });
    }

    for idx in indexes {
        if idx.is_unique && !idx.is_primary && idx.definition.is_none() {
            out.push(DbConstraintInfo {
                name: idx.name.clone(),
                kind: ConstraintKind::Unique,
                columns: idx.columns.clone(),
                expression: None,
            });
        }
    }

    for fk in foreign_keys {
        out.push(DbConstraintInfo {
            name: fk.name.clone(),
            kind: ConstraintKind::ForeignKey,
            columns: fk.columns.clone(),
            expression: Some(format!(
                "REFERENCES {} ({})",
                fk.referenced_table,
                fk.referenced_columns.join(", ")
            )),
        });
    }

    if let Some(sql) = table_sql {
        for (idx, expr) in extract_sqlite_check_clauses(sql).into_iter().enumerate() {
            out.push(DbConstraintInfo {
                name: format!("chk_{table}_{}", idx + 1),
                kind: ConstraintKind::Check,
                columns: Vec::new(),
                expression: Some(expr),
            });
        }
    }

    out.truncate(MAX_INSPECTOR_ITEMS);
    out
}

fn extract_sqlite_where_clause(index_sql: &str) -> Option<String> {
    let upper = index_sql.to_ascii_uppercase();
    let pos = upper.rfind(" WHERE ")?;
    let clause = index_sql.get(pos + 7..)?.trim();
    if clause.is_empty() {
        None
    } else {
        Some(clause.to_string())
    }
}

fn extract_sqlite_check_clauses(create_sql: &str) -> Vec<String> {
    let mut clauses = Vec::new();
    let upper = create_sql.to_ascii_uppercase();
    let mut search_from = 0;

    while let Some(rel_idx) = upper[search_from..].find("CHECK") {
        let abs_idx = search_from + rel_idx;
        let after_check = &create_sql[abs_idx + 5..];
        let trimmed = after_check.trim_start();
        let offset_ws = after_check.len() - trimmed.len();
        if !trimmed.starts_with('(') {
            search_from = abs_idx + 5;
            continue;
        }
        let open_pos = abs_idx + 5 + offset_ws;
        if let Some(inner) = slice_balanced_parens(&create_sql[open_pos..]) {
            clauses.push(inner.to_string());
            search_from = open_pos + inner.len() + 2;
        } else {
            break;
        }
    }

    clauses
}

fn slice_balanced_parens(s: &str) -> Option<&str> {
    let mut depth = 0usize;
    let mut in_quote = false;
    let mut start = None;

    for (idx, ch) in s.char_indices() {
        if ch == '\'' {
            in_quote = !in_quote;
            continue;
        }
        if in_quote {
            continue;
        }
        if ch == '(' {
            if depth == 0 {
                start = Some(idx + 1);
            }
            depth += 1;
        } else if ch == ')' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                let begin = start?;
                return s.get(begin..idx).map(str::trim);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    #[test]
    fn parses_postgres_catalog_fixtures_including_expressions_and_composite_fks() {
        let raw_idx = vec![
            RawPgIndexRow {
                index_name: "users_pkey".to_string(),
                is_unique: true,
                is_primary: true,
                method: "btree".to_string(),
                predicate: None,
                definition: Some("CREATE UNIQUE INDEX users_pkey ON public.users USING btree (id)".to_string()),
                columns_json: r#"["id"]"#.to_string(),
            },
            RawPgIndexRow {
                index_name: "idx_users_lower_email".to_string(),
                is_unique: true,
                is_primary: false,
                method: "btree".to_string(),
                predicate: Some("(deleted_at IS NULL)".to_string()),
                definition: Some(
                    "CREATE UNIQUE INDEX idx_users_lower_email ON public.users USING btree (lower(email)) WHERE (deleted_at IS NULL)".to_string(),
                ),
                columns_json: r#"["lower(email)"]"#.to_string(),
            },
        ];

        let (indexes, trunc) = parse_pg_index_rows(raw_idx);
        assert!(!trunc);
        assert_eq!(indexes.len(), 2);
        assert!(indexes[0].is_primary);
        assert_eq!(indexes[1].columns, vec!["lower(email)"]);
        assert_eq!(
            indexes[1].predicate.as_deref(),
            Some("(deleted_at IS NULL)")
        );

        let raw_fks = vec![RawPgFkRow {
            fk_name: "fk_orders_account".to_string(),
            ref_schema: "billing".to_string(),
            ref_table: "accounts".to_string(),
            del_action: "c".to_string(),
            upd_action: "r".to_string(),
            local_cols_json: r#"["tenant_id","account_id"]"#.to_string(),
            ref_cols_json: r#"["tenant_id","id"]"#.to_string(),
        }];
        let (fks, fk_trunc) = parse_pg_fk_rows(raw_fks);
        assert!(!fk_trunc);
        assert_eq!(fks.len(), 1);
        assert_eq!(fks[0].referenced_schema, "billing");
        assert_eq!(fks[0].columns, vec!["tenant_id", "account_id"]);
        assert_eq!(fks[0].referenced_columns, vec!["tenant_id", "id"]);
        assert_eq!(fks[0].on_delete, "CASCADE");
        assert_eq!(fks[0].on_update, "RESTRICT");

        let raw_cons = vec![
            RawPgConstraintRow {
                name: "chk_age".to_string(),
                contype: "c".to_string(),
                definition: Some("CHECK ((age >= 18))".to_string()),
                cols_json: r#"["age"]"#.to_string(),
            },
            RawPgConstraintRow {
                name: "excl_slot".to_string(),
                contype: "x".to_string(),
                definition: Some("EXCLUDE USING gist (room WITH =)".to_string()),
                cols_json: r#"["room"]"#.to_string(),
            },
        ];
        let (cons, _) = parse_pg_constraint_rows(raw_cons);
        assert_eq!(cons[0].kind, ConstraintKind::Check);
        assert_eq!(cons[1].kind, ConstraintKind::Exclusion);
    }

    #[test]
    fn aggregates_mysql_statistics_and_composite_fks_from_fixtures() {
        let stats = vec![
            RawMysqlStatRow {
                index_name: "PRIMARY".to_string(),
                non_unique: 0,
                index_type: "BTREE".to_string(),
                column_name: Some("id".to_string()),
            },
            RawMysqlStatRow {
                index_name: "idx_tenant_email".to_string(),
                non_unique: 0,
                index_type: "BTREE".to_string(),
                column_name: Some("tenant_id".to_string()),
            },
            RawMysqlStatRow {
                index_name: "idx_tenant_email".to_string(),
                non_unique: 0,
                index_type: "BTREE".to_string(),
                column_name: Some("email".to_string()),
            },
        ];
        let (indexes, trunc) = aggregate_mysql_indexes(stats);
        assert!(!trunc);
        assert_eq!(indexes.len(), 2);
        assert!(indexes[0].is_primary);
        assert_eq!(indexes[1].columns, vec!["tenant_id", "email"]);
        assert_eq!(indexes[1].method, "btree");

        let fk_rows = vec![
            RawMysqlFkRow {
                fk_name: "fk_item_order".to_string(),
                column_name: "tenant_id".to_string(),
                ref_schema: "core".to_string(),
                ref_table: "orders".to_string(),
                ref_column: "tenant_id".to_string(),
                delete_rule: "CASCADE".to_string(),
                update_rule: "NO ACTION".to_string(),
            },
            RawMysqlFkRow {
                fk_name: "fk_item_order".to_string(),
                column_name: "order_id".to_string(),
                ref_schema: "core".to_string(),
                ref_table: "orders".to_string(),
                ref_column: "id".to_string(),
                delete_rule: "CASCADE".to_string(),
                update_rule: "NO ACTION".to_string(),
            },
        ];
        let (fks, _) = aggregate_mysql_fks(fk_rows);
        assert_eq!(fks.len(), 1);
        assert_eq!(fks[0].columns, vec!["tenant_id", "order_id"]);
        assert_eq!(fks[0].referenced_columns, vec!["tenant_id", "id"]);
        assert_eq!(fks[0].referenced_schema, "core");
    }

    #[tokio::test]
    async fn sqlite_in_memory_inspects_indexes_composite_fks_checks_and_unicode_names(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?;

        sqlx::query(
            r#"
            CREATE TABLE "org accounts" (
                tenant_id INTEGER NOT NULL,
                account_id INTEGER NOT NULL,
                email TEXT NOT NULL,
                PRIMARY KEY (tenant_id, account_id)
            )
            "#,
        )
        .execute(&pool)
        .await?;

        sqlx::query(
            r#"
            CREATE TABLE "orders café" (
                id INTEGER PRIMARY KEY,
                tenant_id INTEGER NOT NULL,
                account_id INTEGER NOT NULL,
                amount REAL NOT NULL CHECK (amount >= 0),
                code TEXT NOT NULL UNIQUE,
                FOREIGN KEY (tenant_id, account_id)
                    REFERENCES "org accounts" (tenant_id, account_id)
                    ON DELETE CASCADE ON UPDATE RESTRICT
            )
            "#,
        )
        .execute(&pool)
        .await?;

        sqlx::query(
            r#"
            CREATE INDEX idx_orders_lower_code
            ON "orders café" (lower(code))
            WHERE amount > 0
            "#,
        )
        .execute(&pool)
        .await?;

        let active = ActiveDbPool::Sqlite(pool);
        let inspected = inspect_table_structure(&active, "main", "orders café").await?;

        assert_eq!(inspected.engine, DbEngine::Sqlite);
        assert_eq!(inspected.columns.len(), 5);

        assert_eq!(inspected.foreign_keys.len(), 1);
        let fk = &inspected.foreign_keys[0];
        assert_eq!(fk.referenced_table, "org accounts");
        assert_eq!(fk.columns, vec!["tenant_id", "account_id"]);
        assert_eq!(fk.referenced_columns, vec!["tenant_id", "account_id"]);
        assert_eq!(fk.on_delete, "CASCADE");
        assert_eq!(fk.on_update, "RESTRICT");

        let expr_idx = inspected
            .indexes
            .iter()
            .find(|i| i.name == "idx_orders_lower_code")
            .expect("expression index present");
        assert_eq!(expr_idx.columns, vec!["<expression>"]);
        assert_eq!(expr_idx.predicate.as_deref(), Some("amount > 0"));

        assert!(inspected
            .constraints
            .iter()
            .any(|c| matches!(c.kind, ConstraintKind::Check)
                && c.expression.as_deref() == Some("amount >= 0")));
        assert!(inspected.ddl.contains("CREATE TABLE"));
        assert!(inspected.ddl.contains("idx_orders_lower_code"));

        active.close().await;
        Ok(())
    }
}
