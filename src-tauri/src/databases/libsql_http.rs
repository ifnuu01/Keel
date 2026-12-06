use crate::contracts::{DbCellValue, KeelError, KeelResult, SslMode};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

const LIBSQL_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Result of executing a single SQL statement over Turso / libSQL Hrana v2 HTTP.
#[derive(Debug, Clone, PartialEq)]
pub struct LibsqlQueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<DbCellValue>>,
    pub affected_row_count: u64,
}

impl LibsqlQueryResult {
    /// Materializes rows as column-name keyed maps for catalog/schema inspection helpers.
    pub fn into_maps(self) -> Vec<HashMap<String, DbCellValue>> {
        let mut out = Vec::with_capacity(self.rows.len());
        for row in self.rows {
            let mut map = HashMap::with_capacity(self.columns.len());
            for (idx, col) in self.columns.iter().enumerate() {
                let val = row.get(idx).cloned().unwrap_or(DbCellValue::Null);
                map.insert(col.clone(), val);
            }
            out.push(map);
        }
        out
    }
}

/// Lightweight Hrana v2 HTTP (`POST /v2/pipeline`) client for Turso Cloud and local `sqld`.
#[derive(Clone)]
pub struct LibsqlClient {
    pipeline_url: String,
    auth_token: Option<SecretString>,
    http: reqwest::Client,
}

impl fmt::Debug for LibsqlClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LibsqlClient")
            .field("pipeline_url", &self.pipeline_url)
            .field("has_auth_token", &self.auth_token.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Serialize)]
struct HranaPipelineRequest<'a> {
    requests: Vec<HranaPipelineItem<'a>>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum HranaPipelineItem<'a> {
    Execute { stmt: HranaStmt<'a> },
    Close,
}

#[derive(Serialize)]
struct HranaStmt<'a> {
    sql: &'a str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    args: Vec<HranaValue>,
    want_rows: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
enum HranaValue {
    Null,
    Integer { value: String },
    Float { value: f64 },
    Text { value: String },
    Blob { base64: String },
}

#[derive(Deserialize)]
struct HranaPipelineResponse {
    results: Vec<HranaStreamResult>,
}

#[derive(Deserialize)]
struct HranaStreamResult {
    #[serde(rename = "type")]
    kind: String,
    response: Option<HranaStreamResponse>,
    error: Option<HranaErrorPayload>,
}

#[derive(Deserialize)]
struct HranaStreamResponse {
    #[serde(rename = "type")]
    kind: String,
    result: Option<HranaStmtResult>,
}

#[derive(Deserialize)]
struct HranaStmtResult {
    #[serde(default)]
    cols: Vec<HranaCol>,
    #[serde(default)]
    rows: Vec<Vec<HranaValue>>,
    #[serde(default)]
    affected_row_count: u64,
}

#[derive(Deserialize)]
struct HranaCol {
    name: Option<String>,
}

#[derive(Deserialize)]
struct HranaErrorPayload {
    message: String,
    code: Option<String>,
}

fn is_loopback_host(host: &str) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    lower == "localhost"
        || lower == "127.0.0.1"
        || lower == "::1"
        || lower == "[::1]"
        || lower.starts_with("127.0.0.1:")
        || lower.starts_with("localhost:")
        || lower.starts_with("[::1]:")
}

/// Normalizes a user-supplied host/URL into an HTTP(S) Hrana `/v2/pipeline` endpoint.
pub fn normalize_libsql_endpoint(
    raw_host: &str,
    port: u16,
    ssl_mode: SslMode,
) -> KeelResult<String> {
    let trimmed = raw_host.trim();
    if trimmed.is_empty() {
        return Err(KeelError::new(
            "DB_INVALID_CONFIG",
            "Turso / libSQL host or endpoint URL cannot be empty.",
        ));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(KeelError::new(
            "DB_INVALID_CONFIG",
            "Turso / libSQL endpoint cannot contain whitespace or control characters.",
        ));
    }

    let candidate = if let Some(rest) = trimmed.strip_prefix("libsql://") {
        let scheme = if ssl_mode == SslMode::Disable && is_loopback_host(rest) {
            "http"
        } else {
            "https"
        };
        format!("{scheme}://{rest}")
    } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if trimmed.contains("://") {
        return Err(KeelError::new(
            "DB_INVALID_CONFIG",
            "Unsupported Turso / libSQL scheme. Use libsql://, https://, or http://.",
        ));
    } else {
        let scheme = if ssl_mode == SslMode::Disable || is_loopback_host(trimmed) {
            "http"
        } else {
            "https"
        };
        format!("{scheme}://{trimmed}")
    };

    let mut url = reqwest::Url::parse(&candidate).map_err(|err| {
        KeelError::with_detail(
            "DB_INVALID_CONFIG",
            "Invalid Turso / libSQL endpoint URL.",
            err.to_string(),
        )
    })?;

    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
        return Err(KeelError::new(
            "DB_INVALID_CONFIG",
            "Turso / libSQL endpoint must be a valid http:// or https:// host.",
        ));
    }

    if url.port().is_none() && port > 0 && !trimmed.contains("://") {
        let _ = url.set_port(Some(port));
    }

    let path = url.path().trim_end_matches('/');
    let pipeline_path = if path.ends_with("/v2/pipeline") {
        path.to_string()
    } else if path.is_empty() {
        String::from("/v2/pipeline")
    } else {
        format!("{path}/v2/pipeline")
    };
    url.set_path(&pipeline_path);

    Ok(url.to_string())
}

fn cell_to_hrana(val: &DbCellValue) -> HranaValue {
    match val {
        DbCellValue::Null => HranaValue::Null,
        DbCellValue::Bool(b) => HranaValue::Integer {
            value: if *b {
                String::from("1")
            } else {
                String::from("0")
            },
        },
        DbCellValue::Int(i) => HranaValue::Integer {
            value: i.to_string(),
        },
        DbCellValue::Float(f) => {
            if f.is_finite() {
                HranaValue::Float { value: *f }
            } else {
                HranaValue::Null
            }
        }
        DbCellValue::String(s) => HranaValue::Text { value: s.clone() },
    }
}

fn hrana_to_cell(val: HranaValue) -> DbCellValue {
    match val {
        HranaValue::Null => DbCellValue::Null,
        HranaValue::Integer { value } => match value.parse::<i64>() {
            Ok(i) => DbCellValue::Int(i),
            Err(_) => DbCellValue::String(value),
        },
        HranaValue::Float { value } => DbCellValue::Float(value),
        HranaValue::Text { value } => DbCellValue::String(value),
        HranaValue::Blob { base64 } => match BASE64_STANDARD.decode(base64.as_bytes()) {
            Ok(bytes) => {
                DbCellValue::String(format!("0x{} ({} bytes)", hex_preview(&bytes), bytes.len()))
            }
            Err(_) => DbCellValue::String(base64),
        },
    }
}

fn hex_preview(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len().min(16) * 2 + 3);
    for b in bytes.iter().take(16) {
        let _ = write!(out, "{b:02x}");
    }
    if bytes.len() > 16 {
        out.push_str("...");
    }
    out
}

impl LibsqlClient {
    /// Builds a [`LibsqlClient`] and verifies connectivity via `SELECT 1`.
    pub async fn connect(
        host: &str,
        port: u16,
        auth_token: Option<&str>,
        ssl_mode: SslMode,
        ca_pem: Option<Vec<u8>>,
    ) -> KeelResult<Self> {
        let pipeline_url = normalize_libsql_endpoint(host, port, ssl_mode)?;

        let mut builder = reqwest::Client::builder()
            .timeout(LIBSQL_REQUEST_TIMEOUT)
            .connect_timeout(Duration::from_secs(8));

        if let Some(pem) = ca_pem {
            let cert = reqwest::Certificate::from_pem(&pem).map_err(|err| {
                KeelError::with_detail(
                    "DB_INVALID_CA_CERT",
                    "Failed to parse CA certificate for Turso / libSQL.",
                    err.to_string(),
                )
            })?;
            builder = builder.add_root_certificate(cert);
        }

        let http = builder.build().map_err(|err| {
            KeelError::with_detail(
                "DB_CONNECT_FAILED",
                "Failed to build HTTP client for Turso / libSQL.",
                err.to_string(),
            )
        })?;

        let token = auth_token
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| SecretString::from(s.to_string()));

        let client = Self {
            pipeline_url,
            auth_token: token,
            http,
        };
        client.ping().await?;
        Ok(client)
    }

    pub async fn ping(&self) -> KeelResult<()> {
        let _ = self.execute("SELECT 1", &[]).await?;
        Ok(())
    }

    pub async fn execute(&self, sql: &str, args: &[DbCellValue]) -> KeelResult<LibsqlQueryResult> {
        let mut results = self
            .execute_batch(&[(sql.to_string(), args.to_vec())], false)
            .await?;
        Ok(results.pop().unwrap_or(LibsqlQueryResult {
            columns: Vec::new(),
            rows: Vec::new(),
            affected_row_count: 0,
        }))
    }

    pub async fn execute_batch(
        &self,
        statements: &[(String, Vec<DbCellValue>)],
        transactional: bool,
    ) -> KeelResult<Vec<LibsqlQueryResult>> {
        if statements.is_empty() {
            return Ok(Vec::new());
        }

        let mut requests = Vec::with_capacity(statements.len() + if transactional { 3 } else { 1 });
        if transactional {
            requests.push(HranaPipelineItem::Execute {
                stmt: HranaStmt {
                    sql: "BEGIN",
                    args: Vec::new(),
                    want_rows: false,
                },
            });
        }
        for (sql, args) in statements {
            requests.push(HranaPipelineItem::Execute {
                stmt: HranaStmt {
                    sql: sql.as_str(),
                    args: args.iter().map(cell_to_hrana).collect(),
                    want_rows: true,
                },
            });
        }
        if transactional {
            requests.push(HranaPipelineItem::Execute {
                stmt: HranaStmt {
                    sql: "COMMIT",
                    args: Vec::new(),
                    want_rows: false,
                },
            });
        }
        requests.push(HranaPipelineItem::Close);

        let payload = HranaPipelineRequest { requests };
        let body = serde_json::to_vec(&payload).map_err(|err| {
            KeelError::with_detail(
                "DB_QUERY_ERROR",
                "Failed to serialize Turso / libSQL request payload.",
                err.to_string(),
            )
        })?;
        let mut req_builder = self
            .http
            .post(&self.pipeline_url)
            .header(CONTENT_TYPE, "application/json")
            .body(body);

        if let Some(ref secret) = self.auth_token {
            req_builder =
                req_builder.header(AUTHORIZATION, format!("Bearer {}", secret.expose_secret()));
        }

        let response = req_builder.send().await.map_err(|err| {
            let kind = if err.is_timeout() {
                "DB_QUERY_TIMEOUT"
            } else {
                "DB_CONNECT_FAILED"
            };
            KeelError::with_detail(
                kind,
                "Failed to reach Turso / libSQL endpoint.",
                err.to_string(),
            )
        })?;

        let status = response.status();
        let raw_body = response.text().await.map_err(|err| {
            KeelError::with_detail(
                "DB_QUERY_ERROR",
                "Failed reading response from Turso / libSQL endpoint.",
                err.to_string(),
            )
        })?;

        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(KeelError::with_detail(
                "DB_AUTH_FAILED",
                "Turso / libSQL authentication failed. Verify the auth token.",
                format!("HTTP {status}"),
            ));
        }

        if !status.is_success() {
            let summary = extract_error_summary(&raw_body)
                .unwrap_or_else(|| format!("HTTP {status}: {}", raw_body.trim()));
            return Err(KeelError::with_detail(
                "DB_QUERY_ERROR",
                "Turso / libSQL server returned an HTTP error.",
                summary,
            ));
        }

        let parsed: HranaPipelineResponse = serde_json::from_str(&raw_body).map_err(|err| {
            KeelError::with_detail(
                "DB_QUERY_ERROR",
                "Invalid Hrana JSON response from Turso / libSQL endpoint.",
                err.to_string(),
            )
        })?;

        decode_pipeline_results(parsed, statements.len(), transactional)
    }
}

fn extract_error_summary(raw_body: &str) -> Option<String> {
    let val: Value = serde_json::from_str(raw_body).ok()?;
    val.get("error")
        .and_then(Value::as_str)
        .or_else(|| val.get("message").and_then(Value::as_str))
        .map(ToString::to_string)
}

fn decode_pipeline_results(
    parsed: HranaPipelineResponse,
    stmt_count: usize,
    transactional: bool,
) -> KeelResult<Vec<LibsqlQueryResult>> {
    let start_idx = usize::from(transactional);
    let end_idx = start_idx.saturating_add(stmt_count);
    let mut out = Vec::with_capacity(stmt_count);

    for (idx, item) in parsed.results.into_iter().enumerate() {
        if item.kind.eq_ignore_ascii_case("error") {
            let msg = item.error.map_or_else(
                || "Unknown Turso / libSQL execution error.".to_string(),
                |e| match e.code {
                    Some(code) if !code.is_empty() => format!("[{code}] {}", e.message),
                    _ => e.message,
                },
            );
            let code = if msg.to_ascii_lowercase().contains("no such table")
                || msg.to_ascii_lowercase().contains("no such column")
            {
                "DB_QUERY_SYNTAX_ERROR"
            } else {
                "DB_QUERY_ERROR"
            };
            return Err(KeelError::with_detail(
                code,
                "Turso / libSQL statement execution failed.",
                msg,
            ));
        }

        if idx < start_idx || idx >= end_idx {
            continue;
        }

        let Some(stmt_res) = item.response.and_then(|r| {
            if r.kind.eq_ignore_ascii_case("execute") {
                r.result
            } else {
                None
            }
        }) else {
            out.push(LibsqlQueryResult {
                columns: Vec::new(),
                rows: Vec::new(),
                affected_row_count: 0,
            });
            continue;
        };

        let columns: Vec<String> = stmt_res
            .cols
            .into_iter()
            .enumerate()
            .map(|(col_idx, col)| col.name.unwrap_or_else(|| format!("col_{col_idx}")))
            .collect();
        let rows: Vec<Vec<DbCellValue>> = stmt_res
            .rows
            .into_iter()
            .map(|row| row.into_iter().map(hrana_to_cell).collect())
            .collect();

        out.push(LibsqlQueryResult {
            columns,
            rows,
            affected_row_count: stmt_res.affected_row_count,
        });
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_libsql_urls_across_cloud_and_local_targets() {
        assert_eq!(
            normalize_libsql_endpoint("my-db-org.turso.io", 0, SslMode::Require)
                .expect("cloud host"),
            "https://my-db-org.turso.io/v2/pipeline"
        );
        assert_eq!(
            normalize_libsql_endpoint("libsql://my-db-org.turso.io", 443, SslMode::Prefer)
                .expect("libsql scheme"),
            "https://my-db-org.turso.io/v2/pipeline"
        );
        assert_eq!(
            normalize_libsql_endpoint("127.0.0.1", 8080, SslMode::Prefer).expect("local sqld"),
            "http://127.0.0.1:8080/v2/pipeline"
        );
        assert_eq!(
            normalize_libsql_endpoint("http://127.0.0.1:8080/v2/pipeline", 8080, SslMode::Disable)
                .expect("explicit pipeline path"),
            "http://127.0.0.1:8080/v2/pipeline"
        );
        assert!(normalize_libsql_endpoint("ftp://bad.example.com", 21, SslMode::Disable).is_err());
        assert!(normalize_libsql_endpoint("  ", 8080, SslMode::Disable).is_err());
    }

    #[test]
    fn converts_hrana_values_and_decodes_pipeline_response() {
        assert_eq!(
            cell_to_hrana(&DbCellValue::Int(42)),
            HranaValue::Integer {
                value: String::from("42")
            }
        );
        assert_eq!(
            cell_to_hrana(&DbCellValue::Bool(true)),
            HranaValue::Integer {
                value: String::from("1")
            }
        );
        assert_eq!(
            hrana_to_cell(HranaValue::Integer {
                value: String::from("-99")
            }),
            DbCellValue::Int(-99)
        );
        assert_eq!(
            hrana_to_cell(HranaValue::Float { value: 3.5 }),
            DbCellValue::Float(3.5)
        );

        let json = r#"{
            "results": [
                {"type":"ok","response":{"type":"execute","result":{"cols":[{"name":"id"},{"name":"name"}],"rows":[[{"type":"integer","value":"1"},{"type":"text","value":"neon"}]],"affected_row_count":0}}},
                {"type":"ok","response":{"type":"close"}}
            ]
        }"#;
        let parsed: HranaPipelineResponse = serde_json::from_str(json).expect("valid hrana json");
        let decoded = decode_pipeline_results(parsed, 1, false).expect("decoded");
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].columns, vec!["id", "name"]);
        assert_eq!(
            decoded[0].rows,
            vec![vec![
                DbCellValue::Int(1),
                DbCellValue::String(String::from("neon"))
            ]]
        );
    }

    #[test]
    fn surfaces_hrana_error_payload_cleanly() {
        let json = r#"{
            "results": [
                {"type":"error","error":{"message":"no such table: missing_tbl","code":"SQLITE_ERROR"}}
            ]
        }"#;
        let parsed: HranaPipelineResponse = serde_json::from_str(json).expect("valid error json");
        let err = decode_pipeline_results(parsed, 1, false).expect_err("must surface error");
        assert_eq!(err.code, "DB_QUERY_SYNTAX_ERROR");
        assert!(err.detail.as_deref().unwrap_or("").contains("missing_tbl"));
    }
}
