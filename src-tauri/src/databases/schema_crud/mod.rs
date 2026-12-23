mod csv;
mod ddl;
mod inspector;
mod metadata;
mod mutations;
mod pool;
mod query;

use crate::contracts::DbEngine;
use crate::databases::libsql_http::LibsqlClient;
use crate::databases::mongo_ops::MongoPool;
use serde::{Deserialize, Serialize};
use sqlx::{MySqlPool, PgPool, SqlitePool};

pub use csv::{
    escape_csv_field, export_table_csv, format_csv_rfc4180, DbCsvExportResult,
    DEFAULT_CSV_EXPORT_LIMIT, MAX_CSV_EXPORT_LIMIT,
};
pub use ddl::{
    build_create_database_sql, build_create_table_sql, build_drop_database_sql,
    build_drop_table_sql, build_table_ddl, build_truncate_table_sql, execute_create_database,
    execute_create_table, execute_drop_database, execute_drop_table, execute_truncate_table,
    format_ddl_column_default, format_ddl_column_type, is_system_database, ValidatedIdent,
};
pub use inspector::inspect_table_structure;
pub(crate) use metadata::match_dollar_tag;
pub use metadata::{
    get_table_structure, list_tables, quote_ident_mysql, quote_ident_pg, quote_ident_sqlite,
    validate_where_clause,
};
pub use mutations::{delete_row, delete_rows_bulk, insert_row, update_row, MAX_BULK_DELETE_ROWS};
pub use pool::{connect_pool, ping_pool, validate_and_load_ca_cert};
pub use query::{query_rows, scan_redis_keys};

/// Sort direction for paginated table browsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SortDirection {
    Asc,
    Desc,
}

/// Paginated row query request for a table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbRowQueryRequest {
    pub schema: String,
    pub table: String,
    pub where_clause: Option<String>,
    pub sort_column: Option<String>,
    pub sort_direction: Option<SortDirection>,
    pub limit: u32,
    pub offset: u32,
}

/// Active database connection pool/client handle managed by `DatabaseManager`.
pub enum ActiveDbPool {
    Postgres(PgPool),
    Mysql(MySqlPool),
    Sqlite(SqlitePool),
    Libsql(LibsqlClient),
    Mongodb(MongoPool),
    Redis(redis::Client),
}

impl ActiveDbPool {
    pub fn engine(&self) -> DbEngine {
        match self {
            Self::Postgres(_) => DbEngine::Postgres,
            Self::Mysql(_) => DbEngine::Mysql,
            Self::Sqlite(_) => DbEngine::Sqlite,
            Self::Libsql(_) => DbEngine::Libsql,
            Self::Mongodb(_) => DbEngine::Mongodb,
            Self::Redis(_) => DbEngine::Redis,
        }
    }

    pub async fn close(self) {
        match self {
            Self::Postgres(pool) => pool.close().await,
            Self::Mysql(pool) => pool.close().await,
            Self::Sqlite(pool) => pool.close().await,
            Self::Libsql(_) | Self::Mongodb(_) | Self::Redis(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{
        CreateTableRequest, DbCellValue, DbColumnDef, DdlColumnDefault, DdlColumnSpec,
        DdlColumnType, DropTableRequest, TruncateTableRequest,
    };
    use sqlx::sqlite::SqlitePoolOptions;
    use std::collections::HashMap;

    async fn setup_sqlite_memory() -> Result<ActiveDbPool, Box<dyn std::error::Error>> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?;

        sqlx::query(
            r"
            CREATE TABLE users (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                email TEXT,
                active BOOLEAN NOT NULL DEFAULT 1,
                score REAL
            )
            ",
        )
        .execute(&pool)
        .await?;

        sqlx::query(
            r"
            CREATE TABLE audit_log (
                event TEXT NOT NULL,
                payload TEXT
            )
            ",
        )
        .execute(&pool)
        .await?;

        Ok(ActiveDbPool::Sqlite(pool))
    }

    #[tokio::test]
    async fn sqlite_parameterized_crud_and_injection_safety(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let pool = setup_sqlite_memory().await?;

        let tables = list_tables(&pool).await?;
        assert_eq!(tables.len(), 2);
        let users_meta = tables.iter().find(|t| t.name == "users");
        let audit_meta = tables.iter().find(|t| t.name == "audit_log");
        assert!(users_meta.is_some_and(|t| t.has_primary_key));
        assert!(audit_meta.is_some_and(|t| !t.has_primary_key));

        // Parameterized INSERT with SQL injection payload + explicit NULL + bool
        let mut new_row = HashMap::new();
        new_row.insert(
            "name".to_string(),
            DbCellValue::String("Alice'); DROP TABLE users; --".to_string()),
        );
        new_row.insert("email".to_string(), DbCellValue::Null);
        new_row.insert("active".to_string(), DbCellValue::Bool(true));
        new_row.insert("score".to_string(), DbCellValue::Float(98.5));

        let inserted = insert_row(&pool, "main", "users", &new_row).await?;
        assert_eq!(inserted, 1);

        // Query back and verify table is intact and value stored verbatim
        let page = query_rows(
            &pool,
            &DbRowQueryRequest {
                schema: "main".to_string(),
                table: "users".to_string(),
                where_clause: None,
                sort_column: Some("id".to_string()),
                sort_direction: Some(SortDirection::Asc),
                limit: 50,
                offset: 0,
            },
        )
        .await?;

        assert_eq!(page.total_count, 1);
        assert!(page.has_primary_key);
        assert_eq!(page.rows.len(), 1);
        assert_eq!(
            page.rows[0].get("name"),
            Some(&DbCellValue::String(
                "Alice'); DROP TABLE users; --".to_string()
            ))
        );
        assert_eq!(page.rows[0].get("email"), Some(&DbCellValue::Null));
        assert_eq!(page.rows[0].get("active"), Some(&DbCellValue::Bool(true)));

        // Parameterized UPDATE via primary key
        let mut pks = HashMap::new();
        pks.insert("id".to_string(), DbCellValue::Int(1));
        let mut updates = HashMap::new();
        updates.insert(
            "email".to_string(),
            DbCellValue::String("alice@keel.dev".to_string()),
        );
        updates.insert("active".to_string(), DbCellValue::Bool(false));

        let updated = update_row(&pool, "main", "users", &pks, &updates).await?;
        assert_eq!(updated, 1);

        let after_update = query_rows(
            &pool,
            &DbRowQueryRequest {
                schema: "main".to_string(),
                table: "users".to_string(),
                where_clause: Some("active = 0".to_string()),
                sort_column: None,
                sort_direction: None,
                limit: 50,
                offset: 0,
            },
        )
        .await?;
        assert_eq!(after_update.total_count, 1);
        assert_eq!(
            after_update.rows[0].get("email"),
            Some(&DbCellValue::String("alice@keel.dev".to_string()))
        );
        assert_eq!(
            after_update.rows[0].get("active"),
            Some(&DbCellValue::Bool(false))
        );

        // Parameterized DELETE via primary key
        let deleted = delete_row(&pool, "main", "users", &pks).await?;
        assert_eq!(deleted, 1);

        let after_delete = query_rows(
            &pool,
            &DbRowQueryRequest {
                schema: "main".to_string(),
                table: "users".to_string(),
                where_clause: None,
                sort_column: None,
                sort_direction: None,
                limit: 50,
                offset: 0,
            },
        )
        .await?;
        assert_eq!(after_delete.total_count, 0);

        pool.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn rejects_update_and_delete_on_table_without_primary_key(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let pool = setup_sqlite_memory().await?;

        let mut pks = HashMap::new();
        pks.insert("event".to_string(), DbCellValue::String("boot".to_string()));
        let mut updates = HashMap::new();
        updates.insert("payload".to_string(), DbCellValue::String("v2".to_string()));

        let update_err = update_row(&pool, "main", "audit_log", &pks, &updates).await;
        assert!(matches!(update_err, Err(ref e) if e.code == "DB_READ_ONLY_NO_PK"));

        let delete_err = delete_row(&pool, "main", "audit_log", &pks).await;
        assert!(matches!(delete_err, Err(ref e) if e.code == "DB_READ_ONLY_NO_PK"));

        pool.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn invalid_where_filter_returns_structured_syntax_error(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let pool = setup_sqlite_memory().await?;

        let stacked = query_rows(
            &pool,
            &DbRowQueryRequest {
                schema: "main".to_string(),
                table: "users".to_string(),
                where_clause: Some("1=1; DROP TABLE users".to_string()),
                sort_column: None,
                sort_direction: None,
                limit: 25,
                offset: 0,
            },
        )
        .await;
        assert!(matches!(stacked, Err(ref e) if e.code == "DB_QUERY_SYNTAX_ERROR"));

        let bad_syntax = query_rows(
            &pool,
            &DbRowQueryRequest {
                schema: "main".to_string(),
                table: "users".to_string(),
                where_clause: Some("id === ???".to_string()),
                sort_column: None,
                sort_direction: None,
                limit: 25,
                offset: 0,
            },
        )
        .await;
        assert!(matches!(bad_syntax, Err(ref e) if e.code == "DB_QUERY_SYNTAX_ERROR"));

        pool.close().await;
        Ok(())
    }

    #[test]
    fn formats_rfc4180_csv_with_commas_quotes_newlines_and_nulls() {
        let cols = vec![
            DbColumnDef {
                name: "id".to_string(),
                data_type: "integer".to_string(),
                nullable: false,
                is_primary_key: true,
                default_value: None,
            },
            DbColumnDef {
                name: "bio".to_string(),
                data_type: "text".to_string(),
                nullable: true,
                is_primary_key: false,
                default_value: None,
            },
            DbColumnDef {
                name: "active".to_string(),
                data_type: "boolean".to_string(),
                nullable: false,
                is_primary_key: false,
                default_value: None,
            },
            DbColumnDef {
                name: "notes".to_string(),
                data_type: "text".to_string(),
                nullable: true,
                is_primary_key: false,
                default_value: None,
            },
        ];

        let mut row1 = HashMap::new();
        row1.insert("id".to_string(), DbCellValue::Int(1));
        row1.insert(
            "bio".to_string(),
            DbCellValue::String("Hello, \"Keel\"\nLine 2".to_string()),
        );
        row1.insert("active".to_string(), DbCellValue::Bool(true));
        row1.insert("notes".to_string(), DbCellValue::Null);

        let csv = format_csv_rfc4180(&cols, &[row1]);
        assert_eq!(
            csv,
            "id,bio,active,notes\r\n1,\"Hello, \"\"Keel\"\"\nLine 2\",true,"
        );
    }

    #[test]
    fn csv_guards_spreadsheet_formula_injection() {
        assert_eq!(escape_csv_field("=SUM(A1:A2)"), "'=SUM(A1:A2)");
        assert_eq!(
            escape_csv_field("+cmd|' /C calc'!A0"),
            "'+cmd|' /C calc'!A0"
        );
        assert_eq!(escape_csv_field("-2+3"), "'-2+3");
        assert_eq!(escape_csv_field("@SUM(1+1)"), "'@SUM(1+1)");
        assert_eq!(escape_csv_field("=1,2"), "\"'=1,2\"");
        assert_eq!(escape_csv_field("safe_value"), "safe_value");
    }

    #[tokio::test]
    async fn export_table_csv_reports_exact_counts_and_truncation(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let pool = setup_sqlite_memory().await?;
        for i in 1..=12_i64 {
            let mut row = HashMap::new();
            row.insert(
                "name".to_string(),
                DbCellValue::String(format!("=user_{i}")),
            );
            row.insert("email".to_string(), DbCellValue::Null);
            row.insert("active".to_string(), DbCellValue::Bool(true));
            row.insert("score".to_string(), DbCellValue::Float(1.5));
            let _ = insert_row(&pool, "main", "users", &row).await?;
        }

        let capped = export_table_csv(&pool, "main", "users", None, None, None, Some(5)).await?;
        assert_eq!(capped.exported_rows, 5);
        assert_eq!(capped.total_rows, 12);
        assert!(capped.truncated);
        assert!(capped.csv.contains("'=user_1"));

        let full = export_table_csv(&pool, "main", "users", None, None, None, None).await?;
        assert_eq!(full.exported_rows, 12);
        assert_eq!(full.total_rows, 12);
        assert!(!full.truncated);

        pool.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn sqlite_ddl_lifecycle_create_truncate_drop_and_fk_error(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?;
        sqlx::query("PRAGMA foreign_keys = ON;")
            .execute(&pool)
            .await?;
        let active_pool = ActiveDbPool::Sqlite(pool);

        // 1. Create table via typed DDL request
        let created = execute_create_table(
            &active_pool,
            &CreateTableRequest {
                connection_id: "sqlite-mem".to_string(),
                schema: Some("main".to_string()),
                table_name: "projects".to_string(),
                if_not_exists: false,
                columns: vec![
                    DdlColumnSpec {
                        name: "id".to_string(),
                        column_type: DdlColumnType::Integer,
                        nullable: false,
                        is_primary_key: true,
                        default_value: DdlColumnDefault::None,
                    },
                    DdlColumnSpec {
                        name: "title".to_string(),
                        column_type: DdlColumnType::Varchar(80),
                        nullable: false,
                        is_primary_key: false,
                        default_value: DdlColumnDefault::Literal("untitled".to_string()),
                    },
                    DdlColumnSpec {
                        name: "active".to_string(),
                        column_type: DdlColumnType::Boolean,
                        nullable: false,
                        is_primary_key: false,
                        default_value: DdlColumnDefault::Bool(true),
                    },
                ],
            },
        )
        .await?;
        assert!(created.statement.contains(r#"CREATE TABLE "projects""#));

        let tables = list_tables(&active_pool).await?;
        assert!(tables
            .iter()
            .any(|t| t.name == "projects" && t.has_primary_key));

        // 2. Insert rows, then Truncate via DELETE FROM
        let mut row = HashMap::new();
        row.insert("id".to_string(), DbCellValue::Int(1));
        row.insert("title".to_string(), DbCellValue::String("Keel".to_string()));
        row.insert("active".to_string(), DbCellValue::Bool(true));
        let _ = insert_row(&active_pool, "main", "projects", &row).await?;

        let truncated = execute_truncate_table(
            &active_pool,
            &TruncateTableRequest {
                connection_id: "sqlite-mem".to_string(),
                schema: "main".to_string(),
                table_name: "projects".to_string(),
            },
        )
        .await?;
        assert_eq!(truncated.statement, r#"DELETE FROM "projects";"#);

        let page_after_truncate = query_rows(
            &active_pool,
            &DbRowQueryRequest {
                schema: "main".to_string(),
                table: "projects".to_string(),
                where_clause: None,
                sort_column: None,
                sort_direction: None,
                limit: 50,
                offset: 0,
            },
        )
        .await?;
        assert_eq!(page_after_truncate.total_count, 0);

        // 3. Foreign key failure surfaces structured DB_FOREIGN_KEY_CONSTRAINT
        let _ = insert_row(&active_pool, "main", "projects", &row).await?;
        if let ActiveDbPool::Sqlite(ref sq) = active_pool {
            sqlx::query(
                r"CREATE TABLE tasks (id INTEGER PRIMARY KEY, project_id INTEGER NOT NULL REFERENCES projects(id));",
            )
            .execute(sq)
            .await?;
            sqlx::query("INSERT INTO tasks (id, project_id) VALUES (1, 1);")
                .execute(sq)
                .await?;
        }
        let fk_err = execute_truncate_table(
            &active_pool,
            &TruncateTableRequest {
                connection_id: "sqlite-mem".to_string(),
                schema: "main".to_string(),
                table_name: "projects".to_string(),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(fk_err.code, "DB_FOREIGN_KEY_CONSTRAINT");

        // 4. Drop child then parent with typed-name confirmation
        let _ = execute_drop_table(
            &active_pool,
            &DropTableRequest {
                connection_id: "sqlite-mem".to_string(),
                schema: "main".to_string(),
                table_name: "tasks".to_string(),
                confirm_name: "tasks".to_string(),
                cascade: false,
            },
        )
        .await?;
        let dropped = execute_drop_table(
            &active_pool,
            &DropTableRequest {
                connection_id: "sqlite-mem".to_string(),
                schema: "main".to_string(),
                table_name: "projects".to_string(),
                confirm_name: "projects".to_string(),
                cascade: false,
            },
        )
        .await?;
        assert_eq!(dropped.statement, r#"DROP TABLE "projects";"#);

        let remaining = list_tables(&active_pool).await?;
        assert_eq!(remaining.len(), 0);

        active_pool.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn delete_rows_bulk_commits_atomically_and_rolls_back_on_partial_failure(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let pool = setup_sqlite_memory().await?;
        if let ActiveDbPool::Sqlite(ref sq) = pool {
            sqlx::query(
                r"
                CREATE TRIGGER prevent_delete_protected
                BEFORE DELETE ON users
                WHEN OLD.email = 'protected@keel.dev'
                BEGIN
                    SELECT RAISE(ABORT, 'protected row cannot be deleted');
                END;
                ",
            )
            .execute(sq)
            .await?;
        }

        for (name, email) in [
            ("Alice", "alice@keel.dev"),
            ("Bob", "protected@keel.dev"),
            ("Charlie", "charlie@keel.dev"),
        ] {
            let mut row = HashMap::new();
            row.insert("name".to_string(), DbCellValue::String(name.to_string()));
            row.insert("email".to_string(), DbCellValue::String(email.to_string()));
            row.insert("active".to_string(), DbCellValue::Bool(true));
            let _ = insert_row(&pool, "main", "users", &row).await?;
        }

        // Partial failure (row id=2 triggers ABORT) MUST roll back row id=1 too
        let mut pk1 = HashMap::new();
        pk1.insert("id".to_string(), DbCellValue::Int(1));
        let mut pk2 = HashMap::new();
        pk2.insert("id".to_string(), DbCellValue::Int(2));
        let mut pk3 = HashMap::new();
        pk3.insert("id".to_string(), DbCellValue::Int(3));

        let err = delete_rows_bulk(&pool, "main", "users", &[pk1.clone(), pk2.clone()]).await;
        assert!(matches!(err, Err(ref e) if e.code == "DB_DELETE_FAILED"));

        let after_rollback = query_rows(
            &pool,
            &DbRowQueryRequest {
                schema: "main".to_string(),
                table: "users".to_string(),
                where_clause: None,
                sort_column: Some("id".to_string()),
                sort_direction: Some(SortDirection::Asc),
                limit: 50,
                offset: 0,
            },
        )
        .await?;
        assert_eq!(after_rollback.total_count, 3);

        // Valid bulk delete of rows 1 and 3 commits atomically
        let deleted = delete_rows_bulk(&pool, "main", "users", &[pk1, pk3]).await?;
        assert_eq!(deleted, 2);

        let after_commit = query_rows(
            &pool,
            &DbRowQueryRequest {
                schema: "main".to_string(),
                table: "users".to_string(),
                where_clause: None,
                sort_column: None,
                sort_direction: None,
                limit: 50,
                offset: 0,
            },
        )
        .await?;
        assert_eq!(after_commit.total_count, 1);
        assert_eq!(
            after_commit.rows[0].get("email"),
            Some(&DbCellValue::String("protected@keel.dev".to_string()))
        );

        pool.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn delete_rows_bulk_rejects_limit_exceeded_and_missing_pk(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let pool = setup_sqlite_memory().await?;

        // > 500 rows rejected with DB_BULK_LIMIT_EXCEEDED
        let too_many: Vec<HashMap<String, DbCellValue>> = (1..=501_i64)
            .map(|id| {
                let mut m = HashMap::new();
                m.insert("id".to_string(), DbCellValue::Int(id));
                m
            })
            .collect();
        let limit_err = delete_rows_bulk(&pool, "main", "users", &too_many).await;
        assert!(matches!(limit_err, Err(ref e) if e.code == "DB_BULK_LIMIT_EXCEEDED"));

        // Table without PK rejected with DB_NO_PRIMARY_KEY
        let mut no_pk_row = HashMap::new();
        no_pk_row.insert("event".to_string(), DbCellValue::String("boot".to_string()));
        let no_pk_err = delete_rows_bulk(&pool, "main", "audit_log", &[no_pk_row]).await;
        assert!(matches!(no_pk_err, Err(ref e) if e.code == "DB_NO_PRIMARY_KEY"));

        pool.close().await;
        Ok(())
    }
}
