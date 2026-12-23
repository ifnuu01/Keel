use super::*;
use crate::contracts::{DbCellValue, DbEngine};
use crate::databases::{DatabaseManager, ManualConnectionInput};
use uuid::Uuid;

fn req(tab_id: &str, connection_id: &str, db_name: Option<&str>, sql: &str) -> SqlExecuteRequest {
    SqlExecuteRequest {
        tab_id: tab_id.to_string(),
        connection_id: connection_id.to_string(),
        db_name: db_name.map(str::to_string),
        sql: sql.to_string(),
        confirmed_destructive: false,
        row_limit: None,
        tx_mode: TxMode::Auto,
        timeout_secs: None,
    }
}

#[test]
fn splits_statements_respecting_quotes_and_comments() {
    let sql = r"
            -- leading ; comment
            SELECT 'hello;world', 'don''t;split';
            /* block ; comment */
            UPDATE users SET name = 'a;b' WHERE id = 1;
            SELECT 'unterminated string with ;
        ";
    let stmts = split_sql_statements(sql);
    assert_eq!(stmts.len(), 3);
    assert!(stmts[0].contains("'don''t;split'"));
    assert!(stmts[1].contains("UPDATE users"));
    assert!(stmts[2].contains("unterminated"));
}

#[test]
fn parses_use_and_psql_meta_commands() {
    assert_eq!(
        parse_meta_command("USE billing;"),
        Some(MetaCommand::UseDatabase("billing".to_string()))
    );
    assert_eq!(
        parse_meta_command("use `analytics_prod`;"),
        Some(MetaCommand::UseDatabase("analytics_prod".to_string()))
    );
    assert_eq!(
        parse_meta_command("\\c acme_dev"),
        Some(MetaCommand::UseDatabase("acme_dev".to_string()))
    );
    assert_eq!(
        parse_meta_command("\\connect \"billing\""),
        Some(MetaCommand::UseDatabase("billing".to_string()))
    );
    assert_eq!(
        parse_meta_command("SHOW DATABASES;"),
        Some(MetaCommand::ListDatabases)
    );
    assert_eq!(parse_meta_command("\\l"), Some(MetaCommand::ListDatabases));
    assert_eq!(parse_meta_command("SELECT 1"), None);
}

#[test]
fn detects_destructive_sql_and_ignores_safe_queries() {
    let drop_warn = detect_destructive_sql("DROP TABLE users;");
    assert_eq!(drop_warn.map(|w| w.kind), Some(DestructiveSqlKind::Drop));

    let trunc_warn = detect_destructive_sql("TRUNCATE TABLE audit_logs;");
    assert_eq!(
        trunc_warn.map(|w| w.kind),
        Some(DestructiveSqlKind::Truncate)
    );

    let del_warn = detect_destructive_sql("DELETE FROM sessions;");
    assert_eq!(
        del_warn.map(|w| w.kind),
        Some(DestructiveSqlKind::UnfilteredDelete)
    );

    let upd_warn = detect_destructive_sql("UPDATE accounts SET active = false;");
    assert_eq!(
        upd_warn.map(|w| w.kind),
        Some(DestructiveSqlKind::UnfilteredUpdate)
    );

    assert!(detect_destructive_sql("DELETE FROM sessions WHERE id = 42;").is_none());
    assert!(detect_destructive_sql("UPDATE accounts SET active = false WHERE id = 7;").is_none());
    assert!(detect_destructive_sql("SELECT 'DROP TABLE users' AS msg;").is_none());
    assert!(detect_destructive_sql("-- DROP TABLE users\nSELECT 1;").is_none());
    assert!(detect_destructive_sql("/* TRUNCATE TABLE x */ SELECT 42;").is_none());
}

#[test]
fn clamps_row_limit_and_timeout_safely() {
    assert_eq!(clamp_row_limit(None), DEFAULT_SQL_ROW_LIMIT);
    assert_eq!(clamp_row_limit(Some(0)), 1);
    assert_eq!(clamp_row_limit(Some(250)), 250);
    assert_eq!(clamp_row_limit(Some(999_999)), MAX_SQL_ROW_LIMIT);

    assert_eq!(clamp_timeout_secs(None), DEFAULT_SQL_TIMEOUT_SECS);
    assert_eq!(clamp_timeout_secs(Some(0)), MIN_SQL_TIMEOUT_SECS);
    assert_eq!(clamp_timeout_secs(Some(45)), 45);
    assert_eq!(clamp_timeout_secs(Some(9_999)), MAX_SQL_TIMEOUT_SECS);
}

#[test]
fn tx_mode_serializes_kebab_case_and_defaults_to_auto() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(TxMode::default(), TxMode::Auto);
    assert_eq!(serde_json::to_string(&TxMode::Auto)?, "\"auto\"");
    assert_eq!(
        serde_json::to_string(&TxMode::Transaction)?,
        "\"transaction\""
    );
    assert_eq!(serde_json::from_str::<TxMode>("\"auto\"")?, TxMode::Auto);
    assert_eq!(
        serde_json::from_str::<TxMode>("\"transaction\"")?,
        TxMode::Transaction
    );
    Ok(())
}

#[test]
fn decoder_helpers_bound_text_format_bytea_and_mark_unsupported() {
    // Small string unchanged
    assert_eq!(bound_cell_text("hello".to_string()), "hello");

    // Multi-byte UTF-8 string over 64 KiB truncates on a valid char boundary
    let huge = "é".repeat(MAX_CELL_TEXT_BYTES);
    let bounded = bound_cell_text(huge);
    assert!(bounded.contains("… [truncated "));
    assert!(bounded.len() < MAX_CELL_TEXT_BYTES + 64);

    // Bytea formatting
    assert_eq!(format_bytea(&[0xde, 0xad, 0xbe, 0xef]), "\\xdeadbeef");
    let big_blob = vec![0xab_u8; MAX_HEX_RAW_BYTES + 128];
    let formatted_blob = format_bytea(&big_blob);
    assert!(formatted_blob.starts_with("\\xabab"));
    assert!(formatted_blob.ends_with("… [truncated 128 bytes]"));

    // Unsupported marker is never NULL
    assert_eq!(
        unsupported_cell("INTERVAL"),
        DbCellValue::String("<unsupported: INTERVAL>".to_string())
    );
    assert_eq!(
        unsupported_cell("  "),
        DbCellValue::String("<unsupported: unknown>".to_string())
    );
}

#[tokio::test]
async fn per_tab_session_isolation_never_mutates_sibling_tabs() {
    let registry = SqlSessionRegistry::new();

    let t1 = registry
        .upsert_session("tab-1", "conn-pg", Some("acme_dev".to_string()))
        .await;
    let t2 = registry.upsert_session("tab-2", "conn-pg", None).await;

    assert_eq!(t1.db_name.as_deref(), Some("acme_dev"));
    assert_eq!(t2.db_name, None);

    let t2_updated = registry
        .set_tab_database("tab-2", "conn-pg", Some("billing".to_string()))
        .await;
    assert_eq!(t2_updated.db_name.as_deref(), Some("billing"));

    let t1_after = registry.get_session("tab-1").await;
    assert_eq!(
        t1_after.as_ref().and_then(|s| s.db_name.as_deref()),
        Some("acme_dev")
    );

    registry.close_tab("tab-2").await;
    assert!(registry.get_session("tab-2").await.is_none());
    assert_eq!(
        registry.get_session("tab-1").await.and_then(|s| s.db_name),
        Some("acme_dev".to_string())
    );

    // Cancelling an idle/missing tab is a safe no-op
    assert!(!registry.cancel_tab_query("tab-1").await);
    assert!(!registry.cancel_tab_query("missing-tab").await);
}

#[tokio::test]
async fn executes_sqlite_queries_with_guardrail_and_tab_isolation(
) -> Result<(), Box<dyn std::error::Error>> {
    let temp_dir = std::env::temp_dir().join(format!("keel-sql-test-{}", Uuid::new_v4()));
    let manager = DatabaseManager::new(temp_dir.to_string_lossy().into_owned());

    let saved = manager
        .save_manual_connection(ManualConnectionInput {
            id: None,
            name: "SQL Console Test SQLite".to_string(),
            engine: DbEngine::Sqlite,
            host: String::new(),
            port: 0,
            database: ":memory:".to_string(),
            username: String::new(),
            password: None,
            ssl_mode: crate::contracts::SslMode::Disable,
            ca_cert_path: None,
        })
        .await?;

    manager.connect(&saved.id).await?;

    manager
        .sql_sessions
        .upsert_session("tab-1", &saved.id, Some("acme_dev".to_string()))
        .await;
    manager
        .sql_sessions
        .upsert_session("tab-2", &saved.id, None)
        .await;

    let use_res =
        execute_sql_in_tab(&manager, req("tab-2", &saved.id, None, "USE billing;")).await?;
    assert!(use_res.switched_database);
    assert_eq!(use_res.active_db.as_deref(), Some("billing"));

    let tab1_session = manager.sql_sessions.get_session("tab-1").await;
    assert_eq!(
        tab1_session.and_then(|s| s.db_name),
        Some("acme_dev".to_string())
    );

    let create_res = execute_sql_in_tab(
        &manager,
        req(
            "tab-1",
            &saved.id,
            Some("acme_dev"),
            "CREATE TABLE items (id INTEGER PRIMARY KEY, label TEXT, raw_blob BLOB, note TEXT); \
             INSERT INTO items (id, label, raw_blob, note) VALUES (1, 'alpha', X'DEADBEEF', NULL), (2, 'beta', X'0102', 'ok');",
        ),
    )
    .await?;
    assert!(create_res.error.is_none());
    assert_eq!(create_res.affected_rows, Some(2));

    // Verify typed decoding: NULL stays Null, BLOB renders \x..., INT/TEXT decode cleanly
    let sel_res = execute_sql_in_tab(
        &manager,
        req(
            "tab-1",
            &saved.id,
            Some("acme_dev"),
            "SELECT id, label, raw_blob, note FROM items ORDER BY id;",
        ),
    )
    .await?;
    assert_eq!(sel_res.columns, vec!["id", "label", "raw_blob", "note"]);
    assert_eq!(sel_res.rows.len(), 2);
    assert!(!sel_res.truncated);
    assert_eq!(sel_res.rows[0][0], DbCellValue::Int(1));
    assert_eq!(sel_res.rows[0][1], DbCellValue::String("alpha".to_string()));
    assert_eq!(
        sel_res.rows[0][2],
        DbCellValue::String("\\xdeadbeef".to_string())
    );
    assert_eq!(sel_res.rows[0][3], DbCellValue::Null);

    // Unfiltered DELETE blocked by guardrail when confirmed_destructive = false
    let blocked = execute_sql_in_tab(
        &manager,
        req("tab-1", &saved.id, Some("acme_dev"), "DELETE FROM items;"),
    )
    .await?;
    assert!(blocked.requires_confirmation);
    assert_eq!(
        blocked.destructive_warning.map(|w| w.kind),
        Some(DestructiveSqlKind::UnfilteredDelete)
    );

    // Confirmed destructive DELETE executes cleanly
    let mut allowed_req = req("tab-1", &saved.id, Some("acme_dev"), "DELETE FROM items;");
    allowed_req.confirmed_destructive = true;
    let allowed = execute_sql_in_tab(&manager, allowed_req).await?;
    assert!(!allowed.requires_confirmation);
    assert_eq!(allowed.affected_rows, Some(2));

    let _ = std::fs::remove_dir_all(&temp_dir);
    Ok(())
}

#[tokio::test]
async fn sqlite_pinned_connection_preserves_temp_tables_and_manual_transactions(
) -> Result<(), Box<dyn std::error::Error>> {
    let temp_dir = std::env::temp_dir().join(format!("keel-sql-pin-{}", Uuid::new_v4()));
    let manager = DatabaseManager::new(temp_dir.to_string_lossy().into_owned());

    let saved = manager
        .save_manual_connection(ManualConnectionInput {
            id: None,
            name: "Pinned Tab SQLite".to_string(),
            engine: DbEngine::Sqlite,
            host: String::new(),
            port: 0,
            database: ":memory:".to_string(),
            username: String::new(),
            password: None,
            ssl_mode: crate::contracts::SslMode::Disable,
            ca_cert_path: None,
        })
        .await?;
    manager.connect(&saved.id).await?;

    // Run 1: create TEMP table on tab-1
    let r1 = execute_sql_in_tab(
        &manager,
        req(
            "tab-1",
            &saved.id,
            None,
            "CREATE TEMP TABLE scratch (k TEXT); INSERT INTO scratch VALUES ('persisted');",
        ),
    )
    .await?;
    assert!(r1.error.is_none());

    // Run 2: TEMP table is still visible in the SAME tab because the connection is pinned
    let r2 = execute_sql_in_tab(
        &manager,
        req("tab-1", &saved.id, None, "SELECT k FROM scratch;"),
    )
    .await?;
    assert!(r2.error.is_none());
    assert_eq!(
        r2.rows,
        vec![vec![DbCellValue::String("persisted".to_string())]]
    );

    // Manual BEGIN / ROLLBACK across separate runs in Auto mode
    let r3 = execute_sql_in_tab(
        &manager,
        req(
            "tab-1",
            &saved.id,
            None,
            "BEGIN; INSERT INTO scratch VALUES ('uncommitted');",
        ),
    )
    .await?;
    assert!(r3.error.is_none());

    let r4 = execute_sql_in_tab(
        &manager,
        req(
            "tab-1",
            &saved.id,
            None,
            "ROLLBACK; SELECT COUNT(*) FROM scratch;",
        ),
    )
    .await?;
    assert!(r4.error.is_none());
    assert_eq!(r4.rows, vec![vec![DbCellValue::Int(1)]]);

    let _ = std::fs::remove_dir_all(&temp_dir);
    Ok(())
}

#[tokio::test]
async fn sqlite_transaction_mode_rolls_back_on_error_and_row_limit_truncates(
) -> Result<(), Box<dyn std::error::Error>> {
    let temp_dir = std::env::temp_dir().join(format!("keel-sql-tx-{}", Uuid::new_v4()));
    let manager = DatabaseManager::new(temp_dir.to_string_lossy().into_owned());

    let saved = manager
        .save_manual_connection(ManualConnectionInput {
            id: None,
            name: "Tx & Limit SQLite".to_string(),
            engine: DbEngine::Sqlite,
            host: String::new(),
            port: 0,
            database: ":memory:".to_string(),
            username: String::new(),
            password: None,
            ssl_mode: crate::contracts::SslMode::Disable,
            ca_cert_path: None,
        })
        .await?;
    manager.connect(&saved.id).await?;

    let setup = execute_sql_in_tab(
        &manager,
        req(
            "tab-tx",
            &saved.id,
            None,
            "CREATE TABLE ledger (id INTEGER PRIMARY KEY, amount INTEGER NOT NULL);",
        ),
    )
    .await?;
    assert!(setup.error.is_none());

    // Transaction mode: second statement fails -> first insert MUST roll back
    let mut failing_tx = req(
        "tab-tx",
        &saved.id,
        None,
        "INSERT INTO ledger VALUES (1, 100); INSERT INTO missing_table VALUES (2);",
    );
    failing_tx.tx_mode = TxMode::Transaction;
    let tx_fail_res = execute_sql_in_tab(&manager, failing_tx).await?;
    assert!(tx_fail_res.error.is_some());
    assert!(tx_fail_res
        .error
        .as_deref()
        .is_some_and(|e| e.contains("rolled back")));

    let check_empty = execute_sql_in_tab(
        &manager,
        req("tab-tx", &saved.id, None, "SELECT COUNT(*) FROM ledger;"),
    )
    .await?;
    assert_eq!(check_empty.rows, vec![vec![DbCellValue::Int(0)]]);

    // Transaction mode: all statements succeed -> committed
    let mut ok_tx = req(
        "tab-tx",
        &saved.id,
        None,
        "INSERT INTO ledger VALUES (1, 10), (2, 20), (3, 30), (4, 40), (5, 50), (6, 60);",
    );
    ok_tx.tx_mode = TxMode::Transaction;
    let tx_ok_res = execute_sql_in_tab(&manager, ok_tx).await?;
    assert!(tx_ok_res.error.is_none());

    // Row cap streaming truncation test: 6 rows in table, row_limit = 3
    let mut capped_req = req(
        "tab-tx",
        &saved.id,
        None,
        "SELECT id, amount FROM ledger ORDER BY id;",
    );
    capped_req.row_limit = Some(3);
    let capped_res = execute_sql_in_tab(&manager, capped_req).await?;
    assert!(capped_res.error.is_none());
    assert_eq!(capped_res.rows.len(), 3);
    assert!(capped_res.truncated);
    assert_eq!(capped_res.row_limit, 3);

    // Row cap higher than row count: not truncated
    let mut uncapped_req = req(
        "tab-tx",
        &saved.id,
        None,
        "SELECT id, amount FROM ledger ORDER BY id;",
    );
    uncapped_req.row_limit = Some(20);
    let uncapped_res = execute_sql_in_tab(&manager, uncapped_req).await?;
    assert_eq!(uncapped_res.rows.len(), 6);
    assert!(!uncapped_res.truncated);

    let _ = std::fs::remove_dir_all(&temp_dir);
    Ok(())
}

#[tokio::test]
async fn multi_statement_select_collects_multiple_result_sets_and_caps_at_max(
) -> Result<(), Box<dyn std::error::Error>> {
    let temp_dir = std::env::temp_dir().join(format!("keel-sql-multi-{}", Uuid::new_v4()));
    let manager = DatabaseManager::new(temp_dir.to_string_lossy().into_owned());

    let saved = manager
        .save_manual_connection(ManualConnectionInput {
            id: None,
            name: "Multi-Result SQLite".to_string(),
            engine: DbEngine::Sqlite,
            host: String::new(),
            port: 0,
            database: ":memory:".to_string(),
            username: String::new(),
            password: None,
            ssl_mode: crate::contracts::SslMode::Disable,
            ca_cert_path: None,
        })
        .await?;
    manager.connect(&saved.id).await?;

    // 3 SELECTs (interleaved with DML) -> 3 result sets, not truncated
    let multi = execute_sql_in_tab(
        &manager,
        req(
            "tab-multi",
            &saved.id,
            None,
            "CREATE TEMP TABLE nums (n INT); \
             INSERT INTO nums VALUES (10), (20); \
             SELECT n FROM nums ORDER BY n ASC; \
             SELECT COUNT(*) AS total FROM nums; \
             SELECT MAX(n) AS peak FROM nums;",
        ),
    )
    .await?;
    assert!(multi.error.is_none());
    assert!(!multi.results_truncated);
    assert_eq!(multi.results.len(), 3);
    assert_eq!(multi.results[0].columns, vec!["n"]);
    assert_eq!(
        multi.results[0].rows,
        vec![vec![DbCellValue::Int(10)], vec![DbCellValue::Int(20)]]
    );
    assert_eq!(multi.results[1].columns, vec!["total"]);
    assert_eq!(multi.results[1].rows, vec![vec![DbCellValue::Int(2)]]);
    assert_eq!(multi.results[2].columns, vec!["peak"]);
    assert_eq!(multi.results[2].rows, vec![vec![DbCellValue::Int(20)]]);
    // Compatibility summary fields still mirror the last statement
    assert_eq!(multi.columns, vec!["peak"]);
    assert_eq!(multi.rows, vec![vec![DbCellValue::Int(20)]]);

    // 12 SELECTs -> capped at MAX_RESULT_SETS (10) with results_truncated = true
    let twelve_selects = (1..=12)
        .map(|i| format!("SELECT {i} AS val;"))
        .collect::<Vec<_>>()
        .join("\n");
    let capped =
        execute_sql_in_tab(&manager, req("tab-multi", &saved.id, None, &twelve_selects)).await?;
    assert!(capped.error.is_none());
    assert_eq!(capped.results.len(), MAX_RESULT_SETS);
    assert!(capped.results_truncated);
    assert_eq!(capped.results[0].rows, vec![vec![DbCellValue::Int(1)]]);
    assert_eq!(capped.results[9].rows, vec![vec![DbCellValue::Int(10)]]);

    let _ = std::fs::remove_dir_all(&temp_dir);
    Ok(())
}

#[test]
fn splits_tagged_dollar_quotes_and_keeps_parameters_and_identifiers() {
    let stmts = split_sql_statements(
        "CREATE FUNCTION f() RETURNS int AS $body$ BEGIN; SELECT $$x;y$$; END; $body$ LANGUAGE plpgsql; SELECT $1; SELECT a$b$c; SELECT 2;",
    );
    assert_eq!(stmts.len(), 4, "{stmts:?}");
    assert!(stmts[0].ends_with("LANGUAGE plpgsql"));
    assert_eq!(stmts[2], "SELECT a$b$c");
}

#[test]
fn keeps_mysql_version_comments_as_statements() {
    let stmts =
        split_sql_statements("/*!40014 SET FOREIGN_KEY_CHECKS=0 */; /* plain */; SELECT 1;");
    assert_eq!(
        stmts,
        vec!["/*!40014 SET FOREIGN_KEY_CHECKS=0 */", "SELECT 1"]
    );
    assert!(detect_destructive_sql("/*!50000 DROP TABLE users */;").is_some());
}

#[test]
fn detects_data_loss_hidden_in_ctes_and_alter_table() {
    let kind = |sql: &str| detect_destructive_sql(sql).map(|warning| warning.kind);

    assert_eq!(
        kind("WITH gone AS (DELETE FROM users RETURNING *) SELECT count(*) FROM gone WHERE true"),
        Some(DestructiveSqlKind::UnfilteredDelete)
    );
    assert_eq!(
        kind("WITH a AS (SELECT 1 WHERE true), b AS (UPDATE users SET x = 1 RETURNING *) SELECT * FROM b"),
        Some(DestructiveSqlKind::UnfilteredUpdate)
    );
    assert_eq!(
        kind("EXPLAIN (ANALYZE) DELETE FROM users"),
        Some(DestructiveSqlKind::UnfilteredDelete)
    );
    for sql in [
        "ALTER TABLE users DROP COLUMN email",
        "ALTER TABLE users DROP email",
        "ALTER TABLE users DROP \"email\", ADD COLUMN x int",
        "ALTER TABLE IF EXISTS ONLY users ADD y int, DROP COLUMN IF EXISTS z",
    ] {
        assert_eq!(kind(sql), Some(DestructiveSqlKind::Drop), "{sql}");
    }

    for sql in [
        "WITH gone AS (DELETE FROM users WHERE id = 1 RETURNING *) SELECT * FROM gone",
        "WITH a AS (SELECT id FROM t FOR UPDATE) SELECT * FROM a",
        "EXPLAIN DELETE FROM users",
        "ALTER TABLE users ALTER COLUMN email DROP NOT NULL",
        "ALTER TABLE users DROP CONSTRAINT users_pkey",
        "ALTER TABLE users ALTER email DROP DEFAULT",
        "ALTER TABLE users ADD COLUMN age int",
        "SELECT $q$ DROP TABLE users $q$",
    ] {
        assert_eq!(kind(sql), None, "{sql}");
    }
}

#[tokio::test]
async fn closing_a_tab_rolls_back_its_open_transaction() -> Result<(), Box<dyn std::error::Error>> {
    let temp_dir = std::env::temp_dir().join(format!("keel-tab-tx-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&temp_dir)?;
    let db_file = temp_dir.join("tx.sqlite");
    std::fs::write(&db_file, b"")?;
    let manager = DatabaseManager::new(temp_dir.to_string_lossy().into_owned());
    let profile = manager
        .save_manual_connection(ManualConnectionInput {
            id: None,
            name: "tx".to_string(),
            engine: DbEngine::Sqlite,
            host: String::new(),
            port: 0,
            database: db_file.to_string_lossy().into_owned(),
            username: String::new(),
            password: None,
            ssl_mode: crate::contracts::SslMode::Disable,
            ca_cert_path: None,
        })
        .await?;
    manager.connect(&profile.id).await?;

    let setup = req("a", &profile.id, None, "CREATE TABLE t (id INTEGER)");
    assert!(execute_sql_in_tab(&manager, setup).await?.error.is_none());
    let open = req("a", &profile.id, None, "BEGIN; INSERT INTO t VALUES (1)");
    assert!(execute_sql_in_tab(&manager, open).await?.error.is_none());
    manager.sql_sessions.close_tab("a").await;

    // A leaked transaction would keep the write lock and leave the row visible to the next tab
    // that is handed the same connection.
    let write = req("b", &profile.id, None, "INSERT INTO t VALUES (2)");
    let written = execute_sql_in_tab(&manager, write).await?;
    assert_eq!(written.error, None);
    let read = req("b", &profile.id, None, "SELECT id FROM t");
    let rows = execute_sql_in_tab(&manager, read).await?;
    assert_eq!(rows.rows, vec![vec![DbCellValue::Int(2)]]);

    manager.disconnect(&profile.id).await?;
    let _ = std::fs::remove_dir_all(&temp_dir);
    Ok(())
}
