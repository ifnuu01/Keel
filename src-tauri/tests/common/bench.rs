use crate::common::{emit_bench_line, sample_rss_mb, unique_ident, TempDirGuard, TestResult};
use futures_util::StreamExt;
use keel_lib::databases::import::{
    import_csv_on_pool, CsvColumnMapping, CsvImportRequest, ImportCommitMode, ImportProgressSink,
};
use keel_lib::databases::schema_crud::{quote_ident_pg, ActiveDbPool};
use keel_lib::databases::sql_console::{
    decode_pg_row_cells, decode_sqlite_row_cells, execute_sql_in_tab, run_statements_batched,
    ScriptBatchOptions, ScriptCommitMode, ScriptProgressSink, SqlExecuteRequest, TxMode,
};
use keel_lib::databases::DatabaseManager;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::io::Cursor;
use std::str::FromStr;
use std::time::{Duration, Instant};
use tokio::io::BufReader;
use tokio_util::sync::CancellationToken;

fn format_bench_json(
    engine: &str,
    scenario: &str,
    rows: u64,
    elapsed_ms: u128,
    peak_rss_mb: f64,
    notes: &str,
) -> String {
    let secs = (elapsed_ms as f64) / 1000.0;
    let rows_per_sec = if secs > 0.0 {
        (rows as f64) / secs
    } else {
        rows as f64
    };
    serde_json::json!({
        "engine": engine,
        "scenario": scenario,
        "rows": rows,
        "elapsedMs": elapsed_ms,
        "rowsPerSec": rows_per_sec.round(),
        "peakRssMb": (peak_rss_mb * 100.0).round() / 100.0,
        "notes": notes,
    })
    .to_string()
}

fn record_metric(
    engine: &str,
    scenario: &str,
    rows: u64,
    elapsed_ms: u128,
    peak_rss_mb: f64,
    notes: &str,
) {
    let payload = format_bench_json(engine, scenario, rows, elapsed_ms, peak_rss_mb, notes);
    emit_bench_line(&format!("BENCH_JSON {payload}"));
}

fn build_10k_insert_statements(table: &str) -> Vec<String> {
    (1..=10_000_u64)
        .map(|i| {
            format!(
                "INSERT INTO {table} (id, name, note) VALUES ({i}, 'user_{i}', 'keel_bench_payload')"
            )
        })
        .collect()
}

fn build_10k_csv_payload() -> String {
    let mut out = String::with_capacity(10_000 * 36);
    out.push_str("id,name,note\n");
    for i in 1..=10_000_u64 {
        use std::fmt::Write as _;
        let _ = writeln!(out, "{i},user_{i},keel_bench_payload");
    }
    out
}

fn bench_mappings() -> Vec<CsvColumnMapping> {
    vec![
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
    ]
}

/// Runs 10,000-insert (autocommit vs batched transaction vs multi-row CSV import)
/// and 1,000,000-row SELECT benchmarks on SQLite.
pub async fn run_sqlite_benchmarks() -> TestResult {
    let temp = TempDirGuard::new("keel-bench-sqlite")?;
    let mut peak_rss = sample_rss_mb();

    // 1. In-memory SQLite: autocommit vs batched transaction vs multi-row CSV import (10k rows)
    let stmts = build_10k_insert_statements("bench_items");
    let ddl = "CREATE TABLE bench_items (id INTEGER PRIMARY KEY, name TEXT NOT NULL, note TEXT)";

    let mem_auto = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;
    sqlx::query(ddl).execute(&mem_auto).await?;
    let t0 = Instant::now();
    for stmt in &stmts {
        sqlx::query(stmt).execute(&mem_auto).await?;
    }
    let auto_ms = t0.elapsed().as_millis();
    peak_rss = peak_rss.max(sample_rss_mb());
    record_metric(
        "sqlite-memory",
        "10k_insert_autocommit",
        10_000,
        auto_ms,
        peak_rss,
        "10k individual sqlx::query().execute()",
    );
    mem_auto.close().await;

    let mem_batch = ActiveDbPool::Sqlite(
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?,
    );
    if let ActiveDbPool::Sqlite(ref sq) = mem_batch {
        sqlx::query(ddl).execute(sq).await?;
    }
    let t1 = Instant::now();
    let batch_out = run_statements_batched(
        &mem_batch,
        &stmts,
        ScriptBatchOptions {
            commit_mode: ScriptCommitMode::Atomic,
            batch_size: 500,
            batch_timeout: Duration::from_secs(60),
        },
        &CancellationToken::new(),
        &ScriptProgressSink::Noop,
    )
    .await;
    let batch_ms = t1.elapsed().as_millis();
    assert!(batch_out.error.is_none());
    assert_eq!(batch_out.executed_statements, 10_000);
    peak_rss = peak_rss.max(sample_rss_mb());
    record_metric(
        "sqlite-memory",
        "10k_insert_batched_tx",
        10_000,
        batch_ms,
        peak_rss,
        "ScriptCommitMode::Atomic batch_size=500",
    );
    mem_batch.close().await;

    let csv_payload = build_10k_csv_payload();
    let mem_csv = ActiveDbPool::Sqlite(
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?,
    );
    if let ActiveDbPool::Sqlite(ref sq) = mem_csv {
        sqlx::query(ddl).execute(sq).await?;
    }
    let csv_req = CsvImportRequest {
        import_id: "bench-sqlite-csv".to_string(),
        connection_id: "bench".to_string(),
        db_name: None,
        schema: "main".to_string(),
        table: "bench_items".to_string(),
        file_path: "mem.csv".to_string(),
        mappings: bench_mappings(),
        has_header: true,
        empty_as_null: true,
        commit_mode: ImportCommitMode::Atomic,
        batch_size: Some(1_000),
        batch_timeout_secs: Some(60),
    };
    let t2 = Instant::now();
    let csv_out = import_csv_on_pool(
        &mem_csv,
        BufReader::new(Cursor::new(csv_payload.as_bytes())),
        &csv_req,
        &CancellationToken::new(),
        &ImportProgressSink::Noop,
    )
    .await?;
    let csv_ms = t2.elapsed().as_millis();
    assert_eq!(csv_out.rows_imported, 10_000);
    peak_rss = peak_rss.max(sample_rss_mb());
    record_metric(
        "sqlite-memory",
        "10k_insert_multirow_csv",
        10_000,
        csv_ms,
        peak_rss,
        "import_csv_on_pool multi-row parameterized INSERT",
    );
    mem_csv.close().await;

    // 2. File-backed WAL SQLite: 1,000,000-row table SELECT (bounded Console + full streaming scan)
    let db_file = temp.path().join("bench_1m.sqlite");
    let db_str = db_file.to_string_lossy().into_owned();
    let opts = SqliteConnectOptions::from_str(&format!("sqlite://{db_str}"))?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal);
    let seed_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await?;
    sqlx::query("CREATE TABLE million_rows (id INTEGER PRIMARY KEY, label TEXT NOT NULL)")
        .execute(&seed_pool)
        .await?;
    // Seed 1,000,000 rows fast using recursive CTE inside one transaction
    let t_seed = Instant::now();
    sqlx::query(
        r"
        WITH RECURSIVE cnt(x) AS (
            SELECT 1
            UNION ALL
            SELECT x + 1 FROM cnt WHERE x < 1000000
        )
        INSERT INTO million_rows (id, label)
        SELECT x, 'row_' || x FROM cnt;
        ",
    )
    .execute(&seed_pool)
    .await?;
    let seed_ms = t_seed.elapsed().as_millis();
    peak_rss = peak_rss.max(sample_rss_mb());
    record_metric(
        "sqlite-wal",
        "1m_seed_cte_insert",
        1_000_000,
        seed_ms,
        peak_rss,
        "Recursive CTE seed into file-backed WAL SQLite",
    );

    // Measure full 1M-row streaming scan + typed decode (without holding all 1M Vecs in RAM)
    let t_stream = Instant::now();
    let mut stream = sqlx::query("SELECT id, label FROM million_rows").fetch(&seed_pool);
    let mut streamed: u64 = 0;
    while let Some(row_res) = stream.next().await {
        let row = row_res?;
        let cells = decode_sqlite_row_cells(&row);
        std::hint::black_box(cells);
        streamed = streamed.saturating_add(1);
        if streamed.is_multiple_of(250_000) {
            peak_rss = peak_rss.max(sample_rss_mb());
        }
    }
    drop(stream);
    let stream_ms = t_stream.elapsed().as_millis();
    assert_eq!(streamed, 1_000_000);
    peak_rss = peak_rss.max(sample_rss_mb());
    record_metric(
        "sqlite-wal",
        "1m_select_stream_decode",
        1_000_000,
        stream_ms,
        peak_rss,
        "sqlx streaming fetch + decode_sqlite_row_cells",
    );
    seed_pool.close().await;

    // Measure bounded SQL Console execute_sql_in_tab on the 1M-row table (row_limit = 1_000 and 10_000)
    let mgr = crate::common::new_test_manager(temp.path());
    let profile =
        crate::common::register_and_connect_sqlite_file(&mgr, &db_file, "Bench1M").await?;

    for limit in [1_000_u32, 10_000_u32] {
        let tab_id = format!("bench-tab-{limit}");
        let t_q = Instant::now();
        let res = execute_sql_in_tab(
            &mgr,
            SqlExecuteRequest {
                tab_id: tab_id.clone(),
                connection_id: profile.id.clone(),
                db_name: None,
                sql: "SELECT id, label FROM million_rows".to_string(),
                confirmed_destructive: false,
                row_limit: Some(limit),
                tx_mode: TxMode::Auto,
                timeout_secs: Some(60),
            },
        )
        .await?;
        let q_ms = t_q.elapsed().as_millis();
        assert!(res.error.is_none());
        assert!(res.truncated);
        assert_eq!(res.rows.len(), usize::try_from(limit).unwrap_or(0));
        peak_rss = peak_rss.max(sample_rss_mb());
        record_metric(
            "sqlite-wal",
            &format!("1m_select_console_cap_{limit}"),
            u64::from(limit),
            q_ms,
            peak_rss,
            "execute_sql_in_tab bounded streaming take(limit + 1)",
        );
        mgr.sql_sessions.close_tab(&tab_id).await;
    }

    mgr.disconnect(&profile.id).await?;
    Ok(())
}

/// Runs 10k-insert (autocommit vs batched vs COPY) and 1M-row SELECT benchmarks on live Postgres.
pub async fn run_postgres_benchmarks(mgr: &DatabaseManager, conn_id: &str) -> TestResult {
    let pool = mgr.get_pool(conn_id).await?;
    let ActiveDbPool::Postgres(ref pg) = *pool else {
        return Err("expected Postgres pool".into());
    };
    let schema = unique_ident("keel_bench");
    let q_schema = quote_ident_pg(&schema)?;
    sqlx::query(&format!("CREATE SCHEMA {q_schema}"))
        .execute(pg)
        .await?;

    let outcome = run_pg_bench_inner(mgr, conn_id, &pool, pg, &schema, &q_schema).await;
    let cleanup = sqlx::query(&format!("DROP SCHEMA IF EXISTS {q_schema} CASCADE"))
        .execute(pg)
        .await;
    outcome?;
    cleanup?;
    Ok(())
}

async fn run_pg_bench_inner(
    mgr: &DatabaseManager,
    conn_id: &str,
    pool: &ActiveDbPool,
    pg: &sqlx::PgPool,
    schema: &str,
    q_schema: &str,
) -> TestResult {
    let mut peak_rss = sample_rss_mb();
    let tbl_auto = format!("{q_schema}.bench_auto");
    let tbl_batch = format!("{q_schema}.bench_batch");
    let tbl_copy = format!("{q_schema}.bench_copy");

    for tbl in [&tbl_auto, &tbl_batch, &tbl_copy] {
        sqlx::query(&format!(
            "CREATE TABLE {tbl} (id BIGINT PRIMARY KEY, name TEXT NOT NULL, note TEXT)"
        ))
        .execute(pg)
        .await?;
    }

    // 1. 10k individual autocommit INSERTs
    let stmts_auto = build_10k_insert_statements(&tbl_auto);
    let t0 = Instant::now();
    for stmt in &stmts_auto {
        sqlx::query(stmt).execute(pg).await?;
    }
    let auto_ms = t0.elapsed().as_millis();
    peak_rss = peak_rss.max(sample_rss_mb());
    record_metric(
        "postgres",
        "10k_insert_autocommit",
        10_000,
        auto_ms,
        peak_rss,
        "10k individual autocommit statements",
    );

    // 2. 10k batched transaction INSERTs via ScriptRunner
    let stmts_batch = build_10k_insert_statements(&tbl_batch);
    let t1 = Instant::now();
    let batch_out = run_statements_batched(
        pool,
        &stmts_batch,
        ScriptBatchOptions {
            commit_mode: ScriptCommitMode::Atomic,
            batch_size: 500,
            batch_timeout: Duration::from_secs(120),
        },
        &CancellationToken::new(),
        &ScriptProgressSink::Noop,
    )
    .await;
    let batch_ms = t1.elapsed().as_millis();
    assert!(batch_out.error.is_none());
    peak_rss = peak_rss.max(sample_rss_mb());
    record_metric(
        "postgres",
        "10k_insert_batched_tx",
        10_000,
        batch_ms,
        peak_rss,
        "run_statements_batched Atomic batch_size=500",
    );

    // 3. 10k COPY ... FROM STDIN via import_csv_on_pool
    let csv_payload = build_10k_csv_payload();
    let csv_req = CsvImportRequest {
        import_id: "bench-pg-copy".to_string(),
        connection_id: conn_id.to_string(),
        db_name: None,
        schema: schema.to_string(),
        table: "bench_copy".to_string(),
        file_path: "mem.csv".to_string(),
        mappings: bench_mappings(),
        has_header: true,
        empty_as_null: true,
        commit_mode: ImportCommitMode::Atomic,
        batch_size: Some(1_000),
        batch_timeout_secs: Some(120),
    };
    let t2 = Instant::now();
    let copy_out = import_csv_on_pool(
        pool,
        BufReader::new(Cursor::new(csv_payload.as_bytes())),
        &csv_req,
        &CancellationToken::new(),
        &ImportProgressSink::Noop,
    )
    .await?;
    let copy_ms = t2.elapsed().as_millis();
    assert_eq!(copy_out.rows_imported, 10_000);
    peak_rss = peak_rss.max(sample_rss_mb());
    record_metric(
        "postgres",
        "10k_insert_copy_stdin",
        10_000,
        copy_ms,
        peak_rss,
        "import_csv_on_pool COPY ... FROM STDIN",
    );

    // 4. 1M-row SELECT on Postgres (bounded console caps + streaming 1M decode)
    for limit in [1_000_u32, 10_000_u32] {
        let tab_id = format!("bench-pg-{limit}");
        let t_q = Instant::now();
        let res = execute_sql_in_tab(
            mgr,
            SqlExecuteRequest {
                tab_id: tab_id.clone(),
                connection_id: conn_id.to_string(),
                db_name: None,
                sql: "SELECT g AS id, 'row_' || g AS label FROM generate_series(1, 1000000) AS g"
                    .to_string(),
                confirmed_destructive: false,
                row_limit: Some(limit),
                tx_mode: TxMode::Auto,
                timeout_secs: Some(120),
            },
        )
        .await?;
        let q_ms = t_q.elapsed().as_millis();
        assert!(res.error.is_none());
        assert!(res.truncated);
        peak_rss = peak_rss.max(sample_rss_mb());
        record_metric(
            "postgres",
            &format!("1m_select_console_cap_{limit}"),
            u64::from(limit),
            q_ms,
            peak_rss,
            "execute_sql_in_tab on generate_series(1, 1000000)",
        );
        mgr.sql_sessions.close_tab(&tab_id).await;
    }

    let t_stream = Instant::now();
    let mut stream =
        sqlx::query("SELECT g AS id, 'row_' || g AS label FROM generate_series(1, 1000000) AS g")
            .fetch(pg);
    let mut streamed: u64 = 0;
    while let Some(row_res) = stream.next().await {
        let row = row_res?;
        let cells = decode_pg_row_cells(&row);
        std::hint::black_box(cells);
        streamed = streamed.saturating_add(1);
        if streamed.is_multiple_of(250_000) {
            peak_rss = peak_rss.max(sample_rss_mb());
        }
    }
    drop(stream);
    let stream_ms = t_stream.elapsed().as_millis();
    assert_eq!(streamed, 1_000_000);
    record_metric(
        "postgres",
        "1m_select_stream_decode",
        1_000_000,
        stream_ms,
        peak_rss.max(sample_rss_mb()),
        "sqlx streaming fetch + decode_pg_row_cells",
    );

    Ok(())
}

/// Runs 10k-insert (autocommit vs batched vs multi-row CSV) benchmarks on live MySQL.
pub async fn run_mysql_benchmarks(
    mgr: &DatabaseManager,
    conn_id: &str,
    schema: &str,
) -> TestResult {
    let pool = mgr.get_pool(conn_id).await?;
    let ActiveDbPool::Mysql(ref my) = *pool else {
        return Err("expected MySQL pool".into());
    };
    let mut peak_rss = sample_rss_mb();
    let tbl_auto = unique_ident("bench_my_auto");
    let tbl_batch = unique_ident("bench_my_batch");
    let tbl_multi = unique_ident("bench_my_multi");

    for tbl in [&tbl_auto, &tbl_batch, &tbl_multi] {
        sqlx::query(&format!(
            "CREATE TABLE `{tbl}` (id BIGINT PRIMARY KEY, name VARCHAR(64) NOT NULL, note VARCHAR(64))"
        ))
        .execute(my)
        .await?;
    }

    let run_res = async {
        let stmts_auto = build_10k_insert_statements(&format!("`{tbl_auto}`"));
        let t0 = Instant::now();
        for stmt in &stmts_auto {
            sqlx::query(stmt).execute(my).await?;
        }
        let auto_ms = t0.elapsed().as_millis();
        peak_rss = peak_rss.max(sample_rss_mb());
        record_metric(
            "mysql",
            "10k_insert_autocommit",
            10_000,
            auto_ms,
            peak_rss,
            "10k individual autocommit statements",
        );

        let stmts_batch = build_10k_insert_statements(&format!("`{tbl_batch}`"));
        let t1 = Instant::now();
        let batch_out = run_statements_batched(
            &pool,
            &stmts_batch,
            ScriptBatchOptions {
                commit_mode: ScriptCommitMode::Atomic,
                batch_size: 500,
                batch_timeout: Duration::from_secs(120),
            },
            &CancellationToken::new(),
            &ScriptProgressSink::Noop,
        )
        .await;
        let batch_ms = t1.elapsed().as_millis();
        assert!(batch_out.error.is_none());
        peak_rss = peak_rss.max(sample_rss_mb());
        record_metric(
            "mysql",
            "10k_insert_batched_tx",
            10_000,
            batch_ms,
            peak_rss,
            "run_statements_batched Atomic batch_size=500",
        );

        let csv_payload = build_10k_csv_payload();
        let csv_req = CsvImportRequest {
            import_id: "bench-mysql-multi".to_string(),
            connection_id: conn_id.to_string(),
            db_name: None,
            schema: schema.to_string(),
            table: tbl_multi.clone(),
            file_path: "mem.csv".to_string(),
            mappings: bench_mappings(),
            has_header: true,
            empty_as_null: true,
            commit_mode: ImportCommitMode::Atomic,
            batch_size: Some(1_000),
            batch_timeout_secs: Some(120),
        };
        let t2 = Instant::now();
        let multi_out = import_csv_on_pool(
            &pool,
            BufReader::new(Cursor::new(csv_payload.as_bytes())),
            &csv_req,
            &CancellationToken::new(),
            &ImportProgressSink::Noop,
        )
        .await?;
        let multi_ms = t2.elapsed().as_millis();
        assert_eq!(multi_out.rows_imported, 10_000);
        peak_rss = peak_rss.max(sample_rss_mb());
        record_metric(
            "mysql",
            "10k_insert_multirow_csv",
            10_000,
            multi_ms,
            peak_rss,
            "import_csv_on_pool multi-row parameterized INSERT",
        );
        Ok::<(), crate::common::TestError>(())
    }
    .await;

    for tbl in [&tbl_auto, &tbl_batch, &tbl_multi] {
        let _ = sqlx::query(&format!("DROP TABLE IF EXISTS `{tbl}`"))
            .execute(my)
            .await;
    }
    run_res
}
