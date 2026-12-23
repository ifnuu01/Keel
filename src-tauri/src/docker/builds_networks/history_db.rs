use crate::config::write_string_atomic;
use crate::contracts::{BuildRecord, BuildStatus};
use crate::state::KEEL_WSL_DISTRO;
use crate::wsl::CREATE_NO_WINDOW;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tracing::warn;

const BUILDKIT_HISTORY_DB_PATH: &str = "/var/lib/docker/buildkit/history.db";
const PERSISTED_BUILD_HISTORY_FILE: &str = "build_history.json";
const MAX_HISTORY_DB_BYTES: usize = 16 * 1024 * 1024;
const MAX_BBOLT_DEPTH: usize = 16;
const MAX_CLI_BUILD_RECORDS: usize = 50;
const BBOLT_MAGIC: u32 = 0xED0C_DAED;
const PAGE_HEADER_LEN: usize = 16;
const BRANCH_ELEM_LEN: usize = 16;
const LEAF_ELEM_LEN: usize = 16;
const BUCKET_HEADER_LEN: usize = 16;
const FLAG_BRANCH: u16 = 0x01;
const FLAG_LEAF: u16 = 0x02;
const FLAG_BUCKET_LEAF: u32 = 0x01;
const WSL_HISTORY_TIMEOUT: Duration = Duration::from_secs(5);

#[inline]
fn read_u16_le(buf: &[u8], offset: usize) -> Option<u16> {
    let slice = buf.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
pub(super) fn read_u32_le(buf: &[u8], offset: usize) -> Option<u32> {
    let slice = buf.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[inline]
fn read_u64_le(buf: &[u8], offset: usize) -> Option<u64> {
    let slice = buf.get(offset..offset.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn read_bbolt_meta(buf: &[u8], page_offset: usize) -> Option<(u64, u64)> {
    // Meta payload starts after 16-byte page header:
    // +16: magic(u32), +20: version(u32), +24: pageSize(u32), +28: flags(u32),
    // +32: root bucket (pgid u64 @ +32, seq u64 @ +40), +64: txid(u64)
    let magic = read_u32_le(buf, page_offset.checked_add(16)?)?;
    if magic != BBOLT_MAGIC {
        return None;
    }
    let root_pgid = read_u64_le(buf, page_offset.checked_add(32)?)?;
    let txid = read_u64_le(buf, page_offset.checked_add(64)?)?;
    Some((root_pgid, txid))
}

fn page_offset_checked(buf: &[u8], pgid: u64, page_size: usize) -> Option<usize> {
    let pgid_usize = usize::try_from(pgid).ok()?;
    let off = pgid_usize.checked_mul(page_size)?;
    if off.checked_add(PAGE_HEADER_LEN)? > buf.len() {
        return None;
    }
    Some(off)
}

fn walk_bbolt_page(
    buf: &[u8],
    pgid: u64,
    page_size: usize,
    in_records_bucket: bool,
    depth: usize,
    visited: &mut HashSet<u64>,
    out: &mut Vec<(String, Vec<u8>)>,
) {
    if depth >= MAX_BBOLT_DEPTH || out.len() >= MAX_CLI_BUILD_RECORDS * 2 || !visited.insert(pgid) {
        return;
    }
    let Some(off) = page_offset_checked(buf, pgid, page_size) else {
        return;
    };
    let Some(flags) = read_u16_le(buf, off + 8) else {
        return;
    };
    let Some(count) = read_u16_le(buf, off + 10) else {
        return;
    };

    if (flags & FLAG_BRANCH) != 0 {
        for i in 0..usize::from(count) {
            let Some(elem) = off.checked_add(PAGE_HEADER_LEN + i * BRANCH_ELEM_LEN) else {
                break;
            };
            let Some(child_pgid) = read_u64_le(buf, elem + 8) else {
                break;
            };
            walk_bbolt_page(
                buf,
                child_pgid,
                page_size,
                in_records_bucket,
                depth + 1,
                visited,
                out,
            );
        }
        return;
    }

    if (flags & FLAG_LEAF) == 0 {
        return;
    }

    for i in 0..usize::from(count) {
        let Some(elem) = off.checked_add(PAGE_HEADER_LEN + i * LEAF_ELEM_LEN) else {
            break;
        };
        let (Some(eflags), Some(pos), Some(ksize), Some(vsize)) = (
            read_u32_le(buf, elem),
            read_u32_le(buf, elem + 4),
            read_u32_le(buf, elem + 8),
            read_u32_le(buf, elem + 12),
        ) else {
            break;
        };

        let (Ok(pos_u), Ok(ksize_u), Ok(vsize_u)) = (
            usize::try_from(pos),
            usize::try_from(ksize),
            usize::try_from(vsize),
        ) else {
            continue;
        };
        let Some(key_start) = elem.checked_add(pos_u) else {
            continue;
        };
        let Some(val_start) = key_start.checked_add(ksize_u) else {
            continue;
        };
        let Some(val_end) = val_start.checked_add(vsize_u) else {
            continue;
        };
        let Some(key_bytes) = buf.get(key_start..val_start) else {
            continue;
        };
        let Some(val_bytes) = buf.get(val_start..val_end) else {
            continue;
        };

        let key_str = String::from_utf8_lossy(key_bytes).into_owned();
        if (eflags & FLAG_BUCKET_LEAF) != 0 {
            if key_str == "_records" {
                let Some(sub_root) = read_u64_le(val_bytes, 0) else {
                    continue;
                };
                if sub_root == 0 {
                    collect_inline_bucket_entries(
                        val_bytes.get(BUCKET_HEADER_LEN..).unwrap_or_default(),
                        out,
                    );
                } else {
                    walk_bbolt_page(buf, sub_root, page_size, true, depth + 1, visited, out);
                }
            }
        } else if in_records_bucket {
            out.push((key_str, val_bytes.to_vec()));
        }
    }
}

fn collect_inline_bucket_entries(inline_page: &[u8], out: &mut Vec<(String, Vec<u8>)>) {
    let Some(flags) = read_u16_le(inline_page, 8) else {
        return;
    };
    let Some(count) = read_u16_le(inline_page, 10) else {
        return;
    };
    if (flags & FLAG_LEAF) == 0 {
        return;
    }

    for i in 0..usize::from(count) {
        if out.len() >= MAX_CLI_BUILD_RECORDS * 2 {
            break;
        }
        let elem = PAGE_HEADER_LEN + i * LEAF_ELEM_LEN;
        let (Some(eflags), Some(pos), Some(ksize), Some(vsize)) = (
            read_u32_le(inline_page, elem),
            read_u32_le(inline_page, elem + 4),
            read_u32_le(inline_page, elem + 8),
            read_u32_le(inline_page, elem + 12),
        ) else {
            break;
        };
        if (eflags & FLAG_BUCKET_LEAF) != 0 {
            continue;
        }
        let (Ok(pos_u), Ok(ksize_u), Ok(vsize_u)) = (
            usize::try_from(pos),
            usize::try_from(ksize),
            usize::try_from(vsize),
        ) else {
            continue;
        };
        let Some(ks) = elem.checked_add(pos_u) else {
            continue;
        };
        let Some(vs) = ks.checked_add(ksize_u) else {
            continue;
        };
        let Some(ve) = vs.checked_add(vsize_u) else {
            continue;
        };
        let (Some(kb), Some(vb)) = (inline_page.get(ks..vs), inline_page.get(vs..ve)) else {
            continue;
        };
        out.push((String::from_utf8_lossy(kb).into_owned(), vb.to_vec()));
    }
}

fn read_pb_varint(buf: &[u8], idx: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *idx < buf.len() {
        let byte = buf[*idx];
        *idx += 1;
        val |= u64::from(byte & 0x7F).checked_shl(shift)?;
        if (byte & 0x80) == 0 {
            return Some(val);
        }
        shift = shift.checked_add(7)?;
        if shift >= 64 {
            return None;
        }
    }
    None
}

pub(super) enum PbField<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Skip,
}

pub(super) fn next_pb_field<'a>(buf: &'a [u8], idx: &mut usize) -> Option<(u32, PbField<'a>)> {
    if *idx >= buf.len() {
        return None;
    }
    let tag = read_pb_varint(buf, idx)?;
    let fn_num = u32::try_from(tag >> 3).ok()?;
    let wire_type = tag & 0x07;
    match wire_type {
        0 => Some((fn_num, PbField::Varint(read_pb_varint(buf, idx)?))),
        1 => {
            let end = idx.checked_add(8)?;
            if end > buf.len() {
                return None;
            }
            *idx = end;
            Some((fn_num, PbField::Skip))
        }
        2 => {
            let len = usize::try_from(read_pb_varint(buf, idx)?).ok()?;
            let end = idx.checked_add(len)?;
            let slice = buf.get(*idx..end)?;
            *idx = end;
            Some((fn_num, PbField::Bytes(slice)))
        }
        5 => {
            let end = idx.checked_add(4)?;
            if end > buf.len() {
                return None;
            }
            *idx = end;
            Some((fn_num, PbField::Skip))
        }
        _ => None,
    }
}

fn decode_pb_map_entry(buf: &[u8]) -> Option<(String, String)> {
    let mut idx = 0;
    let mut key = None;
    let mut val = None;
    while let Some((fn_num, field)) = next_pb_field(buf, &mut idx) {
        if let PbField::Bytes(raw) = field {
            match fn_num {
                1 => key = Some(String::from_utf8_lossy(raw).into_owned()),
                2 => val = Some(String::from_utf8_lossy(raw).into_owned()),
                _ => {}
            }
        }
    }
    Some((key?, val.unwrap_or_default()))
}

pub(super) fn decode_pb_timestamp_ms(buf: &[u8]) -> Option<i64> {
    let mut idx = 0;
    let mut secs: Option<i64> = None;
    let mut nanos: i64 = 0;
    while let Some((fn_num, field)) = next_pb_field(buf, &mut idx) {
        if let PbField::Varint(v) = field {
            match fn_num {
                1 => secs = i64::try_from(v).ok(),
                2 => nanos = i64::try_from(v).unwrap_or(0),
                _ => {}
            }
        }
    }
    let s = secs?;
    s.checked_mul(1000)
        .and_then(|ms| ms.checked_add(nanos / 1_000_000))
}

fn decode_pb_timestamp_secs(buf: &[u8]) -> Option<i64> {
    decode_pb_timestamp_ms(buf).map(|ms| ms.div_euclid(1000))
}

fn decode_pb_descriptor_digest(buf: &[u8]) -> Option<String> {
    let mut idx = 0;
    while let Some((fn_num, field)) = next_pb_field(buf, &mut idx) {
        if fn_num == 2 {
            if let PbField::Bytes(raw) = field {
                let text = String::from_utf8_lossy(raw).trim().to_string();
                if let Some(hex) = text.strip_prefix("sha256:") {
                    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Some(format!("sha256:{}", hex.to_ascii_lowercase()));
                    }
                }
            }
        }
    }
    None
}

fn decode_pb_rpc_error(buf: &[u8]) -> Option<String> {
    let mut idx = 0;
    let mut message = None;
    while let Some((fn_num, field)) = next_pb_field(buf, &mut idx) {
        if fn_num == 2 {
            if let PbField::Bytes(raw) = field {
                let text = String::from_utf8_lossy(raw).trim().to_string();
                if !text.is_empty() {
                    message = Some(text);
                }
            }
        }
    }
    message
}

fn decode_pb_exporter_image_name(buf: &[u8]) -> Option<String> {
    let mut idx = 0;
    let mut attrs = Vec::new();
    while let Some((fn_num, field)) = next_pb_field(buf, &mut idx) {
        if fn_num == 2 {
            if let PbField::Bytes(raw) = field {
                if let Some((k, v)) = decode_pb_map_entry(raw) {
                    attrs.push((k, v));
                }
            }
        }
    }
    for (k, v) in attrs {
        if k == "name" && !v.trim().is_empty() {
            return v
                .split(',')
                .map(str::trim)
                .find(|s| !s.is_empty())
                .map(ToString::to_string);
        }
    }
    None
}

pub(super) struct DecodedHistoryEntry {
    pub record: BuildRecord,
    pub status_digest: Option<String>,
}

/// Decodes one protobuf `BuildHistoryRecord` (shared by `history.db` and the live gRPC stream).
pub(super) fn decode_buildkit_entry(record_key: &str, raw: &[u8]) -> Option<DecodedHistoryEntry> {
    let mut idx = 0;
    let mut ref_id = record_key.to_string();
    let mut dockerfile = String::from("Dockerfile");
    let mut context_path = String::from("CLI BuildKit context");
    let mut image_tag: Option<String> = None;
    let mut error_message: Option<String> = None;
    let mut created_at: Option<i64> = None;
    let mut completed_at: Option<i64> = None;
    let mut status_digest: Option<String> = None;
    let mut cached_steps: Option<u32> = None;
    let mut total_steps: Option<u32> = None;

    while let Some((fn_num, field)) = next_pb_field(raw, &mut idx) {
        match (fn_num, field) {
            (1, PbField::Bytes(b)) => {
                let s = String::from_utf8_lossy(b).trim().to_string();
                if !s.is_empty() {
                    ref_id = s;
                }
            }
            (3, PbField::Bytes(b)) => {
                if let Some((k, v)) = decode_pb_map_entry(b) {
                    let trimmed = v.trim();
                    if k == "filename" && !trimmed.is_empty() {
                        dockerfile = trimmed.to_string();
                    } else if k == "context" && !trimmed.is_empty() {
                        context_path = if trimmed.starts_with("http://buildkit-session/") {
                            "CLI BuildKit session".to_string()
                        } else {
                            trimmed.to_string()
                        };
                    }
                }
            }
            (4, PbField::Bytes(b)) => {
                if image_tag.is_none() {
                    image_tag = decode_pb_exporter_image_name(b);
                }
            }
            (5, PbField::Bytes(b)) => {
                error_message = decode_pb_rpc_error(b).or(error_message);
            }
            (6, PbField::Bytes(b)) => created_at = decode_pb_timestamp_secs(b),
            (7, PbField::Bytes(b)) => completed_at = decode_pb_timestamp_secs(b),
            (8, PbField::Bytes(b)) => {
                if status_digest.is_none() {
                    status_digest = decode_pb_descriptor_digest(b);
                }
            }
            (15, PbField::Varint(v)) => cached_steps = u32::try_from(v).ok(),
            (16, PbField::Varint(v)) => total_steps = u32::try_from(v).ok(),
            _ => {}
        }
    }

    let started_at = created_at?;
    let duration_ms = match completed_at {
        Some(end) if end >= started_at => u64::try_from(end - started_at).unwrap_or(0) * 1000,
        _ => 0,
    };
    let status = if error_message
        .as_deref()
        .is_some_and(is_cancelled_build_error)
    {
        BuildStatus::Cancelled
    } else if error_message.is_some() {
        BuildStatus::Failed
    } else if completed_at.is_some() {
        BuildStatus::Succeeded
    } else {
        BuildStatus::Running
    };
    let tag = image_tag.unwrap_or_else(|| {
        let short_id: String = ref_id.chars().take(12).collect();
        format!("buildkit:{short_id}")
    });

    Some(DecodedHistoryEntry {
        record: BuildRecord {
            id: ref_id,
            tag,
            context_path,
            dockerfile,
            status,
            started_at,
            duration_ms,
            steps: Vec::new(),
            error_message,
            source: Some("cli".to_string()),
            cached_steps: cached_steps.or_else(|| total_steps.map(|_| 0)),
            total_steps,
        },
        status_digest,
    })
}

/// Returns `true` when a `BuildKit` error means the client aborted the build (e.g. `Ctrl+C`).
fn is_cancelled_build_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("context canceled") || lower.contains("context cancelled")
}

/// Returns `true` when a CLI `BuildKit` record is the same build as a Keel UI build
/// (same tag, started within 5 seconds), so it is never listed twice.
pub fn is_same_build_window(ui: &BuildRecord, cli: &BuildRecord) -> bool {
    ui.tag == cli.tag && ui.started_at.abs_diff(cli.started_at) <= 5
}

pub(super) fn parse_buildkit_history_entries(buf: &[u8]) -> Vec<DecodedHistoryEntry> {
    if buf.len() < PAGE_HEADER_LEN * 2 || buf.len() > MAX_HISTORY_DB_BYTES {
        return Vec::new();
    }
    let Some(page_size_u32) = read_u32_le(buf, 24) else {
        return Vec::new();
    };
    let Ok(page_size) = usize::try_from(page_size_u32) else {
        return Vec::new();
    };
    if !page_size.is_power_of_two() || !(1024..=65536).contains(&page_size) {
        return Vec::new();
    }

    let meta0 = read_bbolt_meta(buf, 0);
    let meta1 = read_bbolt_meta(buf, page_size);
    let root_pgid = match (meta0, meta1) {
        (Some((r0, t0)), Some((r1, t1))) => {
            if t1 > t0 {
                r1
            } else {
                r0
            }
        }
        (Some((r0, _)), None) => r0,
        (None, Some((r1, _))) => r1,
        (None, None) => return Vec::new(),
    };

    let mut raw_entries = Vec::new();
    let mut visited = HashSet::new();
    walk_bbolt_page(
        buf,
        root_pgid,
        page_size,
        false,
        0,
        &mut visited,
        &mut raw_entries,
    );

    let mut entries: Vec<DecodedHistoryEntry> = raw_entries
        .iter()
        .filter_map(|(k, v)| decode_buildkit_entry(k, v))
        .collect();
    entries.sort_by_key(|e| std::cmp::Reverse(e.record.started_at));
    entries.truncate(MAX_CLI_BUILD_RECORDS);
    entries
}

/// Parses raw bytes of `/var/lib/docker/buildkit/history.db` into normalized `BuildRecord` entries.
pub fn parse_buildkit_history_db(buf: &[u8]) -> Vec<BuildRecord> {
    parse_buildkit_history_entries(buf)
        .into_iter()
        .map(|e| e.record)
        .collect()
}

pub(super) async fn read_wsl_file_bytes(path: &str, max_bytes: usize) -> Option<Vec<u8>> {
    let mut cmd = Command::new("wsl.exe");
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.args(["-d", KEEL_WSL_DISTRO, "-u", "root", "--", "cat", path]);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let output = match tokio::time::timeout(WSL_HISTORY_TIMEOUT, cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => out,
        _ => return None,
    };
    if output.stdout.len() > max_bytes {
        warn!(path = %path, bytes = output.stdout.len(), "WSL file exceeded safety byte cap");
        return None;
    }
    Some(output.stdout)
}

/// Reads `BuildKit`'s decoded `history.db` entries (including status digest) from `keel-wsl`.
pub(super) async fn fetch_buildkit_cli_entries() -> Vec<DecodedHistoryEntry> {
    let Some(raw) = read_wsl_file_bytes(BUILDKIT_HISTORY_DB_PATH, MAX_HISTORY_DB_BYTES).await
    else {
        return Vec::new();
    };
    tokio::task::spawn_blocking(move || parse_buildkit_history_entries(&raw))
        .await
        .unwrap_or_default()
}

/// Reads `BuildKit`'s `history.db` from `keel-wsl` via `wsl.exe` (non-fatal if distro/file unavailable).
pub async fn fetch_buildkit_cli_history() -> Vec<BuildRecord> {
    fetch_buildkit_cli_entries()
        .await
        .into_iter()
        .map(|e| e.record)
        .collect()
}

pub(super) async fn fetch_buildkit_status_digest(build_id: &str) -> Option<String> {
    let raw = read_wsl_file_bytes(BUILDKIT_HISTORY_DB_PATH, MAX_HISTORY_DB_BYTES).await?;
    let target = build_id.to_string();
    tokio::task::spawn_blocking(move || {
        parse_buildkit_history_entries(&raw)
            .into_iter()
            .find(|e| e.record.id == target)
            .and_then(|e| e.status_digest)
    })
    .await
    .ok()
    .flatten()
}

fn persisted_history_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join(PERSISTED_BUILD_HISTORY_FILE)
}

/// Loads persisted UI build history from `%LOCALAPPDATA%\Keel\build_history.json` (best-effort).
pub fn load_persisted_build_history(data_dir: &str) -> Vec<BuildRecord> {
    let path = persisted_history_path(data_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    if raw.trim().is_empty() {
        return Vec::new();
    }
    match serde_json::from_str::<Vec<BuildRecord>>(&raw) {
        Ok(mut records) => {
            for r in &mut records {
                if r.source.is_none() {
                    r.source = Some("ui".to_string());
                }
            }
            records.truncate(MAX_CLI_BUILD_RECORDS);
            records
        }
        Err(err) => {
            warn!(error = %err, "Could not parse persisted build_history.json; ignoring");
            Vec::new()
        }
    }
}

/// Persists UI build history atomically to `%LOCALAPPDATA%\Keel\build_history.json`.
pub fn persist_build_history_atomic(data_dir: &str, records: &[BuildRecord]) {
    let path = persisted_history_path(data_dir);
    let Ok(payload) = serde_json::to_string_pretty(records) else {
        return;
    };
    if let Err(err) = write_string_atomic(
        &path,
        &format!("{payload}\n"),
        "BUILD_HISTORY_WRITE_FAILED",
        "Failed to persist Keel build history",
    ) {
        warn!(error = %err, "Failed saving build_history.json");
    }
}

/// Merges persisted UI builds and live `BuildKit` CLI builds, deduplicating overlapping entries.
pub fn merge_build_history(
    ui_records: &[BuildRecord],
    cli_records: &[BuildRecord],
    limit: usize,
) -> Vec<BuildRecord> {
    let mut merged: Vec<BuildRecord> = Vec::with_capacity(ui_records.len() + cli_records.len());
    let mut seen_ids: HashSet<String> = HashSet::new();

    for ui in ui_records {
        if seen_ids.insert(ui.id.clone()) {
            let mut item = ui.clone();
            if item.source.is_none() {
                item.source = Some("ui".to_string());
            }
            merged.push(item);
        }
    }

    for cli in cli_records {
        if seen_ids.contains(&cli.id) {
            continue;
        }
        let matches_ui_window = ui_records.iter().any(|ui| is_same_build_window(ui, cli));
        if matches_ui_window {
            continue;
        }
        if seen_ids.insert(cli.id.clone()) {
            let mut item = cli.clone();
            item.source = Some("cli".to_string());
            merged.push(item);
        }
    }

    merged.sort_by_key(|r| std::cmp::Reverse(r.started_at));
    merged.truncate(limit);
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let byte = u8::try_from(v & 0x7F).expect("low 7 bits fit u8");
            v >>= 7;
            if v == 0 {
                out.push(byte);
                break;
            }
            out.push(byte | 0x80);
        }
    }

    fn pb_bytes(fn_num: u32, bytes: &[u8], out: &mut Vec<u8>) {
        encode_varint((u64::from(fn_num) << 3) | 2, out);
        encode_varint(u64::try_from(bytes.len()).expect("len"), out);
        out.extend_from_slice(bytes);
    }

    fn pb_varint(fn_num: u32, v: u64, out: &mut Vec<u8>) {
        encode_varint(u64::from(fn_num) << 3, out);
        encode_varint(v, out);
    }

    fn pb_map_entry(k: &str, v: &str) -> Vec<u8> {
        let mut out = Vec::new();
        pb_bytes(1, k.as_bytes(), &mut out);
        pb_bytes(2, v.as_bytes(), &mut out);
        out
    }

    fn build_pb_history_record(
        id: &str,
        tag: &str,
        created: u64,
        completed: u64,
        err: Option<&str>,
        cached: Option<u64>,
        total: u64,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        pb_bytes(1, id.as_bytes(), &mut out);
        pb_bytes(3, &pb_map_entry("filename", "Dockerfile"), &mut out);
        pb_bytes(
            3,
            &pb_map_entry("context", "http://buildkit-session/abc123"),
            &mut out,
        );

        let mut exporter = Vec::new();
        pb_bytes(1, b"image", &mut exporter);
        pb_bytes(2, &pb_map_entry("name", tag), &mut exporter);
        pb_bytes(4, &exporter, &mut out);

        if let Some(msg) = err {
            let mut rpc = Vec::new();
            pb_varint(1, 2, &mut rpc);
            pb_bytes(2, msg.as_bytes(), &mut rpc);
            pb_bytes(5, &rpc, &mut out);
        }

        let mut ts_start = Vec::new();
        pb_varint(1, created, &mut ts_start);
        pb_bytes(6, &ts_start, &mut out);

        let mut ts_end = Vec::new();
        pb_varint(1, completed, &mut ts_end);
        pb_bytes(7, &ts_end, &mut out);

        if let Some(c) = cached {
            pb_varint(15, c, &mut out);
        }
        pb_varint(16, total, &mut out);
        out
    }

    fn synthetic_bbolt_with_records(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        const PS: usize = 4096;
        let mut db = vec![0u8; PS * 4];

        // Page 0: meta0 (txid=8, root=2)
        db[16..20].copy_from_slice(&BBOLT_MAGIC.to_le_bytes());
        db[24..28].copy_from_slice(&u32::try_from(PS).expect("ps").to_le_bytes());
        db[32..40].copy_from_slice(&2u64.to_le_bytes());
        db[64..72].copy_from_slice(&8u64.to_le_bytes());

        // Page 2: root leaf pointing to "_records" bucket on page 3
        let p2 = 2 * PS;
        db[p2 + 8..p2 + 10].copy_from_slice(&FLAG_LEAF.to_le_bytes());
        db[p2 + 10..p2 + 12].copy_from_slice(&1u16.to_le_bytes());
        let elem2 = p2 + 16;
        db[elem2..elem2 + 4].copy_from_slice(&FLAG_BUCKET_LEAF.to_le_bytes());
        db[elem2 + 4..elem2 + 8].copy_from_slice(&16u32.to_le_bytes()); // pos relative to elem
        db[elem2 + 8..elem2 + 12].copy_from_slice(&8u32.to_le_bytes()); // "_records"
        db[elem2 + 12..elem2 + 16].copy_from_slice(&16u32.to_le_bytes()); // bucket header
        db[elem2 + 16..elem2 + 24].copy_from_slice(b"_records");
        db[elem2 + 24..elem2 + 32].copy_from_slice(&3u64.to_le_bytes()); // sub_root = 3

        // Page 3: "_records" leaf entries
        let p3 = 3 * PS;
        db[p3 + 8..p3 + 10].copy_from_slice(&FLAG_LEAF.to_le_bytes());
        db[p3 + 10..p3 + 12]
            .copy_from_slice(&u16::try_from(entries.len()).expect("count").to_le_bytes());
        let mut payload_cursor = p3 + 16 + entries.len() * 16;
        for (i, (k, v)) in entries.iter().enumerate() {
            let e = p3 + 16 + i * 16;
            let pos = payload_cursor - e;
            db[e..e + 4].copy_from_slice(&0u32.to_le_bytes());
            db[e + 4..e + 8].copy_from_slice(&u32::try_from(pos).expect("pos").to_le_bytes());
            db[e + 8..e + 12].copy_from_slice(&u32::try_from(k.len()).expect("klen").to_le_bytes());
            db[e + 12..e + 16]
                .copy_from_slice(&u32::try_from(v.len()).expect("vlen").to_le_bytes());
            db[payload_cursor..payload_cursor + k.len()].copy_from_slice(k.as_bytes());
            payload_cursor += k.len();
            db[payload_cursor..payload_cursor + v.len()].copy_from_slice(v);
            payload_cursor += v.len();
        }
        db
    }

    #[test]
    fn parses_synthetic_bbolt_buildkit_records_cleanly() {
        let ok_rec = build_pb_history_record(
            "ref-ok-1",
            "us-west1-docker.pkg.dev/app/web:v1,us-west1-docker.pkg.dev/app/web:latest",
            1_796_617_885,
            1_796_618_186,
            None,
            Some(10),
            20,
        );
        let oom_rec = build_pb_history_record(
            "ref-oom-2",
            "us-west1-docker.pkg.dev/app/web:staging",
            1_796_617_476,
            1_796_617_702,
            Some(
                r#"process "/bin/sh -c npm run build" did not complete successfully: exit code: 134"#,
            ),
            None,
            19,
        );

        let bytes = synthetic_bbolt_with_records(&[("ref-ok-1", ok_rec), ("ref-oom-2", oom_rec)]);
        let parsed = parse_buildkit_history_db(&bytes);
        assert_eq!(parsed.len(), 2);

        assert_eq!(parsed[0].id, "ref-ok-1");
        assert_eq!(parsed[0].tag, "us-west1-docker.pkg.dev/app/web:v1");
        assert_eq!(parsed[0].status, BuildStatus::Succeeded);
        assert_eq!(parsed[0].duration_ms, 301_000);
        assert_eq!(parsed[0].cached_steps, Some(10));
        assert_eq!(parsed[0].total_steps, Some(20));
        assert_eq!(parsed[0].source.as_deref(), Some("cli"));

        assert_eq!(parsed[1].id, "ref-oom-2");
        assert_eq!(parsed[1].status, BuildStatus::Failed);
        assert!(parsed[1]
            .error_message
            .as_deref()
            .unwrap_or("")
            .contains("exit code: 134"));
    }

    #[test]
    fn ctrl_c_context_canceled_record_maps_to_cancelled_status() {
        let rec = build_pb_history_record(
            "ref-cancel",
            "app:dev",
            1_796_617_000,
            1_796_617_010,
            Some("context canceled"),
            None,
            4,
        );
        let entry = decode_buildkit_entry("ref-cancel", &rec).expect("decodes");
        assert_eq!(entry.record.status, BuildStatus::Cancelled);
        assert_eq!(entry.record.duration_ms, 10_000);
    }

    #[test]
    fn corrupt_or_empty_history_db_returns_empty_safely() {
        assert_eq!(parse_buildkit_history_db(&[]), Vec::<BuildRecord>::new());
        assert_eq!(
            parse_buildkit_history_db(b"not a bbolt db at all"),
            Vec::<BuildRecord>::new()
        );
    }

    #[test]
    fn merge_build_history_deduplicates_matching_ui_builds() {
        let ui = vec![BuildRecord {
            id: "ui-1".to_string(),
            tag: "app:latest".to_string(),
            context_path: r"C:\dev\app".to_string(),
            dockerfile: "Dockerfile".to_string(),
            status: BuildStatus::Succeeded,
            started_at: 1000,
            duration_ms: 4000,
            steps: Vec::new(),
            error_message: None,
            source: Some("ui".to_string()),
            cached_steps: Some(2),
            total_steps: Some(4),
        }];
        let cli = vec![
            BuildRecord {
                id: "bk-dup".to_string(),
                tag: "app:latest".to_string(),
                context_path: "CLI BuildKit session".to_string(),
                dockerfile: "Dockerfile".to_string(),
                status: BuildStatus::Succeeded,
                started_at: 1002,
                duration_ms: 4000,
                steps: Vec::new(),
                error_message: None,
                source: Some("cli".to_string()),
                cached_steps: Some(2),
                total_steps: Some(4),
            },
            BuildRecord {
                id: "bk-cli-only".to_string(),
                tag: "oms:prod".to_string(),
                context_path: "CLI BuildKit session".to_string(),
                dockerfile: "Dockerfile".to_string(),
                status: BuildStatus::Succeeded,
                started_at: 2000,
                duration_ms: 12_000,
                steps: Vec::new(),
                error_message: None,
                source: Some("cli".to_string()),
                cached_steps: Some(5),
                total_steps: Some(10),
            },
        ];

        let merged = merge_build_history(&ui, &cli, 50);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].id, "bk-cli-only");
        assert_eq!(merged[0].source.as_deref(), Some("cli"));
        assert_eq!(merged[1].id, "ui-1");
        assert_eq!(merged[1].source.as_deref(), Some("ui"));
    }
}
