use super::history_db::{
    decode_pb_timestamp_ms, fetch_buildkit_status_digest, next_pb_field, read_u32_le,
    read_wsl_file_bytes, PbField,
};
use super::BuildDetailsResponse;
use crate::config::write_string_atomic;
use crate::contracts::{BuildStatus, BuildStep};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use tracing::warn;

const BUILDKIT_CONTENT_BLOB_DIR: &str = "/var/lib/docker/buildkit/content/blobs/sha256";
const DISMISSED_CLI_BUILDS_FILE: &str = "dismissed_cli_builds.json";
const MAX_STATUS_BLOB_BYTES: usize = 8 * 1024 * 1024;
const MAX_LOG_LINES: usize = 1_000;
const MAX_DISMISSED_CLI_BUILDS: usize = 500;
const STALE_BUILD_SECS: i64 = 30 * 60;

#[derive(Default)]
struct RawVertex {
    order: usize,
    name: String,
    cached: bool,
    started_ms: Option<i64>,
    completed_ms: Option<i64>,
    error: String,
}

/// Validates a `sha256:<64-hex>` BuildKit content digest and returns the lowercase hex string.
pub fn validate_sha256_digest(digest: &str) -> Option<String> {
    let hex = digest.trim().strip_prefix("sha256:")?;
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(hex.to_ascii_lowercase())
}

fn collapse_whitespace_single_line(raw: &str) -> String {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_ansi_sequences(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            } else if chars.peek() == Some(&']') {
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == '\x1b' && chars.peek() == Some(&'\\')) {
                        if c == '\x1b' {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn sanitize_log_line(raw: &str) -> Option<String> {
    let latest = raw.rsplit('\r').next().unwrap_or(raw);
    let cleaned = strip_ansi_sequences(latest).trim_end().to_string();
    if cleaned.trim().is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn decode_vertex(buf: &[u8]) -> (String, RawVertex) {
    let mut idx = 0;
    let mut digest = String::new();
    let mut vertex = RawVertex::default();
    while let Some((fn_num, field)) = next_pb_field(buf, &mut idx) {
        match (fn_num, field) {
            (1, PbField::Bytes(b)) => digest = String::from_utf8_lossy(b).trim().to_string(),
            (3, PbField::Bytes(b)) => {
                vertex.name = collapse_whitespace_single_line(&String::from_utf8_lossy(b));
            }
            (4, PbField::Varint(v)) => vertex.cached = v != 0,
            (5, PbField::Bytes(b)) => vertex.started_ms = decode_pb_timestamp_ms(b),
            (6, PbField::Bytes(b)) => vertex.completed_ms = decode_pb_timestamp_ms(b),
            (7, PbField::Bytes(b)) => {
                vertex.error = String::from_utf8_lossy(b).trim().to_string();
            }
            _ => {}
        }
    }
    (digest, vertex)
}

fn decode_vertex_log<'a>(buf: &'a [u8]) -> (String, &'a [u8]) {
    let mut idx = 0;
    let mut vertex_digest = String::new();
    let mut msg: &'a [u8] = &[];
    while let Some((fn_num, field)) = next_pb_field(buf, &mut idx) {
        match (fn_num, field) {
            (1, PbField::Bytes(b)) => vertex_digest = String::from_utf8_lossy(b).trim().to_string(),
            (4, PbField::Bytes(b)) => msg = b,
            _ => {}
        }
    }
    (vertex_digest, msg)
}

fn merge_vertex(existing: &mut RawVertex, incoming: RawVertex) {
    if existing.name.is_empty() && !incoming.name.is_empty() {
        existing.name = incoming.name;
    }
    existing.cached |= incoming.cached;
    if incoming.started_ms.is_some() {
        existing.started_ms = incoming.started_ms;
    }
    if incoming.completed_ms.is_some() {
        existing.completed_ms = incoming.completed_ms;
    }
    if !incoming.error.is_empty() {
        existing.error = incoming.error;
    }
}

/// Decodes a length-prefixed BuildKit `status.v0` blob into chronological steps and stdout/stderr logs.
pub fn decode_status_blob(raw: &[u8]) -> BuildDetailsResponse {
    decode_status_blob_with_activity(raw).0
}

/// Decodes a BuildKit `status.v0` blob and also returns the latest vertex timestamp (Unix seconds).
pub fn decode_status_blob_with_activity(raw: &[u8]) -> (BuildDetailsResponse, Option<i64>) {
    if raw.len() > MAX_STATUS_BLOB_BYTES {
        return (BuildDetailsResponse::default(), None);
    }

    let mut vertices: HashMap<String, RawVertex> = HashMap::new();
    let mut vertex_seq: usize = 0;
    let mut pending_by_vertex: HashMap<String, String> = HashMap::new();
    let mut buffer_order: Vec<String> = Vec::new();
    let mut logs: Vec<String> = Vec::new();

    let mut offset = 0usize;
    while let Some(frame_len_u32) = read_u32_le(raw, offset) {
        let Some(frame_start) = offset.checked_add(4) else {
            break;
        };
        let Ok(frame_len) = usize::try_from(frame_len_u32) else {
            break;
        };
        let Some(frame_end) = frame_start.checked_add(frame_len) else {
            break;
        };
        let Some(frame) = raw.get(frame_start..frame_end) else {
            break;
        };
        offset = frame_end;

        let mut pb_idx = 0usize;
        while let Some((fn_num, field)) = next_pb_field(frame, &mut pb_idx) {
            let PbField::Bytes(bytes) = field else {
                continue;
            };
            match fn_num {
                1 => {
                    let (mut digest, mut vertex) = decode_vertex(bytes);
                    if digest.is_empty() {
                        digest = format!("__anon_{vertex_seq}");
                    }
                    if let Some(existing) = vertices.get_mut(&digest) {
                        merge_vertex(existing, vertex);
                    } else {
                        vertex.order = vertex_seq;
                        vertex_seq = vertex_seq.saturating_add(1);
                        vertices.insert(digest, vertex);
                    }
                }
                3 => {
                    let (vertex_digest, chunk) = decode_vertex_log(bytes);
                    if chunk.is_empty() || logs.len() >= MAX_LOG_LINES {
                        continue;
                    }
                    if !pending_by_vertex.contains_key(&vertex_digest) {
                        buffer_order.push(vertex_digest.clone());
                    }
                    let buf = pending_by_vertex.entry(vertex_digest).or_default();
                    let text = String::from_utf8_lossy(chunk).replace("\r\n", "\n");
                    buf.push_str(&text);

                    while let Some(nl_pos) = buf.find('\n') {
                        let line_raw: String = buf.drain(..=nl_pos).collect();
                        let line_body = line_raw.trim_end_matches('\n');
                        if let Some(cleaned) = sanitize_log_line(line_body) {
                            if logs.len() < MAX_LOG_LINES {
                                logs.push(cleaned);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    for key in buffer_order {
        if logs.len() >= MAX_LOG_LINES {
            break;
        }
        if let Some(rem) = pending_by_vertex.remove(&key) {
            if let Some(cleaned) = sanitize_log_line(&rem) {
                logs.push(cleaned);
            }
        }
    }

    let mut ordered_vertices: Vec<RawVertex> = vertices
        .into_values()
        .filter(|v| !v.name.is_empty())
        .collect();
    ordered_vertices.sort_by_key(|v| {
        (
            v.started_ms.unwrap_or(i64::MAX),
            v.completed_ms.unwrap_or(i64::MAX),
            v.order,
        )
    });

    let mut max_vertex_ms: Option<i64> = None;
    for v in &ordered_vertices {
        for ts in [v.started_ms, v.completed_ms].into_iter().flatten() {
            max_vertex_ms = Some(max_vertex_ms.map_or(ts, |prev| prev.max(ts)));
        }
    }

    let mut vertex_errors: Vec<String> = Vec::new();
    let steps: Vec<BuildStep> = ordered_vertices
        .into_iter()
        .enumerate()
        .map(|(idx, v)| {
            let duration_ms = match (v.started_ms, v.completed_ms) {
                (Some(s), Some(e)) if e >= s => u64::try_from(e - s).unwrap_or(0),
                _ => 0,
            };
            let status = if !v.error.is_empty() {
                vertex_errors.push(v.error);
                BuildStatus::Failed
            } else if v.completed_ms.is_some() || v.cached {
                BuildStatus::Succeeded
            } else {
                BuildStatus::Running
            };
            BuildStep {
                index: u32::try_from(idx + 1).unwrap_or(u32::MAX),
                command: v.name,
                cached: v.cached,
                duration_ms,
                status,
            }
        })
        .collect();

    for err in vertex_errors {
        if logs.len() >= MAX_LOG_LINES {
            break;
        }
        if !logs.iter().any(|l| l.contains(&err)) {
            logs.push(format!("ERROR: {err}"));
        }
    }

    (
        BuildDetailsResponse { steps, logs },
        max_vertex_ms.map(|ms| ms.div_euclid(1000)),
    )
}

/// Returns `true` if a running CLI BuildKit build has seen no vertex activity for at least 30 minutes.
pub fn is_cli_build_stale(started_at: i64, last_vertex_secs: Option<i64>, now_secs: i64) -> bool {
    let last = last_vertex_secs.unwrap_or(started_at).max(started_at);
    now_secs.saturating_sub(last) >= STALE_BUILD_SECS
}

/// Fetches and decodes `BuildDetailsResponse` + last vertex timestamp directly from a `status.v0` digest.
pub async fn fetch_status_blob_details(digest: &str) -> (BuildDetailsResponse, Option<i64>) {
    let Some(hex) = validate_sha256_digest(digest) else {
        return (BuildDetailsResponse::default(), None);
    };
    let blob_path = format!("{BUILDKIT_CONTENT_BLOB_DIR}/{hex}");
    let Some(raw) = read_wsl_file_bytes(&blob_path, MAX_STATUS_BLOB_BYTES).await else {
        return (BuildDetailsResponse::default(), None);
    };

    tokio::task::spawn_blocking(move || decode_status_blob_with_activity(&raw))
        .await
        .unwrap_or_default()
}

/// Fetches and decodes `BuildDetailsResponse` from `keel-wsl` BuildKit content blobs for a CLI build ID.
pub async fn fetch_cli_build_details(build_id: &str) -> BuildDetailsResponse {
    let Some(digest) = fetch_buildkit_status_digest(build_id).await else {
        return BuildDetailsResponse::default();
    };
    fetch_status_blob_details(&digest).await.0
}

fn dismissed_cli_builds_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join(DISMISSED_CLI_BUILDS_FILE)
}

fn load_dismissed_cli_build_list(data_dir: &str) -> Vec<String> {
    let path = dismissed_cli_builds_path(data_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    if raw.trim().is_empty() {
        return Vec::new();
    }
    match serde_json::from_str::<Vec<String>>(&raw) {
        Ok(ids) => ids,
        Err(err) => {
            warn!(error = %err, "Could not parse dismissed_cli_builds.json; ignoring");
            Vec::new()
        }
    }
}

/// Loads dismissed BuildKit CLI build IDs from `%LOCALAPPDATA%\Keel\dismissed_cli_builds.json`.
pub fn load_dismissed_cli_builds(data_dir: &str) -> HashSet<String> {
    load_dismissed_cli_build_list(data_dir)
        .into_iter()
        .collect()
}

/// Appends dismissed CLI build IDs atomically (bounded to 500 recent IDs).
pub fn record_dismissed_cli_builds(data_dir: &str, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let mut existing = load_dismissed_cli_build_list(data_dir);
    let mut seen: HashSet<String> = existing.iter().cloned().collect();
    for id in ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            existing.push(trimmed.to_string());
        }
    }
    if existing.len() > MAX_DISMISSED_CLI_BUILDS {
        let drain_count = existing.len() - MAX_DISMISSED_CLI_BUILDS;
        existing.drain(..drain_count);
    }
    let Ok(payload) = serde_json::to_string_pretty(&existing) else {
        return;
    };
    let path = dismissed_cli_builds_path(data_dir);
    if let Err(err) = write_string_atomic(
        &path,
        &format!("{payload}\n"),
        "DISMISSED_BUILDS_WRITE_FAILED",
        "Failed to persist dismissed CLI builds",
    ) {
        warn!(error = %err, "Failed saving dismissed_cli_builds.json");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push(((v & 0x7F) as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    fn encode_pb_bytes(fn_num: u32, payload: &[u8], out: &mut Vec<u8>) {
        encode_varint((u64::from(fn_num) << 3) | 2, out);
        encode_varint(payload.len() as u64, out);
        out.extend_from_slice(payload);
    }

    fn encode_pb_varint_field(fn_num: u32, val: u64, out: &mut Vec<u8>) {
        encode_varint(u64::from(fn_num) << 3, out);
        encode_varint(val, out);
    }

    fn encode_ts(secs: u64, nanos: u64) -> Vec<u8> {
        let mut ts = Vec::new();
        encode_pb_varint_field(1, secs, &mut ts);
        encode_pb_varint_field(2, nanos, &mut ts);
        ts
    }

    fn wrap_status_frame(resp: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(4 + resp.len());
        frame.extend_from_slice(&(resp.len() as u32).to_le_bytes());
        frame.extend_from_slice(resp);
        frame
    }

    #[test]
    fn validate_sha256_digest_rejects_traversal_and_accepts_valid_hex() {
        let valid = "sha256:8B7D35A91C36441ECC7161A8BE0CB527876B17031FC367EEB4749AE18D667AA3";
        assert_eq!(
            validate_sha256_digest(valid).as_deref(),
            Some("8b7d35a91c36441ecc7161a8be0cb527876b17031fc367eeb4749ae18d667aa3")
        );
        assert!(validate_sha256_digest("../etc/passwd").is_none());
        assert!(validate_sha256_digest("sha256:short").is_none());
        assert!(validate_sha256_digest("sha256:zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz").is_none());
    }

    #[test]
    fn decode_status_blob_extracts_ordered_steps_and_reassembled_logs() {
        let mut v1 = Vec::new();
        encode_pb_bytes(1, b"vtx-1", &mut v1);
        encode_pb_bytes(3, b"[stage 1/2] FROM node:20-alpine", &mut v1);
        encode_pb_varint_field(4, 1, &mut v1);
        encode_pb_bytes(5, &encode_ts(100, 0), &mut v1);
        encode_pb_bytes(6, &encode_ts(100, 250_000_000), &mut v1);

        let mut v2 = Vec::new();
        encode_pb_bytes(1, b"vtx-2", &mut v2);
        encode_pb_bytes(3, b"[stage 2/2] RUN npm run build", &mut v2);
        encode_pb_bytes(5, &encode_ts(101, 0), &mut v2);
        encode_pb_bytes(6, &encode_ts(115, 500_000_000), &mut v2);
        encode_pb_bytes(7, b"exit code: 134", &mut v2);

        let mut log1 = Vec::new();
        encode_pb_bytes(1, b"vtx-2", &mut log1);
        encode_pb_bytes(4, b"\x1b[32m> vite build\x1b[0m\nFATAL ERROR: ", &mut log1);

        let mut log2 = Vec::new();
        encode_pb_bytes(1, b"vtx-2", &mut log2);
        encode_pb_bytes(4, b"Reached heap limit\n", &mut log2);

        let mut frame1 = Vec::new();
        encode_pb_bytes(1, &v2, &mut frame1);
        encode_pb_bytes(1, &v1, &mut frame1);
        encode_pb_bytes(3, &log1, &mut frame1);

        let mut frame2 = Vec::new();
        encode_pb_bytes(3, &log2, &mut frame2);

        let mut blob = wrap_status_frame(&frame1);
        blob.extend_from_slice(&wrap_status_frame(&frame2));

        let details = decode_status_blob(&blob);
        assert_eq!(details.steps.len(), 2);
        assert_eq!(details.steps[0].index, 1);
        assert_eq!(details.steps[0].command, "[stage 1/2] FROM node:20-alpine");
        assert!(details.steps[0].cached);
        assert_eq!(details.steps[0].duration_ms, 250);
        assert_eq!(details.steps[0].status, BuildStatus::Succeeded);

        assert_eq!(details.steps[1].index, 2);
        assert_eq!(details.steps[1].command, "[stage 2/2] RUN npm run build");
        assert!(!details.steps[1].cached);
        assert_eq!(details.steps[1].duration_ms, 14_500);
        assert_eq!(details.steps[1].status, BuildStatus::Failed);

        assert_eq!(
            details.logs,
            vec![
                "> vite build".to_string(),
                "FATAL ERROR: Reached heap limit".to_string(),
                "ERROR: exit code: 134".to_string(),
            ]
        );
    }

    #[test]
    fn dismissed_cli_builds_round_trips_deduplicates_and_caps() {
        let dir = std::env::temp_dir().join(format!("keel-tkt78-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data_dir = dir.to_string_lossy().to_string();

        record_dismissed_cli_builds(&data_dir, &["a".into(), "b".into(), "a".into()]);
        record_dismissed_cli_builds(&data_dir, &["c".into()]);
        let set = load_dismissed_cli_builds(&data_dir);
        assert_eq!(set.len(), 3);
        assert!(set.contains("a") && set.contains("b") && set.contains("c"));

        let many: Vec<String> = (0..520).map(|i| format!("id-{i}")).collect();
        record_dismissed_cli_builds(&data_dir, &many);
        let list = load_dismissed_cli_build_list(&data_dir);
        assert_eq!(list.len(), MAX_DISMISSED_CLI_BUILDS);
        assert!(!list.contains(&"a".to_string()));
        assert!(list.contains(&"id-519".to_string()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_build_stale_threshold_detects_30m_inactivity() {
        let now = 2_000_000;
        assert!(!is_cli_build_stale(now - 60, None, now));
        assert!(!is_cli_build_stale(now - 3600, Some(now - 120), now));
        assert!(is_cli_build_stale(now - 1800, None, now));
        assert!(is_cli_build_stale(now - 3600, Some(now - 1805), now));
    }
}
