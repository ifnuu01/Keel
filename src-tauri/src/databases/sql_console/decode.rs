use crate::contracts::DbCellValue;
use sqlx::mysql::{MySqlColumn, MySqlRow};
use sqlx::postgres::types::Oid;
use sqlx::postgres::{PgColumn, PgRow, PgValueFormat};
use sqlx::sqlite::{SqliteColumn, SqliteRow};
use sqlx::types::chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use sqlx::types::{Decimal, JsonValue, Uuid};
use sqlx::{Column, Row, TypeInfo, ValueRef};
use std::fmt::Write as _;

/// Maximum byte length of a single decoded text cell before truncation.
pub const MAX_CELL_TEXT_BYTES: usize = 64 * 1024;

/// Maximum raw byte count rendered as hex for binary/bytea cells (32 KiB hex output).
pub const MAX_HEX_RAW_BYTES: usize = 16 * 1024;

/// Bounds a cell string to `MAX_CELL_TEXT_BYTES` on a valid UTF-8 boundary,
/// appending a truncation marker when exceeded.
pub fn bound_cell_text(s: String) -> String {
    if s.len() <= MAX_CELL_TEXT_BYTES {
        return s;
    }
    let mut end = MAX_CELL_TEXT_BYTES;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let omitted = s.len().saturating_sub(end);
    format!("{}… [truncated {omitted} bytes]", &s[..end])
}

/// Formats binary/bytea payloads as PostgreSQL-style `\x...` hex, bounded to `MAX_HEX_RAW_BYTES`.
pub fn format_bytea(bytes: &[u8]) -> String {
    let shown = bytes.len().min(MAX_HEX_RAW_BYTES);
    let mut out = String::with_capacity(2 + shown * 2 + 32);
    out.push_str("\\x");
    for byte in &bytes[..shown] {
        let _ = write!(out, "{byte:02x}");
    }
    if bytes.len() > shown {
        let omitted = bytes.len().saturating_sub(shown);
        let _ = write!(out, "… [truncated {omitted} bytes]");
    }
    out
}

/// Explicit non-null placeholder when a database value cannot be decoded.
///
/// Undecodable non-null values must never silently become `DbCellValue::Null`.
pub fn unsupported_cell(type_name: &str) -> DbCellValue {
    let label = if type_name.trim().is_empty() {
        "unknown"
    } else {
        type_name
    };
    DbCellValue::String(format!("<unsupported: {label}>"))
}

fn format_array_json<T: serde::Serialize>(items: &[Option<T>], type_name: &str) -> DbCellValue {
    serde_json::to_string(items).map_or_else(
        |_| unsupported_cell(type_name),
        |json| DbCellValue::String(bound_cell_text(json)),
    )
}

fn format_display_array<T: std::fmt::Display>(items: &[Option<T>], type_name: &str) -> DbCellValue {
    let strings: Vec<Option<String>> = items
        .iter()
        .map(|opt| opt.as_ref().map(ToString::to_string))
        .collect();
    format_array_json(&strings, type_name)
}

// ============================================================================
// PostgreSQL Row Decoder
// ============================================================================

pub fn decode_pg_row_cells(row: &PgRow) -> Vec<DbCellValue> {
    let cols = row.columns();
    let mut cells = Vec::with_capacity(cols.len());
    for (idx, col) in cols.iter().enumerate() {
        cells.push(decode_pg_cell(row, idx, col));
    }
    cells
}

fn pg_raw_text_fallback(row: &PgRow, idx: usize) -> Option<DbCellValue> {
    if let Ok(s) = row.try_get::<String, _>(idx) {
        return Some(DbCellValue::String(bound_cell_text(s)));
    }
    if let Ok(raw) = row.try_get_raw(idx) {
        if raw.format() == PgValueFormat::Text {
            if let Ok(s) = raw.as_str() {
                return Some(DbCellValue::String(bound_cell_text(s.to_string())));
            }
        }
    }
    None
}

fn decode_pg_cell(row: &PgRow, idx: usize, col: &PgColumn) -> DbCellValue {
    let type_name = col.type_info().name();
    match row.try_get_raw(idx) {
        Ok(raw) if raw.is_null() => return DbCellValue::Null,
        Ok(_) => {}
        Err(_) => return unsupported_cell(type_name),
    }

    let decoded: Option<DbCellValue> = match type_name {
        "BOOL" => row.try_get::<bool, _>(idx).ok().map(DbCellValue::Bool),
        "INT2" => row
            .try_get::<i16, _>(idx)
            .ok()
            .map(|v| DbCellValue::Int(i64::from(v))),
        "INT4" => row
            .try_get::<i32, _>(idx)
            .ok()
            .map(|v| DbCellValue::Int(i64::from(v))),
        "INT8" => row.try_get::<i64, _>(idx).ok().map(DbCellValue::Int),
        "OID" => row
            .try_get::<Oid, _>(idx)
            .ok()
            .map(|v| DbCellValue::Int(i64::from(v.0))),
        "FLOAT4" => row
            .try_get::<f32, _>(idx)
            .ok()
            .map(|v| DbCellValue::Float(f64::from(v))),
        "FLOAT8" => row.try_get::<f64, _>(idx).ok().map(DbCellValue::Float),
        "NUMERIC" => row
            .try_get::<Decimal, _>(idx)
            .ok()
            .map(|v| DbCellValue::String(v.to_string())),
        "UUID" => row
            .try_get::<Uuid, _>(idx)
            .ok()
            .map(|v| DbCellValue::String(v.to_string())),
        "TIMESTAMPTZ" => row
            .try_get::<DateTime<Utc>, _>(idx)
            .ok()
            .map(|v| DbCellValue::String(v.to_rfc3339())),
        "TIMESTAMP" => row
            .try_get::<NaiveDateTime, _>(idx)
            .ok()
            .map(|v| DbCellValue::String(v.format("%Y-%m-%d %H:%M:%S%.f").to_string())),
        "DATE" => row
            .try_get::<NaiveDate, _>(idx)
            .ok()
            .map(|v| DbCellValue::String(v.to_string())),
        "TIME" => row
            .try_get::<NaiveTime, _>(idx)
            .ok()
            .map(|v| DbCellValue::String(v.to_string())),
        "JSON" | "JSONB" => row
            .try_get::<JsonValue, _>(idx)
            .ok()
            .map(|v| DbCellValue::String(bound_cell_text(v.to_string()))),
        "BYTEA" => row
            .try_get::<Vec<u8>, _>(idx)
            .ok()
            .map(|b| DbCellValue::String(format_bytea(&b))),
        "TEXT" | "VARCHAR" | "BPCHAR" | "CHAR" | "NAME" | "CITEXT" | "UNKNOWN" => row
            .try_get::<String, _>(idx)
            .ok()
            .map(|s| DbCellValue::String(bound_cell_text(s))),
        "TEXT[]" | "VARCHAR[]" | "BPCHAR[]" | "NAME[]" => row
            .try_get::<Vec<Option<String>>, _>(idx)
            .ok()
            .map(|arr| format_array_json(&arr, type_name)),
        "INT2[]" => row
            .try_get::<Vec<Option<i16>>, _>(idx)
            .ok()
            .map(|arr| format_array_json(&arr, type_name)),
        "INT4[]" => row
            .try_get::<Vec<Option<i32>>, _>(idx)
            .ok()
            .map(|arr| format_array_json(&arr, type_name)),
        "INT8[]" => row
            .try_get::<Vec<Option<i64>>, _>(idx)
            .ok()
            .map(|arr| format_array_json(&arr, type_name)),
        "FLOAT4[]" => row
            .try_get::<Vec<Option<f32>>, _>(idx)
            .ok()
            .map(|arr| format_array_json(&arr, type_name)),
        "FLOAT8[]" => row
            .try_get::<Vec<Option<f64>>, _>(idx)
            .ok()
            .map(|arr| format_array_json(&arr, type_name)),
        "BOOL[]" => row
            .try_get::<Vec<Option<bool>>, _>(idx)
            .ok()
            .map(|arr| format_array_json(&arr, type_name)),
        "UUID[]" => row
            .try_get::<Vec<Option<Uuid>>, _>(idx)
            .ok()
            .map(|arr| format_display_array(&arr, type_name)),
        "NUMERIC[]" => row
            .try_get::<Vec<Option<Decimal>>, _>(idx)
            .ok()
            .map(|arr| format_display_array(&arr, type_name)),
        "TIMESTAMPTZ[]" => row
            .try_get::<Vec<Option<DateTime<Utc>>>, _>(idx)
            .ok()
            .map(|arr| {
                let formatted: Vec<Option<String>> = arr
                    .iter()
                    .map(|opt| opt.map(|dt| dt.to_rfc3339()))
                    .collect();
                format_array_json(&formatted, type_name)
            }),
        "TIMESTAMP[]" => row
            .try_get::<Vec<Option<NaiveDateTime>>, _>(idx)
            .ok()
            .map(|arr| {
                let formatted: Vec<Option<String>> = arr
                    .iter()
                    .map(|opt| opt.map(|dt| dt.format("%Y-%m-%d %H:%M:%S%.f").to_string()))
                    .collect();
                format_array_json(&formatted, type_name)
            }),
        "DATE[]" => row
            .try_get::<Vec<Option<NaiveDate>>, _>(idx)
            .ok()
            .map(|arr| format_display_array(&arr, type_name)),
        "JSON[]" | "JSONB[]" => row
            .try_get::<Vec<Option<JsonValue>>, _>(idx)
            .ok()
            .map(|arr| format_array_json(&arr, type_name)),
        _ => None,
    };

    decoded
        .or_else(|| pg_raw_text_fallback(row, idx))
        .unwrap_or_else(|| unsupported_cell(type_name))
}

// ============================================================================
// MySQL / MariaDB Row Decoder
// ============================================================================

pub fn decode_mysql_row_cells(row: &MySqlRow) -> Vec<DbCellValue> {
    let cols = row.columns();
    let mut cells = Vec::with_capacity(cols.len());
    for (idx, col) in cols.iter().enumerate() {
        cells.push(decode_mysql_cell(row, idx, col));
    }
    cells
}

pub(crate) fn decode_mysql_cell(row: &MySqlRow, idx: usize, col: &MySqlColumn) -> DbCellValue {
    let type_name = col.type_info().name();
    match row.try_get_raw(idx) {
        Ok(raw) if raw.is_null() => return DbCellValue::Null,
        Ok(_) => {}
        Err(_) => return unsupported_cell(type_name),
    }

    let decoded: Option<DbCellValue> = match type_name {
        "BOOLEAN" | "BOOL" => row.try_get::<bool, _>(idx).ok().map(DbCellValue::Bool),
        "TINYINT" | "SMALLINT" | "INT" | "BIGINT" | "MEDIUMINT" | "YEAR" => row
            .try_get::<i64, _>(idx)
            .map(DbCellValue::Int)
            .or_else(|_| {
                row.try_get::<u64, _>(idx)
                    .map(|v| DbCellValue::String(v.to_string()))
            })
            .ok(),
        "TINYINT UNSIGNED" | "SMALLINT UNSIGNED" | "INT UNSIGNED" | "MEDIUMINT UNSIGNED"
        | "BIGINT UNSIGNED" => row.try_get::<u64, _>(idx).ok().map(|v| {
            i64::try_from(v).map_or_else(|_| DbCellValue::String(v.to_string()), DbCellValue::Int)
        }),
        "FLOAT" | "DOUBLE" => row.try_get::<f64, _>(idx).ok().map(DbCellValue::Float),
        "DECIMAL" | "NEWDECIMAL" => row
            .try_get::<Decimal, _>(idx)
            .ok()
            .map(|v| DbCellValue::String(v.to_string())),
        "DATETIME" => row
            .try_get::<NaiveDateTime, _>(idx)
            .ok()
            .map(|v| DbCellValue::String(v.format("%Y-%m-%d %H:%M:%S%.f").to_string())),
        "TIMESTAMP" => row
            .try_get::<DateTime<Utc>, _>(idx)
            .map(|v| DbCellValue::String(v.to_rfc3339()))
            .or_else(|_| {
                row.try_get::<NaiveDateTime, _>(idx)
                    .map(|v| DbCellValue::String(v.format("%Y-%m-%d %H:%M:%S%.f").to_string()))
            })
            .ok(),
        "DATE" => row
            .try_get::<NaiveDate, _>(idx)
            .ok()
            .map(|v| DbCellValue::String(v.to_string())),
        "TIME" => row
            .try_get::<NaiveTime, _>(idx)
            .ok()
            .map(|v| DbCellValue::String(v.to_string())),
        "JSON" => row
            .try_get::<JsonValue, _>(idx)
            .ok()
            .map(|v| DbCellValue::String(bound_cell_text(v.to_string()))),
        "BLOB" | "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" | "BINARY" | "VARBINARY" | "BIT" => row
            .try_get::<Vec<u8>, _>(idx)
            .ok()
            .map(|b| DbCellValue::String(format_bytea(&b))),
        _ => None,
    };

    decoded
        .or_else(|| {
            row.try_get::<String, _>(idx)
                .ok()
                .map(|s| DbCellValue::String(bound_cell_text(s)))
        })
        .or_else(|| {
            row.try_get::<Vec<u8>, _>(idx).ok().map(|b| {
                DbCellValue::String(bound_cell_text(String::from_utf8_lossy(&b).into_owned()))
            })
        })
        .unwrap_or_else(|| unsupported_cell(type_name))
}

// ============================================================================
// SQLite Row Decoder
// ============================================================================

pub fn decode_sqlite_row_cells(row: &SqliteRow) -> Vec<DbCellValue> {
    let cols = row.columns();
    let mut cells = Vec::with_capacity(cols.len());
    for (idx, col) in cols.iter().enumerate() {
        cells.push(decode_sqlite_cell(row, idx, col));
    }
    cells
}

fn decode_sqlite_cell(row: &SqliteRow, idx: usize, col: &SqliteColumn) -> DbCellValue {
    let col_type = col.type_info().name();
    let val_type = match row.try_get_raw(idx) {
        Ok(raw) if raw.is_null() => return DbCellValue::Null,
        Ok(raw) => raw.type_info().name().to_string(),
        Err(_) => return unsupported_cell(col_type),
    };

    if col_type == "BOOLEAN" {
        if let Ok(b) = row.try_get::<bool, _>(idx) {
            return DbCellValue::Bool(b);
        }
        if let Ok(i) = row.try_get::<i64, _>(idx) {
            return DbCellValue::Bool(i != 0);
        }
    }

    let decoded: Option<DbCellValue> = match val_type.as_str() {
        "INTEGER" => row.try_get::<i64, _>(idx).ok().map(DbCellValue::Int),
        "REAL" => row.try_get::<f64, _>(idx).ok().map(DbCellValue::Float),
        "TEXT" => row
            .try_get::<String, _>(idx)
            .ok()
            .map(|s| DbCellValue::String(bound_cell_text(s))),
        "BLOB" => row
            .try_get::<Vec<u8>, _>(idx)
            .ok()
            .map(|b| DbCellValue::String(format_bytea(&b))),
        _ => None,
    };

    decoded
        .or_else(|| {
            row.try_get::<String, _>(idx)
                .ok()
                .map(|s| DbCellValue::String(bound_cell_text(s)))
        })
        .or_else(|| row.try_get::<i64, _>(idx).ok().map(DbCellValue::Int))
        .or_else(|| row.try_get::<f64, _>(idx).ok().map(DbCellValue::Float))
        .or_else(|| {
            row.try_get::<Vec<u8>, _>(idx)
                .ok()
                .map(|b| DbCellValue::String(format_bytea(&b)))
        })
        .unwrap_or_else(|| unsupported_cell(col_type))
}
