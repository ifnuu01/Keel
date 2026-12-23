use super::metadata::{quote_ident_mysql, quote_ident_pg, quote_ident_sqlite};
use super::ActiveDbPool;
use crate::contracts::{
    ConstraintKind, CreateDatabaseRequest, CreateTableRequest, DbColumnDef, DbConstraintInfo,
    DbEngine, DbForeignKeyInfo, DbIndexInfo, DdlColumnDefault, DdlColumnType, DdlExecutionResult,
    DropDatabaseRequest, DropDatabaseResult, DropTableRequest, KeelError, KeelResult,
    TruncateTableRequest,
};
use crate::databases::DatabaseManager;
use std::collections::HashSet;
use std::time::Duration;

const DDL_TIMEOUT_SECS: u64 = 15;
const MAX_LITERAL_DEFAULT_LEN: usize = 1024;
const SYSTEM_DATABASES: &[&str] = &[
    "postgres",
    "template0",
    "template1",
    "mysql",
    "information_schema",
    "performance_schema",
    "sys",
    "admin",
    "local",
    "config",
];

pub(crate) fn quote_ident_for_engine(engine: DbEngine, ident: &str) -> KeelResult<String> {
    match engine {
        DbEngine::Postgres => quote_ident_pg(ident),
        DbEngine::Mysql | DbEngine::Mariadb => quote_ident_mysql(ident),
        DbEngine::Sqlite | DbEngine::Libsql => quote_ident_sqlite(ident),
        DbEngine::Redis | DbEngine::Mongodb => Err(KeelError::new(
            "DB_UNSUPPORTED_ENGINE",
            "SQL identifier quoting is not applicable to this engine.",
        )),
    }
}

pub(crate) fn format_qualified_table(
    engine: DbEngine,
    schema: &str,
    table: &str,
) -> KeelResult<String> {
    let q_table = quote_ident_for_engine(engine, table)?;
    let trimmed_schema = schema.trim();
    if trimmed_schema.is_empty()
        || (matches!(engine, DbEngine::Sqlite | DbEngine::Libsql)
            && trimmed_schema.eq_ignore_ascii_case("main"))
    {
        Ok(q_table)
    } else {
        let q_schema = quote_ident_for_engine(engine, trimmed_schema)?;
        Ok(format!("{q_schema}.{q_table}"))
    }
}

/// Maps `PostgreSQL` `pg_constraint.confdeltype` / `confupdtype` single-char codes
/// into standard SQL referential action keywords.
pub(crate) fn map_pg_fk_action(code: &str) -> &'static str {
    match code.trim() {
        "r" => "RESTRICT",
        "c" => "CASCADE",
        "n" => "SET NULL",
        "d" => "SET DEFAULT",
        _ => "NO ACTION",
    }
}

/// Builds a readable, copy-ready DDL script (`CREATE TABLE ...` + `CREATE INDEX ...`)
/// purely from inspected metadata so it can be unit-tested without live DB connections.
pub fn build_table_ddl(
    engine: DbEngine,
    schema: &str,
    table: &str,
    columns: &[DbColumnDef],
    indexes: &[DbIndexInfo],
    foreign_keys: &[DbForeignKeyInfo],
    constraints: &[DbConstraintInfo],
) -> KeelResult<String> {
    if engine == DbEngine::Redis {
        return Ok(build_redis_ddl(schema, table));
    }

    let fq_table = format_qualified_table(engine, schema, table)?;
    if columns.is_empty() {
        return Ok(format!("-- No columns found for {fq_table}"));
    }

    let mut body_lines = Vec::with_capacity(columns.len() + constraints.len() + foreign_keys.len());

    for col in columns {
        let q_col = quote_ident_for_engine(engine, &col.name)?;
        let mut line = format!("    {q_col} {}", col.data_type);
        if !col.nullable {
            line.push_str(" NOT NULL");
        }
        if let Some(def) = col
            .default_value
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            line.push_str(" DEFAULT ");
            line.push_str(def.trim());
        }
        body_lines.push(line);
    }

    append_pk_and_table_constraints(engine, columns, constraints, &mut body_lines)?;
    append_foreign_key_clauses(engine, foreign_keys, &mut body_lines)?;

    let mut statements = Vec::new();
    statements.push(format!(
        "CREATE TABLE {fq_table} (\n{}\n);",
        body_lines.join(",\n")
    ));

    let unique_constraint_names: HashSet<&str> = constraints
        .iter()
        .filter(|c| matches!(c.kind, ConstraintKind::Unique))
        .map(|c| c.name.as_str())
        .collect();

    for idx in indexes {
        if idx.is_primary || unique_constraint_names.contains(idx.name.as_str()) {
            continue;
        }
        if let Some(def) = idx.definition.as_deref().filter(|s| !s.trim().is_empty()) {
            let trimmed = def.trim().trim_end_matches(';');
            statements.push(format!("{trimmed};"));
            continue;
        }
        let q_idx = quote_ident_for_engine(engine, &idx.name)?;
        let unique_kw = if idx.is_unique { "UNIQUE " } else { "" };
        let cols = format_index_column_list(engine, &idx.columns)?;
        let mut stmt = format!("CREATE {unique_kw}INDEX {q_idx} ON {fq_table} ({cols})");
        if let Some(pred) = idx.predicate.as_deref().filter(|s| !s.trim().is_empty()) {
            stmt.push_str(" WHERE ");
            stmt.push_str(pred.trim());
        }
        stmt.push(';');
        statements.push(stmt);
    }

    Ok(statements.join("\n\n"))
}

pub(crate) fn build_redis_ddl(schema: &str, table: &str) -> String {
    format!(
        "-- Redis keyspace ({schema}.{table})\n\
         -- Key inspection uses cursor-based SCAN MATCH <pattern> COUNT <count>\n\
         -- Supported types: string, list, set, zset, hash, stream"
    )
}

fn append_pk_and_table_constraints(
    engine: DbEngine,
    columns: &[DbColumnDef],
    constraints: &[DbConstraintInfo],
    body_lines: &mut Vec<String>,
) -> KeelResult<()> {
    let pk_constraint = constraints
        .iter()
        .find(|c| matches!(c.kind, ConstraintKind::PrimaryKey));

    if let Some(pk) = pk_constraint {
        let pk_cols = if pk.columns.is_empty() {
            columns
                .iter()
                .filter(|c| c.is_primary_key)
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
        } else {
            pk.columns.iter().map(String::as_str).collect::<Vec<_>>()
        };
        if !pk_cols.is_empty() {
            let quoted_cols = quote_ident_list(engine, &pk_cols)?;
            if pk.name.trim().is_empty() || pk.name.eq_ignore_ascii_case("PRIMARY") {
                body_lines.push(format!("    PRIMARY KEY ({quoted_cols})"));
            } else {
                let q_name = quote_ident_for_engine(engine, &pk.name)?;
                body_lines.push(format!(
                    "    CONSTRAINT {q_name} PRIMARY KEY ({quoted_cols})"
                ));
            }
        }
    } else {
        let pk_cols: Vec<&str> = columns
            .iter()
            .filter(|c| c.is_primary_key)
            .map(|c| c.name.as_str())
            .collect();
        if !pk_cols.is_empty() {
            let quoted_cols = quote_ident_list(engine, &pk_cols)?;
            body_lines.push(format!("    PRIMARY KEY ({quoted_cols})"));
        }
    }

    for c in constraints {
        match &c.kind {
            ConstraintKind::PrimaryKey | ConstraintKind::ForeignKey => {}
            ConstraintKind::Unique => {
                if c.columns.is_empty() {
                    continue;
                }
                let q_name = quote_ident_for_engine(engine, &c.name)?;
                let col_refs: Vec<&str> = c.columns.iter().map(String::as_str).collect();
                let quoted_cols = quote_ident_list(engine, &col_refs)?;
                body_lines.push(format!("    CONSTRAINT {q_name} UNIQUE ({quoted_cols})"));
            }
            ConstraintKind::Check => {
                let q_name = quote_ident_for_engine(engine, &c.name)?;
                if let Some(expr) = c.expression.as_deref().filter(|s| !s.trim().is_empty()) {
                    let trimmed = expr.trim();
                    if trimmed.to_ascii_uppercase().starts_with("CHECK") {
                        body_lines.push(format!("    CONSTRAINT {q_name} {trimmed}"));
                    } else {
                        body_lines.push(format!("    CONSTRAINT {q_name} CHECK ({trimmed})"));
                    }
                }
            }
            ConstraintKind::Exclusion | ConstraintKind::Other(_) => {
                if let Some(expr) = c.expression.as_deref().filter(|s| !s.trim().is_empty()) {
                    let q_name = quote_ident_for_engine(engine, &c.name)?;
                    body_lines.push(format!("    CONSTRAINT {q_name} {}", expr.trim()));
                }
            }
        }
    }

    Ok(())
}

fn append_foreign_key_clauses(
    engine: DbEngine,
    foreign_keys: &[DbForeignKeyInfo],
    body_lines: &mut Vec<String>,
) -> KeelResult<()> {
    for fk in foreign_keys {
        if fk.columns.is_empty() || fk.referenced_table.trim().is_empty() {
            continue;
        }
        let col_refs: Vec<&str> = fk.columns.iter().map(String::as_str).collect();
        let local_cols = quote_ident_list(engine, &col_refs)?;
        let ref_table =
            format_qualified_table(engine, &fk.referenced_schema, &fk.referenced_table)?;

        let ref_cols_part = if fk.referenced_columns.is_empty() {
            String::new()
        } else {
            let ref_col_refs: Vec<&str> =
                fk.referenced_columns.iter().map(String::as_str).collect();
            format!(" ({})", quote_ident_list(engine, &ref_col_refs)?)
        };

        let mut clause = if fk.name.trim().is_empty() {
            format!("    FOREIGN KEY ({local_cols}) REFERENCES {ref_table}{ref_cols_part}")
        } else {
            let q_name = quote_ident_for_engine(engine, &fk.name)?;
            format!(
                "    CONSTRAINT {q_name} FOREIGN KEY ({local_cols}) REFERENCES {ref_table}{ref_cols_part}"
            )
        };

        if !fk.on_delete.trim().is_empty() && !fk.on_delete.trim().eq_ignore_ascii_case("NO ACTION")
        {
            clause.push_str(" ON DELETE ");
            clause.push_str(fk.on_delete.trim());
        }
        if !fk.on_update.trim().is_empty() && !fk.on_update.trim().eq_ignore_ascii_case("NO ACTION")
        {
            clause.push_str(" ON UPDATE ");
            clause.push_str(fk.on_update.trim());
        }

        body_lines.push(clause);
    }
    Ok(())
}

fn quote_ident_list(engine: DbEngine, idents: &[&str]) -> KeelResult<String> {
    let mut parts = Vec::with_capacity(idents.len());
    for ident in idents {
        parts.push(quote_ident_for_engine(engine, ident)?);
    }
    Ok(parts.join(", "))
}

fn format_index_column_list(engine: DbEngine, cols: &[String]) -> KeelResult<String> {
    let mut parts = Vec::with_capacity(cols.len());
    for col in cols {
        let trimmed = col.trim();
        // Functional expressions (e.g. `lower(email)`) should not be wrapped as raw identifiers
        if trimmed.contains('(') || trimmed.contains(')') || trimmed.starts_with('"') {
            parts.push(trimmed.to_string());
        } else {
            parts.push(quote_ident_for_engine(engine, trimmed)?);
        }
    }
    Ok(parts.join(", "))
}

// ============================================================================
// Validated DDL Builders & Executors (TKT-KEEL-49)
// ============================================================================

/// Validated SQL identifier enforcing non-empty, control-char-free, engine-bounded names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedIdent(String);

impl ValidatedIdent {
    /// Parses and validates a SQL identifier for the given database engine.
    pub fn parse(engine: DbEngine, raw: &str, kind: &str) -> KeelResult<Self> {
        if engine == DbEngine::Redis {
            return Err(KeelError::new(
                "DB_UNSUPPORTED_ENGINE",
                "SQL DDL operations are not supported for Redis.",
            ));
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(KeelError::new(
                "DB_INVALID_DDL",
                format!("{kind} name cannot be empty."),
            ));
        }
        if trimmed.chars().any(char::is_control) {
            return Err(KeelError::new(
                "DB_INVALID_DDL",
                format!("{kind} name cannot contain control characters or NUL bytes."),
            ));
        }
        match engine {
            DbEngine::Postgres if trimmed.len() > 63 => {
                return Err(KeelError::new(
                    "DB_INVALID_DDL",
                    format!("PostgreSQL {kind} name exceeds the 63-byte identifier limit."),
                ));
            }
            DbEngine::Mysql | DbEngine::Mariadb if trimmed.chars().count() > 64 => {
                return Err(KeelError::new(
                    "DB_INVALID_DDL",
                    format!("MySQL {kind} name exceeds the 64-character identifier limit."),
                ));
            }
            DbEngine::Sqlite | DbEngine::Libsql if trimmed.len() > 128 => {
                return Err(KeelError::new(
                    "DB_INVALID_DDL",
                    format!("SQLite {kind} name exceeds the 128-byte identifier limit."),
                ));
            }
            DbEngine::Postgres
            | DbEngine::Mysql
            | DbEngine::Mariadb
            | DbEngine::Sqlite
            | DbEngine::Libsql
            | DbEngine::Mongodb
            | DbEngine::Redis => {}
        }
        Ok(Self(trimmed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn quote(&self, engine: DbEngine) -> KeelResult<String> {
        quote_ident_for_engine(engine, &self.0)
    }
}

/// Returns `true` if `name` matches a protected system database on PostgreSQL or MySQL/MariaDB.
pub fn is_system_database(name: &str) -> bool {
    let trimmed = name.trim();
    SYSTEM_DATABASES
        .iter()
        .any(|sys| sys.eq_ignore_ascii_case(trimmed))
}

fn format_validated_table_ident(
    engine: DbEngine,
    schema: Option<&str>,
    table: &str,
) -> KeelResult<(ValidatedIdent, String)> {
    let table_ident = ValidatedIdent::parse(engine, table, "Table")?;
    let q_table = table_ident.quote(engine)?;
    let trimmed_schema = schema.map_or("", str::trim);
    if trimmed_schema.is_empty() {
        if engine == DbEngine::Postgres {
            let q_schema = quote_ident_pg("public")?;
            return Ok((table_ident, format!("{q_schema}.{q_table}")));
        }
        return Ok((table_ident, q_table));
    }
    if matches!(engine, DbEngine::Sqlite | DbEngine::Libsql)
        && trimmed_schema.eq_ignore_ascii_case("main")
    {
        return Ok((table_ident, q_table));
    }
    let schema_ident = ValidatedIdent::parse(engine, trimmed_schema, "Schema")?;
    let q_schema = schema_ident.quote(engine)?;
    Ok((table_ident, format!("{q_schema}.{q_table}")))
}

/// Maps a typed [`DdlColumnType`] to the safe SQL type keyword for `engine`.
pub fn format_ddl_column_type(engine: DbEngine, col_type: DdlColumnType) -> KeelResult<String> {
    if engine == DbEngine::Redis {
        return Err(KeelError::new(
            "DB_UNSUPPORTED_ENGINE",
            "SQL column types are not supported for Redis.",
        ));
    }
    if let DdlColumnType::Varchar(0) = col_type {
        return Err(KeelError::new(
            "DB_INVALID_DDL",
            "VARCHAR length must be between 1 and 65535.",
        ));
    }

    let rendered = match (engine, col_type) {
        (DbEngine::Redis | DbEngine::Mongodb, _) => {
            return Err(KeelError::new(
                "DB_UNSUPPORTED_ENGINE",
                "SQL column types are not supported for this engine.",
            ))
        }
        (_, DdlColumnType::Varchar(len)) => format!("VARCHAR({len})"),
        (_, DdlColumnType::Text)
        | (
            DbEngine::Sqlite | DbEngine::Libsql,
            DdlColumnType::TimestampTz | DdlColumnType::Uuid | DdlColumnType::Jsonb,
        ) => "TEXT".to_string(),
        (DbEngine::Postgres | DbEngine::Sqlite | DbEngine::Libsql, DdlColumnType::Integer) => {
            "INTEGER".to_string()
        }
        (DbEngine::Mysql | DbEngine::Mariadb, DdlColumnType::Integer) => "INT".to_string(),
        (_, DdlColumnType::BigInt) => "BIGINT".to_string(),
        (DbEngine::Postgres | DbEngine::Sqlite | DbEngine::Libsql, DdlColumnType::Boolean) => {
            "BOOLEAN".to_string()
        }
        (DbEngine::Mysql | DbEngine::Mariadb, DdlColumnType::Boolean) => "TINYINT(1)".to_string(),
        (DbEngine::Postgres | DbEngine::Sqlite | DbEngine::Libsql, DdlColumnType::Numeric) => {
            "NUMERIC".to_string()
        }
        (DbEngine::Mysql | DbEngine::Mariadb, DdlColumnType::Numeric) => {
            "DECIMAL(18, 4)".to_string()
        }
        (DbEngine::Postgres, DdlColumnType::TimestampTz) => "TIMESTAMPTZ".to_string(),
        (DbEngine::Mysql | DbEngine::Mariadb, DdlColumnType::TimestampTz) => {
            "DATETIME(6)".to_string()
        }
        (DbEngine::Postgres, DdlColumnType::Uuid) => "UUID".to_string(),
        (DbEngine::Mysql | DbEngine::Mariadb, DdlColumnType::Uuid) => "CHAR(36)".to_string(),
        (DbEngine::Postgres, DdlColumnType::Jsonb) => "JSONB".to_string(),
        (DbEngine::Mysql | DbEngine::Mariadb, DdlColumnType::Jsonb) => "JSON".to_string(),
        (DbEngine::Postgres, DdlColumnType::Blob) => "BYTEA".to_string(),
        (
            DbEngine::Mysql | DbEngine::Mariadb | DbEngine::Sqlite | DbEngine::Libsql,
            DdlColumnType::Blob,
        ) => "BLOB".to_string(),
    };
    Ok(rendered)
}

/// Formats a typed [`DdlColumnDefault`] with strict engine-specific escaping.
pub fn format_ddl_column_default(
    engine: DbEngine,
    default: &DdlColumnDefault,
) -> KeelResult<Option<String>> {
    if engine == DbEngine::Redis {
        return Err(KeelError::new(
            "DB_UNSUPPORTED_ENGINE",
            "SQL column defaults are not supported for Redis.",
        ));
    }
    match default {
        DdlColumnDefault::None => Ok(None),
        DdlColumnDefault::Now => Ok(Some("CURRENT_TIMESTAMP".to_string())),
        DdlColumnDefault::UuidGen => match engine {
            DbEngine::Postgres => Ok(Some("gen_random_uuid()".to_string())),
            DbEngine::Mysql => Ok(Some("(UUID())".to_string())),
            DbEngine::Mariadb => Ok(Some("UUID()".to_string())),
            DbEngine::Sqlite | DbEngine::Libsql => {
                Ok(Some("(lower(hex(randomblob(16))))".to_string()))
            }
            DbEngine::Redis | DbEngine::Mongodb => Err(KeelError::new(
                "DB_UNSUPPORTED_ENGINE",
                "SQL column defaults are not supported for this engine.",
            )),
        },
        DdlColumnDefault::Bool(val) => match engine {
            DbEngine::Postgres | DbEngine::Mysql | DbEngine::Mariadb => {
                Ok(Some(if *val { "TRUE" } else { "FALSE" }.to_string()))
            }
            DbEngine::Sqlite | DbEngine::Libsql => {
                Ok(Some(if *val { "1" } else { "0" }.to_string()))
            }
            DbEngine::Redis | DbEngine::Mongodb => Err(KeelError::new(
                "DB_UNSUPPORTED_ENGINE",
                "SQL column defaults are not supported for this engine.",
            )),
        },
        DdlColumnDefault::Int(val) => Ok(Some(val.to_string())),
        DdlColumnDefault::Literal(raw) => {
            if raw.contains('\0') || raw.contains('\r') || raw.contains('\n') {
                return Err(KeelError::new(
                    "DB_INVALID_DDL",
                    "Default literal cannot contain NUL or newline characters.",
                ));
            }
            if raw.len() > MAX_LITERAL_DEFAULT_LEN {
                return Err(KeelError::new(
                    "DB_INVALID_DDL",
                    format!("Default literal exceeds {MAX_LITERAL_DEFAULT_LEN} bytes."),
                ));
            }
            let escaped = match engine {
                DbEngine::Postgres | DbEngine::Sqlite | DbEngine::Libsql => {
                    format!("'{}'", raw.replace('\'', "''"))
                }
                DbEngine::Mysql | DbEngine::Mariadb => {
                    format!("'{}'", raw.replace('\\', "\\\\").replace('\'', "''"))
                }
                DbEngine::Redis | DbEngine::Mongodb => {
                    return Err(KeelError::new(
                        "DB_UNSUPPORTED_ENGINE",
                        "SQL column defaults are not supported for this engine.",
                    ))
                }
            };
            Ok(Some(escaped))
        }
    }
}

/// Builds a validated `CREATE TABLE` statement for `engine`.
pub fn build_create_table_sql(engine: DbEngine, req: &CreateTableRequest) -> KeelResult<String> {
    if req.columns.is_empty() {
        return Err(KeelError::new(
            "DB_INVALID_DDL",
            "Table must define at least one column.",
        ));
    }

    let (_, fq_table) =
        format_validated_table_ident(engine, req.schema.as_deref(), &req.table_name)?;

    let mut seen_cols = HashSet::with_capacity(req.columns.len());
    let mut lines = Vec::with_capacity(req.columns.len() + 1);
    let mut pk_cols = Vec::new();

    for col in &req.columns {
        let col_ident = ValidatedIdent::parse(engine, &col.name, "Column")?;
        let key = col_ident.as_str().to_ascii_lowercase();
        if !seen_cols.insert(key) {
            return Err(KeelError::new(
                "DB_INVALID_DDL",
                format!("Duplicate column name '{}'.", col_ident.as_str()),
            ));
        }

        let q_col = col_ident.quote(engine)?;
        let sql_type = format_ddl_column_type(engine, col.column_type)?;
        let mut line = format!("    {q_col} {sql_type}");
        if col.is_primary_key || !col.nullable {
            line.push_str(" NOT NULL");
        }
        if let Some(def_sql) = format_ddl_column_default(engine, &col.default_value)? {
            line.push_str(" DEFAULT ");
            line.push_str(&def_sql);
        }
        if col.is_primary_key {
            pk_cols.push(q_col);
        }
        lines.push(line);
    }

    if !pk_cols.is_empty() {
        lines.push(format!("    PRIMARY KEY ({})", pk_cols.join(", ")));
    }

    let if_not_exists = if req.if_not_exists {
        "IF NOT EXISTS "
    } else {
        ""
    };
    Ok(format!(
        "CREATE TABLE {if_not_exists}{fq_table} (\n{}\n);",
        lines.join(",\n")
    ))
}

/// Builds a validated `TRUNCATE TABLE` (or SQLite `DELETE FROM`) statement for `engine`.
pub fn build_truncate_table_sql(
    engine: DbEngine,
    req: &TruncateTableRequest,
) -> KeelResult<String> {
    let (_, fq_table) = format_validated_table_ident(engine, Some(&req.schema), &req.table_name)?;
    match engine {
        DbEngine::Postgres => Ok(format!("TRUNCATE TABLE {fq_table} RESTART IDENTITY;")),
        DbEngine::Mysql | DbEngine::Mariadb => Ok(format!("TRUNCATE TABLE {fq_table};")),
        DbEngine::Sqlite | DbEngine::Libsql => Ok(format!("DELETE FROM {fq_table};")),
        DbEngine::Redis | DbEngine::Mongodb => Err(KeelError::new(
            "DB_UNSUPPORTED_ENGINE",
            "TRUNCATE TABLE SQL builder is not used for this engine.",
        )),
    }
}

/// Builds a validated `DROP TABLE` statement after verifying typed-name confirmation.
pub fn build_drop_table_sql(engine: DbEngine, req: &DropTableRequest) -> KeelResult<String> {
    let (table_ident, fq_table) =
        format_validated_table_ident(engine, Some(&req.schema), &req.table_name)?;
    if req.confirm_name.trim() != table_ident.as_str() {
        return Err(KeelError::new(
            "DB_CONFIRMATION_MISMATCH",
            format!(
                "Typed confirmation '{}' does not match table name '{}'.",
                req.confirm_name.trim(),
                table_ident.as_str()
            ),
        ));
    }
    match engine {
        DbEngine::Postgres => {
            let suffix = if req.cascade { " CASCADE" } else { "" };
            Ok(format!("DROP TABLE {fq_table}{suffix};"))
        }
        DbEngine::Mysql | DbEngine::Mariadb | DbEngine::Sqlite | DbEngine::Libsql => {
            Ok(format!("DROP TABLE {fq_table};"))
        }
        DbEngine::Redis | DbEngine::Mongodb => Err(KeelError::new(
            "DB_UNSUPPORTED_ENGINE",
            "DROP TABLE SQL builder is not used for this engine.",
        )),
    }
}

/// Builds a validated `CREATE DATABASE` statement for PostgreSQL or MySQL/MariaDB.
pub fn build_create_database_sql(
    engine: DbEngine,
    req: &CreateDatabaseRequest,
) -> KeelResult<String> {
    match engine {
        DbEngine::Sqlite | DbEngine::Libsql | DbEngine::Redis | DbEngine::Mongodb => {
            return Err(KeelError::new(
                "DB_UNSUPPORTED_ENGINE",
                "SQL CREATE DATABASE builder is only supported on PostgreSQL and MySQL/MariaDB.",
            ));
        }
        DbEngine::Postgres | DbEngine::Mysql | DbEngine::Mariadb => {}
    }

    let db_ident = ValidatedIdent::parse(engine, &req.database_name, "Database")?;
    if is_system_database(db_ident.as_str()) {
        return Err(KeelError::new(
            "DB_SYSTEM_PROTECTED",
            format!(
                "System database '{}' is protected and cannot be created or overwritten.",
                db_ident.as_str()
            ),
        ));
    }

    let q_db = db_ident.quote(engine)?;
    match engine {
        DbEngine::Postgres => Ok(format!("CREATE DATABASE {q_db};")),
        DbEngine::Mysql | DbEngine::Mariadb => {
            let ine = if req.if_not_exists {
                "IF NOT EXISTS "
            } else {
                ""
            };
            Ok(format!("CREATE DATABASE {ine}{q_db};"))
        }
        DbEngine::Sqlite | DbEngine::Libsql | DbEngine::Redis | DbEngine::Mongodb => {
            Err(KeelError::new(
                "DB_UNSUPPORTED_ENGINE",
                "SQL CREATE DATABASE builder is only supported on PostgreSQL and MySQL/MariaDB.",
            ))
        }
    }
}

/// Builds a validated `DROP DATABASE` statement after rejecting system databases and verifying confirmation.
pub fn build_drop_database_sql(engine: DbEngine, req: &DropDatabaseRequest) -> KeelResult<String> {
    match engine {
        DbEngine::Sqlite | DbEngine::Libsql | DbEngine::Redis | DbEngine::Mongodb => {
            return Err(KeelError::new(
                "DB_UNSUPPORTED_ENGINE",
                "SQL DROP DATABASE builder is only supported on PostgreSQL and MySQL/MariaDB.",
            ));
        }
        DbEngine::Postgres | DbEngine::Mysql | DbEngine::Mariadb => {}
    }

    let db_ident = ValidatedIdent::parse(engine, &req.database_name, "Database")?;
    if is_system_database(db_ident.as_str()) {
        return Err(KeelError::new(
            "DB_SYSTEM_PROTECTED",
            format!(
                "System database '{}' is protected and cannot be dropped.",
                db_ident.as_str()
            ),
        ));
    }
    if req.confirm_name.trim() != db_ident.as_str() {
        return Err(KeelError::new(
            "DB_CONFIRMATION_MISMATCH",
            format!(
                "Typed confirmation '{}' does not match database name '{}'.",
                req.confirm_name.trim(),
                db_ident.as_str()
            ),
        ));
    }

    let q_db = db_ident.quote(engine)?;
    Ok(format!("DROP DATABASE {q_db};"))
}

fn classify_ddl_error(op_label: &str, raw_err: &str) -> KeelError {
    let lower = raw_err.to_ascii_lowercase();
    if lower.contains("foreign key")
        || lower.contains("referenced by")
        || lower.contains("dependent objects")
        || lower.contains("use drop ... cascade")
    {
        return KeelError::with_detail(
            "DB_FOREIGN_KEY_CONSTRAINT",
            format!(
                "{op_label} blocked by a foreign key constraint referencing this table. Remove referencing rows/tables or use CASCADE."
            ),
            raw_err,
        );
    }
    if lower.contains("being accessed by other users") || lower.contains("currently open database")
    {
        return KeelError::with_detail(
            "DB_DATABASE_IN_USE",
            format!("{op_label} blocked because other sessions still hold open connections to this database."),
            raw_err,
        );
    }
    if lower.contains("already exists") {
        return KeelError::with_detail(
            "DB_ALREADY_EXISTS",
            format!("{op_label} failed because the target already exists."),
            raw_err,
        );
    }
    if lower.contains("does not exist")
        || lower.contains("unknown database")
        || lower.contains("unknown table")
        || lower.contains("no such table")
    {
        return KeelError::with_detail(
            "DB_NOT_FOUND",
            format!("{op_label} failed because the target was not found."),
            raw_err,
        );
    }
    KeelError::with_detail("DB_DDL_ERROR", format!("{op_label} failed."), raw_err)
}

async fn execute_ddl_statement(pool: &ActiveDbPool, sql: &str, op_label: &str) -> KeelResult<()> {
    let timeout = Duration::from_secs(DDL_TIMEOUT_SECS);
    let outcome = match pool {
        ActiveDbPool::Postgres(pg) => tokio::time::timeout(timeout, sqlx::query(sql).execute(pg))
            .await
            .map_err(|_| KeelError::new("DB_DDL_TIMEOUT", format!("{op_label} timed out.")))?
            .map(|_| ()),
        ActiveDbPool::Mysql(my) => tokio::time::timeout(timeout, sqlx::Executor::execute(my, sql))
            .await
            .map_err(|_| KeelError::new("DB_DDL_TIMEOUT", format!("{op_label} timed out.")))?
            .map(|_| ()),
        ActiveDbPool::Sqlite(sq) => tokio::time::timeout(timeout, sqlx::query(sql).execute(sq))
            .await
            .map_err(|_| KeelError::new("DB_DDL_TIMEOUT", format!("{op_label} timed out.")))?
            .map(|_| ()),
        ActiveDbPool::Libsql(client) => {
            return client.execute(sql, &[]).await.map(|_| ()).map_err(|err| {
                let raw = err.detail.unwrap_or(err.message);
                classify_ddl_error(op_label, &raw)
            });
        }
        ActiveDbPool::Redis(_) | ActiveDbPool::Mongodb(_) => {
            return Err(KeelError::new(
                "DB_UNSUPPORTED_ENGINE",
                "SQL DDL operations are not supported for this engine.",
            ))
        }
    };
    outcome.map_err(|err| classify_ddl_error(op_label, &err.to_string()))
}

/// Executes a validated `CREATE TABLE` DDL statement with bounded timeout.
pub async fn execute_create_table(
    pool: &ActiveDbPool,
    req: &CreateTableRequest,
) -> KeelResult<DdlExecutionResult> {
    if let ActiveDbPool::Mongodb(mongo) = pool {
        let coll_ident = ValidatedIdent::parse(DbEngine::Mongodb, &req.table_name, "Collection")?;
        let coll_name = coll_ident.as_str();
        let db_name = req.schema.as_deref().unwrap_or("");
        let statement =
            crate::databases::mongo_ops::create_collection(mongo, db_name, coll_name).await?;
        return Ok(DdlExecutionResult {
            statement,
            message: format!("Created collection '{coll_name}'."),
        });
    }
    let sql = build_create_table_sql(pool.engine(), req)?;
    let table_name = req.table_name.trim();
    execute_ddl_statement(pool, &sql, &format!("Create table '{table_name}'")).await?;
    Ok(DdlExecutionResult {
        statement: sql,
        message: format!("Created table '{table_name}'."),
    })
}

/// Executes a validated `TRUNCATE TABLE` (or SQLite `DELETE FROM`) statement with bounded timeout.
pub async fn execute_truncate_table(
    pool: &ActiveDbPool,
    req: &TruncateTableRequest,
) -> KeelResult<DdlExecutionResult> {
    if let ActiveDbPool::Mongodb(mongo) = pool {
        let coll_ident = ValidatedIdent::parse(DbEngine::Mongodb, &req.table_name, "Collection")?;
        let coll_name = coll_ident.as_str();
        let statement =
            crate::databases::mongo_ops::truncate_collection(mongo, &req.schema, coll_name).await?;
        return Ok(DdlExecutionResult {
            statement,
            message: format!("Truncated collection '{coll_name}'."),
        });
    }
    let sql = build_truncate_table_sql(pool.engine(), req)?;
    let table_name = req.table_name.trim();
    execute_ddl_statement(pool, &sql, &format!("Truncate table '{table_name}'")).await?;
    Ok(DdlExecutionResult {
        statement: sql,
        message: format!("Truncated table '{table_name}'."),
    })
}

/// Executes a validated `DROP TABLE` statement after typed-name confirmation.
pub async fn execute_drop_table(
    pool: &ActiveDbPool,
    req: &DropTableRequest,
) -> KeelResult<DdlExecutionResult> {
    if let ActiveDbPool::Mongodb(mongo) = pool {
        let coll_ident = ValidatedIdent::parse(DbEngine::Mongodb, &req.table_name, "Collection")?;
        let coll_name = coll_ident.as_str();
        if req.confirm_name.trim() != coll_name {
            return Err(KeelError::new(
                "DB_CONFIRMATION_MISMATCH",
                format!(
                    "Typed confirmation '{}' does not match collection name '{coll_name}'.",
                    req.confirm_name.trim()
                ),
            ));
        }
        let statement =
            crate::databases::mongo_ops::drop_collection(mongo, &req.schema, coll_name).await?;
        return Ok(DdlExecutionResult {
            statement,
            message: format!("Dropped collection '{coll_name}'."),
        });
    }
    let sql = build_drop_table_sql(pool.engine(), req)?;
    let table_name = req.table_name.trim();
    execute_ddl_statement(pool, &sql, &format!("Drop table '{table_name}'")).await?;
    Ok(DdlExecutionResult {
        statement: sql,
        message: format!("Dropped table '{table_name}'."),
    })
}

/// Executes a validated `CREATE DATABASE` statement with bounded timeout.
pub async fn execute_create_database(
    pool: &ActiveDbPool,
    req: &CreateDatabaseRequest,
) -> KeelResult<DdlExecutionResult> {
    if let ActiveDbPool::Mongodb(mongo) = pool {
        let db_ident = ValidatedIdent::parse(DbEngine::Mongodb, &req.database_name, "Database")?;
        let db_name = db_ident.as_str();
        let statement = crate::databases::mongo_ops::create_database(mongo, db_name).await?;
        return Ok(DdlExecutionResult {
            statement,
            message: format!("Created database '{db_name}'."),
        });
    }
    let engine = pool.engine();
    let sql = build_create_database_sql(engine, req)?;
    let db_name = req.database_name.trim();

    if engine == DbEngine::Postgres && req.if_not_exists {
        if let ActiveDbPool::Postgres(pg) = pool {
            let exists = tokio::time::timeout(
                Duration::from_secs(DDL_TIMEOUT_SECS),
                sqlx::query_scalar::<_, i32>("SELECT 1 FROM pg_database WHERE datname = $1")
                    .bind(db_name)
                    .fetch_optional(pg),
            )
            .await
            .map_err(|_| KeelError::new("DB_DDL_TIMEOUT", "Database existence check timed out."))?
            .map_err(|err| classify_ddl_error("Create database", &err.to_string()))?;
            if exists.is_some() {
                return Ok(DdlExecutionResult {
                    statement: sql,
                    message: format!("Database '{db_name}' already exists."),
                });
            }
        }
    }

    execute_ddl_statement(pool, &sql, &format!("Create database '{db_name}'")).await?;
    Ok(DdlExecutionResult {
        statement: sql,
        message: format!("Created database '{db_name}'."),
    })
}

/// Executes a validated `DROP DATABASE`, closing active SQL Console tab pools and switching away if needed.
pub async fn execute_drop_database(
    manager: &DatabaseManager,
    req: &DropDatabaseRequest,
) -> KeelResult<DropDatabaseResult> {
    let profile = manager
        .get_profile(&req.connection_id)
        .await
        .ok_or_else(|| {
            KeelError::new(
                "DB_NOT_FOUND",
                format!("Database connection '{}' was not found.", req.connection_id),
            )
        })?;

    let target_db = req.database_name.trim();

    if profile.engine == DbEngine::Mongodb {
        let db_ident = ValidatedIdent::parse(DbEngine::Mongodb, target_db, "Database")?;
        let validated_db = db_ident.as_str();
        if is_system_database(validated_db) {
            return Err(KeelError::new(
                "DB_SYSTEM_PROTECTED",
                format!("System database '{validated_db}' is protected and cannot be dropped."),
            ));
        }
        if req.confirm_name.trim() != validated_db {
            return Err(KeelError::new(
                "DB_CONFIRMATION_MISMATCH",
                format!(
                    "Typed confirmation '{}' does not match database name '{validated_db}'.",
                    req.confirm_name.trim()
                ),
            ));
        }

        manager
            .sql_sessions
            .clear_connection_pools(&req.connection_id)
            .await;

        let mut next_active_database: Option<String> = None;
        let pool = manager.get_pool(&req.connection_id).await?;
        let statement = match &*pool {
            ActiveDbPool::Mongodb(mongo) => {
                crate::databases::mongo_ops::drop_database(mongo, validated_db).await?
            }
            _ => {
                return Err(KeelError::new(
                    "DB_UNSUPPORTED_ENGINE",
                    "Expected MongoDB connection pool.",
                ))
            }
        };
        drop(pool);

        if profile.database.trim().eq_ignore_ascii_case(validated_db)
            && manager
                .switch_database(&req.connection_id, "admin")
                .await
                .is_ok()
        {
            next_active_database = Some("admin".to_string());
        }

        return Ok(DropDatabaseResult {
            statement,
            message: format!("Dropped database '{validated_db}'."),
            next_active_database,
        });
    }

    let sql = build_drop_database_sql(profile.engine, req)?;
    let target_db = req.database_name.trim();

    // Release cached SQL Console tab pools & pinned connections before dropping
    manager
        .sql_sessions
        .clear_connection_pools(&req.connection_id)
        .await;

    let mut next_active_database: Option<String> = None;
    let dropping_active_pg =
        profile.engine == DbEngine::Postgres && profile.database.trim() == target_db;
    if dropping_active_pg {
        let maintenance_db = if manager
            .switch_database(&req.connection_id, "postgres")
            .await
            .is_ok()
        {
            "postgres".to_string()
        } else {
            let _ = manager
                .switch_database(&req.connection_id, "template1")
                .await?;
            "template1".to_string()
        };
        next_active_database = Some(maintenance_db);
    }

    let pool = manager.get_pool(&req.connection_id).await?;
    let exec_res =
        execute_ddl_statement(&pool, &sql, &format!("Drop database '{target_db}'")).await;
    drop(pool);
    exec_res?;

    if matches!(profile.engine, DbEngine::Mysql | DbEngine::Mariadb)
        && profile.database.trim().eq_ignore_ascii_case(target_db)
        && manager
            .switch_database(&req.connection_id, "")
            .await
            .is_ok()
    {
        next_active_database = Some(String::new());
    }

    Ok(DropDatabaseResult {
        statement: sql,
        message: format!("Dropped database '{target_db}'."),
        next_active_database,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::DdlColumnSpec;

    #[test]
    fn constraint_kind_maps_catalog_values_and_preserves_unknown_as_other() {
        assert_eq!(
            ConstraintKind::from_catalog("PRIMARY KEY"),
            ConstraintKind::PrimaryKey
        );
        assert_eq!(
            ConstraintKind::from_catalog("p"),
            ConstraintKind::PrimaryKey
        );
        assert_eq!(
            ConstraintKind::from_catalog("UNIQUE"),
            ConstraintKind::Unique
        );
        assert_eq!(ConstraintKind::from_catalog("u"), ConstraintKind::Unique);
        assert_eq!(ConstraintKind::from_catalog("CHECK"), ConstraintKind::Check);
        assert_eq!(ConstraintKind::from_catalog("c"), ConstraintKind::Check);
        assert_eq!(
            ConstraintKind::from_catalog("FOREIGN KEY"),
            ConstraintKind::ForeignKey
        );
        assert_eq!(
            ConstraintKind::from_catalog("f"),
            ConstraintKind::ForeignKey
        );
        assert_eq!(ConstraintKind::from_catalog("x"), ConstraintKind::Exclusion);
        assert_eq!(
            ConstraintKind::from_catalog("TRIGGER"),
            ConstraintKind::Other("TRIGGER".to_string())
        );
        assert_eq!(ConstraintKind::PrimaryKey.label(), "PRIMARY KEY");
        assert_eq!(
            ConstraintKind::Other("CUSTOM".to_string()).label(),
            "CUSTOM"
        );
    }

    #[test]
    fn build_table_ddl_quotes_unicode_spaces_and_includes_constraints_and_fks() {
        let columns = vec![
            DbColumnDef {
                name: "order id".to_string(),
                data_type: "bigint".to_string(),
                nullable: false,
                is_primary_key: true,
                default_value: Some("nextval('seq')".to_string()),
            },
            DbColumnDef {
                name: "user_id".to_string(),
                data_type: "bigint".to_string(),
                nullable: false,
                is_primary_key: false,
                default_value: None,
            },
            DbColumnDef {
                name: "tenant_id".to_string(),
                data_type: "bigint".to_string(),
                nullable: false,
                is_primary_key: false,
                default_value: None,
            },
            DbColumnDef {
                name: "email".to_string(),
                data_type: "text".to_string(),
                nullable: true,
                is_primary_key: false,
                default_value: None,
            },
        ];

        let indexes = vec![
            DbIndexInfo {
                name: "orders_pkey".to_string(),
                columns: vec!["order id".to_string()],
                is_unique: true,
                is_primary: true,
                method: "btree".to_string(),
                predicate: None,
                definition: None,
            },
            DbIndexInfo {
                name: "idx_orders_lower_email".to_string(),
                columns: vec!["lower(email)".to_string()],
                is_unique: false,
                is_primary: false,
                method: "btree".to_string(),
                predicate: Some("email IS NOT NULL".to_string()),
                definition: None,
            },
        ];

        let foreign_keys = vec![DbForeignKeyInfo {
            name: "fk_orders_user_tenant".to_string(),
            columns: vec!["user_id".to_string(), "tenant_id".to_string()],
            referenced_schema: "auth".to_string(),
            referenced_table: "users".to_string(),
            referenced_columns: vec!["id".to_string(), "tenant_id".to_string()],
            on_delete: "CASCADE".to_string(),
            on_update: "NO ACTION".to_string(),
        }];

        let constraints = vec![
            DbConstraintInfo {
                name: "orders_pkey".to_string(),
                kind: ConstraintKind::PrimaryKey,
                columns: vec!["order id".to_string()],
                expression: None,
            },
            DbConstraintInfo {
                name: "chk_positive_user".to_string(),
                kind: ConstraintKind::Check,
                columns: vec!["user_id".to_string()],
                expression: Some("user_id > 0".to_string()),
            },
        ];

        let ddl = build_table_ddl(
            DbEngine::Postgres,
            "sales \"v2\"",
            "order items café",
            &columns,
            &indexes,
            &foreign_keys,
            &constraints,
        )
        .expect("build postgres ddl");

        assert!(ddl.contains(r#"CREATE TABLE "sales ""v2"""."order items café""#));
        assert!(ddl.contains(r#""order id" bigint NOT NULL DEFAULT nextval('seq')"#));
        assert!(ddl.contains(r#"CONSTRAINT "orders_pkey" PRIMARY KEY ("order id")"#));
        assert!(ddl.contains(r#"CONSTRAINT "chk_positive_user" CHECK (user_id > 0)"#));
        assert!(ddl.contains(
            r#"CONSTRAINT "fk_orders_user_tenant" FOREIGN KEY ("user_id", "tenant_id") REFERENCES "auth"."users" ("id", "tenant_id") ON DELETE CASCADE"#
        ));
        assert!(ddl.contains(
            r#"CREATE INDEX "idx_orders_lower_email" ON "sales ""v2"""."order items café" (lower(email)) WHERE email IS NOT NULL;"#
        ));
        assert!(!ddl.contains(r#"CREATE UNIQUE INDEX "orders_pkey""#));
    }

    #[test]
    fn build_table_ddl_uses_backticks_for_mysql() {
        let columns = vec![DbColumnDef {
            name: "id".to_string(),
            data_type: "bigint".to_string(),
            nullable: false,
            is_primary_key: true,
            default_value: None,
        }];
        let ddl = build_table_ddl(
            DbEngine::Mysql,
            "app_db",
            "users`v1",
            &columns,
            &[],
            &[],
            &[],
        )
        .expect("build mysql ddl");

        assert!(ddl.contains("CREATE TABLE `app_db`.`users``v1`"));
        assert!(ddl.contains("PRIMARY KEY (`id`)"));
    }

    #[test]
    fn build_create_table_sql_builds_safe_statements_for_all_sql_engines() {
        let req = CreateTableRequest {
            connection_id: "conn-1".to_string(),
            schema: Some("analytics".to_string()),
            table_name: "events".to_string(),
            if_not_exists: true,
            columns: vec![
                DdlColumnSpec {
                    name: "id".to_string(),
                    column_type: DdlColumnType::Uuid,
                    nullable: false,
                    is_primary_key: true,
                    default_value: DdlColumnDefault::UuidGen,
                },
                DdlColumnSpec {
                    name: "name".to_string(),
                    column_type: DdlColumnType::Varchar(120),
                    nullable: false,
                    is_primary_key: false,
                    default_value: DdlColumnDefault::Literal("O'Reilly\\test".to_string()),
                },
                DdlColumnSpec {
                    name: "active".to_string(),
                    column_type: DdlColumnType::Boolean,
                    nullable: false,
                    is_primary_key: false,
                    default_value: DdlColumnDefault::Bool(true),
                },
                DdlColumnSpec {
                    name: "retries".to_string(),
                    column_type: DdlColumnType::Integer,
                    nullable: false,
                    is_primary_key: false,
                    default_value: DdlColumnDefault::Int(0),
                },
                DdlColumnSpec {
                    name: "created_at".to_string(),
                    column_type: DdlColumnType::TimestampTz,
                    nullable: false,
                    is_primary_key: false,
                    default_value: DdlColumnDefault::Now,
                },
            ],
        };

        let pg = build_create_table_sql(DbEngine::Postgres, &req).expect("pg create table");
        assert!(pg.contains(r#"CREATE TABLE IF NOT EXISTS "analytics"."events""#));
        assert!(pg.contains(r#""id" UUID NOT NULL DEFAULT gen_random_uuid()"#));
        assert!(pg.contains(r#""name" VARCHAR(120) NOT NULL DEFAULT 'O''Reilly\test'"#));
        assert!(pg.contains(r#""active" BOOLEAN NOT NULL DEFAULT TRUE"#));
        assert!(pg.contains(r#""created_at" TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP"#));
        assert!(pg.contains(r#"PRIMARY KEY ("id")"#));

        let my = build_create_table_sql(DbEngine::Mysql, &req).expect("mysql create table");
        assert!(my.contains("CREATE TABLE IF NOT EXISTS `analytics`.`events`"));
        assert!(my.contains("`id` CHAR(36) NOT NULL DEFAULT (UUID())"));
        assert!(my.contains("`name` VARCHAR(120) NOT NULL DEFAULT 'O''Reilly\\\\test'"));
        assert!(my.contains("`active` TINYINT(1) NOT NULL DEFAULT TRUE"));

        let sq_req = CreateTableRequest {
            schema: Some("main".to_string()),
            ..req
        };
        let sq = build_create_table_sql(DbEngine::Sqlite, &sq_req).expect("sqlite create table");
        assert!(sq.contains(r#"CREATE TABLE IF NOT EXISTS "events""#));
        assert!(sq.contains(r#""active" BOOLEAN NOT NULL DEFAULT 1"#));
    }

    #[test]
    fn build_create_table_rejects_duplicates_empty_and_injection_inputs() {
        let dup_req = CreateTableRequest {
            connection_id: "c".to_string(),
            schema: None,
            table_name: "users".to_string(),
            if_not_exists: false,
            columns: vec![
                DdlColumnSpec {
                    name: "id".to_string(),
                    column_type: DdlColumnType::BigInt,
                    nullable: false,
                    is_primary_key: true,
                    default_value: DdlColumnDefault::None,
                },
                DdlColumnSpec {
                    name: "ID".to_string(),
                    column_type: DdlColumnType::Text,
                    nullable: true,
                    is_primary_key: false,
                    default_value: DdlColumnDefault::None,
                },
            ],
        };
        let dup_err = build_create_table_sql(DbEngine::Postgres, &dup_req).unwrap_err();
        assert_eq!(dup_err.code, "DB_INVALID_DDL");

        let empty_cols = CreateTableRequest {
            columns: vec![],
            ..dup_req.clone()
        };
        assert_eq!(
            build_create_table_sql(DbEngine::Postgres, &empty_cols)
                .unwrap_err()
                .code,
            "DB_INVALID_DDL"
        );

        let long_pg_name = "a".repeat(64);
        assert_eq!(
            ValidatedIdent::parse(DbEngine::Postgres, &long_pg_name, "Table")
                .unwrap_err()
                .code,
            "DB_INVALID_DDL"
        );
        assert!(ValidatedIdent::parse(DbEngine::Mysql, &long_pg_name, "Table").is_ok());
        assert_eq!(
            ValidatedIdent::parse(DbEngine::Mysql, &"b".repeat(65), "Table")
                .unwrap_err()
                .code,
            "DB_INVALID_DDL"
        );

        let nul_ident = ValidatedIdent::parse(DbEngine::Postgres, "bad\0name", "Table");
        assert_eq!(nul_ident.unwrap_err().code, "DB_INVALID_DDL");

        let bad_varchar = format_ddl_column_type(DbEngine::Postgres, DdlColumnType::Varchar(0));
        assert_eq!(bad_varchar.unwrap_err().code, "DB_INVALID_DDL");

        let bad_default = format_ddl_column_default(
            DbEngine::Postgres,
            &DdlColumnDefault::Literal("line1\nline2".to_string()),
        );
        assert_eq!(bad_default.unwrap_err().code, "DB_INVALID_DDL");
    }

    #[test]
    fn truncate_drop_and_database_ddl_enforce_engine_rules_and_system_guards() {
        let trunc = TruncateTableRequest {
            connection_id: "c".to_string(),
            schema: "public".to_string(),
            table_name: "orders".to_string(),
        };
        assert_eq!(
            build_truncate_table_sql(DbEngine::Postgres, &trunc).expect("pg trunc"),
            r#"TRUNCATE TABLE "public"."orders" RESTART IDENTITY;"#
        );
        assert_eq!(
            build_truncate_table_sql(DbEngine::Mysql, &trunc).expect("mysql trunc"),
            "TRUNCATE TABLE `public`.`orders`;"
        );
        assert_eq!(
            build_truncate_table_sql(DbEngine::Sqlite, &trunc).expect("sqlite trunc"),
            r#"DELETE FROM "public"."orders";"#
        );
        assert_eq!(
            build_truncate_table_sql(DbEngine::Redis, &trunc)
                .unwrap_err()
                .code,
            "DB_UNSUPPORTED_ENGINE"
        );

        let mismatch_drop = DropTableRequest {
            connection_id: "c".to_string(),
            schema: "public".to_string(),
            table_name: "orders".to_string(),
            confirm_name: "wrong".to_string(),
            cascade: true,
        };
        assert_eq!(
            build_drop_table_sql(DbEngine::Postgres, &mismatch_drop)
                .unwrap_err()
                .code,
            "DB_CONFIRMATION_MISMATCH"
        );
        let ok_drop = DropTableRequest {
            confirm_name: "orders".to_string(),
            ..mismatch_drop
        };
        assert_eq!(
            build_drop_table_sql(DbEngine::Postgres, &ok_drop).expect("pg drop cascade"),
            r#"DROP TABLE "public"."orders" CASCADE;"#
        );

        for sys_db in [
            "postgres",
            "PostgreS",
            "template0",
            "template1",
            "mysql",
            "information_schema",
            "performance_schema",
            "sys",
        ] {
            let err = build_drop_database_sql(
                DbEngine::Postgres,
                &DropDatabaseRequest {
                    connection_id: "c".to_string(),
                    database_name: sys_db.to_string(),
                    confirm_name: sys_db.to_string(),
                },
            )
            .unwrap_err();
            assert_eq!(err.code, "DB_SYSTEM_PROTECTED");
        }

        assert_eq!(
            build_create_database_sql(
                DbEngine::Sqlite,
                &CreateDatabaseRequest {
                    connection_id: "c".to_string(),
                    database_name: "app".to_string(),
                    if_not_exists: false,
                }
            )
            .unwrap_err()
            .code,
            "DB_UNSUPPORTED_ENGINE"
        );

        assert_eq!(
            build_create_database_sql(
                DbEngine::Mysql,
                &CreateDatabaseRequest {
                    connection_id: "c".to_string(),
                    database_name: "keel_app".to_string(),
                    if_not_exists: true,
                }
            )
            .expect("mysql create db"),
            "CREATE DATABASE IF NOT EXISTS `keel_app`;"
        );
    }
}
