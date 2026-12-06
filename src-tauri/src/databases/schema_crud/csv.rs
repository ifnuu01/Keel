use super::{query_rows, ActiveDbPool, DbRowQueryRequest, SortDirection};
use crate::contracts::{DbCellValue, DbColumnDef, KeelResult};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;

const EXPORT_CHUNK_SIZE: u32 = 1000;
pub const DEFAULT_CSV_EXPORT_LIMIT: u32 = 50_000;
pub const MAX_CSV_EXPORT_LIMIT: u32 = 100_000;

/// Structured result for table CSV export so callers always know whether rows were truncated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbCsvExportResult {
    pub csv: String,
    pub exported_rows: u64,
    pub total_rows: u64,
    pub truncated: bool,
}

/// Neutralizes spreadsheet formula injection by prefixing fields starting with
/// `=`, `+`, `-`, or `@` with a leading single quote (`'`).
fn guard_csv_formula(field: &str) -> Cow<'_, str> {
    if field.starts_with(['=', '+', '-', '@']) {
        Cow::Owned(format!("'{field}"))
    } else {
        Cow::Borrowed(field)
    }
}

/// Escapes a single CSV field according to RFC 4180 with spreadsheet formula-injection protection.
///
/// Fields starting with `=`, `+`, `-`, or `@` are prefixed with `'`.
/// Fields containing commas, double quotes, CR, or LF are wrapped in double
/// quotes and internal double quotes are doubled.
pub fn escape_csv_field(field: &str) -> String {
    let guarded = guard_csv_formula(field);
    if guarded.contains(',')
        || guarded.contains('"')
        || guarded.contains('\n')
        || guarded.contains('\r')
    {
        let escaped = guarded.replace('"', "\"\"");
        format!("\"{escaped}\"")
    } else {
        guarded.into_owned()
    }
}

fn cell_to_csv_string(val: &DbCellValue) -> String {
    match val {
        DbCellValue::Null => String::new(),
        DbCellValue::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        DbCellValue::Int(i) => i.to_string(),
        DbCellValue::Float(f) => f.to_string(),
        DbCellValue::String(s) => s.clone(),
    }
}

/// Formats table columns and rows into an RFC 4180 CSV document (`\r\n` endings).
pub fn format_csv_rfc4180(
    columns: &[DbColumnDef],
    rows: &[HashMap<String, DbCellValue>],
) -> String {
    let mut lines = Vec::with_capacity(rows.len() + 1);
    let header: Vec<String> = columns.iter().map(|c| escape_csv_field(&c.name)).collect();
    lines.push(header.join(","));

    for row in rows {
        let fields: Vec<String> = columns
            .iter()
            .map(|c| {
                let raw = row.get(&c.name).map_or_default(cell_to_csv_string);
                escape_csv_field(&raw)
            })
            .collect();
        lines.push(fields.join(","));
    }

    lines.join("\r\n")
}

/// Exports table rows in paginated chunks up to a bounded limit and reports exact
/// exported vs. total counts so callers never silently truncate data.
pub async fn export_table_csv(
    pool: &ActiveDbPool,
    schema: &str,
    table: &str,
    where_clause: Option<String>,
    sort_column: Option<String>,
    sort_direction: Option<SortDirection>,
    requested_limit: Option<u32>,
) -> KeelResult<DbCsvExportResult> {
    let max_rows = requested_limit
        .unwrap_or(DEFAULT_CSV_EXPORT_LIMIT)
        .clamp(1, MAX_CSV_EXPORT_LIMIT);

    let mut columns: Vec<DbColumnDef> = Vec::new();
    let mut all_rows: Vec<HashMap<String, DbCellValue>> = Vec::new();
    let mut total_rows: u64 = 0;
    let mut offset: u32 = 0;

    loop {
        let collected = u32::try_from(all_rows.len()).unwrap_or(max_rows);
        let remaining = max_rows.saturating_sub(collected);
        if remaining == 0 {
            break;
        }
        let chunk_limit = remaining.min(EXPORT_CHUNK_SIZE);

        let page = query_rows(
            pool,
            &DbRowQueryRequest {
                schema: schema.to_string(),
                table: table.to_string(),
                where_clause: where_clause.clone(),
                sort_column: sort_column.clone(),
                sort_direction,
                limit: chunk_limit,
                offset,
            },
        )
        .await?;

        if columns.is_empty() {
            columns = page.columns;
        }
        total_rows = page.total_count;

        let batch_len = page.rows.len();
        all_rows.extend(page.rows);

        if batch_len < usize::try_from(chunk_limit).unwrap_or(0)
            || u64::try_from(all_rows.len()).unwrap_or(u64::MAX) >= total_rows
        {
            break;
        }

        let Some(next_offset) = offset.checked_add(chunk_limit) else {
            break;
        };
        offset = next_offset;
    }

    let exported_rows = u64::try_from(all_rows.len()).unwrap_or(u64::MAX);
    let truncated = exported_rows < total_rows;
    let csv = format_csv_rfc4180(&columns, &all_rows);

    Ok(DbCsvExportResult {
        csv,
        exported_rows,
        total_rows,
        truncated,
    })
}
