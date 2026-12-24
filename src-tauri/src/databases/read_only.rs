//! Read-only mode per database connection.
//!
//! Two layers: Keel refuses everything here that is not a known read, for every engine, and
//! `connect_pool` also opens `PostgreSQL`, `MySQL` and `SQLite` sessions as read-only, which
//! catches writes hidden inside functions. It protects against mistakes, not against someone who
//! wants to get around it: only a database user without write access can do that.

use crate::contracts::{DbConnectionProfile, DbConnectionSource, DbEngine, KeelError, KeelResult};
use crate::databases::mongo_ops::parse_mongo_console_input;
use crate::databases::sql_console::{
    extract_sql_words_with_depth, parse_meta_command, parse_redis_command_args,
    split_sql_statements,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tracing::warn;

const READ_ONLY_FILE: &str = "db_read_only.json";

const READ_STATEMENTS: [&str; 14] = [
    "SELECT", "WITH", "VALUES", "TABLE", "SHOW", "EXPLAIN", "DESCRIBE", "DESC", "PRAGMA", "BEGIN",
    "START", "COMMIT", "ROLLBACK", "END",
];

/// Words that make a `WITH` or `EXPLAIN ANALYZE` statement change data.
const WRITE_WORDS: [&str; 7] = [
    "INSERT", "UPDATE", "DELETE", "MERGE", "CREATE", "EXECUTE", "CALL",
];

/// `PRAGMA name(value)` sets most pragmas; these only take the object to look at.
const READ_PRAGMAS: [&str; 10] = [
    "TABLE_INFO",
    "TABLE_XINFO",
    "TABLE_LIST",
    "INDEX_LIST",
    "INDEX_INFO",
    "INDEX_XINFO",
    "FOREIGN_KEY_LIST",
    "FOREIGN_KEY_CHECK",
    "INTEGRITY_CHECK",
    "QUICK_CHECK",
];

const REDIS_READS: [&str; 57] = [
    "PING",
    "ECHO",
    "INFO",
    "DBSIZE",
    "TIME",
    "SELECT",
    "COMMAND",
    "KEYS",
    "SCAN",
    "TYPE",
    "TTL",
    "PTTL",
    "EXISTS",
    "RANDOMKEY",
    "DUMP",
    "OBJECT",
    "MEMORY",
    "GET",
    "MGET",
    "STRLEN",
    "GETRANGE",
    "GETBIT",
    "BITCOUNT",
    "BITPOS",
    "HGET",
    "HMGET",
    "HGETALL",
    "HKEYS",
    "HVALS",
    "HLEN",
    "HEXISTS",
    "HSCAN",
    "HSTRLEN",
    "LRANGE",
    "LLEN",
    "LINDEX",
    "LPOS",
    "SMEMBERS",
    "SCARD",
    "SISMEMBER",
    "SMISMEMBER",
    "SRANDMEMBER",
    "SSCAN",
    "SINTER",
    "SUNION",
    "SDIFF",
    "ZRANGE",
    "ZREVRANGE",
    "ZRANGEBYSCORE",
    "ZSCORE",
    "ZCARD",
    "ZCOUNT",
    "ZRANK",
    "ZSCAN",
    "XRANGE",
    "XREVRANGE",
    "XLEN",
];

const MONGO_READS: [&str; 7] = [
    "_keelShow",
    "collection",
    "find",
    "aggregate",
    "count",
    "limit",
    "sort",
];

pub(super) fn blocked(what: &str) -> KeelError {
    KeelError::with_detail(
        "DB_READ_ONLY",
        "This connection is read-only in Keel.",
        format!("Blocked: {what}. Turn off read-only for this connection to allow changes."),
    )
}

/// Refuses the first statement of `sql` that is not a known read.
pub(super) fn check_console_input(engine: DbEngine, sql: &str) -> KeelResult<()> {
    if engine == DbEngine::Mongodb {
        return check_mongo(sql);
    }
    let is_read = if engine == DbEngine::Redis {
        is_redis_read
    } else {
        is_sql_read
    };
    split_sql_statements(sql)
        .iter()
        .find(|stmt| parse_meta_command(stmt).is_none() && !is_read(stmt))
        .map_or(Ok(()), |stmt| {
            Err(blocked(&stmt.trim().chars().take(80).collect::<String>()))
        })
}

fn is_sql_read(stmt: &str) -> bool {
    // MySQL runs the body of `/*! ... */`, which the word scanner below skips as a comment.
    if stmt.contains("/*!") {
        return false;
    }
    let tokens = extract_sql_words_with_depth(stmt);
    let words: Vec<&str> = tokens.iter().map(|(word, _)| word.as_str()).collect();
    let Some(first) = words.first().copied() else {
        return false;
    };
    if !READ_STATEMENTS.contains(&first) {
        return false;
    }
    match first {
        "PRAGMA" => {
            !stmt.contains('=')
                && (!stmt.contains('(') || words.iter().any(|word| READ_PRAGMAS.contains(word)))
        }
        "EXPLAIN" | "DESCRIBE" | "DESC" if !words.contains(&"ANALYZE") => true,
        // `SELECT ... INTO` creates a table in PostgreSQL and a server-side file in MySQL.
        "SELECT" => !words.contains(&"INTO"),
        _ => !words
            .iter()
            .any(|word| *word == "INTO" || WRITE_WORDS.contains(word)),
    }
}

fn is_redis_read(stmt: &str) -> bool {
    let Ok(parts) = parse_redis_command_args(stmt) else {
        // The console reports the syntax error itself, without running anything.
        return true;
    };
    let word = |index: usize| parts.get(index).map(|p| p.to_ascii_uppercase());
    match (word(0).as_deref(), word(1).as_deref()) {
        (None, _) | (Some("CONFIG" | "SLOWLOG"), Some("GET")) => true,
        (Some("MEMORY"), Some(sub)) => matches!(sub, "USAGE" | "STATS"),
        (Some(command), _) => REDIS_READS.contains(&command),
    }
}

fn check_mongo(script: &str) -> KeelResult<()> {
    let command = parse_mongo_console_input(script)?;
    if let Some(key) = command.keys().find(|k| !MONGO_READS.contains(&k.as_str())) {
        return Err(blocked(key));
    }
    let stages = command
        .get("aggregate")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_object);
    for stage in stages {
        if let Some(key) = stage
            .keys()
            .find(|k| matches!(k.as_str(), "$out" | "$merge"))
        {
            return Err(blocked(&format!("aggregate stage {key}")));
        }
    }
    Ok(())
}

/// The name a connection keeps when its container is recreated, which changes the profile ID.
pub(super) fn stable_key(profile: &DbConnectionProfile) -> String {
    match profile.source {
        DbConnectionSource::Docker => format!("docker-name:{}", profile.name),
        DbConnectionSource::Manual => profile.id.clone(),
    }
}

fn store_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join(READ_ONLY_FILE)
}

pub(super) fn load_keys(data_dir: &str) -> HashSet<String> {
    let path = store_path(data_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return HashSet::new();
    };
    serde_json::from_str(&raw).unwrap_or_else(|err| {
        warn!(error = %err, "Saved read-only list is damaged; recovering");
        crate::config::quarantine_and_read_backup(&path)
            .and_then(|backup| serde_json::from_str(&backup).ok())
            .unwrap_or_default()
    })
}

pub(super) fn save_keys(data_dir: &str, keys: &HashSet<String>) -> KeelResult<()> {
    let mut sorted: Vec<&String> = keys.iter().collect();
    sorted.sort();
    let json = serde_json::to_string_pretty(&sorted).map_err(|err| {
        KeelError::with_detail(
            "DB_READ_ONLY_SAVE_FAILED",
            "Could not save the read-only setting",
            err.to_string(),
        )
    })?;
    let path = store_path(data_dir);
    crate::config::backup_before_overwrite(&path);
    crate::config::write_string_atomic(&path, &json, "DB_READ_ONLY", "read-only connections file")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(engine: DbEngine, input: &str) -> bool {
        check_console_input(engine, input).is_ok()
    }

    #[test]
    fn sql_reads_pass_and_everything_else_is_blocked() {
        for sql in [
            "SELECT * FROM users WHERE note = 'DELETE FROM x'",
            "-- hi\nselect 1; SHOW TABLES;",
            "WITH a AS (SELECT 1) SELECT * FROM a",
            "EXPLAIN DELETE FROM users",
            "EXPLAIN ANALYZE SELECT 1",
            "PRAGMA table_info(users)",
            "USE billing; SELECT 1",
            "\\c billing",
            "BEGIN; SELECT 1; COMMIT",
        ] {
            assert!(allowed(DbEngine::Postgres, sql), "{sql}");
        }
        for sql in [
            "DELETE FROM users WHERE id = 1",
            "SELECT 1; UPDATE users SET a = 1 WHERE id = 1",
            "WITH d AS (DELETE FROM users RETURNING *) SELECT * FROM d",
            "WITH a AS (SELECT 1) REPLACE INTO users SELECT * FROM a",
            "EXPLAIN ANALYZE DELETE FROM users WHERE id = 1",
            "SELECT * INTO copy FROM users",
            "SET default_transaction_read_only = off",
            "PRAGMA query_only = OFF",
            "PRAGMA query_only(0)",
            "/*!50000 DROP TABLE users */",
            "SELECT 1 /*! INTO OUTFILE '/tmp/x' */",
            "CREATE TABLE t (id int)",
            "CALL cleanup()",
            "DO $$ BEGIN DELETE FROM users; END $$",
            "VACUUM",
        ] {
            assert!(!allowed(DbEngine::Mysql, sql), "{sql}");
        }
    }

    #[test]
    fn redis_and_mongo_writes_are_blocked() {
        for cmd in ["GET a", "hgetall user:1", "CONFIG GET maxmemory", "SCAN 0"] {
            assert!(allowed(DbEngine::Redis, cmd), "{cmd}");
        }
        for cmd in [
            "SET a 1",
            "del a",
            "FLUSHALL",
            "CONFIG SET x 1",
            "EVAL x 0",
            "MEMORY PURGE",
        ] {
            assert!(!allowed(DbEngine::Redis, cmd), "{cmd}");
        }
        for cmd in [
            "db.users.find({}).limit(5)",
            "show collections",
            "db.users.countDocuments({})",
            "db.users.aggregate([{\"$match\": {}}])",
        ] {
            assert!(allowed(DbEngine::Mongodb, cmd), "{cmd}");
        }
        for cmd in [
            "db.users.insertOne({\"a\": 1})",
            "db.users.deleteMany({})",
            "db.dropDatabase()",
            "db.users.aggregate([{\"$out\": \"copy\"}])",
            "{\"collection\": \"users\", \"find\": {}, \"drop\": true}",
        ] {
            assert!(!allowed(DbEngine::Mongodb, cmd), "{cmd}");
        }
    }
}
