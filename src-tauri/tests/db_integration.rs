#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration test assertions and test helpers"
)]

mod common;

use common::bench::{run_mysql_benchmarks, run_postgres_benchmarks, run_sqlite_benchmarks};
use common::{
    env_opt, mysql_test_url, new_test_manager, pg_test_url, redis_test_url,
    register_and_connect_sqlite_file, register_and_connect_uri, sql_req, unique_ident,
    with_mysql_table, with_pg_schema, TempDirGuard, TestResult, BENCH_TIMEOUT, TEST_TIMEOUT,
};
use keel_lib::contracts::{
    CreateTableRequest, DbCellValue, DbEngine, DdlColumnDefault, DdlColumnSpec, DdlColumnType,
    DropTableRequest, ExplainMode, SaveSqlSnippetInput, SqlExecutionStatus, TruncateTableRequest,
};
use keel_lib::databases::import::{
    import_csv_on_pool, import_sql_reader_on_pool, preview_csv_file, CsvColumnMapping,
    CsvImportRequest, ImportCommitMode, ImportProgress, ImportProgressSink, SqlImportRequest,
};
use keel_lib::databases::schema_crud::{
    delete_rows_bulk, execute_create_table, execute_drop_table, execute_truncate_table,
    export_table_csv, insert_row, inspect_table_structure, list_tables, query_rows,
    quote_ident_mysql, quote_ident_pg, update_row, ActiveDbPool, DbRowQueryRequest, SortDirection,
};
use keel_lib::databases::secrets::{
    parse_connection_uri, redact_connection_uri, redact_secret_text,
};
use keel_lib::databases::sql_console::{
    clamp_row_limit, clamp_timeout_secs, execute_sql_in_tab, explain_sql_in_tab,
    list_databases_for_connection, RecordHistoryInput, SqlExplainRequest, TxMode, MAX_RESULT_SETS,
    MAX_SQL_ROW_LIMIT,
};
use secrecy::ExposeSecret;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::io::BufReader;
use tokio_util::sync::CancellationToken;

fn assert_non_null_decoded(cell: &DbCellValue, col_name: &str) {
    assert_ne!(
        cell,
        &DbCellValue::Null,
        "column '{col_name}' must not silently decode as NULL"
    );
    if let DbCellValue::String(s) = cell {
        assert!(
            !s.starts_with("<unsupported:"),
            "column '{col_name}' decoded as unsupported: {s}"
        );
    }
}

// ============================================================================
// 1. Offline Integration Tests (run by default in `cargo test`)
// ============================================================================

#[tokio::test]
async fn offline_manager_sqlite_session_isolation_tx_limits_history_and_snippets() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-offline-sql")?;
        let mgr = new_test_manager(dir.path());
        let db_file = dir.path().join("studio.sqlite");
        let profile = register_and_connect_sqlite_file(&mgr, &db_file, "Offline Studio").await?;

        // Seed table via tab-1
        let setup = execute_sql_in_tab(
            &mgr,
            sql_req(
                "tab-1",
                &profile.id,
                None,
                "CREATE TABLE ledger (id INTEGER PRIMARY KEY, label TEXT NOT NULL, val INT NOT NULL);",
            ),
        )
        .await?;
        assert!(setup.error.is_none());

        // Cross-statement BEGIN ... COMMIT on pinned tab-1 connection
        let begin_res = execute_sql_in_tab(
            &mgr,
            sql_req(
                "tab-1",
                &profile.id,
                None,
                "BEGIN; INSERT INTO ledger VALUES (1, 'pinned', 10);",
            ),
        )
        .await?;
        assert!(begin_res.error.is_none());

        let commit_res = execute_sql_in_tab(
            &mgr,
            sql_req(
                "tab-1",
                &profile.id,
                None,
                "INSERT INTO ledger VALUES (2, 'committed', 20); COMMIT;",
            ),
        )
        .await?;
        assert!(commit_res.error.is_none());

        // TxMode::Transaction rolls back first statement when second fails
        let mut failing_tx = sql_req(
            "tab-1",
            &profile.id,
            None,
            "INSERT INTO ledger VALUES (3, 'rolled_back', 30); INSERT INTO missing_tbl VALUES (1);",
        );
        failing_tx.tx_mode = TxMode::Transaction;
        let tx_err = execute_sql_in_tab(&mgr, failing_tx).await?;
        assert!(tx_err.error.is_some());

        // Tab isolation: tab-2 switching DB context does not affect tab-1
        mgr.sql_sessions
            .upsert_session("tab-1", &profile.id, Some("main".to_string()))
            .await;
        let use_res =
            execute_sql_in_tab(&mgr, sql_req("tab-2", &profile.id, None, "USE analytics;"))
                .await?;
        assert!(use_res.switched_database);
        assert_eq!(
            mgr.sql_sessions
                .get_session("tab-1")
                .await
                .and_then(|s| s.db_name),
            Some("main".to_string())
        );

        // Row limit & truncation
        let mut insert_more = String::new();
        for i in 10..=25 {
            use std::fmt::Write as _;
            let _ = writeln!(
                insert_more,
                "INSERT INTO ledger VALUES ({i}, 'r_{i}', {i});"
            );
        }
        let seed_more = execute_sql_in_tab(&mgr, sql_req("tab-1", &profile.id, None, &insert_more))
            .await?;
        assert!(seed_more.error.is_none());

        let mut capped = sql_req(
            "tab-1",
            &profile.id,
            None,
            "SELECT id, label, val FROM ledger ORDER BY id;",
        );
        capped.row_limit = Some(5);
        let capped_res = execute_sql_in_tab(&mgr, capped).await?;
        assert_eq!(capped_res.rows.len(), 5);
        assert!(capped_res.truncated);

        // Multi-result set cap at MAX_RESULT_SETS
        let twelve = (1..=12)
            .map(|i| format!("SELECT {i} AS n;"))
            .collect::<Vec<_>>()
            .join(" ");
        let multi_res = execute_sql_in_tab(&mgr, sql_req("tab-1", &profile.id, None, &twelve)).await?;
        assert_eq!(multi_res.results.len(), MAX_RESULT_SETS);
        assert!(multi_res.results_truncated);

        // History + Snippet persistence
        let hist = mgr
            .sql_history
            .record_execution(RecordHistoryInput {
                connection_id: &profile.id,
                db_name: Some("main".to_string()),
                sql: "SELECT COUNT(*) FROM ledger;",
                duration_ms: 4,
                status: SqlExecutionStatus::Success,
                row_count: Some(1),
                affected_rows: None,
                error: None,
            })
            .await?;
        assert_ne!(hist.id, "");
        let listed = mgr.sql_history.list_history(&profile.id, Some("ledger"), None).await;
        assert_eq!(listed.len(), 1);

        let snippet = mgr
            .sql_history
            .save_snippet(SaveSqlSnippetInput {
                id: None,
                name: "Ledger count".to_string(),
                sql: "SELECT COUNT(*) FROM ledger;".to_string(),
                description: Some("Integration test snippet".to_string()),
                connection_id: Some(profile.id.clone()),
                engine: Some(DbEngine::Sqlite),
            })
            .await?;
        assert_eq!(mgr.sql_history.list_snippets(Some(&profile.id), None).await.len(), 1);
        assert!(mgr.sql_history.delete_snippet(&snippet.id).await?);

        mgr.sql_sessions.close_tab("tab-1").await;
        mgr.sql_sessions.close_tab("tab-2").await;
        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn offline_sqlite_schema_crud_ddl_explain_and_csv_export() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-offline-crud")?;
        let mgr = new_test_manager(dir.path());
        let db_file = dir.path().join("crud.sqlite");
        let profile = register_and_connect_sqlite_file(&mgr, &db_file, "Offline CRUD").await?;
        let pool = mgr.get_pool(&profile.id).await?;

        let created = execute_create_table(
            &pool,
            &CreateTableRequest {
                connection_id: profile.id.clone(),
                schema: Some("main".to_string()),
                table_name: "widgets".to_string(),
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
                        name: "name".to_string(),
                        column_type: DdlColumnType::Text,
                        nullable: false,
                        is_primary_key: false,
                        default_value: DdlColumnDefault::None,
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
        assert!(created.statement.contains("CREATE TABLE"));

        for (id, name) in [(1, "=HYPERLINK(\"http://bad\")"), (2, "gear"), (3, "bolt")] {
            let mut row = HashMap::new();
            row.insert("id".to_string(), DbCellValue::Int(id));
            row.insert("name".to_string(), DbCellValue::String(name.to_string()));
            row.insert("active".to_string(), DbCellValue::Bool(id != 2));
            let _ = insert_row(&pool, "main", "widgets", &row).await?;
        }

        // Update + Query + Inspect
        let mut pk2 = HashMap::new();
        pk2.insert("id".to_string(), DbCellValue::Int(2));
        let mut updates = HashMap::new();
        updates.insert(
            "name".to_string(),
            DbCellValue::String("sprocket".to_string()),
        );
        assert_eq!(
            update_row(&pool, "main", "widgets", &pk2, &updates).await?,
            1
        );

        let page = query_rows(
            &pool,
            &DbRowQueryRequest {
                schema: "main".to_string(),
                table: "widgets".to_string(),
                where_clause: Some("id >= 1".to_string()),
                sort_column: Some("id".to_string()),
                sort_direction: Some(SortDirection::Asc),
                limit: 10,
                offset: 0,
            },
        )
        .await?;
        assert_eq!(page.total_count, 3);
        assert_eq!(
            page.rows[1].get("name"),
            Some(&DbCellValue::String("sprocket".to_string()))
        );

        let structure = inspect_table_structure(&pool, "main", "widgets").await?;
        assert_eq!(structure.columns.len(), 3);
        assert!(structure.ddl.contains("\"widgets\""));

        // Export CSV with formula neutralization + truncation flag
        let csv_capped =
            export_table_csv(&pool, "main", "widgets", None, None, None, Some(2)).await?;
        assert_eq!(csv_capped.exported_rows, 2);
        assert_eq!(csv_capped.total_rows, 3);
        assert!(csv_capped.truncated);
        assert!(csv_capped.csv.contains("'=HYPERLINK"));

        // Explain Plan works on SQLite, Explain Analyze returns structured error
        let plan = explain_sql_in_tab(
            &mgr,
            SqlExplainRequest {
                tab_id: "tab-explain".to_string(),
                connection_id: profile.id.clone(),
                db_name: None,
                sql: "SELECT id, name FROM widgets WHERE id = 2;".to_string(),
                mode: ExplainMode::Plan,
                confirmed_destructive: false,
                timeout_secs: Some(10),
            },
        )
        .await?;
        assert!(plan.error.is_none());
        assert_ne!(plan.plan_lines.len(), 0);

        let analyze_err = explain_sql_in_tab(
            &mgr,
            SqlExplainRequest {
                tab_id: "tab-explain".to_string(),
                connection_id: profile.id.clone(),
                db_name: None,
                sql: "SELECT id FROM widgets;".to_string(),
                mode: ExplainMode::Analyze,
                confirmed_destructive: false,
                timeout_secs: Some(10),
            },
        )
        .await;
        assert!(matches!(analyze_err, Err(ref e) if e.code == "EXPLAIN_ANALYZE_UNSUPPORTED"));

        // Bulk delete, truncate, drop
        let mut pk1 = HashMap::new();
        pk1.insert("id".to_string(), DbCellValue::Int(1));
        assert_eq!(delete_rows_bulk(&pool, "main", "widgets", &[pk1]).await?, 1);

        let _ = execute_truncate_table(
            &pool,
            &TruncateTableRequest {
                connection_id: profile.id.clone(),
                schema: "main".to_string(),
                table_name: "widgets".to_string(),
            },
        )
        .await?;
        assert_eq!(
            list_tables(&pool)
                .await?
                .iter()
                .find(|t| t.name == "widgets")
                .and_then(|t| t.row_estimate),
            Some(0)
        );

        let _ = execute_drop_table(
            &pool,
            &DropTableRequest {
                connection_id: profile.id.clone(),
                schema: "main".to_string(),
                table_name: "widgets".to_string(),
                confirm_name: "widgets".to_string(),
                cascade: false,
            },
        )
        .await?;
        assert_eq!(list_tables(&pool).await?.len(), 0);

        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn offline_sqlite_streaming_csv_and_sql_import_with_rollback_and_cancel() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-offline-import")?;
        let mgr = new_test_manager(dir.path());
        let db_file = dir.path().join("import.sqlite");
        let profile = register_and_connect_sqlite_file(&mgr, &db_file, "Offline Import").await?;
        let pool = mgr.get_pool(&profile.id).await?;

        if let keel_lib::databases::schema_crud::ActiveDbPool::Sqlite(ref sq) = *pool {
            sqlx::query("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL, note TEXT)")
                .execute(sq)
                .await?;
        }

        // Write a real CSV file to disk and preview it
        let csv_path = dir.path().join("sample.csv");
        tokio::fs::write(
            &csv_path,
            "\u{FEFF}id,name,note\r\n1,\"Alpha, One\",\"line1\nline2\"\r\n2,Beta,\r\n3,Gamma,ok\r\n",
        )
        .await?;
        let preview = preview_csv_file(&csv_path, Some(2)).await?;
        assert_eq!(preview.headers, vec!["id", "name", "note"]);
        assert_eq!(preview.preview_rows.len(), 2);

        let events = Arc::new(StdMutex::new(Vec::<ImportProgress>::new()));
        let req = CsvImportRequest {
            import_id: "it-csv-1".to_string(),
            connection_id: profile.id.clone(),
            db_name: None,
            schema: "main".to_string(),
            table: "items".to_string(),
            file_path: csv_path.to_string_lossy().into_owned(),
            mappings: vec![
                CsvColumnMapping {
                    csv_index: 0,
                    column_name: "id".to_string(),
                },
                CsvColumnMapping {
                    csv_index: 1,
                    column_name: "name".to_string(),
                },
                CsvColumnMapping {
                    csv_index: 2,
                    column_name: "note".to_string(),
                },
            ],
            has_header: true,
            empty_as_null: true,
            commit_mode: ImportCommitMode::Atomic,
            batch_size: Some(2),
            batch_timeout_secs: Some(15),
        };
        let file = tokio::fs::File::open(&csv_path).await?;
        let summary = import_csv_on_pool(
            &pool,
            tokio::io::BufReader::new(file),
            &req,
            &CancellationToken::new(),
            &ImportProgressSink::Collector(Arc::clone(&events)),
        )
        .await?;
        assert_eq!(summary.rows_imported, 3);
        assert!(!summary.rolled_back);

        // Pre-cancelled token rolls back without mutating table
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let cancel_res = import_sql_reader_on_pool(
            &pool,
            BufReader::new(Cursor::new(
                "INSERT INTO items (id, name) VALUES (99, 'never');\n".as_bytes(),
            )),
            &SqlImportRequest {
                import_id: "it-sql-cancel".to_string(),
                connection_id: profile.id.clone(),
                db_name: None,
                file_path: "mem.sql".to_string(),
                commit_mode: ImportCommitMode::Atomic,
                batch_size: Some(10),
                batch_timeout_secs: Some(10),
            },
            &cancelled,
            &ImportProgressSink::Noop,
        )
        .await?;
        assert!(cancel_res.cancelled);
        assert!(cancel_res.rolled_back);

        // Failed SQL statement rolls back batch atomically
        let bad_sql = "INSERT INTO items (id, name) VALUES (10, 'ok');\nINSERT INTO items (id, name) VALUES (1, 'dup-pk');\n";
        let fail_res = import_sql_reader_on_pool(
            &pool,
            BufReader::new(Cursor::new(bad_sql.as_bytes())),
            &SqlImportRequest {
                import_id: "it-sql-fail".to_string(),
                connection_id: profile.id.clone(),
                db_name: None,
                file_path: "mem.sql".to_string(),
                commit_mode: ImportCommitMode::Atomic,
                batch_size: Some(10),
                batch_timeout_secs: Some(10),
            },
            &CancellationToken::new(),
            &ImportProgressSink::Noop,
        )
        .await?;
        assert!(fail_res.rolled_back);
        assert_eq!(fail_res.failed_row, Some(2));

        let page = query_rows(
            &pool,
            &DbRowQueryRequest {
                schema: "main".to_string(),
                table: "items".to_string(),
                where_clause: None,
                sort_column: Some("id".to_string()),
                sort_direction: Some(SortDirection::Asc),
                limit: 50,
                offset: 0,
            },
        )
        .await?;
        assert_eq!(page.total_count, 3);

        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn offline_uri_parsing_secret_redaction_and_idle_cancel_cleanup() -> TestResult {
    let parsed = parse_connection_uri(
        "postgres://keel_user:p%40ss%2Fsecret@127.0.0.1:55432/keel_test?sslmode=disable",
    )?;
    assert_eq!(parsed.engine, DbEngine::Postgres);
    assert_eq!(parsed.port, 55432);
    assert_eq!(
        parsed.password.as_ref().map(ExposeSecret::expose_secret),
        Some("p@ss/secret")
    );
    assert!(!format!("{parsed:?}").contains("p@ss/secret"));

    let redacted_uri =
        redact_connection_uri("error on postgres://admin:topsecret@localhost:5432/db");
    assert!(!redacted_uri.contains("topsecret"));
    let redacted_txt = redact_secret_text("auth error for my_pw", Some("my_pw"));
    assert!(!redacted_txt.contains("my_pw"));

    assert_eq!(clamp_row_limit(Some(0)), 1);
    assert_eq!(clamp_row_limit(Some(999_999)), MAX_SQL_ROW_LIMIT);
    assert_eq!(clamp_timeout_secs(Some(0)), 1);

    let dir = TempDirGuard::new("keel-it-offline-cancel")?;
    let mgr = new_test_manager(dir.path());
    assert!(!mgr.sql_sessions.cancel_tab_query("nonexistent").await);
    assert!(!mgr.import_cancels.cancel("nonexistent").await);
    Ok(())
}

// ============================================================================
// 2. Live PostgreSQL Integration Tests (`#[ignore]` — opt-in with Docker/env)
// ============================================================================

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_postgres_typed_decode_non_null_and_null_cells() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-pg-decode")?;
        let mgr = new_test_manager(dir.path());
        let profile = register_and_connect_uri(&mgr, "Live PG Decode", &pg_test_url()).await?;
        let pool = mgr.get_pool(&profile.id).await?;

        with_pg_schema(&pool, |schema| {
            let mgr = &mgr;
            let conn_id = profile.id.clone();
            async move {
                let q_schema = quote_ident_pg(&schema)?;
                let ddl = format!(
                    r#"
                    CREATE TABLE {q_schema}.all_types (
                        id INT PRIMARY KEY,
                        flag BOOL,
                        small_i INT2,
                        big_i INT8,
                        flt4 FLOAT4,
                        flt8 FLOAT8,
                        num NUMERIC(18, 4),
                        uid UUID,
                        ts TIMESTAMPTZ,
                        naive_ts TIMESTAMP,
                        dt DATE,
                        tm TIME,
                        payload JSONB,
                        raw_bytes BYTEA,
                        tags TEXT[],
                        nums INT4[],
                        uids UUID[]
                    );
                    INSERT INTO {q_schema}.all_types VALUES (
                        1,
                        true,
                        7,
                        9000000000,
                        1.5,
                        2.25,
                        12345.6789,
                        '11111111-2222-3333-4444-555555555555'::uuid,
                        '2026-06-01T12:34:56Z'::timestamptz,
                        '2026-06-01 12:34:56',
                        '2026-06-01',
                        '12:34:56',
                        '{{"k": "v", "n": 42}}'::jsonb,
                        E'\\xDEADBEEF'::bytea,
                        ARRAY['alpha', 'beta'],
                        ARRAY[10, 20, 30],
                        ARRAY['11111111-2222-3333-4444-555555555555'::uuid]
                    );
                    INSERT INTO {q_schema}.all_types (id) VALUES (2);
                    "#
                );
                let setup =
                    execute_sql_in_tab(mgr, sql_req("tab-pg-types", &conn_id, None, &ddl)).await?;
                assert!(setup.error.is_none(), "DDL/seed failed: {:?}", setup.error);

                let sel = execute_sql_in_tab(
                    mgr,
                    sql_req(
                        "tab-pg-types",
                        &conn_id,
                        None,
                        &format!("SELECT * FROM {q_schema}.all_types ORDER BY id;"),
                    ),
                )
                .await?;
                assert!(sel.error.is_none(), "SELECT failed: {:?}", sel.error);
                assert_eq!(sel.rows.len(), 2);

                // Row 1: every column must decode non-NULL without `<unsupported:...>`
                for (col, cell) in sel.columns.iter().zip(sel.rows[0].iter()) {
                    assert_non_null_decoded(cell, col);
                }
                assert_eq!(sel.rows[0][1], DbCellValue::Bool(true));
                assert_eq!(sel.rows[0][3], DbCellValue::Int(9_000_000_000));
                assert_eq!(
                    sel.rows[0][6],
                    DbCellValue::String("12345.6789".to_string())
                );
                assert_eq!(
                    sel.rows[0][7],
                    DbCellValue::String("11111111-2222-3333-4444-555555555555".to_string())
                );
                assert_eq!(
                    sel.rows[0][13],
                    DbCellValue::String("\\xdeadbeef".to_string())
                );

                // Row 2: nullable columns must actually be DbCellValue::Null
                assert_eq!(sel.rows[1][0], DbCellValue::Int(2));
                for cell in sel.rows[1].iter().skip(1) {
                    assert_eq!(cell, &DbCellValue::Null);
                }

                // Also verify schema_crud query_rows + inspect_table_structure
                let pool_now = mgr.get_pool(&conn_id).await?;
                let page = query_rows(
                    &pool_now,
                    &DbRowQueryRequest {
                        schema: schema.clone(),
                        table: "all_types".to_string(),
                        where_clause: None,
                        sort_column: Some("id".to_string()),
                        sort_direction: Some(SortDirection::Asc),
                        limit: 10,
                        offset: 0,
                    },
                )
                .await?;
                assert_eq!(page.total_count, 2);
                let inspected = inspect_table_structure(&pool_now, &schema, "all_types").await?;
                assert_eq!(inspected.columns.len(), 17);
                Ok(())
            }
        })
        .await?;
        drop(pool);
        mgr.sql_sessions.close_tab("tab-pg-types").await;
        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_postgres_pinned_tab_transactions_isolation_and_db_switch() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-pg-tx")?;
        let mgr = new_test_manager(dir.path());
        let profile = register_and_connect_uri(&mgr, "Live PG Tx", &pg_test_url()).await?;
        let pool = mgr.get_pool(&profile.id).await?;

        with_pg_schema(&pool, |schema| {
            let mgr = &mgr;
            let conn_id = profile.id.clone();
            async move {
                let q_schema = quote_ident_pg(&schema)?;
                let setup = execute_sql_in_tab(
                    mgr,
                    sql_req(
                        "tab-a",
                        &conn_id,
                        None,
                        &format!(
                            "CREATE TABLE {q_schema}.tx_items (id INT PRIMARY KEY, note TEXT);"
                        ),
                    ),
                )
                .await?;
                assert!(setup.error.is_none());

                // Cross-statement BEGIN on tab-a: uncommitted insert hidden from tab-b until COMMIT
                let r1 = execute_sql_in_tab(
                    mgr,
                    sql_req(
                        "tab-a",
                        &conn_id,
                        None,
                        &format!(
                            "BEGIN; INSERT INTO {q_schema}.tx_items VALUES (1, 'uncommitted');"
                        ),
                    ),
                )
                .await?;
                assert!(r1.error.is_none(), "BEGIN failed: {:?}", r1.error);

                let seen_by_b_before = execute_sql_in_tab(
                    mgr,
                    sql_req(
                        "tab-b",
                        &conn_id,
                        None,
                        &format!("SELECT COUNT(*) FROM {q_schema}.tx_items;"),
                    ),
                )
                .await?;
                assert_eq!(seen_by_b_before.rows, vec![vec![DbCellValue::Int(0)]]);

                let r2 =
                    execute_sql_in_tab(mgr, sql_req("tab-a", &conn_id, None, "COMMIT;")).await?;
                assert!(r2.error.is_none());

                let seen_by_b_after = execute_sql_in_tab(
                    mgr,
                    sql_req(
                        "tab-b",
                        &conn_id,
                        None,
                        &format!("SELECT COUNT(*) FROM {q_schema}.tx_items;"),
                    ),
                )
                .await?;
                assert_eq!(seen_by_b_after.rows, vec![vec![DbCellValue::Int(1)]]);

                // TxMode::Transaction rolls back on statement error
                let mut tx_fail = sql_req(
                    "tab-a",
                    &conn_id,
                    None,
                    &format!(
                        "INSERT INTO {q_schema}.tx_items VALUES (2, 'should_rollback'); \
                         INSERT INTO {q_schema}.nonexistent VALUES (3);"
                    ),
                );
                tx_fail.tx_mode = TxMode::Transaction;
                let fail_res = execute_sql_in_tab(mgr, tx_fail).await?;
                assert!(fail_res.error.is_some());

                let count_after_rb = execute_sql_in_tab(
                    mgr,
                    sql_req(
                        "tab-b",
                        &conn_id,
                        None,
                        &format!("SELECT COUNT(*) FROM {q_schema}.tx_items;"),
                    ),
                )
                .await?;
                assert_eq!(count_after_rb.rows, vec![vec![DbCellValue::Int(1)]]);

                // Database list & per-tab \c isolation
                let dbs = list_databases_for_connection(mgr, &conn_id).await?;
                assert!(dbs.iter().any(|d| d == "postgres"));

                let switched =
                    execute_sql_in_tab(mgr, sql_req("tab-a", &conn_id, None, "\\c postgres"))
                        .await?;
                assert!(switched.switched_database);
                assert_eq!(switched.active_db.as_deref(), Some("postgres"));
                assert_ne!(
                    mgr.sql_sessions
                        .get_session("tab-b")
                        .await
                        .and_then(|s| s.db_name),
                    Some("postgres".to_string())
                );
                Ok(())
            }
        })
        .await?;
        drop(pool);
        mgr.sql_sessions.close_tab("tab-a").await;
        mgr.sql_sessions.close_tab("tab-b").await;
        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_postgres_row_limit_truncation_timeout_and_cancel() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-pg-ctrl")?;
        let mgr = Arc::new(new_test_manager(dir.path()));
        let profile = register_and_connect_uri(&mgr, "Live PG Control", &pg_test_url()).await?;

        // 1. Row limit + truncated
        let mut req_cap = sql_req(
            "tab-cap",
            &profile.id,
            None,
            "SELECT g FROM generate_series(1, 30) AS g;",
        );
        req_cap.row_limit = Some(7);
        let cap_res = execute_sql_in_tab(&mgr, req_cap).await?;
        assert!(cap_res.error.is_none());
        assert_eq!(cap_res.rows.len(), 7);
        assert!(cap_res.truncated);

        // 2. Timeout at 1s on pg_sleep(5)
        let mut req_to = sql_req("tab-timeout", &profile.id, None, "SELECT pg_sleep(5);");
        req_to.timeout_secs = Some(1);
        let to_res = execute_sql_in_tab(&mgr, req_to).await?;
        assert!(to_res
            .error
            .as_deref()
            .is_some_and(|e| e.to_ascii_lowercase().contains("timed out")));

        // 3. Active query cancel via cancel_tab_query -> pg_cancel_backend
        let mgr_bg = Arc::clone(&mgr);
        let conn_bg = profile.id.clone();
        let handle = tokio::spawn(async move {
            let mut r = sql_req("tab-cancel", &conn_bg, None, "SELECT pg_sleep(15);");
            r.timeout_secs = Some(30);
            execute_sql_in_tab(&mgr_bg, r).await
        });

        tokio::time::sleep(Duration::from_millis(300)).await;
        let cancelled = mgr.sql_sessions.cancel_tab_query("tab-cancel").await;
        assert!(cancelled, "active PG tab query should be cancellable");

        let join_res = tokio::time::timeout(Duration::from_secs(5), handle).await??;
        let cancel_resp = join_res?;
        assert!(cancel_resp
            .error
            .as_deref()
            .is_some_and(|e| e.to_ascii_lowercase().contains("cancel")));

        // Pool remains healthy after timeout + cancel
        let probe = execute_sql_in_tab(
            &mgr,
            sql_req("tab-cap", &profile.id, None, "SELECT 42 AS ok;"),
        )
        .await?;
        assert_eq!(probe.rows, vec![vec![DbCellValue::Int(42)]]);

        mgr.sql_sessions.close_tab("tab-cap").await;
        mgr.sql_sessions.close_tab("tab-timeout").await;
        mgr.sql_sessions.close_tab("tab-cancel").await;
        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_postgres_copy_csv_import_rollback_and_cancel() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-pg-copy")?;
        let mgr = new_test_manager(dir.path());
        let profile = register_and_connect_uri(&mgr, "Live PG COPY", &pg_test_url()).await?;
        let pool = mgr.get_pool(&profile.id).await?;

        with_pg_schema(&pool, |schema| {
            let conn_id = profile.id.clone();
            let pool_ref = &pool;
            async move {
                let q_schema = quote_ident_pg(&schema)?;
                if let keel_lib::databases::schema_crud::ActiveDbPool::Postgres(ref pg) = **pool_ref {
                    sqlx::query(&format!(
                        "CREATE TABLE {q_schema}.copy_items (id INT PRIMARY KEY, name TEXT NOT NULL, note TEXT)"
                    ))
                    .execute(pg)
                    .await?;
                }

                let mappings = vec![
                    CsvColumnMapping {
                        csv_index: 0,
                        column_name: "id".to_string(),
                    },
                    CsvColumnMapping {
                        csv_index: 1,
                        column_name: "name".to_string(),
                    },
                    CsvColumnMapping {
                        csv_index: 2,
                        column_name: "note".to_string(),
                    },
                ];
                let req = CsvImportRequest {
                    import_id: "pg-copy-ok".to_string(),
                    connection_id: conn_id.clone(),
                    db_name: None,
                    schema: schema.clone(),
                    table: "copy_items".to_string(),
                    file_path: "mem.csv".to_string(),
                    mappings: mappings.clone(),
                    has_header: true,
                    empty_as_null: true,
                    commit_mode: ImportCommitMode::Atomic,
                    batch_size: Some(2),
                    batch_timeout_secs: Some(20),
                };

                let csv_ok = "id,name,note\n1,\"Alpha, Inc.\",\"line1\nline2\"\n2,Beta,\n3,Gamma,done\n";
                let ok_res = import_csv_on_pool(
                    pool_ref,
                    BufReader::new(Cursor::new(csv_ok.as_bytes())),
                    &req,
                    &CancellationToken::new(),
                    &ImportProgressSink::Noop,
                )
                .await?;
                assert_eq!(ok_res.rows_imported, 3);
                assert!(!ok_res.rolled_back);

                // Constraint error during COPY (duplicate PK 1) rolls back entire failed batch
                let csv_bad = "id,name,note\n10,Ten,ok\n1,DupPk,boom\n";
                let bad_res = import_csv_on_pool(
                    pool_ref,
                    BufReader::new(Cursor::new(csv_bad.as_bytes())),
                    &req,
                    &CancellationToken::new(),
                    &ImportProgressSink::Noop,
                )
                .await?;
                assert!(bad_res.rolled_back);
                assert!(bad_res.error.is_some());

                // Pre-cancelled COPY import leaves row count unchanged at 3
                let cancelled = CancellationToken::new();
                cancelled.cancel();
                let cancel_res = import_csv_on_pool(
                    pool_ref,
                    BufReader::new(Cursor::new("id,name,note\n20,Twenty,x\n".as_bytes())),
                    &req,
                    &cancelled,
                    &ImportProgressSink::Noop,
                )
                .await?;
                assert!(cancel_res.cancelled);
                assert!(cancel_res.rolled_back);

                let page = query_rows(
                    pool_ref,
                    &DbRowQueryRequest {
                        schema: schema.clone(),
                        table: "copy_items".to_string(),
                        where_clause: None,
                        sort_column: Some("id".to_string()),
                        sort_direction: Some(SortDirection::Asc),
                        limit: 20,
                        offset: 0,
                    },
                )
                .await?;
                assert_eq!(page.total_count, 3);
                assert_eq!(page.rows[1].get("note"), Some(&DbCellValue::Null));
                Ok(())
            }
        })
        .await?;

        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_postgres_explain_plan_and_analyze() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-pg-explain")?;
        let mgr = new_test_manager(dir.path());
        let profile = register_and_connect_uri(&mgr, "Live PG Explain", &pg_test_url()).await?;

        let plan = explain_sql_in_tab(
            &mgr,
            SqlExplainRequest {
                tab_id: "tab-exp".to_string(),
                connection_id: profile.id.clone(),
                db_name: None,
                sql: "SELECT 1 AS x;".to_string(),
                mode: ExplainMode::Plan,
                confirmed_destructive: false,
                timeout_secs: Some(10),
            },
        )
        .await?;
        assert!(plan.error.is_none());
        assert_ne!(plan.plan_lines.len(), 0);

        let analyze = explain_sql_in_tab(
            &mgr,
            SqlExplainRequest {
                tab_id: "tab-exp".to_string(),
                connection_id: profile.id.clone(),
                db_name: None,
                sql: "SELECT 1 AS x;".to_string(),
                mode: ExplainMode::Analyze,
                confirmed_destructive: false,
                timeout_secs: Some(10),
            },
        )
        .await?;
        assert!(analyze.error.is_none());
        assert!(!analyze.requires_confirmation);

        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

// ============================================================================
// 3. Live MySQL / MariaDB Integration Tests (`#[ignore]` — opt-in)
// ============================================================================

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_mysql_typed_decode_and_schema_crud() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-my-decode")?;
        let mgr = new_test_manager(dir.path());
        let profile =
            register_and_connect_uri(&mgr, "Live MySQL Decode", &mysql_test_url()).await?;
        let pool = mgr.get_pool(&profile.id).await?;
        let schema_db = profile.database.clone();

        with_mysql_table(
            &pool,
            |q_table| {
                format!(
                    r"
                    CREATE TABLE {q_table} (
                        id INT PRIMARY KEY,
                        flag BOOLEAN,
                        big_i BIGINT,
                        dec_v DECIMAL(12, 4),
                        dbl DOUBLE,
                        txt VARCHAR(64),
                        dt_col DATETIME,
                        ts_col TIMESTAMP NULL,
                        d_col DATE,
                        t_col TIME,
                        js JSON,
                        raw_blob BLOB
                    )
                    "
                )
            },
            |table| {
                let mgr = &mgr;
                let conn_id = profile.id.clone();
                async move {
                    let q_tbl = quote_ident_mysql(&table)?;
                    let seed = format!(
                        r#"
                        INSERT INTO {q_tbl} VALUES (
                            1,
                            TRUE,
                            9000000001,
                            456.7890,
                            3.125,
                            'hello-mysql',
                            '2026-06-01 12:34:56',
                            '2026-06-01 12:34:56',
                            '2026-06-01',
                            '12:34:56',
                            '{{"k": "v"}}',
                            X'DEADBEEF'
                        );
                        INSERT INTO {q_tbl} (id) VALUES (2);
                        "#
                    );
                    let seed_res =
                        execute_sql_in_tab(mgr, sql_req("tab-my", &conn_id, None, &seed)).await?;
                    assert!(
                        seed_res.error.is_none(),
                        "MySQL seed failed: {:?}",
                        seed_res.error
                    );

                    let sel = execute_sql_in_tab(
                        mgr,
                        sql_req(
                            "tab-my",
                            &conn_id,
                            None,
                            &format!("SELECT * FROM {q_tbl} ORDER BY id;"),
                        ),
                    )
                    .await?;
                    assert!(sel.error.is_none());
                    assert_eq!(sel.rows.len(), 2);

                    for (col, cell) in sel.columns.iter().zip(sel.rows[0].iter()) {
                        assert_non_null_decoded(cell, col);
                    }
                    assert_eq!(sel.rows[0][2], DbCellValue::Int(9_000_000_001));
                    assert_eq!(sel.rows[0][3], DbCellValue::String("456.7890".to_string()));
                    assert_eq!(
                        sel.rows[0][11],
                        DbCellValue::String("\\xdeadbeef".to_string())
                    );
                    for cell in sel.rows[1].iter().skip(1) {
                        assert_eq!(cell, &DbCellValue::Null);
                    }

                    // schema_crud insert / update / query / bulk delete
                    let pool_now = mgr.get_pool(&conn_id).await?;
                    let mut row3 = HashMap::new();
                    row3.insert("id".to_string(), DbCellValue::Int(3));
                    row3.insert(
                        "txt".to_string(),
                        DbCellValue::String("via-crud".to_string()),
                    );
                    assert_eq!(insert_row(&pool_now, &schema_db, &table, &row3).await?, 1);

                    let mut pk3 = HashMap::new();
                    pk3.insert("id".to_string(), DbCellValue::Int(3));
                    let mut upd = HashMap::new();
                    upd.insert(
                        "txt".to_string(),
                        DbCellValue::String("updated-crud".to_string()),
                    );
                    assert_eq!(
                        update_row(&pool_now, &schema_db, &table, &pk3, &upd).await?,
                        1
                    );

                    let page = query_rows(
                        &pool_now,
                        &DbRowQueryRequest {
                            schema: schema_db.clone(),
                            table: table.clone(),
                            where_clause: None,
                            sort_column: Some("id".to_string()),
                            sort_direction: Some(SortDirection::Asc),
                            limit: 10,
                            offset: 0,
                        },
                    )
                    .await?;
                    assert_eq!(page.total_count, 3);
                    assert_eq!(
                        delete_rows_bulk(&pool_now, &schema_db, &table, &[pk3]).await?,
                        1
                    );
                    Ok(())
                }
            },
        )
        .await?;
        drop(pool);
        mgr.sql_sessions.close_tab("tab-my").await;
        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_mysql_transactions_row_limit_timeout_and_cancel() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-my-tx")?;
        let mgr = Arc::new(new_test_manager(dir.path()));
        let profile = register_and_connect_uri(&mgr, "Live MySQL Tx", &mysql_test_url()).await?;
        let pool = mgr.get_pool(&profile.id).await?;

        with_mysql_table(
            &pool,
            |q_table| format!("CREATE TABLE {q_table} (id INT PRIMARY KEY, v INT NOT NULL)"),
            |table| {
                let mgr = Arc::clone(&mgr);
                let conn_id = profile.id.clone();
                async move {
                    let q_tbl = quote_ident_mysql(&table)?;

                    // 1. Pinned tab BEGIN ... COMMIT
                    let r1 = execute_sql_in_tab(
                        &mgr,
                        sql_req(
                            "tab-my-a",
                            &conn_id,
                            None,
                            &format!("BEGIN; INSERT INTO {q_tbl} VALUES (1, 100);"),
                        ),
                    )
                    .await?;
                    assert!(r1.error.is_none());

                    let r_commit =
                        execute_sql_in_tab(&mgr, sql_req("tab-my-a", &conn_id, None, "COMMIT;"))
                            .await?;
                    assert!(r_commit.error.is_none());

                    // 2. TxMode::Transaction rollback on error
                    let mut tx_fail = sql_req(
                        "tab-my-a",
                        &conn_id,
                        None,
                        &format!(
                            "INSERT INTO {q_tbl} VALUES (2, 200); INSERT INTO `{}` VALUES (9);",
                            unique_ident("missing_tbl")
                        ),
                    );
                    tx_fail.tx_mode = TxMode::Transaction;
                    let fail_res = execute_sql_in_tab(&mgr, tx_fail).await?;
                    assert!(fail_res.error.is_some());

                    // 3. Seed 15 rows and check row_limit + truncated
                    let mut bulk_sql = String::new();
                    for i in 10..=24 {
                        use std::fmt::Write as _;
                        let _ = writeln!(bulk_sql, "INSERT INTO {q_tbl} VALUES ({i}, {i});");
                    }
                    let seed =
                        execute_sql_in_tab(&mgr, sql_req("tab-my-b", &conn_id, None, &bulk_sql))
                            .await?;
                    assert!(seed.error.is_none());

                    let mut cap_req = sql_req(
                        "tab-my-b",
                        &conn_id,
                        None,
                        &format!("SELECT id, v FROM {q_tbl} ORDER BY id;"),
                    );
                    cap_req.row_limit = Some(5);
                    let cap_res = execute_sql_in_tab(&mgr, cap_req).await?;
                    assert_eq!(cap_res.rows.len(), 5);
                    assert!(cap_res.truncated);

                    // 4. Timeout at 1s
                    let mut to_req = sql_req("tab-my-to", &conn_id, None, "SELECT SLEEP(5);");
                    to_req.timeout_secs = Some(1);
                    let to_res = execute_sql_in_tab(&mgr, to_req).await?;
                    assert!(to_res
                        .error
                        .as_deref()
                        .is_some_and(|e| e.to_ascii_lowercase().contains("timed out")));

                    // 5. Active query cancel via KILL QUERY
                    let mgr_bg = Arc::clone(&mgr);
                    let conn_bg = conn_id.clone();
                    let handle = tokio::spawn(async move {
                        let mut r = sql_req("tab-my-cancel", &conn_bg, None, "SELECT SLEEP(15);");
                        r.timeout_secs = Some(30);
                        execute_sql_in_tab(&mgr_bg, r).await
                    });
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let cancelled = mgr.sql_sessions.cancel_tab_query("tab-my-cancel").await;
                    assert!(cancelled);
                    let cancel_resp =
                        tokio::time::timeout(Duration::from_secs(5), handle).await???;
                    assert!(cancel_resp
                        .error
                        .as_deref()
                        .is_some_and(|e| e.to_ascii_lowercase().contains("cancel")));
                    Ok(())
                }
            },
        )
        .await?;
        drop(pool);
        mgr.sql_sessions.close_tab("tab-my-a").await;
        mgr.sql_sessions.close_tab("tab-my-b").await;
        mgr.sql_sessions.close_tab("tab-my-to").await;
        mgr.sql_sessions.close_tab("tab-my-cancel").await;
        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_mysql_multi_row_insert_csv_import_and_rollback() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-my-import")?;
        let mgr = new_test_manager(dir.path());
        let profile = register_and_connect_uri(&mgr, "Live MySQL Import", &mysql_test_url()).await?;
        let pool = mgr.get_pool(&profile.id).await?;
        let schema_db = profile.database.clone();

        with_mysql_table(
            &pool,
            |q_table| {
                format!(
                    "CREATE TABLE {q_table} (id INT PRIMARY KEY, name VARCHAR(128) NOT NULL, note VARCHAR(255))"
                )
            },
            |table| {
                let conn_id = profile.id.clone();
                let pool_ref = &pool;
                async move {
                    let req = CsvImportRequest {
                        import_id: "my-csv-ok".to_string(),
                        connection_id: conn_id,
                        db_name: None,
                        schema: schema_db.clone(),
                        table: table.clone(),
                        file_path: "mem.csv".to_string(),
                        mappings: vec![
                            CsvColumnMapping {
                                csv_index: 0,
                                column_name: "id".to_string(),
                            },
                            CsvColumnMapping {
                                csv_index: 1,
                                column_name: "name".to_string(),
                            },
                            CsvColumnMapping {
                                csv_index: 2,
                                column_name: "note".to_string(),
                            },
                        ],
                        has_header: true,
                        empty_as_null: true,
                        commit_mode: ImportCommitMode::Atomic,
                        batch_size: Some(2),
                        batch_timeout_secs: Some(20),
                    };

                    let csv_ok = "id,name,note\n1,Alpha,first\n2,Beta,\n3,Gamma,last\n";
                    let ok_res = import_csv_on_pool(
                        pool_ref,
                        BufReader::new(Cursor::new(csv_ok.as_bytes())),
                        &req,
                        &CancellationToken::new(),
                        &ImportProgressSink::Noop,
                    )
                    .await?;
                    assert_eq!(ok_res.rows_imported, 3);
                    assert!(!ok_res.rolled_back);

                    // Duplicate PK triggers rollback
                    let csv_bad = "id,name,note\n10,Ten,ok\n1,Dup,fail\n";
                    let bad_res = import_csv_on_pool(
                        pool_ref,
                        BufReader::new(Cursor::new(csv_bad.as_bytes())),
                        &req,
                        &CancellationToken::new(),
                        &ImportProgressSink::Noop,
                    )
                    .await?;
                    assert!(bad_res.rolled_back);

                    let page = query_rows(
                        pool_ref,
                        &DbRowQueryRequest {
                            schema: schema_db,
                            table,
                            where_clause: None,
                            sort_column: Some("id".to_string()),
                            sort_direction: Some(SortDirection::Asc),
                            limit: 20,
                            offset: 0,
                        },
                    )
                    .await?;
                    assert_eq!(page.total_count, 3);
                    Ok(())
                }
            },
        )
        .await?;

        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

// ============================================================================
// 4. Live Redis Integration Test (`#[ignore]` — opt-in)
// ============================================================================

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_redis_crud_scan_and_console_commands() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-redis")?;
        let mgr = new_test_manager(dir.path());
        let profile = register_and_connect_uri(&mgr, "Live Redis", &redis_test_url()).await?;
        let key = unique_ident("keel:it");

        let ping = execute_sql_in_tab(&mgr, sql_req("tab-r", &profile.id, None, "PING")).await?;
        assert!(ping.error.is_none());

        let set_res = execute_sql_in_tab(
            &mgr,
            sql_req("tab-r", &profile.id, None, &format!("SET {key} hello_keel")),
        )
        .await?;
        assert!(set_res.error.is_none());

        let get_res = execute_sql_in_tab(
            &mgr,
            sql_req("tab-r", &profile.id, None, &format!("GET {key}")),
        )
        .await?;
        assert_eq!(
            get_res.rows,
            vec![vec![DbCellValue::String("hello_keel".to_string())]]
        );

        let _ = execute_sql_in_tab(
            &mgr,
            sql_req("tab-r", &profile.id, None, &format!("DEL {key}")),
        )
        .await;
        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

// ============================================================================
// 5. Performance Benchmarks (`#[ignore]` — run via `scripts/bench-sql.ps1`)
// ============================================================================

#[tokio::test]
#[ignore = "performance benchmark; run with scripts/bench-sql.ps1"]
async fn bench_10k_inserts_and_1m_select_offline_sqlite() -> TestResult {
    tokio::time::timeout(BENCH_TIMEOUT, run_sqlite_benchmarks()).await?
}

#[tokio::test]
#[ignore = "performance benchmark; run with scripts/bench-sql.ps1"]
async fn bench_10k_inserts_and_1m_select_live_postgres_and_mysql() -> TestResult {
    tokio::time::timeout(BENCH_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-bench-live")?;
        let mgr = new_test_manager(dir.path());

        let pg_url = env_opt("KEEL_TEST_PG_URL").unwrap_or_else(pg_test_url);
        let pg_profile = register_and_connect_uri(&mgr, "Bench PG", &pg_url).await?;
        let pg_res = run_postgres_benchmarks(&mgr, &pg_profile.id).await;
        let _ = mgr.disconnect(&pg_profile.id).await;
        pg_res?;

        if let Some(my_url) = env_opt("KEEL_TEST_MYSQL_URL") {
            let my_profile = register_and_connect_uri(&mgr, "Bench MySQL", &my_url).await?;
            let my_res = run_mysql_benchmarks(&mgr, &my_profile.id, &my_profile.database).await;
            let _ = mgr.disconnect(&my_profile.id).await;
            my_res?;
        }
        Ok(())
    })
    .await?
}

// ============================================================================
// Row edits on typed columns and real dump formats
// ============================================================================

fn cells(pairs: &[(&str, &str)]) -> HashMap<String, DbCellValue> {
    pairs
        .iter()
        .map(|(name, value)| {
            (
                (*name).to_string(),
                DbCellValue::String((*value).to_string()),
            )
        })
        .collect()
}

fn page_request(schema: &str, table: &str) -> DbRowQueryRequest {
    DbRowQueryRequest {
        schema: schema.to_string(),
        table: table.to_string(),
        where_clause: None,
        sort_column: None,
        sort_direction: None,
        limit: 50,
        offset: 0,
    }
}

fn dump_request(connection_id: &str) -> SqlImportRequest {
    SqlImportRequest {
        import_id: unique_ident("dump"),
        connection_id: connection_id.to_string(),
        db_name: None,
        file_path: "dump.sql".to_string(),
        commit_mode: ImportCommitMode::Atomic,
        batch_size: Some(50),
        batch_timeout_secs: Some(20),
    }
}

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_postgres_row_edits_on_typed_columns() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-pg-edit")?;
        let mgr = new_test_manager(dir.path());
        let profile = register_and_connect_uri(&mgr, "Live PG edit", &pg_test_url()).await?;
        let pool = mgr.get_pool(&profile.id).await?;
        let pool_ref = &pool;

        with_pg_schema(&pool, |schema| async move {
            let q = quote_ident_pg(&schema)?;
            if let keel_lib::databases::schema_crud::ActiveDbPool::Postgres(ref pg) = **pool_ref {
                for ddl in [
                    format!("CREATE TYPE {q}.\"Mood\" AS ENUM ('ok', 'sad')"),
                    format!(
                        "CREATE TABLE {q}.things (id uuid, seq bigint, meta jsonb, price numeric(12,2), \
                         mood {q}.\"Mood\", tags text[], at timestamptz, short varchar(5), code char(3), \
                         flag boolean, raw bytea, span interval, PRIMARY KEY (id, seq))"
                    ),
                ] {
                    sqlx::query(&ddl).execute(pg).await?;
                }
            }

            let id = "6f1c1c9e-0b51-4a57-9d3a-0c3a2f1b7a10";
            let mut row = cells(&[
                ("id", id),
                ("seq", "9007199254740993"),
                ("meta", "{\"a\": 1}"),
                ("price", "12.30"),
                ("mood", "ok"),
                ("tags", "{x,\"y z\"}"),
                ("at", "2026-01-02 03:04:05+00"),
                ("short", "abcde"),
                ("code", "IDR"),
                ("raw", "\\x00ff"),
                ("span", "1 day"),
            ]);
            row.insert("flag".to_string(), DbCellValue::Bool(true));
            assert_eq!(insert_row(pool_ref, &schema, "things", &row).await?, 1);
            // The neighbour a rounded key would hit instead.
            row.insert("seq".to_string(), DbCellValue::Int(9_007_199_254_740_992));
            assert_eq!(insert_row(pool_ref, &schema, "things", &row).await?, 1);

            let key = cells(&[("id", id), ("seq", "9007199254740993")]);
            let mut updates = cells(&[
                ("meta", "[1, 2]"),
                ("price", "99.95"),
                ("mood", "sad"),
                ("tags", "{}"),
                ("code", "USD"),
            ]);
            updates.insert("at".to_string(), DbCellValue::Null);
            assert_eq!(update_row(pool_ref, &schema, "things", &key, &updates).await?, 1);

            let page = query_rows(pool_ref, &page_request(&schema, "things")).await?;
            let edited = page
                .rows
                .iter()
                .find(|r| r["seq"] == DbCellValue::Int(9_007_199_254_740_993))
                .expect("edited row");
            assert_eq!(edited["price"], DbCellValue::String("99.95".to_string()));
            assert_eq!(edited["mood"], DbCellValue::String("sad".to_string()));
            assert_eq!(edited["code"], DbCellValue::String("USD".to_string()));
            assert_eq!(edited["at"], DbCellValue::Null);
            let neighbour = page
                .rows
                .iter()
                .find(|r| r["seq"] == DbCellValue::Int(9_007_199_254_740_992))
                .expect("neighbour row");
            assert_eq!(neighbour["price"], DbCellValue::String("12.30".to_string()));

            // Over-long and invalid values are refused, never cut or guessed.
            for bad in [("short", "abcdef"), ("mood", "happy"), ("seq", "12abc")] {
                let result = update_row(pool_ref, &schema, "things", &key, &cells(&[bad])).await;
                assert!(result.is_err(), "{bad:?} must be rejected");
            }

            let deleted =
                delete_rows_bulk(pool_ref, &schema, "things", std::slice::from_ref(&key)).await?;
            assert_eq!(deleted, 1);
            let left = query_rows(pool_ref, &page_request(&schema, "things")).await?;
            assert_eq!(left.total_count, 1);
            Ok(())
        })
        .await?;
        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_postgres_imports_pg_dump_with_copy_blocks() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-pg-dump")?;
        let mgr = new_test_manager(dir.path());
        let profile = register_and_connect_uri(&mgr, "Live PG dump", &pg_test_url()).await?;
        let pool = mgr.get_pool(&profile.id).await?;
        let pool_ref = &pool;
        let conn_id = profile.id.clone();

        with_pg_schema(&pool, |schema| async move {
            let q = quote_ident_pg(&schema)?;
            let dump = format!(
                "--\n-- PostgreSQL database dump\n--\n\\restrict tok\nSET statement_timeout = 0;\n\
                 SELECT pg_catalog.set_config('search_path', '', false);\n\
                 CREATE FUNCTION {q}.two() RETURNS int LANGUAGE plpgsql AS $_$\nBEGIN\n  RETURN 2; -- ;\nEND;\n$_$;\n\
                 CREATE TABLE {q}.t (id int PRIMARY KEY, note text);\n\
                 -- Data for Name: t\nCOPY {q}.t (id, note) FROM stdin;\n\
                 1\tsemi;colon 'quote\n2\t\\N\n3\ttab\\there\n\\.\n\n\
                 COPY {q}.t (id, note) FROM stdin;\n\\.\n\n\
                 INSERT INTO {q}.t VALUES (4, 'C:\\');\n\\unrestrict tok\n"
            );
            let import = |sql: String| {
                let request = dump_request(&conn_id);
                async move {
                    import_sql_reader_on_pool(
                        pool_ref,
                        BufReader::new(Cursor::new(sql.into_bytes())),
                        &request,
                        &CancellationToken::new(),
                        &ImportProgressSink::Noop,
                    )
                    .await
                }
            };
            let done = import(dump).await?;
            assert_eq!(done.error, None);

            let mut request = page_request(&schema, "t");
            request.sort_column = Some("id".to_string());
            let page = query_rows(pool_ref, &request).await?;
            assert_eq!(page.total_count, 4);
            assert_eq!(page.rows[0]["note"], DbCellValue::String("semi;colon 'quote".to_string()));
            assert_eq!(page.rows[1]["note"], DbCellValue::Null);
            assert_eq!(page.rows[2]["note"], DbCellValue::String("tab\there".to_string()));
            assert_eq!(page.rows[3]["note"], DbCellValue::String("C:\\".to_string()));

            // A bad COPY row undoes the whole import.
            let failed = import(format!(
                "INSERT INTO {q}.t VALUES (10, 'x');\nCOPY {q}.t (id, note) FROM stdin;\n11\tok\n1\tduplicate\n\\.\n"
            ))
            .await?;
            assert!(failed.rolled_back);
            assert_eq!(failed.failed_row, Some(2));
            assert_eq!(query_rows(pool_ref, &request).await?.total_count, 4);

            // The dump's empty search_path must not stick to pooled connections.
            if let keel_lib::databases::schema_crud::ActiveDbPool::Postgres(ref pg) = **pool_ref {
                let path: String = sqlx::query_scalar("SHOW search_path").fetch_one(pg).await?;
                assert!(path.contains("public"), "{path}");
            }
            Ok(())
        })
        .await?;
        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_postgres_closing_a_tab_ends_its_transaction() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-pg-tab")?;
        let mgr = new_test_manager(dir.path());
        let profile = register_and_connect_uri(&mgr, "Live PG tab", &pg_test_url()).await?;
        let sql = "BEGIN; SET search_path = pg_catalog; CREATE TEMP TABLE leaked (id int);";
        let opened = execute_sql_in_tab(&mgr, sql_req("a", &profile.id, None, sql)).await?;
        assert_eq!(opened.error, None);
        mgr.sql_sessions.close_tab("a").await;
        tokio::time::sleep(Duration::from_millis(500)).await;

        let open_tx = "SELECT count(*)::int4 FROM pg_stat_activity \
                       WHERE datname = current_database() AND state LIKE 'idle in transaction%' \
                       AND query LIKE '%leaked%'";
        let seen = execute_sql_in_tab(&mgr, sql_req("b", &profile.id, None, open_tx)).await?;
        assert_eq!(seen.rows, vec![vec![DbCellValue::Int(0)]]);
        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_mysql_imports_mysqldump_and_edits_unsigned_keys() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-my-dump")?;
        let mgr = new_test_manager(dir.path());
        let profile = register_and_connect_uri(&mgr, "Live MySQL dump", &mysql_test_url()).await?;
        let pool = mgr.get_pool(&profile.id).await?;
        let pool_ref = &pool;
        let schema = profile.database.clone();
        let conn_id = profile.id.clone();

        with_mysql_table(
            &pool,
            |q| format!("CREATE TABLE {q} (id BIGINT UNSIGNED PRIMARY KEY, note VARCHAR(64), parent BIGINT UNSIGNED)"),
            |table| async move {
                let q = quote_ident_mysql(&table)?;
                // `parent` points at a row inserted later: only valid with FK checks off, which
                // mysqldump does inside a version comment.
                let dump = format!(
                    "-- MySQL dump 10.13\n\
                     /*!40014 SET @OLD_FOREIGN_KEY_CHECKS=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0 */;\n\
                     ALTER TABLE {q} ADD CONSTRAINT `{table}_fk` FOREIGN KEY (parent) REFERENCES {q} (id);\n\
                     LOCK TABLES {q} WRITE;\n\
                     /*!40000 ALTER TABLE {q} DISABLE KEYS */;\n\
                     INSERT INTO {q} VALUES (18446744073709551614,'it\\'s; ok',18446744073709551615),(18446744073709551615,'b',NULL);\n\
                     /*!40000 ALTER TABLE {q} ENABLE KEYS */;\n\
                     UNLOCK TABLES;\n\
                     /*!40014 SET FOREIGN_KEY_CHECKS=@OLD_FOREIGN_KEY_CHECKS */;\n"
                );
                let done = import_sql_reader_on_pool(
                    pool_ref,
                    BufReader::new(Cursor::new(dump.into_bytes())),
                    &dump_request(&conn_id),
                    &CancellationToken::new(),
                    &ImportProgressSink::Noop,
                )
                .await?;
                assert_eq!(done.error, None);

                let key = cells(&[("id", "18446744073709551614")]);
                let updated =
                    update_row(pool_ref, &schema, &table, &key, &cells(&[("note", "edited")])).await?;
                assert_eq!(updated, 1, "only the exact key may match");
                let page = query_rows(pool_ref, &page_request(&schema, &table)).await?;
                let note = |id: &str| {
                    page.rows
                        .iter()
                        .find(|r| r["id"] == DbCellValue::String(id.to_string()))
                        .map(|r| r["note"].clone())
                };
                assert_eq!(note("18446744073709551614"), Some(DbCellValue::String("edited".to_string())));
                assert_eq!(note("18446744073709551615"), Some(DbCellValue::String("b".to_string())));
                Ok(())
            },
        )
        .await?;
        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_mysql_grid_shows_stored_values_of_every_type() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = TempDirGuard::new("keel-it-my-grid")?;
        let mgr = new_test_manager(dir.path());
        let profile = register_and_connect_uri(&mgr, "Live MySQL grid", &mysql_test_url()).await?;
        let pool = mgr.get_pool(&profile.id).await?;
        let pool_ref = &pool;
        let schema = profile.database.clone();

        with_mysql_table(
            &pool,
            |q| {
                format!(
                    "CREATE TABLE {q} (id INT PRIMARY KEY, dec_v DECIMAL(12,2), dt DATETIME, ts TIMESTAMP NULL, \
                     d DATE, t TIME, js JSON, u INT UNSIGNED, y YEAR, e ENUM('a','b'), f FLOAT, empty_v DECIMAL(5,2))"
                )
            },
            |table| async move {
                let mut row = cells(&[
                    ("dec_v", "12.30"),
                    ("dt", "2026-01-02 03:04:05"),
                    ("ts", "2026-01-02 03:04:05"),
                    ("d", "2026-01-02"),
                    ("t", "03:04:05"),
                    ("js", "{\"a\": 1}"),
                    ("u", "4000000000"),
                    ("y", "2026"),
                    ("e", "b"),
                    ("f", "1.5"),
                ]);
                row.insert("id".to_string(), DbCellValue::Int(1));
                assert_eq!(insert_row(pool_ref, &schema, &table, &row).await?, 1);
                let page = query_rows(pool_ref, &page_request(&schema, &table)).await?;
                let shown = &page.rows[0];
                for column in ["dec_v", "dt", "ts", "d", "t", "js", "u", "y", "e", "f"] {
                    assert_non_null_decoded(&shown[column], column);
                }
                assert_eq!(shown["dec_v"], DbCellValue::String("12.30".to_string()));
                assert_eq!(shown["u"], DbCellValue::Int(4_000_000_000));
                assert_eq!(shown["empty_v"], DbCellValue::Null);
                Ok(())
            },
        )
        .await?;
        mgr.disconnect(&profile.id).await?;
        Ok(())
    })
    .await?
}

/// A read-only connection refuses writes in Keel, and its session refuses what gets past that.
async fn assert_read_only_connection(uri: &str, hidden_write: &str) -> TestResult {
    let dir = TempDirGuard::new("keel-it-readonly")?;
    let mgr = new_test_manager(dir.path());
    let profile = register_and_connect_uri(&mgr, "Live read-only", uri).await?;
    let table = unique_ident("ro");
    let run = |sql: String| {
        let request = sql_req("a", &profile.id, None, &sql);
        execute_sql_in_tab(&mgr, request)
    };
    let created = run(format!(
        "CREATE TABLE {table} (id int); INSERT INTO {table} VALUES (1)"
    ));
    assert_eq!(created.await?.error, None);

    mgr.set_read_only(&profile.id, true, None).await?;
    let blocked = run(format!("INSERT INTO {table} VALUES (2)")).await;
    assert_eq!(blocked.err().map(|e| e.code), Some("DB_READ_ONLY".into()));
    let read = run(format!("SELECT count(*) FROM {table}")).await?;
    assert_eq!(read.rows, vec![vec![DbCellValue::Int(1)]]);

    let pool = mgr.get_pool(&profile.id).await?;
    let sql = hidden_write.replace("{table}", &table);
    let refused = match pool.as_ref() {
        ActiveDbPool::Postgres(pg) => sqlx::query(&sql).execute(pg).await.is_err(),
        ActiveDbPool::Mysql(my) => sqlx::query(&sql).execute(my).await.is_err(),
        _ => return Err("expected a SQL server".into()),
    };
    assert!(refused, "the session itself must be read-only");
    drop(pool);

    mgr.set_read_only(&profile.id, false, None).await?;
    let mut drop_table = sql_req("a", &profile.id, None, &format!("DROP TABLE {table}"));
    drop_table.confirmed_destructive = true;
    assert_eq!(execute_sql_in_tab(&mgr, drop_table).await?.error, None);
    mgr.disconnect(&profile.id).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_postgres_read_only_connection_refuses_writes() -> TestResult {
    let hidden = "DO $$ BEGIN INSERT INTO {table} VALUES (3); END $$";
    tokio::time::timeout(
        TEST_TIMEOUT,
        assert_read_only_connection(&pg_test_url(), hidden),
    )
    .await?
}

#[tokio::test]
#[ignore = "needs live database; run with scripts/quality-gate.ps1 -Live"]
async fn live_mysql_read_only_connection_refuses_writes() -> TestResult {
    let hidden = "INSERT INTO {table} VALUES (3)";
    let url = mysql_test_url();
    let check = assert_read_only_connection(&url, hidden);
    tokio::time::timeout(TEST_TIMEOUT, check).await?
}
