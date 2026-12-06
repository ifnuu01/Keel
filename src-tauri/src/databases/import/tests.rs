use super::{
    import_csv_on_pool, import_sql_reader_on_pool, parse_csv_record_from_reader, preview_csv_file,
    validate_column_mapping, validate_import_file_path, CsvColumnMapping, CsvImportRequest,
    ImportCommitMode, ImportProgress, ImportProgressSink, SqlImportRequest, StreamingSqlSplitter,
};
use crate::contracts::DbColumnDef;
use crate::databases::schema_crud::ActiveDbPool;
use crate::databases::sql_console::{
    run_statements_batched, split_into_batches, ScriptBatchOptions, ScriptCommitMode,
    ScriptProgress, ScriptProgressSink,
};
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::Row;
use std::io::Cursor;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::io::BufReader;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

async fn setup_sqlite_pool() -> Result<ActiveDbPool, Box<dyn std::error::Error>> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;

    sqlx::query(
        r"
        CREATE TABLE items (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            note TEXT
        )
        ",
    )
    .execute(&pool)
    .await?;

    Ok(ActiveDbPool::Sqlite(pool))
}

async fn count_items(pool: &ActiveDbPool) -> Result<i64, Box<dyn std::error::Error>> {
    let ActiveDbPool::Sqlite(sq) = pool else {
        return Err("expected sqlite pool".into());
    };
    let row = sqlx::query("SELECT COUNT(*) FROM items")
        .fetch_one(sq)
        .await?;
    Ok(row.try_get::<i64, _>(0)?)
}

#[tokio::test]
async fn csv_parser_handles_bom_nested_quotes_commas_newlines_and_mixed_eol(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = "\u{FEFF}id,name,note\r\n1,\"Alice, \"\"The Dev\"\"\",\"Line 1\nLine 2\"\n2,\"Bob\",\"Multi\r\nCRLF cell\"\r\n";
    let mut reader = BufReader::new(Cursor::new(payload.as_bytes()));

    let header = parse_csv_record_from_reader(&mut reader, true).await?;
    assert_eq!(
        header,
        Some(vec![
            "id".to_string(),
            "name".to_string(),
            "note".to_string()
        ])
    );

    let row1 = parse_csv_record_from_reader(&mut reader, false).await?;
    assert_eq!(
        row1,
        Some(vec![
            "1".to_string(),
            "Alice, \"The Dev\"".to_string(),
            "Line 1\nLine 2".to_string()
        ])
    );

    let row2 = parse_csv_record_from_reader(&mut reader, false).await?;
    assert_eq!(
        row2,
        Some(vec![
            "2".to_string(),
            "Bob".to_string(),
            "Multi\r\nCRLF cell".to_string()
        ])
    );

    let eof = parse_csv_record_from_reader(&mut reader, false).await?;
    assert_eq!(eof, None);
    Ok(())
}

#[tokio::test]
async fn csv_parser_rejects_unterminated_quote() {
    let payload = "id,name\n1,\"unclosed value";
    let mut reader = BufReader::new(Cursor::new(payload.as_bytes()));
    let _ = parse_csv_record_from_reader(&mut reader, true).await;
    let err = parse_csv_record_from_reader(&mut reader, false).await;
    assert!(matches!(err, Err(ref e) if e.code == "IMPORT_CSV_PARSE_ERROR"));
}

#[test]
fn validate_column_mapping_rejects_unknown_and_duplicate_columns() {
    let table_cols = vec![
        DbColumnDef {
            name: "id".to_string(),
            data_type: "INTEGER".to_string(),
            nullable: false,
            is_primary_key: true,
            default_value: None,
        },
        DbColumnDef {
            name: "name".to_string(),
            data_type: "TEXT".to_string(),
            nullable: false,
            is_primary_key: false,
            default_value: None,
        },
    ];
    let headers = vec!["id".to_string(), "missing".to_string()];

    let unknown = validate_column_mapping(
        &headers,
        &table_cols,
        &[
            CsvColumnMapping {
                csv_index: 0,
                column_name: "id".to_string(),
            },
            CsvColumnMapping {
                csv_index: 1,
                column_name: "nonexistent".to_string(),
            },
        ],
    );
    assert!(matches!(unknown, Err(ref e) if e.code == "IMPORT_HEADER_MISMATCH"));

    let dup = validate_column_mapping(
        &headers,
        &table_cols,
        &[
            CsvColumnMapping {
                csv_index: 0,
                column_name: "id".to_string(),
            },
            CsvColumnMapping {
                csv_index: 1,
                column_name: "id".to_string(),
            },
        ],
    );
    assert!(matches!(dup, Err(ref e) if e.code == "IMPORT_HEADER_MISMATCH"));

    let oob = validate_column_mapping(
        &headers,
        &table_cols,
        &[CsvColumnMapping {
            csv_index: 5,
            column_name: "id".to_string(),
        }],
    );
    assert!(matches!(oob, Err(ref e) if e.code == "IMPORT_HEADER_MISMATCH"));
}

#[tokio::test]
async fn oversized_file_is_rejected_before_reading() -> Result<(), Box<dyn std::error::Error>> {
    let temp_path = std::env::temp_dir().join(format!("keel-import-size-{}.csv", Uuid::new_v4()));
    tokio::fs::write(&temp_path, "id,name\n1,Alice\n2,Bob\n").await?;

    let err = validate_import_file_path(&temp_path, 8).await;
    assert!(matches!(err, Err(ref e) if e.code == "IMPORT_FILE_TOO_LARGE"));

    let preview = preview_csv_file(&temp_path, Some(5)).await?;
    assert_eq!(preview.headers, vec!["id", "name"]);
    assert_eq!(preview.preview_rows.len(), 2);

    let _ = tokio::fs::remove_file(&temp_path).await;
    Ok(())
}

#[tokio::test]
async fn sqlite_csv_import_happy_path_and_constraint_rollback(
) -> Result<(), Box<dyn std::error::Error>> {
    let pool = setup_sqlite_pool().await?;
    let events = Arc::new(StdMutex::new(Vec::<ImportProgress>::new()));
    let sink = ImportProgressSink::Collector(Arc::clone(&events));
    let token = CancellationToken::new();

    let csv_ok = "id,name,note\n1,Alpha,first\n2,Beta,\n3,Gamma,\"quoted, note\"\n";
    let req = CsvImportRequest {
        import_id: "imp-1".to_string(),
        connection_id: "conn-1".to_string(),
        db_name: None,
        schema: "main".to_string(),
        table: "items".to_string(),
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
        batch_timeout_secs: Some(10),
    };

    let res = import_csv_on_pool(
        &pool,
        BufReader::new(Cursor::new(csv_ok.as_bytes())),
        &req,
        &token,
        &sink,
    )
    .await?;
    assert_eq!(res.error, None);
    assert_eq!(res.rows_imported, 3);
    assert!(!res.rolled_back);
    assert_eq!(count_items(&pool).await?, 3);

    // Now test NOT NULL violation on row #2 in a fresh table -> full rollback!
    let pool2 = setup_sqlite_pool().await?;
    let csv_bad =
        "id,name,note\n1,ValidRow,ok\n2,,null-name-violates-not-null\n3,NeverInserted,x\n";
    let res_bad = import_csv_on_pool(
        &pool2,
        BufReader::new(Cursor::new(csv_bad.as_bytes())),
        &req,
        &token,
        &ImportProgressSink::Noop,
    )
    .await?;
    assert!(res_bad.rolled_back);
    assert_eq!(res_bad.failed_row, Some(2));
    assert!(res_bad
        .error
        .as_deref()
        .is_some_and(|m| m.contains("Row #2")));
    assert_eq!(count_items(&pool2).await?, 0);

    pool.close().await;
    pool2.close().await;
    Ok(())
}

#[tokio::test]
async fn streaming_sql_import_and_rollback_on_error() -> Result<(), Box<dyn std::error::Error>> {
    let mut splitter = StreamingSqlSplitter::new();
    let mut out = Vec::new();
    splitter.push_line("-- header comment\n", &mut out)?;
    splitter.push_line(
        "INSERT INTO items (id, name) VALUES (1, 'a;b');\n",
        &mut out,
    )?;
    splitter.push_line(
        "INSERT INTO items (id, name) VALUES (2, $$c;d$$);\n",
        &mut out,
    )?;
    splitter.finish(&mut out);
    assert_eq!(out.len(), 2);

    let pool = setup_sqlite_pool().await?;
    let sql_bad = "INSERT INTO items (id, name) VALUES (1, 'ok');\nINSERT INTO items (id, name) VALUES (1, 'dup-pk');\n";
    let req = SqlImportRequest {
        import_id: "sql-imp-1".to_string(),
        connection_id: "conn-1".to_string(),
        db_name: None,
        file_path: "mem.sql".to_string(),
        commit_mode: ImportCommitMode::Atomic,
        batch_size: Some(10),
        batch_timeout_secs: Some(10),
    };
    let res = import_sql_reader_on_pool(
        &pool,
        BufReader::new(Cursor::new(sql_bad.as_bytes())),
        &req,
        &CancellationToken::new(),
        &ImportProgressSink::Noop,
    )
    .await?;
    assert!(res.rolled_back);
    assert_eq!(res.failed_row, Some(2));
    assert_eq!(count_items(&pool).await?, 0);

    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn script_runner_10k_inserts_benchmark_and_rollback() -> Result<(), Box<dyn std::error::Error>>
{
    let chunks = split_into_batches(&[1, 2, 3, 4, 5], 2);
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[2], &[5]);

    // 1. Rollback on error mid-script
    let pool_rb = setup_sqlite_pool().await?;
    let stmts_rb = vec![
        "INSERT INTO items (id, name) VALUES (1, 'one')".to_string(),
        "INSERT INTO items (id, name) VALUES (2, 'two')".to_string(),
        "INSERT INTO items (id, name) VALUES (1, 'duplicate-pk')".to_string(),
    ];
    let rb_out = run_statements_batched(
        &pool_rb,
        &stmts_rb,
        ScriptBatchOptions {
            commit_mode: ScriptCommitMode::Atomic,
            batch_size: 2,
            batch_timeout: Duration::from_secs(10),
        },
        &CancellationToken::new(),
        &ScriptProgressSink::Noop,
    )
    .await;
    assert!(rb_out.rolled_back);
    assert_eq!(rb_out.failed_statement_index, Some(3));
    assert_eq!(count_items(&pool_rb).await?, 0);
    pool_rb.close().await;

    // 2. Cancellation before start -> clean rollback
    let pool_cancel = setup_sqlite_pool().await?;
    let pre_cancelled = CancellationToken::new();
    pre_cancelled.cancel();
    let cancel_out = run_statements_batched(
        &pool_cancel,
        &stmts_rb[..2],
        ScriptBatchOptions {
            commit_mode: ScriptCommitMode::Atomic,
            batch_size: 1,
            batch_timeout: Duration::from_secs(10),
        },
        &pre_cancelled,
        &ScriptProgressSink::Noop,
    )
    .await;
    assert!(cancel_out.cancelled);
    assert!(cancel_out.rolled_back);
    assert_eq!(count_items(&pool_cancel).await?, 0);
    pool_cancel.close().await;

    // 3. 10,000 INSERTs benchmark: autocommit vs batched single-transaction
    let statements: Vec<String> = (1..=10_000_i64)
        .map(|i| format!("INSERT INTO items (id, name, note) VALUES ({i}, 'item_{i}', 'bench')"))
        .collect();

    let pool_auto = setup_sqlite_pool().await?;
    let auto_start = Instant::now();
    if let ActiveDbPool::Sqlite(ref sq) = pool_auto {
        for stmt in &statements {
            sqlx::query(stmt).execute(sq).await?;
        }
    }
    let auto_ms = auto_start.elapsed().as_millis();
    assert_eq!(count_items(&pool_auto).await?, 10_000);
    pool_auto.close().await;

    let pool_batched = setup_sqlite_pool().await?;
    let progress_events = Arc::new(StdMutex::new(Vec::<ScriptProgress>::new()));
    let sink = ScriptProgressSink::Collector(Arc::clone(&progress_events));
    let batch_start = Instant::now();
    let out = run_statements_batched(
        &pool_batched,
        &statements,
        ScriptBatchOptions {
            commit_mode: ScriptCommitMode::Atomic,
            batch_size: 500,
            batch_timeout: Duration::from_secs(30),
        },
        &CancellationToken::new(),
        &sink,
    )
    .await;
    let batch_ms = batch_start.elapsed().as_millis();
    assert_eq!(out.error, None);
    assert_eq!(out.statement_count, 10_000);
    assert_eq!(out.executed_statements, 10_000);
    assert_eq!(out.affected_rows, 10_000);
    assert_eq!(count_items(&pool_batched).await?, 10_000);

    let collected = progress_events.lock().map_or_default(|g| g.clone());
    assert!(matches!(
        collected.first(),
        Some(ScriptProgress::Started { total: 10_000 })
    ));
    assert!(matches!(
        collected.last(),
        Some(ScriptProgress::Finished {
            statement_count: 10_000,
            affected_rows: 10_000,
            ..
        })
    ));

    #[allow(
        clippy::print_stderr,
        reason = "benchmark timing output recorded for TKT-KEEL-43 penjelasan.md"
    )]
    {
        eprintln!("BENCH_10K_INSERTS autocommit_ms={auto_ms} batched_tx_ms={batch_ms}");
    }

    pool_batched.close().await;
    Ok(())
}
